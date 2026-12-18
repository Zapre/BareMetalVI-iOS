//! The compile-once stage: the title's compute and mesh pipelines made through the pipeline archive
//! before the title, from a list shipped to the phone, once per list.
//!
//! A first-time area binds pipelines Metal has never made on the phone: launch 1797609684 logged
//! cold compiles of 0.5-2.3 s (p50 0.7 s) where a pipeline from the archive took 20-54 ms. The title
//! creates the same set in every run (some 2,700 compute and 24,800 mesh pipelines among ~83,000),
//! so a list of those creations can be made on the PC and each pipeline made once on the phone.
//! This first form is a slice: at most [`MOST`] pipelines, each timed (its translation and its
//! make) and the archive's growth measured, to size the whole step before it is built.
//!
//! The list is the two files of `compile_list` in [`FOLDER`] of the library cache folder, cut on
//! the PC from a PC run's record of the title's creations and synced to the phone.
//!
//! Each creation is made as the title makes it (`glue::make_host_pipe`): a compute shader
//! translated and made; a mesh shader linked to its pixel shader and fitted, with the graphics
//! state of the stream read as the title's is (`pipeline::read_stream`), then made. A stream that
//! names no targets takes them from its draw, so it is left out, as are creations with other
//! stages. The stage runs at the start of the shader stage before the title (`boot_warm`), before
//! any title code, on a host of its own that is dropped at the end: when the list is new
//! ([`DONE`] holds the BLAKE3 of the last list it started: one try per list, so that a stage iOS
//! ends, or one that crashes, cannot hold every launch after it).

use super::compile_list::{self as list, Kind, Listed};
use std::collections::HashMap;
use std::time::Duration;

/// The folder of the list in the library cache folder.
pub(crate) const FOLDER: &str = "compile-once";
/// The BLAKE3 of the last list the stage started, in [`FOLDER`].
pub(crate) const DONE: &str = "done";
/// The most pipelines the stage makes (the measured slice).
pub(crate) const MOST: usize = 500;

/// How long each of a kind of work took, and how many failed.
#[derive(Default, Debug, Clone)]
pub(crate) struct Tally {
    pub(crate) failed: usize,
    times: Vec<Duration>,
}

impl Tally {
    pub(crate) fn add(&mut self, took: Duration, ok: bool) {
        self.failed += usize::from(!ok);
        self.times.push(took);
    }

    pub(crate) fn count(&self) -> usize {
        self.times.len()
    }

    /// The `p`th percentile (0 to 100) of the times, nearest rank; `None` with none.
    pub(crate) fn percentile(&self, p: u32) -> Option<Duration> {
        let mut t = self.times.clone();
        t.sort_unstable();
        let rank = (t.len() * p.min(100) as usize).div_ceil(100).max(1);
        t.get(rank - 1).copied()
    }

    /// `<what>: <n> (<failed> failed) <s> s in all, ms p50 <> p90 <> most <>`.
    pub(crate) fn line(&self, what: &str) -> String {
        let ms = |p| self.percentile(p).map_or_else(|| "-".to_owned(), |d| d.as_millis().to_string());
        let all: Duration = self.times.iter().sum();
        format!(
            "{what}: {} ({} failed) {:.1} s in all, ms p50 {} p90 {} most {}",
            self.count(),
            self.failed,
            all.as_secs_f64(),
            ms(50),
            ms(90),
            ms(100)
        )
    }
}

/// The pipeline archive files (`*.metalarchive`) in `dir`, by name, with their sizes.
pub(crate) fn archive_files(dir: &std::path::Path) -> HashMap<String, u64> {
    let Ok(entries) = std::fs::read_dir(dir) else { return HashMap::new() };
    entries
        .flatten()
        .filter_map(|e| Some((e.file_name().into_string().ok().filter(|n| n.ends_with(".metalarchive"))?, e.metadata().ok()?.len())))
        .collect()
}

/// The bytes of archive files in `after` that `before` lacks: what was written in between. Each
/// file is written once; opening an archive may delete older ones (the caps), which take nothing
/// from this.
pub(crate) fn written(before: &HashMap<String, u64>, after: &HashMap<String, u64>) -> u64 {
    after.iter().filter(|(name, _)| !before.contains_key(*name)).map(|(_, len)| len).sum()
}

