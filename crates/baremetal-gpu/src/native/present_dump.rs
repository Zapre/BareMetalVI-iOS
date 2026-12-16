//! `BAREMETAL_DUMP_PRESENTS=<dir>,<frame>[,<frame>...]`: the planes each listed present shows,
//! saved as `<dir>/present_<frame>.ppm` for the first (#59) and `present_<frame>_plane<n>.ppm` with
//! `present_<frame>_plane<n>_alpha.pgm` for each plane over it ([`super::present_planes`]). Frames count presents from 1, as the `present=`
//! field of the `frame targets` and `targets dumped of this frame` log lines does, so a dump can
//! be asked for by frame number instead of by seconds (`BAREMETAL_DUMP_TARGETS`).
//!
//! The dump runs on the submit thread after that present's work went to the GPU: an internal
//! host-only fence signal queued behind it on the presenting queue says when the GPU has finished,
//! and only then is the captured host texture read, so the image is the finished frame. The wait
//! holds back only the listed frames. Each plane's line says how many texels hold a colour and how
//! many an alpha, so the log alone tells an empty plane from a drawn one.
//!
//! Off, it costs one read of a value made once per run; the switch is read once.

use super::glue::with_title;
use super::present_planes::supported_format;
use baremetal_backend::resources::{Format, ResourceBackend};
use baremetal_metal::gfx::Texture;
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// The folder and the frames of `BAREMETAL_DUMP_PRESENTS`.
#[derive(Debug, PartialEq, Eq)]
struct Asked {
    dir: String,
    frames: BTreeSet<u64>,
}

/// `<dir>,<frame>[,<frame>...]`; an error, with the reason, for no folder or no frame. A part that
/// is not a frame number (1 or more) makes the whole value invalid: a typo must not silently
/// dump nothing.
fn parse(value: &str) -> Result<Asked, String> {
    let mut parts = value.split(',').map(str::trim);
    let dir = parts
        .next()
        .filter(|d| !d.is_empty())
        .ok_or("no folder")?
        .to_owned();
    let mut frames = BTreeSet::new();
    for p in parts.filter(|p| !p.is_empty()) {
        match p.parse::<u64>() {
            Ok(n) if n > 0 => frames.insert(n),
            _ => return Err(format!("`{p}` is not a frame number (1 or more)")),
        };
    }
    if frames.is_empty() {
        return Err("no frame number".into());
    }
    Ok(Asked { dir, frames })
}

/// The switch, read once.
fn asked() -> Option<&'static Asked> {
    static ASKED: OnceLock<Option<Asked>> = OnceLock::new();
    ASKED
        .get_or_init(|| {
            let v = baremetal_core::switches::DUMP_PRESENTS.var().ok()?;
            parse(&v)
                .map_err(|e| tracing::warn!(value = v, "BAREMETAL_DUMP_PRESENTS ignored: {e}"))
                .ok()
        })
        .as_ref()
}

/// Presents seen so far (only counted while the switch is on): the frame number of the present
/// being run. One `Job::Present` runs per title present, in order, so this follows `PRESENTS`.
static SEEN: AtomicU64 = AtomicU64::new(0);

/// How long a dump waits for the GPU to finish its frame before it reads what is there.
const GPU_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

enum Prepared {
    Dump {
        w: usize,
        h: usize,
        format: Format,
        tex: Rc<Texture>,
    },
    NotFound,
    UnsupportedFormat {
        w: usize,
        h: usize,
        format: Format,
    },
    SizeMismatch {
        w: usize,
        h: usize,
        host_w: usize,
        host_h: usize,
        format: Format,
    },
}

