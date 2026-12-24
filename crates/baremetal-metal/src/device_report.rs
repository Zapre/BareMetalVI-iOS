//! What a device says about itself, and whether it loads a library cache made elsewhere: the
//! first thing to run on a new host (a phone), before any pipeline of the title's is built.
//!
//! [`report`] is text for a log or a file: the Metal device's limits and features that the
//! backend's choices depend on, then, for a library cache folder, how many of its libraries the
//! device loads ([`crate::metal::load_library`]), by shader stage, with the first refusals. A
//! cache converted on a PC for this device's GPU family and OS ([`crate::prebuilt`]) should load
//! whole; a library made for another OS, or for a newer GPU family, is refused here, not at the
//! title's first frame.

use std::fmt::Write as _;
use std::path::Path;

use objc2_metal::{MTLCreateSystemDefaultDevice, MTLDevice, MTLGPUFamily, MTLLibrary};

/// The metallib inside a cache record: a plain record is the stage and the library; a mesh
/// record has eight words and the entry point's name between them (`msc`'s `convert_mesh_cached`).
fn library_of(payload: &[u8]) -> Option<(u32, &[u8])> {
    let stage = u32::from_le_bytes(payload.get(..4)?.try_into().ok()?);
    if payload.get(4..8)? == b"MTLB" {
        return Some((stage, &payload[4..]));
    }
    let entry = u32::from_le_bytes(payload.get(32..36)?.try_into().ok()?) as usize;
    let lib = payload.get(36 + entry..)?;
    lib.starts_with(b"MTLB").then_some((stage, lib))
}

/// The report. `cache`: a library cache folder to load from, `most` libraries at most (0: all).
pub fn report(cache: Option<&Path>, most: usize) -> String {
    let mut out = String::new();
    let Some(dev) = MTLCreateSystemDefaultDevice() else {
        return "device report: no Metal device\n".into();
    };
    let families: Vec<String> = (1006..=1010)
        .filter(|&f| dev.supportsFamily(MTLGPUFamily(f)))
        .map(|f| format!("Apple{}", f - 1000))
        .chain(dev.supportsFamily(MTLGPUFamily::Metal3).then(|| "Metal3".to_owned()))
        .collect();
    let _ = writeln!(out, "device report: {}", dev.name());
    let _ = writeln!(out, "  GPU families: {}", families.join(" "));
    let _ = writeln!(out, "  unified memory: {}", dev.hasUnifiedMemory());
    let _ = writeln!(out, "  max buffer length: {} MiB", dev.maxBufferLength() >> 20);
    let _ = writeln!(out, "  recommended max working set: {} MiB", dev.recommendedMaxWorkingSetSize() >> 20);
    let _ = writeln!(out, "  allocated now: {} MiB", dev.currentAllocatedSize() >> 20);
    let _ = writeln!(out, "  BC texture compression: {}", dev.supportsBCTextureCompression());
    let _ = writeln!(out, "  ray tracing: {}", dev.supportsRaytracing());
    let _ = writeln!(out, "  argument buffers tier: {}", dev.argumentBuffersSupport().0);
    let _ = writeln!(out, "  max samplers in an argument buffer: {}", dev.maxArgumentBufferSamplerCount());
    let _ = writeln!(out, "  32-bit MSAA: {}", dev.supports32BitMSAA());
    let _ = writeln!(out, "  counter sets: {}", dev.counterSets().map_or(0, |sets| sets.count()));
    let _ = writeln!(out, "  64-bit image atomics: {}", crate::metal::image_atomics_64());

    let Some(dir) = cache else { return out };
    match crate::prebuilt::Manifest::read(dir) {
        Some(m) => {
            let _ = writeln!(out, "library cache {}: converter {:?}, GPU family {}, iOS {}", dir.display(), m.id, m.family, m.ios);
        }
        None => {
            let _ = writeln!(out, "library cache {}: no manifest", dir.display());
        }
    }
    let Ok(names) = crate::disk::library_names(dir) else {
        let _ = writeln!(out, "  the folder cannot be read");
        return out;
    };
    if let Some(pack) = crate::packed_cache::PackedCache::in_dir(dir) {
        let _ = writeln!(out, "  a packed file of {} libraries, which are not tried here", pack.entries());
    }
    // (loaded, refused) by converter stage.
    let mut by_stage: std::collections::BTreeMap<u32, (usize, usize)> = Default::default();
    let mut refusals: std::collections::BTreeMap<String, usize> = Default::default();
    let (mut seen, mut functions) = (0usize, 0usize);
    for name in &names {
        let Some(payload) = crate::disk::read(dir, name) else { continue };
        let Some((stage, lib)) = library_of(&payload) else { continue };
        seen += 1;
        let counts = by_stage.entry(stage).or_default();
        match crate::metal::load_library(&dev, lib) {
            Ok(library) => {
                counts.0 += 1;
                functions += library.functionNames().count();
            }
            Err(e) => {
                counts.1 += 1;
                *refusals.entry(e.chars().take(160).collect()).or_default() += 1;
            }
        }
        if most != 0 && seen >= most {
            break;
        }
    }
    let loaded: usize = by_stage.values().map(|c| c.0).sum();
    let _ = writeln!(out, "  libraries tried: {seen} of {} files; loaded {loaded}, refused {}; {functions} functions", names.len(), seen - loaded);
    for (stage, (ok, bad)) in &by_stage {
        let _ = writeln!(out, "  converter stage {stage}: {ok} loaded, {bad} refused");
    }
    let mut rows: Vec<_> = refusals.iter().collect();
    rows.sort_by(|a, b| b.1.cmp(a.1));
    for (why, n) in rows.iter().take(8) {
        let _ = writeln!(out, "  refused {n}: {why}");
    }
    out
}

