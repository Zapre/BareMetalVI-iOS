//! Reading and writing at a place in a file, and the few things only Apple's systems can do.

use std::fs::{File, Metadata};
use std::io::{self, ErrorKind, Write as _};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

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

/// Has the system read `file` from the disk and keep nothing of it: a check has to see what lies there, and
/// tens of gigabytes would push everything else out of memory.
pub fn uncached(file: &File) {
    #[cfg(target_vendor = "apple")]
    {
        use std::os::fd::AsRawFd as _;
        // SAFETY: an open file and a command without a pointer.
        unsafe { libc::fcntl(file.as_raw_fd(), libc::F_NOCACHE, 1) };
    }
    #[cfg(not(target_vendor = "apple"))]
    let _ = file;
}

/// Has the disk take what was written to `file` before anything that is written after this, to whatever file.
/// Cheaper than waiting until all of it is safe, and enough for notes that say what is there.
pub fn settle(file: &File) -> io::Result<()> {
    #[cfg(target_vendor = "apple")]
    {
        use std::os::fd::AsRawFd as _;
        // SAFETY: an open file and a command without a pointer.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_BARRIERFSYNC) } != -1 {
            return Ok(());
        }
    }
    file.sync_data()
}

/// The free bytes of the disk `path` is on, if they can be asked for.
pub fn free(path: &Path) -> Option<u64> {
    #[cfg(target_vendor = "apple")]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
        // SAFETY: zeros are a valid `statfs`, which is numbers and characters.
        let mut out: libc::statfs = unsafe { std::mem::zeroed() };
        // SAFETY: a string that ends with a zero, and a place of the right size to write to.
        let failed = unsafe { libc::statfs(path.as_ptr(), &mut out) } != 0;
        (!failed).then(|| out.f_bavail * u64::from(out.f_bsize))
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        let _ = path;
        None
    }
}

/// Makes `to` a copy of `from` that shares its place on the disk until one of the two is changed. Only on
/// one and the same disk, only on Apple's systems; `false`: it has to be copied.
pub fn clone(from: &Path, to: &Path) -> bool {
    #[cfg(target_vendor = "apple")]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let text = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes());
        let (Ok(from), Ok(to)) = (text(from), text(to)) else {
            return false;
        };
        // SAFETY: two strings that end with a zero.
        unsafe { libc::clonefile(from.as_ptr(), to.as_ptr(), 0) == 0 }
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        let _ = (from, to);
        false
    }
}

/// When a file was changed last, in nanoseconds since 1970.
pub fn changed(meta: &Metadata) -> u64 {
    let since = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok());
    since.map_or(0, |d| d.as_nanos() as u64)
}

/// Seconds since 1970.
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Puts `text` into `file`: the old one or the new one is there at every moment, never half of it.
pub fn write_whole(file: &Path, text: &str) -> io::Result<()> {
    if let Some(folder) = file.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let mut new = file.as_os_str().to_owned();
    new.push(".new");
    let mut out = File::create(&new)?;
    out.write_all(text.as_bytes())?;
    out.sync_all()?;
    drop(out);
    std::fs::rename(&new, file)
}