/// Pipelines made on one host: its archive is saved, its growth read, and the host dropped (with
/// the pipelines it holds) after each batch.
#[cfg(target_vendor = "apple")]
const BATCH: usize = 64;
/// The app's headroom (`os_proc_available_memory`) under which the stage stops: a linked mesh
/// translation takes up to 128 MiB at its peak.
#[cfg(target_vendor = "apple")]
const STOP: u64 = 1 << 30;
/// How long a batch waits for libraries asked for from the PC, retrying what they held back.
#[cfg(target_vendor = "apple")]
const FETCH_WAIT: Duration = Duration::from_secs(30);

/// What became of one listed creation.
#[cfg(target_vendor = "apple")]
enum Outcome {
    Made,
    PutOff,
    Refused(String),
    Skipped(&'static str),
}

/// One creation tried: how long its translation took and whether it translated, how long the
/// host took to make its pipeline, and what became of it.
#[cfg(target_vendor = "apple")]
struct Tried {
    translate: Option<(Duration, bool)>,
    make: Option<Duration>,
    outcome: Outcome,
}

#[cfg(target_vendor = "apple")]
impl Tried {
    fn skipped(why: &'static str) -> Tried {
        Tried { translate: None, make: None, outcome: Outcome::Skipped(why) }
    }