/// Bytes the app may still take before the system ends it (`os_proc_available_memory`): iOS
/// only; 0 elsewhere.
fn available() -> i64 {
    #[cfg(target_os = "ios")]
    {
        unsafe extern "C" {
            fn os_proc_available_memory() -> usize;
        }
        // SAFETY: no arguments, no state.
        unsafe { os_proc_available_memory() as i64 }
    }
    #[cfg(not(target_os = "ios"))]
    0
}

/// Whether Metal wraps file-backed memory without copying, whether the GPU reads and writes it,
/// and what that costs against the app's memory limit, beside the same for anonymous memory:
/// text for a log. `dir` is a writable folder (the file is `mib` MiB, sparse, removed again).
///
/// A phone charges an app for the anonymous memory it touches and not for pages of a file it
/// maps shared. If the GPU can work in such pages, title memory and buffer contents over a file
/// would not count against the limit; whether the pages the GPU wires are charged is what the
/// "after the GPU wrote it" line says.
pub fn file_backed(dir: &Path, mib: usize) -> String {
    use objc2_metal::{
        MTLBlitCommandEncoder, MTLBuffer, MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandEncoder, MTLCommandQueue,
        MTLResourceOptions,
    };
    use std::os::fd::AsRawFd;
    let mut out = String::new();
    let Some(dev) = MTLCreateSystemDefaultDevice() else {
        return "file-backed memory: no Metal device\n".into();
    };
    let len = mib.max(1) << 20;
    let mb = |bytes: i64| bytes / (1 << 20);
    for kind in ["a shared file mapping", "anonymous memory"] {
        let file = kind.starts_with("a shared file");
        let path = dir.join("metal-file-backed-probe.bin");
        let start = available();
        // SAFETY: plain mmap calls; the mapping is unmapped below, after the buffer is released.
        let at = unsafe {
            if file {
                let made = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path);
                let f = match made.and_then(|f| f.set_len(len as u64).map(|()| f)) {
                    Ok(f) => f,
                    Err(e) => {
                        let _ = writeln!(out, "{kind}: no file in {}: {e}", dir.display());
                        continue;
                    }
                };
                libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, f.as_raw_fd(), 0)
            } else {
                libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_ANON | libc::MAP_PRIVATE, -1, 0)
            }
        };
        if at == libc::MAP_FAILED {
            let _ = writeln!(out, "{kind}: mmap of {mib} MiB failed: {}", std::io::Error::last_os_error());
            let _ = std::fs::remove_file(&path);
            continue;
        }
        let bytes = at.cast::<u8>();
        let done = (|| -> Result<String, String> {
            // SAFETY: the mapping outlives the buffer (dropped at the end of this closure).
            let buf = unsafe {
                dev.newBufferWithBytesNoCopy_length_options_deallocator(
                    std::ptr::NonNull::new(at).ok_or("null mapping")?,
                    len,
                    MTLResourceOptions::StorageModeShared,
                    None,
                )
            }
            .ok_or("newBufferWithBytesNoCopy refused it")?;
            let wrapped = available();
            // The CPU writes the first page; the GPU copies it out and fills the rest.
            // SAFETY: inside the mapping.
            unsafe { std::ptr::write_bytes(bytes, 0x5A, 4096) };
            let copy = dev.newBufferWithLength_options(4096, MTLResourceOptions::StorageModeShared).ok_or("no buffer for the copy")?;
            let queue = dev.newCommandQueue().ok_or("no command queue")?;
            crate::metal::queue_made();
            let cb = queue.commandBuffer().ok_or("no command buffer")?;
            let e = cb.blitCommandEncoder().ok_or("no blit encoder")?;
            // SAFETY: both ranges are inside their buffers.
            unsafe { e.copyFromBuffer_sourceOffset_toBuffer_destinationOffset_size(&buf, 0, &copy, 0, 4096) };
            e.fillBuffer_range_value(&buf, objc2_foundation::NSRange::new(4096, len - 4096), 0xA5);
            e.endEncoding();
            cb.commit();
            cb.waitUntilCompleted();
            if cb.status() != MTLCommandBufferStatus::Completed {
                return Err(format!("the command buffer failed: {:?}", cb.error().map(|e| e.localizedDescription().to_string())));
            }
            let written = available();
            // SAFETY: the copy holds 4096 bytes; the offsets are inside the mapping.
            let (read, filled) = unsafe {
                let copied = std::slice::from_raw_parts(copy.contents().as_ptr().cast::<u8>(), 4096);
                let filled = [4096, len / 2, len - 1].iter().all(|&o| *bytes.add(o) == 0xA5);
                (copied.iter().all(|&b| b == 0x5A), filled)
            };
            Ok(format!(
                "wrapped without a copy; the GPU read what the CPU wrote: {read}; the CPU reads what the GPU wrote: {filled}; \
                 memory still available: {} MB at the start, {} MB less once wrapped, {} MB less after the GPU wrote all {mib} MiB",
                mb(start),
                mb(start - wrapped),
                mb(start - written)
            ))
        })();
        let released = available();
        // SAFETY: the mapping made above, no longer wrapped.
        unsafe { libc::munmap(at, len) };
        let _ = std::fs::remove_file(&path);
        let _ = match done {
            Ok(text) => writeln!(
                out,
                "{kind}, {mib} MiB: {text}, {} MB less with the buffer released, {} MB less after unmapping",
                mb(start - released),
                mb(start - available())
            ),
            Err(why) => writeln!(out, "{kind}, {mib} MiB: {why}"),
        };
    }
    out
}
