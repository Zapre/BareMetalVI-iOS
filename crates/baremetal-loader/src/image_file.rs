//! An image laid out in a file as it is in memory, so it can be mapped
//! instead of copied: a mapping of it costs memory only for the pages
//! written, where a copy makes the whole image dirty (about 130 MB of
//! footprint for the title's executable, on a phone with a hard limit).
//!
//! The file holds the headers at 0 and each section's data at its RVA, with
//! zeros between, and is padded to whole pages: what `NativeImage::map`
//! copies into a fresh mapping, unrelocated (laid out for the preferred base).

use std::ops::Range;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use baremetal_pe::ImageInfo;
use baremetal_pe::layout;

/// Bumped when the layout of the files changes, so old ones are not used.
const FORMAT: u32 = 1;

/// The pieces of `original` an image holds once mapped, as (RVA, file
/// range): the headers, then each section's data (no more of it than its
/// virtual size). Checked against the file and against `len`, the image's
/// mapped length.
pub fn pieces(original: &[u8], info: &ImageInfo, len: usize) -> Result<Vec<(usize, Range<usize>)>> {
    let opt = layout::optional_header_offset(original).context("no optional header")?;
    // SizeOfHeaders is at offset 60 of the optional header.
    let headers = layout::read_u32(original, opt + 60).context("no SizeOfHeaders")? as usize;
    let mut out = vec![(0, 0..headers.min(original.len()))];
    for s in &info.sections {
        let size = if s.virtual_size == 0 { s.file_size } else { s.file_size.min(s.virtual_size) };
        let from = s.file_offset as usize;
        out.push((s.rva as usize, from..from.checked_add(size as usize).context("section overflows")?));
    }
    for (rva, range) in &out {
        if range.end > original.len() {
            bail!("section data {:#x}+{:#x} past the file", range.start, range.len());
        }
        if rva.checked_add(range.len()).is_none_or(|end| end > len) {
            bail!("section at {rva:#x}+{:#x} past the image", range.len());
        }
    }
    Ok(out)
}

/// The image's mapped length for pages of `page` bytes.
pub fn mapped_len(info: &ImageInfo, page: usize) -> usize {
    (info.size_of_image as usize).next_multiple_of(page)
}

/// Where the laid-out copy of the executable `exe` is kept under `dir`: its
/// name says which file it came from (name, size, modification time), so a
/// new executable gets a new copy.
pub fn path_for(dir: &Path, exe: &Path) -> Result<PathBuf> {
    let meta = std::fs::metadata(exe).with_context(|| format!("reading {}", exe.display()))?;
    let modified = meta.modified()?.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let name = exe.file_name().unwrap_or_default().to_string_lossy();
    Ok(dir.join(format!("{name}.{}.{}.{}.v{FORMAT}.image", meta.len(), modified.as_secs(), modified.subsec_nanos())))
}

