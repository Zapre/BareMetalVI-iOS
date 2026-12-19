//! A probe, once a process, of whether Metal wraps a read-only alias of a file-backed pool without a
//! copy, and whether the GPU reading such a page leaves it clean.
//!
//! The title's pools are shared mappings of temporary files (`BAREMETAL_POOL_BACKING=file`), and the
//! host wraps their pages without a copy. World entry hangs with Metal's submit thread
//! uninterruptible in `IOGPUCommandQueueSubmitCommandBuffers` while the process writes 2-3 GB to
//! those files. Guess (research-iogpu-stall.md, from XNU's source): IOGPU wires its buffers
//! read/write; `vm_object_iopl_request` marks every page it wires dirty, so a page the GPU only
//! reads must be written back to its file before it can be reclaimed, and a later wiring sleeps on
//! that write-back. A read-only wiring would not dirty it.
//!
//! Three pages, one each:
//! - `alias`: a page of a file-backed pool ([`PagePool::new_file_backed`], as the title's are) seen
//!   through a read-only mapping of the pool's memory entry
//!   ([`baremetal_platform::mem::map_entry_read_only`]): what a read-only alias of a pool would be;
//! - `ro`: a file opened read-only and mapped read-only (the most protection read too);
//! - `rw`: another page of the same pool through the pool's own read/write mapping, as pools are
//!   wrapped today: the control.
//!
//! Each starts clean (written through the file or the pool, then flushed). It is wrapped without a
//! copy and read by a compute pass (a blit if no kernel could be made) into a buffer of Metal's own.
//! One line says, for each: whether Metal made the buffer, whether the pass completed with the
//! page's bytes, what `mincore` said of the page (`-` clean, `M` modified through this mapping, `O`
//! through another) before wrapping, once wrapped, after the pass, once the buffer and the command
//! buffer were released, once Metal's deallocator said it let the memory go, and after the flush
//! (`msync`); how long the deallocator took; and how many KiB the process wrote to storage at the
//! flush: a page the wiring dirtied is written then, if the flush can clean it (build 1344's
//! probe flushed with the command buffer still holding the buffer, and wrote nothing). On its own thread, each pass with a time limit: nothing waits for it.
//!
//! If `rw` turns `M` and is written when flushed while `alias` stays `-` with nothing written, a
//! read-only alias of the pools' pages the GPU only reads is the cure the guess says.

use baremetal_platform::mem::PagePool;
use objc2::runtime::ProtocolObject;
use objc2_foundation::NSString;
use objc2_metal::*;
use std::fmt::Write as _;
use std::os::fd::AsRawFd;

/// `mincore`'s bits for a page modified through this mapping, and through another.
const MODIFIED: u8 = 0x4;
const MODIFIED_OTHER: u8 = 0x10;

/// How long a pass may take before the probe calls it stuck.
const PASS_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

/// The kernel that reads the page: one word a thread.
const READ_KERNEL: &str = "#include <metal_stdlib>\nusing namespace metal;\n\
    kernel void read_page(device const uint* page [[buffer(0)]], device uint* out [[buffer(1)]], uint i [[thread_position_in_grid]]) { out[i] = page[i]; }\n";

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
    if unsafe { libc::mincore(at.cast_mut().cast(), page, v.as_mut_ptr().cast()) } != 0 {
        return '?';
    }
    match (v[0] & MODIFIED != 0, v[0] & MODIFIED_OTHER != 0) {
        (true, _) => 'M',
        (false, true) => 'O',
        _ => '-',
    }
}

/// Bytes the process has written to storage so far (0 if the system will not say).
fn written() -> u64 {
    baremetal_platform::mem::disk_io().map_or(0, |io| io.bytes_written)
}

/// How the probe reads a page on the GPU.
enum Reader {
    Compute(objc2::rc::Retained<ProtocolObject<dyn MTLComputePipelineState>>),
    /// No kernel could be made (why): a blit reads it instead.
    Blit(String),
}

impl Reader {
    fn new(dev: &ProtocolObject<dyn MTLDevice>) -> Reader {
        let made = (|| -> Result<_, String> {
            let lib = dev
                .newLibraryWithSource_options_error(&NSString::from_str(READ_KERNEL), None)
                .map_err(|e| e.localizedDescription().to_string())?;
            let f = lib.newFunctionWithName(&NSString::from_str("read_page")).ok_or("no function")?;
            dev.newComputePipelineStateWithFunction_error(&f).map_err(|e| e.localizedDescription().to_string())
        })();
        made.map_or_else(Reader::Blit, Reader::Compute)
    }

    fn name(&self) -> String {
        match self {
            Reader::Compute(_) => "a compute pass".into(),
            Reader::Blit(why) => format!("a blit (no kernel: {why})"),
        }
    }

