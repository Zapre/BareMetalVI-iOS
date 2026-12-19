//! A probe, once a process, of whether Metal wraps a read-only mapping of a file without a copy, and
//! whether the GPU reading such a page leaves it clean.
//!
//! The title's pools are shared mappings of temporary files (`BAREMETAL_POOL_BACKING=file`), and the
//! host wraps their pages without a copy. World entry hangs with Metal's submit thread
//! uninterruptible in `IOGPUCommandQueueSubmitCommandBuffers` while the process writes 2-3 GB to
//! those files. Guess (research-iogpu-stall.md, from XNU's source): IOGPU wires its buffers
//! read/write; `vm_object_iopl_request` marks every page it wires dirty, so a page the GPU only
//! reads must be written back to its file before it can be reclaimed, and a later wiring sleeps on
//! that write-back. A read-only wiring would not dirty it. If Metal wraps a read-only alias of a
//! pool's file, and the GPU's reading of it leaves the page clean, the pages the GPU only reads
//! (most of the stream pool) can be wrapped so, at no memory cost.
//!
//! Three pages, one each:
//! - `rw`: the read/write shared mapping of a file, as pools are wrapped today;
//! - `alias`: a read-only mapping of the same file, beside the read/write one;
//! - `ro`: a second file mapped read-only only.
//!
//! Each is filled through the file and flushed, so it starts clean. It is then wrapped without a
//! copy and read by a blit. One line says whether Metal made the buffer, whether the blit completed
//! with the file's bytes, and what `mincore` said of the page (modified or not, by this mapping or
//! another) before wrapping, once wrapped, and after the blit. On its own thread, with a time limit:
//! nothing waits for it.

use objc2::runtime::ProtocolObject;
use objc2_metal::*;
use std::fmt::Write as _;
use std::os::fd::AsRawFd;

/// `mincore`'s bits for a page modified through this mapping, and through another.
const MODIFIED: u8 = 0x4;
const MODIFIED_OTHER: u8 = 0x10;

/// How long a blit may take before the probe calls it stuck.
const BLIT_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Starts the probe once a process, on a thread of its own (not in tests).
pub(crate) fn start() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    if cfg!(test) {
        return;
    }
    ONCE.call_once(|| {
        let _ = std::thread::Builder::new().name("metal ro probe".into()).spawn(|| {
            let line = run(&std::env::temp_dir());
            tracing::info!("metal: read-only alias probe: {line}");
        });
    });
}

/// What `mincore` says of the page at `at`: `-` modified by neither, `M` through this mapping, `O`
/// through another, `?` if it could not say.
fn modified(at: *const u8, page: usize) -> char {
    let mut v = [0u8; 1];
    // SAFETY: `at` is a mapped page; `v` holds one byte per page.
    if unsafe { libc::mincore(at.cast(), page, v.as_mut_ptr().cast()) } != 0 {
        return '?';
    }
    match (v[0] & MODIFIED != 0, v[0] & MODIFIED_OTHER != 0) {
        (true, _) => 'M',
        (false, true) => 'O',
        _ => '-',
    }
}

/// A file of `pages` pages, page `i` filled with `fill + i`, flushed so its pages are clean.
fn file(path: &std::path::Path, page: usize, pages: usize, fill: u8) -> std::io::Result<std::fs::File> {
    let bytes: Vec<u8> = (0..pages).flat_map(|i| std::iter::repeat_n(fill.wrapping_add(i as u8), page)).collect();
    std::fs::write(path, &bytes)?;
    let f = std::fs::OpenOptions::new().read(true).write(true).open(path)?;
    f.sync_all()?;
    Ok(f)
}

fn map(f: &std::fs::File, len: usize, prot: i32) -> Option<*mut u8> {
    // SAFETY: a plain shared mapping of an open file, unmapped by the caller.
    let at = unsafe { libc::mmap(std::ptr::null_mut(), len, prot, libc::MAP_SHARED, f.as_raw_fd(), 0) };
    (at != libc::MAP_FAILED).then_some(at.cast())
}

