//! The compile-once stage: the title's compute and mesh pipelines made through the pipeline archive
//! once, from a list synced to the phone, in a stage of the app's own, never in a title's boot.
//!
//! A first-time area binds pipelines Metal has never made on the phone: launch 1797609684 logged
//! cold compiles of 0.5-2.3 s (p50 0.7 s) where a pipeline from the archive took 20-54 ms. The title
//! creates the same set in every run (some 2,700 compute and 35,000 mesh pipelines among ~94,000),
//! so a list of those creations, cut on the PC (`compile_list`, `examples/compile_once_list`), is
//! made once on the phone and kept in archive files of the stage's own (`baremetal_metal::once`),
//! which every run then loads.
//!
//! Each creation is made as the title makes it (`glue::make_host_pipe`): a compute shader
//! translated and made; a mesh shader linked to its pixel shader and fitted, with the graphics
//! state of the stream read as the title's is (`pipeline::read_stream`), then made. A stream that
//! names no targets takes them from its draw, so it is left out, as are creations with other
//! stages. The list's order is the PC's: what a run draws first.
//!
//! The app runs [`run`] as a stage of its own (a button, or after a sync that brought libraries),
//! with the title's settings applied. It goes on where it stopped: [`PROGRESS`] in the stage's
//! folder holds the key of what it made (the prebuilt libraries' manifest, the translator's build
//! folder and the iOS version: another key makes the stage's archive files useless, so they are
//! deleted and the list made again), the list's hash and the next creation, written after each
//! batch's archive files are. It stops cleanly, its progress kept, when the phone's free space
//! would fall under the limit or its files pass their budget (`baremetal_metal::once::Limits`), when
//! the app's memory runs short, or when the app asks ([`stop`]). Loading its files must not cost the
//! app's footprint (an archive whose file Metal reads in would): it measures that once, and if so
//! leaves a note that keeps the archive from loading them (`baremetal_metal::once::NO_LOAD`), so a
//! title never pays for it. Whatever the archive files hold, a pipeline the archive lacks is made at
//! its first use, as without them.

use super::compile_list as list;
#[cfg(target_vendor = "apple")]
use super::compile_list::{Kind, Listed};
use std::collections::HashMap;
use std::time::Duration;

/// The stage's progress in its folder (`baremetal_metal::once::FOLDER`).
pub(crate) const PROGRESS: &str = "progress";
/// Pipelines made between saves of the archive: one archive file each (the archive writes at most
/// 128 pipelines a file).
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
const BATCH: usize = 128;
/// What a pipeline is taken to add to the archive files until the stage has measured it.
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
const GUESS_BYTES: u64 = 1 << 20;

/// The phone's free space as the app reads it: what iOS offers for important use (purgeable space
/// counted), and the file system's own figure.
#[derive(Clone, Copy, Debug, Default)]
pub struct Free {
    pub important: Option<u64>,
    pub file_system: Option<u64>,
}

impl Free {
    /// The room that is really there. The figure for important use is no room: on 22 to 24 December 2026 it stood 55 GB
    /// above the file system's, which fell from 56 to 7 GB while iOS cleared none of the difference. It counts only
    /// where the file system does not tell.
    pub fn really_empty(&self) -> Option<u64> {
        self.file_system.or(self.important)
    }
}

/// How far the stage got: the key of what it made, the list's hash, and the next creation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Progress {
    pub(crate) key: String,
    pub(crate) list: String,
    pub(crate) next: usize,
    pub(crate) total: usize,
}

impl Progress {
    pub(crate) fn parse(text: &str) -> Option<Progress> {
        let field = |name: &str| text.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(' ').map(str::trim));
        Some(Progress {
            key: field("key")?.to_owned(),
            list: field("list")?.to_owned(),
            next: field("next")?.parse().ok()?,
            total: field("total")?.parse().ok()?,
        })
    }

    pub(crate) fn text(&self) -> String {
        format!("key {}\nlist {}\nnext {}\ntotal {}\n", self.key, self.list, self.next, self.total)
    }

    pub(crate) fn finished(&self) -> bool {
        self.next >= self.total
    }
}