/// Writes `original` laid out as mapped to `path`, `len` bytes long, through
/// a file beside it renamed into place, so a file at `path` is always whole.
/// Other laid-out copies in the folder (older executables) are removed.
pub fn write(original: &[u8], info: &ImageInfo, len: usize, path: &Path) -> Result<()> {
    let pieces = pieces(original, info, len)?;
    let dir = path.parent().context("no folder")?;
    std::fs::create_dir_all(dir)?;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            if entry.path() != path && entry.path().extension().is_some_and(|e| e == "image" || e == "partial") {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    let partial = path.with_extension("partial");
    let file = std::fs::File::create(&partial).with_context(|| format!("creating {}", partial.display()))?;
    file.set_len(len as u64)?;
    for (rva, range) in pieces {
        write_at(&file, &original[range], rva as u64)?;
    }
    file.sync_all()?;
    drop(file);
    std::fs::rename(&partial, path)?;
    Ok(())
}

fn write_at(file: &std::fs::File, mut data: &[u8], mut at: u64) -> std::io::Result<()> {
    while !data.is_empty() {
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::write_at(file, data, at)?;
        #[cfg(windows)]
        let n = std::os::windows::fs::FileExt::seek_write(file, data, at)?;
        if n == 0 {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        data = &data[n..];
        at += n as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A PE with two sections: one whose virtual size is under its file
    /// size, one of zeros only (no file data).
    fn image() -> Vec<u8> {
        let mut pe = vec![0u8; 0x600];
        let put16 = |d: &mut [u8], at: usize, v: u16| d[at..at + 2].copy_from_slice(&v.to_le_bytes());
        let put32 = |d: &mut [u8], at: usize, v: u32| d[at..at + 4].copy_from_slice(&v.to_le_bytes());
        pe[0..2].copy_from_slice(b"MZ");
        put32(&mut pe, 0x3C, 0x40);
        pe[0x40..0x44].copy_from_slice(b"PE\0\0");
        put16(&mut pe, 0x44, baremetal_pe::MACHINE_AMD64);
        put16(&mut pe, 0x46, 2);
        put16(&mut pe, 0x54, 240);
        put16(&mut pe, 0x56, 0x2022);
        let opt = 0x58;
        put16(&mut pe, opt, 0x20B);
        pe[opt + 24..opt + 32].copy_from_slice(&0x1_4000_0000u64.to_le_bytes());
        put32(&mut pe, opt + 32, 0x1000);
        put32(&mut pe, opt + 36, 0x200);
        put32(&mut pe, opt + 56, 0x3800);
        put32(&mut pe, opt + 60, 0x200);
        put32(&mut pe, opt + 108, 16);
        let sec = opt + 240;
        pe[sec..sec + 5].copy_from_slice(b".data");
        put32(&mut pe, sec + 8, 0x180); // virtual size under the file size
        put32(&mut pe, sec + 12, 0x1000);
        put32(&mut pe, sec + 16, 0x400);
        put32(&mut pe, sec + 20, 0x200);
        let sec = sec + 40;
        pe[sec..sec + 4].copy_from_slice(b".bss");
        put32(&mut pe, sec + 8, 0x1800);
        put32(&mut pe, sec + 12, 0x2000);
        for (i, b) in pe[0x200..0x600].iter_mut().enumerate() {
            *b = (i % 251) as u8 + 1;
        }
        pe
    }

    /// The file holds each piece where the mapping would, zeros elsewhere,
    /// whole pages long.
    #[test]
    fn a_written_image_is_laid_out_as_mapped() {
        let pe = image();
        let info = ImageInfo::parse(&pe).unwrap();
        let len = mapped_len(&info, 0x4000);
        assert_eq!(len, 0x4000);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.exe.1.2.3.v1.image");
        std::fs::write(dir.path().join("old.image"), b"stale").unwrap();
        write(&pe, &info, len, &path).unwrap();
        let file = std::fs::read(&path).unwrap();
        let mut want = vec![0u8; len];
        want[..0x200].copy_from_slice(&pe[..0x200]);
        want[0x1000..0x1180].copy_from_slice(&pe[0x200..0x380]);
        assert_eq!(file.len(), want.len());
        assert!(file == want, "the file is not the mapped layout");
        assert!(!dir.path().join("old.image").exists(), "an older copy is left");
    }

    /// Data past the file or the image is refused, not written.
    #[test]
    fn pieces_past_the_file_or_image_are_refused() {
        let pe = image();
        let info = ImageInfo::parse(&pe).unwrap();
        assert!(pieces(&pe[..0x300], &info, 0x4000).is_err());
        assert!(pieces(&pe, &info, 0x1100).is_err());
        assert_eq!(pieces(&pe, &info, 0x4000).unwrap().len(), 3);
    }

    /// A new executable (another size or time) gets another file name.
    #[test]
    fn the_path_names_the_executable() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("title.exe");
        std::fs::write(&exe, b"one").unwrap();
        let first = path_for(dir.path(), &exe).unwrap();
        std::fs::write(&exe, b"three").unwrap();
        assert_ne!(path_for(dir.path(), &exe).unwrap(), first);
    }
}