    /// Encodes the read of `page` bytes of `buf` into `out`.
    fn encode(&self, cb: &ProtocolObject<dyn MTLCommandBuffer>, buf: &ProtocolObject<dyn MTLBuffer>, out: &ProtocolObject<dyn MTLBuffer>, page: usize) -> Result<(), String> {
        match self {
            Reader::Compute(pipeline) => {
                let e = cb.computeCommandEncoder().ok_or("no compute encoder")?;
                e.setComputePipelineState(pipeline);
                // SAFETY: both buffers hold `page` bytes, which the kernel reads and writes a word at a time.
                unsafe {
                    e.setBuffer_offset_atIndex(Some(buf), 0, 0);
                    e.setBuffer_offset_atIndex(Some(out), 0, 1);
                }
                let words = page / 4;
                e.dispatchThreadgroups_threadsPerThreadgroup(
                    MTLSize { width: words.div_ceil(64), height: 1, depth: 1 },
                    MTLSize { width: 64, height: 1, depth: 1 },
                );
                e.endEncoding();
            }
            Reader::Blit(_) => {
                let e = cb.blitCommandEncoder().ok_or("no blit encoder")?;
                // SAFETY: both ranges lie inside their buffers.
                unsafe { e.copyFromBuffer_sourceOffset_toBuffer_destinationOffset_size(buf, 0, out, 0, page) };
                e.endEncoding();
            }
        }
        Ok(())
    }
}

