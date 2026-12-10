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
    let Ok(entries) = std::fs::read_dir(dir) else {
        let _ = writeln!(out, "  the folder cannot be read");
        return out;
    };
    let mut names: Vec<String> = entries.filter_map(|e| e.ok()?.file_name().into_string().ok()).collect();
    names.sort();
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
