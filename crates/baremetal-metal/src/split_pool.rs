//! Before a split pool is published, verify a single Metal buffer over two backing files.
//! The worker owns an independent mapping. Even a blocked driver call cannot outlive a
//! borrow of the staged pool or leave Metal referring to the pool's permanent address.

use baremetal_platform::mem::{self, PagePool, Protect};
use objc2_metal::*;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const PAGE: usize = 64 * 1024;
const LEN: usize = 2 * PAGE;
const LEFT: u8 = 0x39;
const RIGHT: u8 = 0xc6;
const LIMIT: Duration = Duration::from_secs(5);

/// Owned by the Metal deallocator block. Drop also covers refusal to make the buffer,
/// failure to start the thread, and errors before handing the mapping to Metal.
struct Alias {
    at: usize,
    released: AtomicBool,
    done: mpsc::Sender<std::io::Result<()>>,
}

impl Alias {
    fn release(&self) {
        if !self.released.swap(true, Ordering::Relaxed) {
            // SAFETY: the private view created below, once only, after its last use.
            let result = unsafe { mem::unmap(self.at as *mut u8, LEN) };
            let _ = self.done.send(result);
        }
    }
}

impl Drop for Alias {
    fn drop(&mut self) {
        self.release();
    }
}

fn matches_pages(bytes: &[u8]) -> bool {
    bytes.len() == LEN && bytes[..PAGE].iter().all(|&b| b == LEFT) && bytes[PAGE..].iter().all(|&b| b == RIGHT)
}

fn blit(alias: Alias, start: Instant) -> Result<(), String> {
    let dev = MTLCreateSystemDefaultDevice().ok_or("no Metal device")?;
    let queue = dev.newCommandQueue().ok_or("no command queue")?;
    crate::metal::queue_made();
    let ptr = NonNull::new(alias.at as *mut std::ffi::c_void).ok_or("null pool alias")?;
    let release = block2::RcBlock::new(move |_: NonNull<std::ffi::c_void>, _: usize| alias.release());
    // SAFETY: the block owns this independent, page-aligned shared mapping until Metal is done.
    let src = unsafe {
        dev.newBufferWithBytesNoCopy_length_options_deallocator(ptr, LEN, MTLResourceOptions::StorageModeShared, Some(&release))
    }
    .ok_or("Metal refused a shared buffer across the split")?;
    let out = dev.newBufferWithLength_options(LEN, MTLResourceOptions::StorageModeShared).ok_or("no readback buffer")?;
    // The ordinary command buffer retains both resources through completion, even on timeout.
    let cb = queue.commandBuffer().ok_or("no command buffer")?;
    let encoder = cb.blitCommandEncoder().ok_or("no blit encoder")?;
    // SAFETY: distinct shared buffers, both LEN bytes.
    unsafe { encoder.copyFromBuffer_sourceOffset_toBuffer_destinationOffset_size(&src, 0, &out, 0, LEN) };
    encoder.endEncoding();
    cb.commit();
    loop {
        match cb.status() {
            MTLCommandBufferStatus::Completed => break,
            MTLCommandBufferStatus::Error => return Err("split pool blit failed".into()),
            _ if start.elapsed() >= LIMIT => return Err("split pool blit timed out".into()),
            _ => std::thread::sleep(Duration::from_millis(2)),
        }
    }
    // SAFETY: the completed blit wrote the full shared output buffer, still held here.
    let bytes = unsafe { std::slice::from_raw_parts(out.contents().as_ptr().cast::<u8>(), LEN) };
    if !matches_pages(bytes) {
        return Err("split pool GPU readback mismatch".into());
    }
    Ok(())
}

/// Called only for an unpublished, exclusively staged pool. Discard that pool on error.
pub(crate) fn check(pool: &PagePool, boundary: usize) -> Result<(), String> {
    if boundary < PAGE || !boundary.is_multiple_of(PAGE) || boundary > pool.len().saturating_sub(PAGE) {
        return Err("invalid split pool test boundary".into());
    }
    let start = Instant::now();
    let offset = boundary - PAGE;
    let base = pool.base().ok_or("no split pool base")?;
    let (done, freed) = mpsc::channel();
    // SAFETY: a fresh mapping of the validated range, released only by Alias.
    let view = unsafe { pool.map(offset, LEN, None, Protect::READ_WRITE) }.map_err(|e| format!("split pool test alias: {e}"))?;
    let alias = Alias { at: view as usize, released: AtomicBool::new(false), done };
    // SAFETY: both full pages are inside the staged pool and no consumer has seen it.
    unsafe {
        base.add(offset).write_bytes(LEFT, PAGE);
        base.add(boundary).write_bytes(RIGHT, PAGE);
    }
    // Even making a buffer or committing a blit can block in the driver. No pool pointer or
    // reference crosses this boundary. Drain autoreleased Metal objects before reporting.
    let (send, result) = mpsc::channel();
    let _worker = std::thread::Builder::new()
        .name("metal split check".into())
        .spawn(move || {
            let readback = objc2::rc::autoreleasepool(|_| blit(alias, start));
            let _ = send.send(readback);
        })
        .map_err(|e| format!("split pool worker: {e}"))?;
    let remaining = || LIMIT.saturating_sub(start.elapsed());
    let readback = result.recv_timeout(remaining()).map_err(|e| format!("split pool Metal check: {e}"))?;
    freed.recv_timeout(remaining()).map_err(|e| format!("split pool Metal release: {e}"))?
        .map_err(|e| format!("split pool alias unmap: {e}"))?;
    // SAFETY: the independent mapping has gone and no staged bytes are in use.
    unsafe { base.add(offset).write_bytes(0, LEN) };
    readback?;
    tracing::info!(boundary_mib = boundary >> 20, ms = start.elapsed().as_millis() as u64, "metal: split pool cross-file blit verified");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_pages_must_be_present_in_order_and_complete() {
        let mut bytes = vec![LEFT; LEN];
        assert!(!matches_pages(&bytes));
        bytes[PAGE..].fill(RIGHT);
        assert!(matches_pages(&bytes));
        assert!(!matches_pages(&bytes[..LEN - 1]));
        for i in [0, PAGE - 1, PAGE, LEN - 1] {
            bytes[i] ^= 1;
            assert!(!matches_pages(&bytes));
            bytes[i] ^= 1;
        }
        bytes.rotate_left(PAGE);
        assert!(!matches_pages(&bytes));
    }
}