/// A present of title textures `keys` on title queue `queue` was handed to the title
/// (`glue::present_now`). Dumps it if its frame is listed.
pub(crate) fn presented(queue: usize, keys: &[usize]) {
    let Some(asked) = asked() else { return };
    let frame = SEEN.fetch_add(1, Ordering::Relaxed) + 1;
    if !asked.frames.contains(&frame) {
        return;
    }
    if keys.is_empty() {
        return;
    }
    // Capture each plane's metadata and clone its host `Rc<Texture>` under TITLE before releasing
    // the lock to wait: no key is dereferenced after waiting. One internal signal covers them all.
    let Some((planes, signal)) = with_title(|t| {
        let mut planes = Vec::with_capacity(keys.len());
        for (i, &key) in keys.iter().enumerate() {
            planes.push((i, key, prepare(t, key)));
        }
        let any = planes.iter().any(|(_, _, p)| matches!(p, Prepared::Dump { .. }));
        let signal = if any { t.signal_internal(queue, frame).err() } else { None };
        (planes, signal)
    }) else {
        return;
    };
    let mut dumps = Vec::new();
    for (plane, key, prepared) in planes {
        match prepared {
            Prepared::Dump { w, h, format, tex } => dumps.push((plane, w, h, format, tex)),
            Prepared::NotFound => {
                tracing::info!(present = frame, plane, key = format!("{key:#x}"), "presented frame not dumped (texture not found)");
            }
            Prepared::UnsupportedFormat { w, h, format } => {
                tracing::info!(present = frame, plane, w, h, format = ?format, "presented frame not dumped (unsupported format)");
            }
            Prepared::SizeMismatch { w, h, host_w, host_h, format } => {
                tracing::info!(present = frame, plane, w, h, host_w, host_h, format = ?format, "presented frame not dumped (host texture size mismatch)");
            }
        }
    }
    if let Some(error) = signal {
        tracing::warn!(present = frame, %error, "presented frame not dumped (failed to queue GPU signal)");
        with_title(|_| drop(dumps));
        return;
    }
    if dumps.is_empty() {
        return;
    }
    let start = std::time::Instant::now();
    let finished = loop {
        // The lock is let go between polls: other threads keep the held queues moving.
        let reached = with_title(|t| t.poll_internal());
        match reached {
            Some(v) if v >= frame => break true,
            None => break false,
            Some(_) if start.elapsed() >= GPU_WAIT => break false,
            Some(_) => std::thread::sleep(std::time::Duration::from_millis(1)),
        }
    };
    let waited_ms = start.elapsed().as_millis() as u64;
    for (plane, w, h, format, tex) in dumps {
        let Some(raw) = with_title(|t| {
            let mut raw = vec![0u8; w * h * 4];
            t.host.backend.read_texture(&tex, 0, 0, &mut raw, w * 4, w * h * 4);
            // Drop `Rc<Texture>` under `TITLE`, matching every other clone/drop of host `Rc`s.
            drop(tex);
            raw
        }) else {
            return;
        };
        let (coloured, covering) = super::present_planes::coverage(format, &raw, w * h);
        let name = super::present_planes::picture_name(frame, plane);
        let mut written = write(&asked.dir, &name, &super::present_planes::ppm(w, h, format, &raw));
        if let Some(alpha) = super::present_planes::alpha_name(frame, plane) {
            written &= write(&asked.dir, &alpha, &super::present_planes::alpha_pgm(w, h, format, &raw));
        }
        if written {
            tracing::info!(
                present = frame,
                plane,
                file = name,
                w,
                h,
                format = ?format,
                coloured,
                covering,
                finished,
                waited_ms,
                "presented frame dumped"
            );
        }
    }
}

/// What a dump of the plane `key` needs, read under TITLE.
fn prepare(t: &mut super::glue::MetalTitle, key: usize) -> Prepared {
    let Some(tex) = t.texture_of(key) else {
        return Prepared::NotFound;
    };
    let Some(desc) = t.title_desc(key) else {
        return Prepared::NotFound;
    };
    let (w, h) = (desc.width, desc.height);
    let format = tex.format();
    if !supported_format(desc.format) || !supported_format(format) {
        return Prepared::UnsupportedFormat { w, h, format: desc.format };
    }
    let (host_w, host_h) = tex.dimensions();
    if w == 0 || h == 0 || (host_w, host_h) != (w, h) || w.checked_mul(h).and_then(|n| n.checked_mul(4)).is_none() {
        return Prepared::SizeMismatch { w, h, host_w, host_h, format };
    }
    Prepared::Dump { w, h, format, tex }
}

/// A dump switch's folder: on iOS a relative one is under `Documents` (`logs/dumps` lands in
/// `Documents/logs/dumps`, which the app's log push and report zip take), since the container's
/// path changes with every install and the app's working folder is not writable. Elsewhere, and
/// for an absolute path, as given.
pub(crate) fn dump_dir(dir: &str) -> std::path::PathBuf {
    under(dir, baremetal_core::sandbox::documents())
}

fn under(dir: &str, documents: Option<std::path::PathBuf>) -> std::path::PathBuf {
    let path = std::path::Path::new(dir);
    match documents {
        Some(docs) if path.is_relative() => docs.join(path),
        _ => path.to_path_buf(),
    }
}

/// Writes `bytes` to `dir/name`, making the folder first. The first failure is logged, later
/// ones are not.
fn write(dir: &str, name: &str, bytes: &[u8]) -> bool {
    static WARNED: AtomicBool = AtomicBool::new(false);
    let dir = &dump_dir(dir);
    let result = std::fs::create_dir_all(dir).and_then(|()| std::fs::write(dir.join(name), bytes));
    if let Err(e) = &result
        && !WARNED.swap(true, Ordering::Relaxed)
    {
        tracing::warn!(
            error = %e,
            "presented frame {} not written (later failures are not logged)",
            dir.join(name).display()
        );
    }
    result.is_ok()
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_relative_dump_folder_is_under_documents_where_there_are_documents() {
        let docs = std::path::PathBuf::from("/var/mobile/Containers/Data/Application/X/Documents");
        assert_eq!(super::under("logs/dumps", Some(docs.clone())), docs.join("logs/dumps"));
        assert_eq!(super::under("/tmp/dumps", Some(docs)), std::path::PathBuf::from("/tmp/dumps"));
        assert_eq!(super::under("logs/dumps", None), std::path::PathBuf::from("logs/dumps"));
    }

    use super::*;

    #[test]
    fn a_value_names_a_folder_and_frames() {
        let a = parse("/tmp/x, 300,120,,120").unwrap();
        assert_eq!(a.dir, "/tmp/x");
        assert_eq!(a.frames.into_iter().collect::<Vec<_>>(), [120, 300]);
    }

    #[test]
    fn a_value_without_a_folder_or_frame_or_with_a_typo_is_refused() {
        assert!(parse("").is_err());
        assert!(parse(",5").is_err());
        assert!(parse("/tmp/x").is_err());
        assert!(parse("/tmp/x,").is_err());
        assert!(parse("/tmp/x,0").is_err());
        assert!(parse("/tmp/x,12;13").is_err());
        assert!(parse("/tmp/x,12s").is_err());
    }
}
