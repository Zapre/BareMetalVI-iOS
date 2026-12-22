//! On iOS, the compute pipelines earlier runs bound are made in the background from boot
//! (`BAREMETAL_COMPUTE_WARM=0` turns it off), so that a frame finds them in the pipeline archive
//! instead of compiling them while it waits.
//!
//! A frame holds for each new compute pipeline until it is made (`compute_hold`), one at a time,
//! and the first world frame of a phone's run bound some 600 new pipelines: the 1740 builds spent
//! minutes of black screen on them, the second run going on with the ones the first never
//! reached. Each run notes what it binds (the list of first binds) and keeps the shaders' containers
//! (`prewarm::keep`), the pipelines bound and never made included. The macOS app makes those
//! compute pipelines before it starts the title (`warm::before_title`); the phone's app makes those
//! whose shaders it translated before the title (`boot_warm`), and the title's own timers start
//! with it, so the rest is made here, beside the title, on a thread of its own at low priority:
//! the containers in the order they were first bound, each translated (from the disk cache,
//! mostly) and its pipeline made through the archive
//! (`ComputeWarmer`), one at a time. Not through the `pipeline-compile` threads, where a dispatch
//! that finds its pipeline started by someone else does not wait for it and is dropped.
//!
//! Render and mesh pipelines are not made here: they need the draw's state (targets, blending),
//! which no run records.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// The kept containers to warm, in the order of the list of first binds (`first`, one short hash
/// a line): those of `kept` (files named by their short hash) the list names, each once.
pub(crate) fn order(first: &str, kept: &[PathBuf]) -> Vec<PathBuf> {
    let by_hash: HashMap<&str, &PathBuf> =
        kept.iter().filter_map(|p| Some((p.file_name()?.to_str()?, p))).collect();
    let mut seen = std::collections::HashSet::new();
    first
        .lines()
        .map(str::trim)
        .filter(|h| seen.insert(*h))
        .filter_map(|h| by_hash.get(h).map(|p| (*p).clone()))
        .collect()
}

/// `files` with those `cached` says are translated already first, each part in its order.
pub(crate) fn cached_first(files: Vec<PathBuf>, cached: impl Fn(&Path) -> bool) -> Vec<PathBuf> {
    let (mut now, later): (Vec<PathBuf>, Vec<PathBuf>) = files.into_iter().partition(|f| cached(f));
    now.extend(later);
    now
}

/// Starts the warm-up once, on iOS, unless switched off.
#[cfg(target_vendor = "apple")]
pub(crate) fn start() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    if !cfg!(target_os = "ios") || !baremetal_core::switches::COMPUTE_WARM.on() {
        return;
    }
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("compute-warm".into()).spawn(run);
    });
}

#[cfg(target_vendor = "apple")]
fn run() {
    crate::prewarm::lower_priority();
    // The native host is made with the title's device; this starts with its first shaders.
    let mut warmer = None;
    for _ in 0..120 {
        warmer = super::glue::with_title(|t| t.host.backend.compute_warmer());
        if warmer.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    let warmer = match warmer {
        Some(Ok(w)) => w,
        Some(Err(e)) => {
            tracing::warn!(error = %e, "no compute warm-up: the pipeline compiler could not be had");
            return;
        }
        None => {
            tracing::warn!("no compute warm-up: no native host after 120 s");
            return;
        }
    };
    let first = crate::shader_cache::first_binds_file()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    let files = order(&first, &super::shaders::kept());
    // `BAREMETAL_PREWARM_YIELD`: the shaders translated already first, the others after, by
    // when the prewarm pool has translated them too, so that this thread does not translate a
    // shader the pool is translating as well.
    let files = if baremetal_metal::title_wait::on() {
        cached_first(files, |f| super::shaders::read_kept(f).is_some_and(|c| super::shaders::cached(&c)))
    } else {
        files
    };
    let started = std::time::Instant::now();
    let (arch_h0, arch_m0) = baremetal_metal::archive_counts();
    let (mut made, mut failed, mut other) = (0usize, 0usize, 0usize);
    for file in &files {
        baremetal_metal::title_wait::give_way();
        match warm_one(&warmer, file) {
            Some(Ok(())) => made += 1,
            Some(Err(_)) => failed += 1,
            None => other += 1,
        }
    }
    let (arch_h1, arch_m1) = baremetal_metal::archive_counts();
    tracing::info!(
        compute = made + failed,
        made,
        failed,
        other_stages = other,
        archive_hit = arch_h1.saturating_sub(arch_h0),
        compiled = arch_m1.saturating_sub(arch_m0),
        secs = started.elapsed().as_secs(),
        "compute pipelines earlier runs bound, made in the background (BAREMETAL_COMPUTE_WARM)"
    );
}

/// Makes the compute pipeline of the kept container in `file`; `None` if it is not a compute
/// shader the host runs (or does not translate, is damaged, or its dispatches are left out).
#[cfg(target_vendor = "apple")]
fn warm_one(warmer: &baremetal_metal::metal::ComputeWarmer, file: &Path) -> Option<Result<(), String>> {
    let container = super::shaders::read_kept(file)?;
    if super::skips::never_runs(&container) {
        return None;
    }
    let shader = super::shaders::translate(&container).ok()?;
    if shader.stage != baremetal_shader::HwStage::Cs
        || super::shaders::threads_of(&shader.dxil).is_none()
        || super::shaders::unsupported(&shader, true).is_some()
    {
        return None;
    }
    let layout = super::list::Binding::of(&shader).layout();
    Some(warmer.warm_with_room(&shader.dxil, layout.as_ref(), baremetal_platform::mem::available))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translated_shaders_are_warmed_first_each_part_in_order() {
        let files: Vec<PathBuf> = ["a", "b", "c", "d"].iter().map(PathBuf::from).collect();
        let got = cached_first(files, |p| p == Path::new("b") || p == Path::new("d"));
        assert_eq!(got, ["b", "d", "a", "c"].iter().map(PathBuf::from).collect::<Vec<_>>());
    }

    #[test]
    fn the_containers_go_in_first_bind_order_once_each() {
        let kept: Vec<PathBuf> = ["c", "a", "b", "z"].iter().map(|h| Path::new("containers").join(h)).collect();
        let first = "b\na\nq\n b \nc\n";
        let order = order(first, &kept);
        let names: Vec<&str> = order.iter().map(|p| p.file_name().unwrap().to_str().unwrap()).collect();
        // `q` has no kept container, `z` was never bound, `b` is warmed once.
        assert_eq!(names, ["b", "a", "c"]);
    }
}
