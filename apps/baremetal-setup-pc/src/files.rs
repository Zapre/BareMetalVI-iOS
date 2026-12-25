//! Reading and writing at a place in a file, and what the file system says of it.

use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Read as _, Write as _};
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};

/// What a drive reads at once at the least, and what [`Buffer`] begins at.
const PAGE: usize = 4096;

#[cfg(unix)]
fn read_some(file: &File, buf: &mut [u8], at: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buf, at)
}

#[cfg(windows)]
fn read_some(file: &File, buf: &mut [u8], at: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, buf, at)
}

#[cfg(unix)]
fn write_some(file: &File, buf: &[u8], at: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::write_at(file, buf, at)
}

#[cfg(windows)]
fn write_some(file: &File, buf: &[u8], at: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_write(file, buf, at)
}

/// Fills `buf` from `at` on, as far as the file goes, and says how much that was.
pub fn read_up_to(file: &File, buf: &mut [u8], at: u64) -> io::Result<usize> {
    let mut got = 0;
    while got < buf.len() {
        match read_some(file, &mut buf[got..], at + got as u64) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
        // Past the system's memory a read has to begin at a whole page: only the last one ends elsewhere.
        if got % PAGE != 0 {
            break;
        }
    }
    Ok(got)
}

/// Fills `buf` from `at` on; a file that ends before is an error.
pub fn read_at(file: &File, mut buf: &mut [u8], mut at: u64) -> io::Result<()> {
    while !buf.is_empty() {
        match read_some(file, buf, at) {
            Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
            Ok(n) => {
                buf = &mut buf[n..];
                at += n as u64;
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

pub fn write_at(file: &File, mut buf: &[u8], mut at: u64) -> io::Result<()> {
    while !buf.is_empty() {
        match write_some(file, buf, at) {
            Ok(0) => return Err(ErrorKind::WriteZero.into()),
            Ok(n) => {
                buf = &buf[n..];
                at += n as u64;
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Bytes that begin at a whole page.
pub struct Buffer {
    bytes: Vec<u8>,
    from: usize,
    len: usize,
}

impl Buffer {
    /// `len` bytes, rounded up to whole pages.
    pub fn new(len: usize) -> Buffer {
        let len = len.next_multiple_of(PAGE);
        let bytes = vec![0; len + PAGE];
        let from = bytes.as_ptr().align_offset(PAGE);
        Buffer { bytes, from, len }
    }
}

impl Deref for Buffer {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.bytes[self.from..self.from + self.len]
    }
}

impl DerefMut for Buffer {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.bytes[self.from..self.from + self.len]
    }
}

/// Opens a file that is read from one end to the other.
pub fn open(path: &Path) -> io::Result<File> {
    let mut how = OpenOptions::new();
    how.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_SEQUENTIAL_SCAN;
        how.custom_flags(FILE_FLAG_SEQUENTIAL_SCAN);
    }
    how.open(path)
}

/// Opens a file to see what lies on the drive, not what the system still has of it in memory. Read it with a
/// [`Buffer`], from places that are whole pages.
pub fn open_on_the_drive(path: &Path) -> io::Result<File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_NO_BUFFERING, FILE_FLAG_SEQUENTIAL_SCAN,
        };
        let flags = FILE_FLAG_NO_BUFFERING | FILE_FLAG_SEQUENTIAL_SCAN;
        let direct = OpenOptions::new().read(true).custom_flags(flags).open(path);
        // Folders of other computers may not know this way. Reading them in the usual one is still a check.
        if let Ok(file) = direct {
            return Ok(file);
        }
    }
    open(path)
}

/// Lists and notes are never longer than this. Whatever is, is something else, and is not read into memory.
pub const LONGEST_TEXT: u64 = 32 << 20;

/// The text of a list or of notes. An error if the file is longer than any of them.
pub fn read_text(path: &Path) -> io::Result<String> {
    let mut text = String::new();
    let file = File::open(path)?.take(LONGEST_TEXT + 1);
    std::io::BufReader::new(file).read_to_string(&mut text)?;
    match text.len() as u64 > LONGEST_TEXT {
        true => Err(ErrorKind::InvalidData.into()),
        false => Ok(text),
    }
}

/// `path` as the system itself calls it: without a way round (`..`, a link), and in one spelling. What is not there
/// yet keeps its name behind the last folder that is.
pub fn resolved(path: &Path) -> PathBuf {
    for there in path.ancestors() {
        if let Ok(known) = std::fs::canonicalize(there) {
            let rest = path.strip_prefix(there).unwrap_or(Path::new(""));
            return if rest.as_os_str().is_empty() {
                known
            } else {
                known.join(rest)
            };
        }
    }
    path.to_owned()
}

/// Whether both are the same file or folder, however they are spelled.
pub fn same(a: &Path, b: &Path) -> bool {
    a == b || std::fs::canonicalize(a).is_ok_and(|a| std::fs::canonicalize(b).is_ok_and(|b| a == b))
}

/// The size of the file at `path`; `None`: there is no file.
pub fn size(path: &Path) -> Option<u64> {
    std::fs::metadata(path)
        .ok()
        .filter(|m| m.is_file())
        .map(|m| m.len())
}

/// When a file was changed last, in nanoseconds since 1970, to the last digit as Python says it: the notes of a
/// set are read by both tools.
pub fn changed(meta: &Metadata) -> u64 {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        // The system counts tenths of microseconds since 1601.
        const SINCE_1601: u64 = 116_444_736_000_000_000;
        meta.last_write_time().saturating_sub(SINCE_1601) * 100
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        (meta.mtime().max(0) as u64) * 1_000_000_000 + meta.mtime_nsec().max(0) as u64
    }
}

/// Puts `text` into `file`: the old one or the new one is there at every moment, never half of it.
pub fn write_whole(file: &Path, text: &str) -> io::Result<()> {
    if let Some(folder) = file.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let new = with_ending(file, ".new");
    let mut out = File::create(&new)?;
    out.write_all(text.as_bytes())?;
    out.sync_all()?;
    drop(out);
    std::fs::rename(&new, file)
}

/// `path` with `ending` behind its name.
pub fn with_ending(path: &Path, ending: &str) -> PathBuf {
    let mut out = path.as_os_str().to_owned();
    out.push(ending);
    out.into()
}

/// Whether a file could not be reached because its drive or folder is gone, as opposed to: it is not there.
pub fn is_gone(path: &Path) -> bool {
    #[cfg(any(test, feature = "stand-in"))]
    if let Some((root, _)) = crate::system::made_up_drive(path) {
        return !root.exists();
    }
    path.ancestors().last().is_none_or(|root| !root.exists())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_read_from_the_drive_to_its_last_byte() {
        let at = tempfile::tempdir().unwrap();
        let path = at.path().join("x");
        let data: Vec<u8> = (0..70_001u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &data).unwrap();
        let file = open_on_the_drive(&path).unwrap();
        let mut buf = Buffer::new(32 << 10);
        assert_eq!(buf.as_ptr() as usize % PAGE, 0);
        let mut got = Vec::new();
        loop {
            let n = read_up_to(&file, &mut buf, got.len() as u64).unwrap();
            got.extend_from_slice(&buf[..n]);
            if n < buf.len() {
                break;
            }
        }
        assert!(got == data);
    }

    #[test]
    fn a_text_that_never_ends_is_not_read_into_memory() {
        let at = tempfile::tempdir().unwrap();
        let path = at.path().join("set.json");
        std::fs::write(&path, "a list").unwrap();
        assert_eq!(read_text(&path).unwrap(), "a list");
        File::create(&path)
            .unwrap()
            .set_len(LONGEST_TEXT + 1)
            .unwrap();
        assert!(read_text(&path).is_err());
    }

    #[test]
    fn a_folder_is_known_in_every_spelling() {
        let at = tempfile::tempdir().unwrap();
        let folder = at.path().join("Packs");
        std::fs::create_dir_all(&folder).unwrap();
        let round = at.path().join("Packs").join("..").join("Packs");
        assert!(same(&folder, &round) && !same(&folder, at.path()));
        assert_eq!(
            resolved(&round.join("not there")),
            resolved(&folder).join("not there")
        );
        #[cfg(windows)]
        assert!(same(&folder, &at.path().join("PACKS")));
    }

    #[test]
    fn a_file_that_is_replaced_is_never_half_there() {
        let at = tempfile::tempdir().unwrap();
        let path = at.path().join("deep/set.json");
        write_whole(&path, "one").unwrap();
        write_whole(&path, "two").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "two");
        assert_eq!(size(&with_ending(&path, ".new")), None);
    }
}