/// One case: wrap the page at `at` (every byte `expect`), read it on the GPU, say what became of it.
/// `flush` is a writable or read-only mapping of the same page, flushed afterwards to count what a
/// dirty page costs.
fn case(dev: &ProtocolObject<dyn MTLDevice>, queue: &ProtocolObject<dyn MTLCommandQueue>, reader: &Reader, at: *const u8, flush: *const u8, page: usize, expect: u8) -> String {
    // The CPU reads it first, so it is in memory and clean.
    // SAFETY: a mapped page.
    let first = unsafe { at.read_volatile() };
    let before = modified(at, page);
    let start = written();
    // Set by Metal once it has let the memory go (the buffer's last reference gone, the work that
    // named it included): only then is the page no longer wired for it.
    let freed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let signal = freed.clone();
    let dealloc = block2::RcBlock::new(move |_: std::ptr::NonNull<std::ffi::c_void>, _: usize| {
        signal.store(true, std::sync::atomic::Ordering::Release);
    });
    // SAFETY: the page stays mapped until after the buffer is released (the caller unmaps it).
    let made = std::ptr::NonNull::new(at.cast_mut().cast()).and_then(|p| unsafe {
        dev.newBufferWithBytesNoCopy_length_options_deallocator(p, page, MTLResourceOptions::StorageModeShared, Some(&dealloc))
    });
    let Some(buf) = made else {
        return format!("made=no (Metal refused it), modified before {before}");
    };
    let wrapped = modified(at, page);
    let Some(out) = dev.newBufferWithLength_options(page, MTLResourceOptions::StorageModeShared) else {
        return "made=yes, no buffer to read into".into();
    };
    let Some(cb) = queue.commandBuffer() else { return "made=yes, no command buffer".into() };
    if let Err(why) = reader.encode(&cb, &buf, &out, page) {
        return format!("made=yes, {why}");
    }
    cb.commit();
    let since = std::time::Instant::now();
    while !matches!(cb.status(), MTLCommandBufferStatus::Completed | MTLCommandBufferStatus::Error) && since.elapsed() < PASS_LIMIT {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let pass = match cb.status() {
        MTLCommandBufferStatus::Completed => "completed".to_owned(),
        MTLCommandBufferStatus::Error => format!("failed ({})", cb.error().map_or_else(String::new, |e| e.localizedDescription().to_string())),
        s => format!("not done after {} s ({s:?})", PASS_LIMIT.as_secs()),
    };
    let done = cb.status() == MTLCommandBufferStatus::Completed;
    // SAFETY: `out` holds `page` bytes, read once the pass completed.
    let data = done && first == expect && unsafe { std::slice::from_raw_parts(out.contents().as_ptr().cast::<u8>(), page) }.iter().all(|&b| b == expect);
    let after = modified(at, page);
    // The command buffer holds the buffer too: both go, then Metal's deallocator says it let go.
    drop(cb);
    drop(buf);
    let released = modified(at, page);
    let since = std::time::Instant::now();
    while !freed.load(std::sync::atomic::Ordering::Acquire) && since.elapsed() < PASS_LIMIT {
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let dealloc = if freed.load(std::sync::atomic::Ordering::Acquire) { format!("{} ms", since.elapsed().as_millis()) } else { "not run".into() };
    let let_go = modified(at, page);
    // SAFETY: a mapped page of the caller's; a flush only writes it to its file if it is dirty.
    let synced = unsafe { libc::msync(flush.cast_mut().cast(), page, libc::MS_SYNC) } == 0;
    let kib = written().saturating_sub(start) >> 10;
    let flushed = modified(at, page);
    // Build 1437: a page Metal had let go stayed `M` through that flush and nothing was written. Is it
    // still wired? A flush that also invalidates is refused for wired pages (EBUSY, as for locked
    // ones); then one more plain flush a second later, in case the wiring goes late.
    std::thread::sleep(std::time::Duration::from_millis(100));
    // SAFETY: as above; invalidating drops the page's cached copy after writing it, and it is read
    // back from its file (the probe's own) if touched again.
    let invalidate = match unsafe { libc::msync(flush.cast_mut().cast(), page, libc::MS_SYNC | libc::MS_INVALIDATE) } {
        0 => "ok".to_owned(),
        _ => format!("refused ({})", std::io::Error::last_os_error()),
    };
    let invalidated = modified(at, page);
    std::thread::sleep(std::time::Duration::from_secs(1));
    // SAFETY: as above.
    let late = unsafe { libc::msync(flush.cast_mut().cast(), page, libc::MS_SYNC) } == 0;
    let late_kib = written().saturating_sub(start) >> 10;
    format!(
        "made=yes pass={pass} data={} modified before/wrapped/after/released/let-go/flushed={before}/{wrapped}/{after}/{released}/{let_go}/{flushed} deallocator={dealloc} written_when_flushed={} invalidate={invalidate} modified_then={invalidated} written_a_second_later={}",
        if data { "ok" } else { "wrong" },
        if synced { format!("{kib} KiB") } else { "? (msync failed)".into() },
        if late { format!("{late_kib} KiB") } else { "? (msync failed)".into() }
    )
}

/// The probe (module docs), its files in `dir`. Returns the line to log.
pub(crate) fn run(dir: &std::path::Path) -> String {
    let Some(dev) = MTLCreateSystemDefaultDevice() else { return "no Metal device".into() };
    let Some(queue) = dev.newCommandQueue() else { return "no command queue".into() };
    crate::metal::queue_made();
    let reader = Reader::new(&dev);
    // A pool's page: the kernel's (16 KiB), whatever the CPU's page.
    let page = 0x4000usize;
    let ro_path = dir.join(format!("baremetal-ro-probe-{}", std::process::id()));
    let mut out = format!("page {page}, read by {}: ", reader.name());
    let result = (|| -> Result<(), String> {
        // A pool of two pages, as the title's: page 0 for `rw`, page 1 for `alias`.
        let pool = PagePool::new_file_backed(2 * page, dir).map_err(|e| format!("no file-backed pool: {e}"))?;
        let base = pool.base().ok_or("no pool mapping")?;
        // SAFETY: the pool's own mapping, two pages long.
        unsafe {
            std::ptr::write_bytes(base, 0x31, page);
            std::ptr::write_bytes(base.add(page), 0x32, page);
            if libc::msync(base.cast(), 2 * page, libc::MS_SYNC) != 0 {
                return Err(format!("flushing the pool: {}", std::io::Error::last_os_error()));
            }
        }
        // SAFETY: the pool's entry, which `pool` keeps until after the alias is unmapped below.
        let alias = unsafe { baremetal_platform::mem::map_entry_read_only(pool.memory_entry(), 2 * page) }.map_err(|e| format!("no read-only alias: {e}"))?;
        std::fs::write(&ro_path, vec![0x61u8; page]).map_err(|e| format!("no file: {e}"))?;
        let ro_file = std::fs::File::open(&ro_path).map_err(|e| format!("no file: {e}"))?;
        ro_file.sync_all().map_err(|e| format!("no flush: {e}"))?;
        // SAFETY: a plain read-only shared mapping of a file opened for reading.
        let ro = unsafe { libc::mmap(std::ptr::null_mut(), page, libc::PROT_READ, libc::MAP_SHARED, ro_file.as_raw_fd(), 0) };
        if ro == libc::MAP_FAILED {
            // SAFETY: the alias made above.
            unsafe { baremetal_platform::mem::unmap(alias.cast_mut(), 2 * page) }.ok();
            return Err(format!("no read-only mapping: {}", std::io::Error::last_os_error()));
        }
        let ro = ro.cast::<u8>().cast_const();
        // The read-only ones first: `rw` may dirty its own page, which is not theirs.
        // SAFETY: page 1 of the alias's two, and of the pool's own mapping.
        let (alias_page, own_page) = unsafe { (alias.add(page), base.add(page).cast_const()) };
        let _ = write!(out, "alias: {}; ", case(&dev, &queue, &reader, alias_page, own_page, page, 0x32));
        let _ = write!(out, "ro: {}; ", case(&dev, &queue, &reader, ro, ro, page, 0x61));
        let _ = write!(out, "rw: {}", case(&dev, &queue, &reader, base.cast_const(), base.cast_const(), page, 0x31));
        // SAFETY: the mappings made above; their buffers are gone.
        unsafe {
            libc::munmap(ro.cast_mut().cast(), page);
            baremetal_platform::mem::unmap(alias.cast_mut(), 2 * page).ok();
        }
        drop(pool);
        Ok(())
    })();
    let _ = std::fs::remove_file(&ro_path);
    if let Err(e) = result {
        let _ = write!(out, "{e}");
    }
    out
}