/// Where the stage starts, given the progress it had: the next creation, and whether its archive
/// files are of another key and to be deleted.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Start {
    pub(crate) next: usize,
    pub(crate) invalidate: bool,
}

pub(crate) fn start_at(had: Option<&Progress>, key: &str, list: &str) -> Start {
    match had {
        // Another translator, converter or iOS: what the files hold is never looked up again.
        Some(p) if p.key != key => Start { next: 0, invalidate: true },
        Some(p) if p.list == list => Start { next: p.next, invalidate: false },
        // Another list, the same key: its pipelines in the files are found there quickly.
        _ => Start { next: 0, invalidate: false },
    }
}

/// The key of what the stage makes: the prebuilt libraries' manifest, the translator's build folder
/// and the iOS version.
pub(crate) fn key(manifest: &[u8], build: &str, os: &str) -> String {
    let mut h = blake3::Hasher::new();
    for part in [manifest, build.as_bytes(), os.as_bytes()] {
        h.update(&(part.len() as u64).to_le_bytes()).update(part);
    }
    h.finalize().to_hex()[..16].to_owned()
}

/// Whether there is room for a batch that adds `batch` bytes: the stage's files (`written`) stay
/// within `budget`, and `keep_free` stays really empty on the phone (unknown free space: no stop for it).
pub(crate) fn room(free: Free, keep_free: u64, written: u64, budget: u64, batch: u64) -> Result<(), &'static str> {
    if written.saturating_add(batch) > budget {
        return Err("the stage's archive files would pass their budget");
    }
    if free.really_empty().is_some_and(|f| f < keep_free.saturating_add(batch)) {
        return Err("the phone's free space would fall under the limit");
    }
    Ok(())
}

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

/// Whether the stage has work in the library cache folder `library_cache`: a list it has not gone
/// through to its end. Reads no setting (the translator's build folder is fixed at its first use,
/// which must come after the app applies its settings); [`run`] also checks the key, and returns
/// at once when there is nothing to make.
pub fn pending(library_cache: &std::path::Path) -> bool {
    let folder = library_cache.join(baremetal_metal::once::FOLDER);
    let Ok(pipelines) = std::fs::read(folder.join(list::PIPELINES)) else { return false };
    let stamp = blake3::hash(&pipelines).to_hex()[..16].to_owned();
    let had = std::fs::read_to_string(folder.join(PROGRESS)).ok().and_then(|t| Progress::parse(&t));
    !had.is_some_and(|p| p.list == stamp && p.finished())
}