/// One case: wrap the page at `at` (bytes `expect`), read it by a blit, say what became of it.
fn case(dev: &ProtocolObject<dyn MTLDevice>, queue: &ProtocolObject<dyn MTLCommandQueue>, at: *mut u8, page: usize, expect: u8) -> String {
    // The CPU reads it first, so it is in memory and clean.
    // SAFETY: a mapped page.
    let first = unsafe { at.read_volatile() };
    let before = modified(at, page);
    // SAFETY: the page stays mapped until after the buffer is released (the caller unmaps it).
    let made = std::ptr::NonNull::new(at.cast()).and_then(|p| unsafe {
        dev.newBufferWithBytesNoCopy_length_options_deallocator(p, page, MTLResourceOptions::StorageModeShared, None)
    });
    let Some(buf) = made else {
        return format!("made=no (Metal refused it); modified before {before}");
    };
    let wrapped = modified(at, page);
    let Some(copy) = dev.newBufferWithLength_options(page, MTLResourceOptions::StorageModeShared) else {
        return "no buffer to copy into".into();
    };
    let Some(cb) = queue.commandBuffer() else { return "no command buffer".into() };
    let Some(e) = cb.blitCommandEncoder() else { return "no blit encoder".into() };
    // SAFETY: both ranges lie inside their buffers.
    unsafe { e.copyFromBuffer_sourceOffset_toBuffer_destinationOffset_size(&buf, 0, &copy, 0, page) };
    e.endEncoding();
    cb.commit();
    let since = std::time::Instant::now();
    while !matches!(cb.status(), MTLCommandBufferStatus::Completed | MTLCommandBufferStatus::Error) && since.elapsed() < BLIT_LIMIT {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let blit = match cb.status() {
        MTLCommandBufferStatus::Completed => "completed".to_owned(),
        MTLCommandBufferStatus::Error => format!("failed ({})", cb.error().map_or_else(String::new, |e| e.localizedDescription().to_string())),
        s => format!("not done after {} s ({s:?})", BLIT_LIMIT.as_secs()),
    };
    // SAFETY: the copy holds `page` bytes, read once the blit completed (zeros otherwise).
    let data = unsafe { std::slice::from_raw_parts(copy.contents().as_ptr().cast::<u8>(), page) };
    let ok = first == expect && data.iter().all(|&b| b == expect);
    let after = modified(at, page);
    drop(buf);
    format!("made=yes blit={blit} data={} modified before/wrapped/after={before}/{wrapped}/{after}", if ok { "ok" } else { "wrong" })
}

/// The probe (module docs), its files in `dir`. Returns the line to log.
pub(crate) fn run(dir: &std::path::Path) -> String {
    let Some(dev) = MTLCreateSystemDefaultDevice() else { return "no Metal device".into() };
    let Some(queue) = dev.newCommandQueue() else { return "no command queue".into() };
    crate::metal::queue_made();
    // SAFETY: sysconf has no preconditions.
    let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap_or(16384).max(4096);
    let pid = std::process::id();
    let (p1, p2) = (dir.join(format!("baremetal-ro-probe-{pid}-1")), dir.join(format!("baremetal-ro-probe-{pid}-2")));
    let mut out = format!("page {page}: ");
    let result = (|| -> Result<(), String> {
        let f1 = file(&p1, page, 2, 0x31).map_err(|e| format!("no file: {e}"))?;
        let f2 = file(&p2, page, 1, 0x61).map_err(|e| format!("no file: {e}"))?;
        let rw = map(&f1, 2 * page, libc::PROT_READ | libc::PROT_WRITE).ok_or("no read/write mapping")?;
        let alias = map(&f1, 2 * page, libc::PROT_READ).ok_or("no read-only alias")?;
        let ro = map(&f2, page, libc::PROT_READ).ok_or("no read-only mapping")?;
        // The read-only ones first: the read/write case may dirty its page, a page of its own.
        // SAFETY: page 1 of the alias's two.
        let _ = write!(out, "alias: {}; ", case(&dev, &queue, unsafe { alias.add(page) }, page, 0x32));
        let _ = write!(out, "ro: {}; ", case(&dev, &queue, ro, page, 0x61));
        let _ = write!(out, "rw: {}", case(&dev, &queue, rw, page, 0x31));
        // SAFETY: the mappings made above; their buffers are gone.
        unsafe {
            libc::munmap(rw.cast(), 2 * page);
            libc::munmap(alias.cast(), 2 * page);
            libc::munmap(ro.cast(), page);
        }
        Ok(())
    })();
    let _ = std::fs::remove_file(&p1);
    let _ = std::fs::remove_file(&p2);
    if let Err(e) = result {
        let _ = write!(out, "{e}");
    }
    out
}
