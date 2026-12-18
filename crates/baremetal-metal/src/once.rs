//! The pipeline archive files of the compile-once stage (`baremetal_gpu::native::compile_once`):
//! what the stage may write, and which of its files the archive loads. Builds on every host.
//!
//! The stage makes thousands of pipelines into archive files named `once-…` in the library cache
//! folder ([`PREFIX`]). The archive (`archive::Archive::open`) loads them beside the run files and
//! outside the run files' caps (2 GiB, 64 files): newest first while they fit in the stage's
//! budget. A file Metal refuses (another OS or GPU) is deleted there, as a run file is.
//!
//! The budget and the free space the stage leaves are in [`LIMITS`], a text file of `name=value`
//! lines in [`FOLDER`] that the PC can serve (no switch): `archive_gb` (default [`ARCHIVE_GB`])
//! and `keep_free_gb` (default [`KEEP_FREE_GB`]). [`NO_LOAD`] in the same folder, written by the
//! stage when loading its files was seen to cost the app's footprint, keeps them unloaded.

use std::path::{Path, PathBuf};

/// The stage's folder in the library cache folder: its list, progress and limits.
pub const FOLDER: &str = "compile-once";
/// The limits file in [`FOLDER`].
pub const LIMITS: &str = "limits";
/// Present in [`FOLDER`]: the archive loads none of the stage's files.
pub const NO_LOAD: &str = "no-load";
/// The start of the stage's archive file names (then the GPU's hash, as the run files').
pub const PREFIX: &str = "once-";
/// The most bytes of archive files the stage writes, unless [`LIMITS`] says other.
pub const ARCHIVE_GB: f64 = 4.0;
/// The free space the stage leaves on the phone, unless [`LIMITS`] says other.
pub const KEEP_FREE_GB: f64 = 6.0;

const GB: f64 = (1u64 << 30) as f64;

/// The stage's limits, in bytes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
    pub archive_bytes: u64,
    pub keep_free: u64,
}

impl Limits {
    /// From a [`LIMITS`] file's text; a line not understood leaves its default.
    pub fn parse(text: &str) -> Limits {
        let gb = |name: &str, default: f64| {
            text.lines()
                .filter_map(|l| l.split_once('='))
                .filter(|(n, _)| n.trim() == name)
                .filter_map(|(_, v)| v.trim().parse::<f64>().ok())
                .rfind(|v| v.is_finite() && *v >= 0.0)
                .unwrap_or(default)
        };
        Limits {
            archive_bytes: (gb("archive_gb", ARCHIVE_GB) * GB) as u64,
            keep_free: (gb("keep_free_gb", KEEP_FREE_GB) * GB) as u64,
        }
    }

    /// The limits of the library cache folder `dir`.
    pub fn of(dir: &Path) -> Limits {
        Limits::parse(&std::fs::read_to_string(dir.join(FOLDER).join(LIMITS)).unwrap_or_default())
    }
}

/// The stage's archive files in `dir` (any GPU's), newest first, with their sizes.
pub fn files(dir: &Path) -> Vec<(PathBuf, u64)> {
    let mut found: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let meta = e.metadata().ok()?;
            (name.starts_with(PREFIX) && name.ends_with(".metalarchive")).then(|| (meta.modified().ok(), e.path(), meta.len()))
        })
        .collect();
    found.sort_by(|a, b| (b.0, &b.1).cmp(&(a.0, &a.1)));
    found.into_iter().map(|(_, p, len)| (p, len)).collect()
}

/// Which of `sizes` (newest first) the archive loads: newest first while their sum stays within
/// `budget`; one that does not fit is passed over, and a smaller older one may still fit.
pub fn to_load(sizes: &[u64], budget: u64) -> Vec<bool> {
    let mut total = 0u64;
    sizes
        .iter()
        .map(|&len| match total.checked_add(len).filter(|&t| t <= budget) {
            Some(t) => {
                total = t;
                true
            }
            None => false,
        })
        .collect()
}

/// Whether the archive is to load the stage's files of library cache folder `dir`.
pub fn loads(dir: &Path) -> bool {
    !dir.join(FOLDER).join(NO_LOAD).exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_take_their_defaults_unless_the_file_names_others() {
        let gib = 1u64 << 30;
        assert_eq!(Limits::parse(""), Limits { archive_bytes: 4 * gib, keep_free: 6 * gib });
        let l = Limits::parse("# from the PC\narchive_gb = 8\nkeep_free_gb=2.5\nother=1\n");
        assert_eq!(l, Limits { archive_bytes: 8 * gib, keep_free: 5 * gib / 2 });
        // Not understood, negative or not finite: the default; the last good line wins.
        let l = Limits::parse("archive_gb=lots\nkeep_free_gb=-1\narchive_gb=NaN\n");
        assert_eq!(l, Limits { archive_bytes: 4 * gib, keep_free: 6 * gib });
        assert_eq!(Limits::parse("archive_gb=1\narchive_gb=2").archive_bytes, 2 * gib);
        assert_eq!(Limits::parse("archive_gb=0").archive_bytes, 0);
    }

    #[test]
    fn the_newest_files_load_while_they_fit_the_budget() {
        assert_eq!(to_load(&[40, 30, 20, 10], 100), [true, true, true, true]);
        assert_eq!(to_load(&[40, 30, 50, 10], 100), [true, true, false, true], "a large one passed over");
        assert_eq!(to_load(&[120, 10], 100), [false, true]);
        assert_eq!(to_load(&[10], 0), [false], "a budget of 0 loads none");
        assert!(to_load(&[], 100).is_empty());
    }

    #[test]
    fn the_stages_files_are_listed_newest_first_and_others_left_out() {
        let dir = std::env::temp_dir().join(format!("once-files-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join(FOLDER)).unwrap();
        let old = dir.join("once-0a1b2c3d-1-2-0.metalarchive");
        std::fs::write(&old, [0u8; 30]).unwrap();
        let file = std::fs::File::options().write(true).open(&old).unwrap();
        file.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(60)).unwrap();
        std::fs::write(dir.join("once-0a1b2c3d-1-2-1.metalarchive"), [0u8; 10]).unwrap();
        std::fs::write(dir.join("pipelines-0a1b2c3d-1-2-0.metalarchive"), [0u8; 5]).unwrap();
        std::fs::write(dir.join("once-0a1b2c3d-1-2-2.metalarchive.tmp"), [0u8; 5]).unwrap();
        let found: Vec<u64> = files(&dir).into_iter().map(|f| f.1).collect();
        assert_eq!(found, [10, 30]);
        assert!(loads(&dir));
        std::fs::write(dir.join(FOLDER).join(NO_LOAD), "").unwrap();
        assert!(!loads(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