/// Set by [`stop`]: the stage stops after the pipeline it is making.
#[cfg(target_vendor = "apple")]
static STOPPING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Asks a running stage to stop after the pipeline it is making; its progress is kept.
#[cfg(target_vendor = "apple")]
pub fn stop() {
    STOPPING.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// The archive files written while the stage runs are its own; and not after, whatever way it ends.
#[cfg(target_vendor = "apple")]
struct OwnFiles;

#[cfg(target_vendor = "apple")]
impl OwnFiles {
    fn on() -> OwnFiles {
        baremetal_metal::write_compile_once(true);
        OwnFiles
    }
}

#[cfg(target_vendor = "apple")]
impl Drop for OwnFiles {
    fn drop(&mut self) {
        baremetal_metal::write_compile_once(false);
    }
}

/// Loaded stage files at least this large say whether loading them costs the footprint.
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
const LOAD_CHECK_BYTES: u64 = 256 << 20;

/// Whether loading `bytes` of the stage's archive files, which grew the app's footprint by
/// `grew`, read them into memory (Metal maps an archive file, it is thought; were it read in, every
/// title would pay for the files): only said once they are large enough to tell.
pub(crate) fn costs_memory(bytes: u64, grew: u64) -> bool {
    bytes >= LOAD_CHECK_BYTES && grew > bytes / 2
}

/// Opens the archive of `metal`, loading its files: the stage's files it loaded and what they
/// grew the footprint by, `(files, bytes, grew)`.
#[cfg(target_vendor = "apple")]
fn open_measured(metal: &baremetal_metal::metal::Metal) -> (u64, u64, u64) {
    let before = baremetal_platform::mem::footprint() as u64;
    metal.open_archive();
    let grew = (baremetal_platform::mem::footprint() as u64).saturating_sub(before);
    let (files, bytes) = baremetal_metal::once_loaded();
    tracing::info!(files, mb = bytes >> 20, footprint_grew_mb = grew >> 20, "compile once: the stage's archive files loaded");
    (files, bytes, grew)
}

/// Keeps every archive from loading the stage's files (`baremetal_metal::once::NO_LOAD`).
#[cfg(target_vendor = "apple")]
fn no_load(folder: &std::path::Path, (files, bytes, grew): (u64, u64, u64)) {
    let _ = std::fs::write(folder.join(baremetal_metal::once::NO_LOAD), format!("{files} files, {} MiB, footprint +{} MiB\n", bytes >> 20, grew >> 20));
    tracing::warn!("compile once: loading the stage's archive files costs the app's memory: no run loads them from now on");
}

/// Writes `p` to the stage's folder, whole or not at all.
#[cfg(target_vendor = "apple")]
fn save(folder: &std::path::Path, p: &Progress) {
    let tmp = folder.join(format!("{PROGRESS}.tmp"));
    if std::fs::write(&tmp, p.text()).is_ok() {
        let _ = std::fs::rename(&tmp, folder.join(PROGRESS));
    }
}

/// The stage (module docs), in the library cache folder `library_cache`, on iOS `os` (its version,
/// part of the key), with the phone's free space as `free` reads it. For an app stage of its own
/// with the title's settings applied, never beside a title. Returns a line for the app's screen.
#[cfg(target_vendor = "apple")]
pub fn run(library_cache: &std::path::Path, os: &str, free: &dyn Fn() -> Free) -> String {
    use baremetal_metal::once;
    use std::sync::atomic::Ordering::Relaxed;
    use std::time::Instant;
    STOPPING.store(false, Relaxed);
    let folder = library_cache.join(once::FOLDER);
    let Ok(pipelines) = std::fs::read(folder.join(list::PIPELINES)) else { return "compile once: no list on the phone".into() };
    let stamp = blake3::hash(&pipelines).to_hex()[..16].to_owned();
    // The caches the title's launch names (`launch::config`), for the translations.
    match baremetal_core::Config::load().and_then(|c| c.cache_subdir("native-shaders")) {
        Ok(dir) => {
            crate::shader_cache::use_native_cache(dir);
        }
        Err(e) => return format!("compile once: no shader cache folder ({e})"),
    }
    let manifest = std::fs::read(library_cache.join(baremetal_metal::prebuilt::MANIFEST)).unwrap_or_default();
    let key = key(&manifest, &crate::shader_cache::build_folder(), os);
    let had = std::fs::read_to_string(folder.join(PROGRESS)).ok().and_then(|t| Progress::parse(&t));
    let listed = list::records(&pipelines);
    let start = start_at(had.as_ref(), &key, &stamp);
    if start.invalidate {
        let old = once::files(library_cache);
        tracing::info!(files = old.len(), mb = old.iter().map(|f| f.1).sum::<u64>() >> 20, "compile once: another translator, converter or iOS: the stage's archive files are deleted and the list made again");
        for (file, _) in old {
            let _ = std::fs::remove_file(file);
        }
        let _ = std::fs::remove_file(folder.join(once::NO_LOAD));
    }
    let mut progress = Progress { key, list: stamp, next: start.next.min(listed.len()), total: listed.len() };
    if progress.finished() {
        save(&folder, &progress);
        return format!("compile once: all {} listed pipelines were made already", listed.len());
    }
    if !once::loads(library_cache) {
        return "compile once: not made (loading the stage's archive files was seen to cost the app's memory)".into();
    }
    let limits = once::Limits::of(library_cache);
    let gb = |b: Option<u64>| b.map_or(-1.0, |b| b as f64 / (1u64 << 30) as f64);
    let space = free();
    tracing::info!(
        list = %progress.list,
        key = %progress.key,
        records = listed.len(),
        from = progress.next,
        free_important_gb = gb(space.important),
        free_file_system_gb = gb(space.file_system),
        budget_gb = gb(Some(limits.archive_bytes)),
        keep_free_gb = gb(Some(limits.keep_free)),
        "compile once: the listed compute and mesh pipelines, made through the archive into files of the stage's own"
    );
    let shaders = std::fs::read(folder.join(list::SHADERS)).unwrap_or_default();
    let containers = list::containers(&shaders);
    let _own = OwnFiles::on();
    let metal = match baremetal_metal::metal::Metal::new() {
        Ok(m) => m,
        Err(e) => return format!("compile once: no Metal device ({e})"),
    };
    // Loading the stage's files must not cost the footprint: once they are large enough to tell.
    let loaded = open_measured(&metal);
    let mut checked = loaded.1 >= LOAD_CHECK_BYTES;
    if costs_memory(loaded.1, loaded.2) {
        no_load(&folder, loaded);
        return "compile once: stopped (its archive files cost memory to load; they are no longer loaded)".into();
    }
    let mut t = MetalTitle::new(metal, std::sync::Arc::new(super::memory::PoolTable::default()));
    let started = Instant::now();
    let (hit0, miss0) = baremetal_metal::archive_counts();
    let written0: u64 = once::files(library_cache).iter().map(|f| f.1).sum();
    super::boot_warm::begin(3, listed.len() - progress.next);
    // Translation and make times by kind (compute, mesh); outcomes made, put off, refused, skipped.
    let (mut translate, mut make) = (<[Tally; 2]>::default(), <[Tally; 2]>::default());
    let mut counts = [0usize; 4];
    let (mut compiled_all, mut added_all) = (0u64, 0u64);
    let mut stopped = "";
    while progress.next < listed.len() && stopped.is_empty() {
        let at = progress.next;
        let batch = &listed[at..(at + BATCH).min(listed.len())];
        let per = added_all.checked_div(compiled_all).unwrap_or(GUESS_BYTES);
        let held: u64 = once::files(library_cache).iter().map(|f| f.1).sum();
        let space = free();
        if let Err(why) = room(space, limits.keep_free, held, limits.archive_bytes, per * batch.len() as u64) {
            stopped = why;
            break;
        }
        let (before, (_, miss_before)) = (archive_files(library_cache), baremetal_metal::archive_counts());
        let since = Instant::now();
        let mut left: Vec<(usize, &Listed)> = batch.iter().enumerate().map(|(i, l)| (at + i, l)).collect();
        while !left.is_empty() {
            let mut put_off = Vec::new();
            for (i, l) in left {
                if STOPPING.load(Relaxed) {
                    stopped = "the app asked";
                } else if baremetal_platform::mem::available().is_some_and(|b| (b as u64) < STOP) {
                    stopped = "the app's memory ran short";
                }
                if !stopped.is_empty() {
                    break;
                }
                progress.next = progress.next.max(i + 1);
                let Some(kind) = l.kind() else {
                    counts[3] += 1;
                    super::boot_warm::DONE.fetch_add(1, Relaxed);
                    continue;
                };
                let (hit, miss) = baremetal_metal::archive_counts();
                let tried = make_one(&mut t, kind, l, &containers);
                let (hit2, miss2) = baremetal_metal::archive_counts();
                // A library asked for from the PC: tried again while the batch waits for it.
                if matches!(tried.outcome, Outcome::PutOff) && since.elapsed() < FETCH_WAIT {
                    put_off.push((i, l));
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
                tracing::info!(
                    at = i,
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
        // The batch's pipelines into a file of their own, then let go; the progress after them.
        baremetal_metal::save_pipeline_archives(Duration::from_secs(60));
        t.libraries = Default::default();
        let (after, (_, miss_after)) = (archive_files(library_cache), baremetal_metal::archive_counts());
        let (compiled, added) = (miss_after.saturating_sub(miss_before), written(&before, &after));
        (compiled_all, added_all) = (compiled_all + compiled, added_all + added);
        save(&folder, &progress);
        // The first time the files are large enough: what loading them costs, as a title would.
        if !checked && held + added >= LOAD_CHECK_BYTES {
            checked = true;
            if let Ok(probe) = baremetal_metal::metal::Metal::new() {
                let loaded = open_measured(&probe);
                drop(probe);
                if costs_memory(loaded.1, loaded.2) {
                    no_load(&folder, loaded);
                    stopped = "its archive files cost memory to load (they are no longer loaded)";
                }
            }
        }
        tracing::info!(
            next = progress.next,
            of = progress.total,
            compiled,
            archive_kb_added = added >> 10,
            kb_per_compiled = added.checked_div(compiled).map_or(0, |b| b >> 10),
            stage_files_mb = (held + added) >> 20,
            free_gb = gb(space.really_empty()),
            secs = started.elapsed().as_secs(),
            "compile once: a batch made and its archive file written"
        );
    }
    super::boot_warm::end();
    drop(t);
    let (hit1, miss1) = baremetal_metal::archive_counts();
    let written1: u64 = once::files(library_cache).iter().map(|f| f.1).sum();
    let [made, put_off, refused, skipped] = counts;
    let per = added_all.checked_div(compiled_all);
    // What the rest of the list would add, at what a pipeline added so far.
    let rest = listed[progress.next..].iter().filter(|l| l.kind().is_some()).count() as u64;
    let need = per.map(|p| written1 + p * rest);
    tracing::info!(
        made,
        put_off,
        refused,
        skipped,
        compiled = miss1.saturating_sub(miss0),
        archive_hit = hit1.saturating_sub(hit0),
        next = progress.next,
        of = progress.total,
        stage_files_mb_before = written0 >> 20,
        stage_files_mb = written1 >> 20,
        kb_per_compiled = per.map_or(0, |b| b >> 10),
        whole_list_gb = gb(need),
        secs = started.elapsed().as_secs(),
        stopped,
        "compile once: done for now"
    );
    for (k, what) in ["compute", "mesh"].iter().enumerate() {
        tracing::info!("compile once: {}; {}", translate[k].line(&format!("{what} translations")), make[k].line(&format!("{what} pipelines")));
    }
    let end = if progress.finished() { "the list is made".to_owned() } else { format!("stopped: {}", if stopped.is_empty() { "-" } else { stopped }) };
    format!(
        "compile once: {made} pipelines made, {} of {} listed gone through, {} MB of archive files; {end}",
        progress.next,
        progress.total,
        written1 >> 20
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_reads_back_as_written_and_says_when_the_list_is_through() {
        let p = Progress { key: "0123456789abcdef".into(), list: "fedcba9876543210".into(), next: 384, total: 37548 };
        assert_eq!(Progress::parse(&p.text()), Some(p.clone()));
        assert!(!p.finished());
        assert!(Progress { next: 37548, ..p.clone() }.finished());
        assert_eq!(Progress::parse("key a\nlist b\nnext x\ntotal 3\n"), None, "a damaged file starts over");
        assert_eq!(Progress::parse(""), None);
    }

    #[test]
    fn the_stage_goes_on_with_its_list_and_starts_over_for_another_key_or_list() {
        let had = Progress { key: "k1".into(), list: "l1".into(), next: 640, total: 1000 };
        assert_eq!(start_at(Some(&had), "k1", "l1"), Start { next: 640, invalidate: false });
        assert_eq!(start_at(Some(&had), "k1", "l2"), Start { next: 0, invalidate: false }, "a new list: the files stay");
        assert_eq!(start_at(Some(&had), "k2", "l1"), Start { next: 0, invalidate: true }, "another key: the files go");
        assert_eq!(start_at(None, "k1", "l1"), Start { next: 0, invalidate: false });
        // Each part of the key counts, and a part cannot pass for another.
        let k = key(b"manifest", "89c6956c56b6e0c1", "26.2");
        assert_ne!(k, key(b"manifest2", "89c6956c56b6e0c1", "26.2"));
        assert_ne!(k, key(b"manifest", "89c6956c56b6e0c2", "26.2"));
        assert_ne!(k, key(b"manifest", "89c6956c56b6e0c1", "26.3"));
        assert_ne!(key(b"ab", "c", ""), key(b"a", "bc", ""));
        assert_eq!(k.len(), 16);
    }

    #[test]
    fn a_batch_goes_ahead_only_within_the_budget_and_the_free_space_kept() {
        let gib = 1u64 << 30;
        let batch = 128 << 20;
        let empty = |bytes| Free { important: None, file_system: Some(bytes) };
        assert_eq!(room(empty(80 * gib), 6 * gib, gib, 4 * gib, batch), Ok(()));
        assert!(room(empty(80 * gib), 6 * gib, 4 * gib - batch + 1, 4 * gib, batch).is_err(), "the budget");
        assert!(room(empty(6 * gib + batch - 1), 6 * gib, 0, 4 * gib, batch).is_err(), "the free space");
        assert_eq!(room(empty(6 * gib + batch), 6 * gib, 0, 4 * gib, batch), Ok(()));
        assert_eq!(room(Free::default(), 6 * gib, 0, 4 * gib, batch), Ok(()), "free space unknown");
        assert!(room(Free::default(), 0, 0, 0, batch).is_err(), "a budget of 0 makes nothing");
    }

    /// The phone on 24 December 2026: 7.13 GB really empty, 61.70 GB by iOS's word. By that word the stage would have
    /// written its 4 GB and left 3 for the game.
    #[test]
    fn the_stage_goes_by_the_room_that_is_really_empty_not_by_what_ios_could_clear() {
        let mb = 1_000_000;
        let keep = baremetal_metal::once::Limits::parse("").keep_free;
        let phone = Free { important: Some(61_700 * mb), file_system: Some(7_130 * mb) };
        assert!(room(phone, keep, 0, 4 << 30, 128 << 20).is_err());
        assert_eq!(room(Free { file_system: Some(9_000 * mb), ..phone }, keep, 0, 4 << 30, 128 << 20), Ok(()));
        // The file system does not tell: iOS's word is better than none.
        assert_eq!(room(Free { file_system: None, ..phone }, keep, 0, 4 << 30, 128 << 20), Ok(()));
    }

    #[test]
    fn loading_costs_memory_when_it_grows_the_footprint_by_more_than_half_of_what_it_loaded() {
        let mib = 1u64 << 20;
        assert!(costs_memory(1024 * mib, 600 * mib));
        assert!(!costs_memory(1024 * mib, 40 * mib), "mapped: a little for the indexes");
        assert!(!costs_memory(100 * mib, 100 * mib), "too little loaded to tell");
    }

    #[test]
    fn a_list_is_pending_until_its_progress_reaches_its_end() {
        let dir = std::env::temp_dir().join(format!("compile-once-pending-{}", std::process::id()));
        let folder = dir.join(baremetal_metal::once::FOLDER);
        std::fs::create_dir_all(&folder).unwrap();
        assert!(!pending(&dir), "no list");
        std::fs::write(folder.join(list::PIPELINES), b"VICPSOS1").unwrap();
        assert!(pending(&dir), "a list, no progress");
        let stamp = blake3::hash(b"VICPSOS1").to_hex()[..16].to_owned();
        let p = Progress { key: "k".into(), list: stamp.clone(), next: 5, total: 10 };
        std::fs::write(folder.join(PROGRESS), p.text()).unwrap();
        assert!(pending(&dir), "halfway");
        std::fs::write(folder.join(PROGRESS), Progress { next: 10, ..p.clone() }.text()).unwrap();
        assert!(!pending(&dir), "through");
        std::fs::write(folder.join(PROGRESS), Progress { list: "other".into(), next: 10, ..p }.text()).unwrap();
        assert!(pending(&dir), "another list was through");
        std::fs::remove_dir_all(&dir).unwrap();
    }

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