    fn untranslated(took: Duration, e: impl std::fmt::Display) -> Tried {
        Tried { translate: Some((took, false)), make: None, outcome: Outcome::Refused(format!("translation: {e}")) }
    }
}

#[cfg(target_vendor = "apple")]
type MetalTitle = super::title::Title<baremetal_metal::metal::Metal>;

/// Makes one listed creation on `t` as the title would.
#[cfg(target_vendor = "apple")]
fn make_one(t: &mut MetalTitle, kind: Kind, l: &Listed, containers: &HashMap<String, &[u8]>) -> Tried {
    use super::title::Pipe;
    use std::time::Instant;
    let container = |stage| l.shader(stage).map(|h| containers.get(h).copied());
    let made = |translated, started: Instant, pipe| {
        let outcome = match pipe {
            Pipe::Compute(_) | Pipe::Render(..) => Outcome::Made,
            Pipe::Refused(w) if w.starts_with("put off") => Outcome::PutOff,
            Pipe::Refused(w) => Outcome::Refused(w.to_owned()),
            Pipe::MeshRefused(r) => Outcome::Refused(format!("mesh {r:?}")),
            _ => Outcome::Refused("no pipeline".to_owned()),
        };
        Tried { translate: Some((translated, true)), make: Some(started.elapsed()), outcome }
    };
    match kind {
        Kind::Compute => {
            let Some(Some(cs)) = container("compute") else { return Tried::skipped("container not listed") };
            let started = Instant::now();
            let cs = match super::shaders::translate(cs) {
                Ok(cs) => cs,
                Err(e) => return Tried::untranslated(started.elapsed(), e),
            };
            let translated = started.elapsed();
            let started = Instant::now();
            made(translated, started, t.compute_pipe(&cs, &format!("compute {}", l.shader("compute").unwrap_or_default())))
        }
        Kind::Mesh => {
            let (Some(Some(mesh)), pixel) = (container("mesh"), container("pixel")) else { return Tried::skipped("container not listed") };
            // No pixel stage, or one whose container is listed.
            let Some(pixel) = pixel.map_or(Some(None), |p| p.map(Some)) else { return Tried::skipped("container not listed") };
            let Some(g) = l.state.as_deref().and_then(list::graphics) else { return Tried::skipped("an input layout") };
            if !g.names_targets() {
                return Tried::skipped("targets from the draw");
            }
            let started = Instant::now();
            let linked = match crate::pipeline::linked_once(mesh, pixel) {
                Ok(linked) => linked,
                Err(e) => return Tried::untranslated(started.elapsed(), e),
            };
            let translated = started.elapsed();
            let more: Vec<&baremetal_shader::emit::HostShader> = linked.passes[1..].iter().map(|p| &**p).collect();
            let name = format!("mesh {}", l.shader("mesh").unwrap_or_default());
            let started = Instant::now();
            made(translated, started, t.render_pipe_passes(&linked.passes[0], &more, linked.pixel.as_deref(), &g, &name))
        }
    }
}

/// The stage (module docs): from `boot_warm::before_title`, before anything else there.
#[cfg(target_vendor = "apple")]
pub(crate) fn run() {
    use std::sync::atomic::Ordering::Relaxed;
    use std::time::Instant;
    let Some(dir) = baremetal_metal::disk::dir().map(std::path::Path::to_path_buf) else { return };
    let folder = dir.join(FOLDER);
    let Ok(pipelines) = std::fs::read(folder.join(list::PIPELINES)) else { return };
    let stamp = blake3::hash(&pipelines).to_hex()[..16].to_owned();
    if std::fs::read_to_string(folder.join(DONE)).is_ok_and(|d| d.trim() == stamp) {
        tracing::info!(list = %stamp, "compile once: this list was made already");
        return;
    }
    let shaders = std::fs::read(folder.join(list::SHADERS)).unwrap_or_default();
    let containers = list::containers(&shaders);
    let listed = list::records(&pipelines);
    let picked: Vec<(Kind, &Listed)> = listed.iter().filter_map(|l| Some((l.kind()?, l))).take(MOST).collect();
    let started = Instant::now();
    let (hit0, miss0) = baremetal_metal::archive_counts();
    let files0 = archive_files(&dir);
    tracing::info!(
        list = %stamp,
        records = listed.len(),
        containers = containers.len(),
        making = picked.len(),
        most = MOST,
        archive_mb = files0.values().sum::<u64>() >> 20,
        "compile once: the listed compute and mesh pipelines, made through the archive before the title"
    );
    // Written before anything is made: a stage that iOS ends, or that crashes, is not tried again at
    // every launch. The log says how far it got.
    let _ = std::fs::write(folder.join(DONE), format!("{stamp}\n"));
    super::boot_warm::begin(3, picked.len());
    // Translation and make times by kind (compute, mesh); outcomes made, put off, refused, skipped.
    let (mut translate, mut make) = (<[Tally; 2]>::default(), <[Tally; 2]>::default());
    let mut counts = [0usize; 4];
    let mut stopped = "";
    for batch in picked.chunk_by(|a, b| a.0 == b.0).flat_map(|run| run.chunks(BATCH)) {
        let mut t = match baremetal_metal::metal::Metal::new() {
            Ok(m) => MetalTitle::new(m, std::sync::Arc::new(super::memory::PoolTable::default())),
            Err(e) => {
                stopped = "no Metal";
                tracing::warn!(error = %e, "compile once: no Metal device");
                break;
            }
        };
        let (kind, before, (_, miss_before)) = (batch[0].0, archive_files(&dir), baremetal_metal::archive_counts());
        let mut left: Vec<&(Kind, &Listed)> = batch.iter().collect();
        let since = Instant::now();
        while !left.is_empty() {
            let mut put_off = Vec::new();
            for entry in left {
                if baremetal_platform::mem::available().is_some_and(|b| (b as u64) < STOP) {
                    stopped = "memory";
                    break;
                }
                let (_, l) = *entry;
                let (hit, miss) = baremetal_metal::archive_counts();
                let tried = make_one(&mut t, kind, l, &containers);
                let (hit2, miss2) = baremetal_metal::archive_counts();
                // A library asked for from the PC: tried again while the batch waits for it.
                if matches!(tried.outcome, Outcome::PutOff) && since.elapsed() < FETCH_WAIT {
                    put_off.push(entry);
                    continue;
                }
                let archive = if miss2 > miss { "compiled" } else if hit2 > hit { "hit" } else { "-" };
                let (n, why) = match &tried.outcome {
                    Outcome::Made => (0, ""),
                    Outcome::PutOff => (1, "put off"),
                    Outcome::Refused(w) => (2, w.as_str()),
                    Outcome::Skipped(w) => (3, *w),
                };
                if let Some((took, ok)) = tried.translate {
                    translate[kind as usize].add(took, ok);
                }
                if let Some(took) = tried.make {
                    make[kind as usize].add(took, n == 0);
                }
                counts[n] += 1;
                super::boot_warm::DONE.fetch_add(1, Relaxed);
                if n >= 2 {
                    super::boot_warm::REFUSED.fetch_add(1, Relaxed);
                }
                baremetal_core::progress::tick();
                tracing::info!(
                    kind = ?kind,
                    shaders = ?l.shaders,
                    translate_ms = tried.translate.map_or(0, |t| t.0.as_millis() as u64),
                    make_ms = tried.make.map_or(0, |t| t.as_millis() as u64),
                    archive,
                    why,
                    "compile once: pipeline"
                );
            }
            if !stopped.is_empty() || put_off.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
            left = put_off;
        }
        baremetal_metal::save_pipeline_archives(Duration::from_secs(60));
        drop(t);
        let (after, (_, miss_after)) = (archive_files(&dir), baremetal_metal::archive_counts());
        let (compiled, added) = (miss_after.saturating_sub(miss_before), written(&before, &after));
        tracing::info!(
            kind = ?kind,
            pipelines = batch.len(),
            compiled,
            archive_kb_added = added >> 10,
            kb_per_compiled = added.checked_div(compiled).map_or(0, |b| b >> 10),
            archive_mb = after.values().sum::<u64>() >> 20,
            "compile once: a batch made and its archive written"
        );
        if !stopped.is_empty() {
            break;
        }
    }
    super::boot_warm::end();
    let (hit1, miss1) = baremetal_metal::archive_counts();
    let files1 = archive_files(&dir);
    let (compiled, added) = (miss1.saturating_sub(miss0), written(&files0, &files1));
    let [made, put_off, refused, skipped] = counts;
    tracing::info!(
        made,
        put_off,
        refused,
        skipped,
        compiled,
        archive_hit = hit1.saturating_sub(hit0),
        archive_mb_added = added >> 20,
        archive_mb = files1.values().sum::<u64>() >> 20,
        kb_per_compiled = added.checked_div(compiled).map_or(0, |b| b >> 10),
        secs = started.elapsed().as_secs(),
        stopped,
        "compile once: done"
    );
    for (k, what) in ["compute", "mesh"].iter().enumerate() {
        tracing::info!("compile once: {}; {}", translate[k].line(&format!("{what} translations")), make[k].line(&format!("{what} pipelines")));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tally_gives_percentiles_by_nearest_rank() {
        let mut t = Tally::default();
        assert_eq!(t.percentile(50), None);
        for (ms, ok) in [(700, true), (55, true), (2200, false), (300, true), (1000, true)] {
            t.add(Duration::from_millis(ms), ok);
        }
        assert_eq!((t.count(), t.failed), (5, 1));
        assert_eq!(t.percentile(50), Some(Duration::from_millis(700)));
        assert_eq!(t.percentile(90), Some(Duration::from_millis(2200)));
        assert_eq!(t.percentile(0), Some(Duration::from_millis(55)));
        assert_eq!(t.line("mesh pipelines"), "mesh pipelines: 5 (1 failed) 4.3 s in all, ms p50 700 p90 2200 most 2200");
        assert_eq!(Tally::default().line("x"), "x: 0 (0 failed) 0.0 s in all, ms p50 - p90 - most -");
    }

    #[test]
    fn what_was_written_is_the_new_archive_files_whatever_was_deleted_meanwhile() {
        let dir = std::env::temp_dir().join(format!("compile-once-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("pipelines-1010-1-2-0.metalarchive"), vec![0u8; 3000]).unwrap();
        std::fs::write(dir.join("pipelines-1010-1-2-1.metalarchive"), vec![0u8; 1000]).unwrap();
        std::fs::write(dir.join("0011223344556677"), vec![0u8; 5000]).unwrap();
        let before = archive_files(&dir);
        assert_eq!(before.values().sum::<u64>(), 4000, "archive files only");
        // A batch writes two files while opening its archive deleted an old one.
        std::fs::remove_file(dir.join("pipelines-1010-1-2-0.metalarchive")).unwrap();
        std::fs::write(dir.join("pipelines-1020-1-3-0.metalarchive"), vec![0u8; 700]).unwrap();
        std::fs::write(dir.join("pipelines-1020-1-3-0-1.metalarchive"), vec![0u8; 300]).unwrap();
        assert_eq!(written(&before, &archive_files(&dir)), 1000);
        assert!(archive_files(&dir.join("absent")).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
