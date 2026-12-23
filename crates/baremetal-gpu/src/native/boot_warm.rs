//! The phone's shader stage before the title (`BAREMETAL_PREWARM_FIRST`, on unless `0`): what
//! `baremetal`'s `warm::before_title` does on a Mac, for the iOS app, which hands [`before_title`]
//! to the launch. It runs on the launch thread, off the main thread, before the title's entry point
//! and so before its timers and its watchdog.
//!
//! After the translator changes, the phone's translation cache is empty, and the first world frame
//! binds some 1,900 shaders. Translated inside the title, beside its own work, they held that frame
//! for minutes, and iOS ended the 0348 run for memory three minutes in, with the heap full of the
//! translator's allocations. Here the shaders earlier runs bound (the list of first binds, in its
//! order, those whose containers are kept) are translated first, on every core, into the cache the
//! run reads, or taken from the PC's translation map when it has them (`shader_cache`, "The
//! translation map": no translation, so no memory gate). Then the compute pipelines of those new to
//! the phone this way are made, for at most [`COMPUTE_MOST`]: their DXIL is new, so their pipelines
//! are likely new to the archive. A warm cache makes the stage a few seconds of reading: a
//! translation the phone has used is only looked up, and no compute pipeline is made for it (the
//! compute warm-up in the title finds those in the archive). The shaders no earlier run bound are
//! left to the prewarm pool in the title, as before.
//!
//! Last, the mesh and pixel programs earlier runs linked are linked again where the cache has no link
//! (`BAREMETAL_BOOT_LINKS`, for at most [`LINK_MOST`]): inside the title a draw waits for each.
//!
//! Memory: a translation takes up to 128 MiB of heap at its peak ([`NEED`]). Translations run
//! under a budget of bytes ([`Gate`]) that each takes that much of before it starts, so no more run
//! at once than the budget holds; the budget is part of what the phone has free when the stage
//! starts ([`budget`]), and while the app's own headroom is short ([`SHORT`]) one translation runs
//! at a time. The heap is given back to the system at the end. A stage that iOS ends anyway loses
//! nothing: each translation is in the cache as soon as it is made, and the next launch goes on
//! from there.
//!
//! Progress: [`progress`] for the app's status line, and a log line every [`LOG_EVERY`] shaders.

use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering::Relaxed};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

#[cfg(target_vendor = "apple")]
use baremetal_shader::{HwStage, emit::HostShader};

/// The longest the compute pipelines may hold the title back; the rest are made in the title.
#[cfg(target_vendor = "apple")]
const COMPUTE_MOST: Duration = Duration::from_secs(120);
/// The same for the links.
#[cfg(target_vendor = "apple")]
const LINK_MOST: Duration = Duration::from_secs(60);
/// Compute pipelines per round under the title lock.
#[cfg(target_vendor = "apple")]
const BATCH: usize = 64;
/// A log line every this many shaders.
#[cfg(target_vendor = "apple")]
const LOG_EVERY: usize = 256;
/// The app's headroom (`os_proc_available_memory`) under which one translation runs at a time.
#[cfg(target_vendor = "apple")]
const SHORT: u64 = 2 << 30;
/// The bounds of the translations' budget ([`budget`]).
const BUDGET_LEAST: u64 = 256 << 20;
const BUDGET_MOST: u64 = 1536 << 20;

/// What the stage is doing, for [`progress`]: 0 nothing, 1 translating, 2 making compute pipelines,
/// 3 making the listed pipelines once (`compile_once`), 4 linking.
static PHASE: AtomicU8 = AtomicU8::new(0);
pub(super) static DONE: AtomicUsize = AtomicUsize::new(0);
static TOTAL: AtomicUsize = AtomicUsize::new(0);
pub(super) static REFUSED: AtomicUsize = AtomicUsize::new(0);
static SINCE: Mutex<Option<Instant>> = Mutex::new(None);

/// What a translation holds in the [`Gate`] while it runs: the most heap one may take at its peak.
/// Measured on the PC over the 19,060 containers of a corpus (the translating thread's live heap):
/// 3.8 MiB on average, 664 over 32 MiB, the largest 123 MiB, none over 128 MiB. The container's
/// size says little about it (one of 21 KB took 115 MiB), so every translation counts as the
/// largest.
const NEED: u64 = 128 << 20;

/// The translations' budget for a phone with `room` bytes free (free and inactive pages, when the
/// stage starts): half of it, within [`BUDGET_LEAST`] and [`BUDGET_MOST`].
pub(crate) fn budget(room: u64) -> u64 {
    (room / 2).clamp(BUDGET_LEAST, BUDGET_MOST)
}

// A phone with room runs as many translations at once as it has cores (six); the least budget, two.
const _: () = assert!(BUDGET_MOST / NEED >= 6 && BUDGET_LEAST / NEED == 2);

/// A budget of bytes shared by the workers: [`Gate::take`] waits until its bytes fit beside the
/// others', or until nothing else runs (so a translation larger than the whole budget still goes,
/// alone).
pub(crate) struct Gate {
    used: Mutex<(u64, usize)>,
    freed: Condvar,
    budget: u64,
}

/// Bytes taken from a [`Gate`], given back when dropped.
pub(crate) struct Taken<'a> {
    gate: &'a Gate,
    bytes: u64,
}

impl Gate {
    pub(crate) fn new(budget: u64) -> Gate {
        Gate { used: Mutex::new((0, 0)), freed: Condvar::new(), budget }
    }

    /// Takes `bytes`, waiting as the type says; `alone`: wait until nothing else runs.
    pub(crate) fn take(&self, bytes: u64, alone: bool) -> Taken<'_> {
        let mut used = self.used.lock().unwrap_or_else(|e| e.into_inner());
        while used.1 > 0 && (alone || used.0 + bytes > self.budget) {
            used = self.freed.wait(used).unwrap_or_else(|e| e.into_inner());
        }
        used.0 += bytes;
        used.1 += 1;
        Taken { gate: self, bytes }
    }
}

impl Drop for Taken<'_> {
    fn drop(&mut self) {
        let mut used = self.gate.used.lock().unwrap_or_else(|e| e.into_inner());
        used.0 -= self.bytes;
        used.1 -= 1;
        self.gate.freed.notify_all();
    }
}

/// The stage's progress line for the app's screen; `None` when it is not running.
pub fn progress() -> Option<String> {
    let elapsed = SINCE.lock().unwrap_or_else(|e| e.into_inner()).map(|t| t.elapsed())?;
    line(PHASE.load(Relaxed), DONE.load(Relaxed), TOTAL.load(Relaxed), REFUSED.load(Relaxed), elapsed)
}

/// [`progress`] for a phase, the work done of `total`, the refusals and the time since the phase
/// started.
fn line(phase: u8, done: usize, total: usize, refused: usize, elapsed: Duration) -> Option<String> {
    let what = match phase {
        1 => "shaders",
        2 => "compute programs",
        3 => "all programs, once",
        4 => "linked shaders",
        _ => return None,
    };
    let mut text = format!("Preparing graphics: {what} {done} of {total}");
    if refused > 0 {
        text.push_str(&format!(" ({refused} refused)"));
    }
    // An estimate once enough is done to say anything.
    if done >= 16 && done < total {
        let left = elapsed.mul_f64((total - done) as f64 / done as f64).as_secs();
        if left < 90 {
            text.push_str(&format!(", about {left} s left"));
        } else {
            text.push_str(&format!(", about {} min left", left.div_ceil(60)));
        }
    }
    Some(text)
}

/// What `work` returns, or `None` where it panicked: one shader the translator cannot take must not end the launch
/// thread, at this start and, as the lists stay, at every later one.
#[cfg_attr(not(any(test, target_vendor = "apple")), allow(dead_code))]
fn unless_it_panics<T>(work: impl FnOnce() -> T) -> Option<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).ok()
}

/// Runs `job` for each of `count` on `workers` threads until `ended` says to stop, and `panicked` for each it
/// panicked at. Returns how many ran.
#[cfg_attr(not(any(test, target_vendor = "apple")), allow(dead_code))]
fn run_all(count: usize, workers: usize, ended: impl Fn() -> bool + Sync, job: impl Fn(usize) + Sync, panicked: impl Fn(usize) + Sync) -> usize {
    let (next, ran) = (AtomicUsize::new(0), AtomicUsize::new(0));
    std::thread::scope(|s| {
        for _ in 0..workers.clamp(1, count.max(1)) {
            s.spawn(|| {
                while !ended() {
                    let i = next.fetch_add(1, Relaxed);
                    if i >= count {
                        break;
                    }
                    if unless_it_panics(|| job(i)).is_none() {
                        panicked(i);
                    }
                    ran.fetch_add(1, Relaxed);
                }
            });
        }
    });
    ran.into_inner()
}

/// The short hash a kept container's file is named by.
#[cfg(target_vendor = "apple")]
fn named(file: &std::path::Path) -> std::borrow::Cow<'_, str> {
    file.file_name().unwrap_or_default().to_string_lossy()
}

/// Links the pairs earlier runs linked, as `baremetal`'s warm-up does on a Mac.
#[cfg(target_vendor = "apple")]
fn make_links(workers: usize, gate: &Gate) {
    let pairs = super::shaders::linked_pairs();
    if pairs.is_empty() || !baremetal_core::switches::BOOT_LINKS.on() {
        return;
    }
    let started = Instant::now();
    begin(4, pairs.len());
    // Cached already, linked now, refused, a container gone or damaged.
    let counts = [const { AtomicUsize::new(0) }; 4];
    let ran = run_all(pairs.len(), workers, || started.elapsed() >= LINK_MOST, |i| {
        let (mesh, pixel) = &pairs[i];
        let read = (super::shaders::read_kept(mesh), pixel.as_deref().map(super::shaders::read_kept));
        let k = match read {
            (Some(_), Some(None)) | (None, _) => 3,
            (Some(mesh), pixel) => {
                let short = baremetal_platform::mem::available().is_some_and(|b| (b as u64) < SHORT);
                let _room = gate.take(NEED, short);
                match super::shaders::link(&mesh, pixel.flatten().as_deref()) {
                    (true, _) => 0,
                    (false, true) => 1,
                    (false, false) => 2,
                }
            }
        };
        counts[k].fetch_add(1, Relaxed);
        DONE.fetch_add(1, Relaxed);
        baremetal_core::progress::tick();
    }, |i| {
        let (mesh, pixel) = &pairs[i];
        tracing::error!(mesh = %named(mesh), pixel = %pixel.as_deref().map_or_else(|| "none".into(), named), "linking this pair panicked; the title starts without it");
        counts[2].fetch_add(1, Relaxed);
        DONE.fetch_add(1, Relaxed);
    });
    let _ = baremetal_platform::mem::heap_relief();
    let [cached, linked, refused, damaged] = counts.map(|c| c.into_inner());
    tracing::info!(pairs = pairs.len(), cached, linked, refused, damaged, left_to_the_title = pairs.len() - ran,
        ms = started.elapsed().as_millis() as u64, "mesh and pixel programs linked before the title (BAREMETAL_BOOT_LINKS)");
}

#[cfg(target_vendor = "apple")]
pub(super) fn begin(phase: u8, total: usize) {
    DONE.store(0, Relaxed);
    REFUSED.store(0, Relaxed);
    TOTAL.store(total, Relaxed);
    PHASE.store(phase, Relaxed);
    *SINCE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
}

#[cfg(target_vendor = "apple")]
pub(super) fn end() {
    PHASE.store(0, Relaxed);
    *SINCE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// The stage (module docs): `Start::before_title` of the iOS app's launch.
#[cfg(target_vendor = "apple")]
pub fn before_title() {
    if !baremetal_core::switches::PREWARM_FIRST.on() {
        tracing::info!("no shader stage before the title (BAREMETAL_PREWARM_FIRST=0)");
        return;
    }
    let first = crate::shader_cache::first_binds_file()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    let files = super::compute_warm::order(&first, &super::shaders::kept());
    if files.is_empty() {
        tracing::info!("no shader stage before the title: no shader an earlier run bound is kept");
        return;
    }
    let started = Instant::now();
    let workers = std::thread::available_parallelism().map_or(4, usize::from).clamp(1, files.len());
    let room = baremetal_platform::mem::host_memory().map_or(0, |m| m.free + m.inactive + m.speculative + m.purgeable);
    let gate = Gate::new(budget(room));
    tracing::info!(
        shaders = files.len(),
        workers,
        budget_mib = gate.budget >> 20,
        phone_room_mib = room >> 20,
        "shader stage before the title: translating the shaders earlier runs bound (BAREMETAL_PREWARM_FIRST)"
    );
    begin(1, files.len());
    // Cached, translated now, refused now, damaged, refusals cached, taken from the map.
    let counts = [const { AtomicUsize::new(0) }; 6];
    let compute = Mutex::new(Vec::new());
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                while let Some(file) = files.get(next.fetch_add(1, Relaxed)) {
                    let k = unless_it_panics(|| translate_one(file, &gate, &compute)).unwrap_or_else(|| {
                        tracing::error!(shader = %named(file), "translating this shader panicked; the title starts without it");
                        2
                    });
                    counts[k].fetch_add(1, Relaxed);
                    if matches!(k, 2..=4) {
                        REFUSED.fetch_add(1, Relaxed);
                    }
                    // The stall report counts this as progress.
                    baremetal_core::progress::tick();
                    let done = DONE.fetch_add(1, Relaxed) + 1;
                    if done.is_multiple_of(LOG_EVERY) {
                        tracing::info!(
                            done,
                            of = files.len(),
                            translated = counts[1].load(Relaxed),
                            from_map = counts[5].load(Relaxed),
                            refused = counts[2].load(Relaxed),
                            secs = started.elapsed().as_secs(),
                            footprint_mb = baremetal_platform::mem::footprint() >> 20,
                            left_mb = baremetal_platform::mem::available().map_or(0, |b| b >> 20),
                            "shader stage before the title so far"
                        );
                    }
                }
            });
        }
    });
    let peak = baremetal_platform::mem::footprint_peak() >> 20;
    let given_back = baremetal_platform::mem::heap_relief() >> 20;
    let [cached, translated, refused, damaged, cached_refused, from_map] = counts.map(|c| c.into_inner());
    tracing::info!(
        shaders = files.len(),
        cached = cached + cached_refused,
        from_map,
        translated,
        refused,
        damaged,
        secs = started.elapsed().as_secs(),
        footprint_peak_mb = peak,
        footprint_mb = baremetal_platform::mem::footprint() >> 20,
        heap_given_back_mb = given_back,
        "shaders translated before the title"
    );
    let compute = compute.into_inner().unwrap_or_else(|e| e.into_inner());
    if !compute.is_empty() {
        make_compute(compute);
    }
    make_links(workers, &gate);
    end();
    tracing::info!(secs = started.elapsed().as_secs(), "shader stage before the title done; starting the title");
}

/// Prepare a kept container unless the phone has already used a local translation.
/// Mapped entries remain in the map. Returns the index of the startup counter.
/// A compute shader new to the phone goes into `compute`.
#[cfg(target_vendor = "apple")]
fn translate_one(file: &std::path::Path, gate: &Gate, compute: &Mutex<Vec<(String, HostShader)>>) -> usize {
    let Some(container) = super::shaders::read_kept(file) else { return 3 };
    // Nothing to make: made already, or of no use as its dispatches are left out.
    if super::skips::never_runs(&container) || super::shaders::cached_here(&container) {
        return 0;
    }
    // A missing or damaged entry is only certain after a validated
    // lookup. Reserve memory at that point, for every converter attempt.
    let (made, cached) = super::shaders::translate_guarded(&container, || {
        let short = baremetal_platform::mem::available().is_some_and(|b| (b as u64) < SHORT);
        gate.take(NEED, short)
    });
    match made {
        Ok(h) => {
            if h.stage == HwStage::Cs
                && let Some(name) = file.file_name().and_then(|n| n.to_str())
            {
                compute.lock().unwrap_or_else(|e| e.into_inner()).push((format!("compute {name}"), h));
            }
            if cached { 5 } else { 1 }
        }
        Err(_) if cached => 4,
        Err(_) => 2,
    }
}

/// Makes the compute pipelines of `shaders` into the library the title's dispatches look in, on
/// the `pipeline-compile` threads, for at most [`COMPUTE_MOST`] (`glue::prepare_compute`, with an
/// end: a library the phone lacks comes from the PC, which may be away).
#[cfg(target_vendor = "apple")]
fn make_compute(shaders: Vec<(String, HostShader)>) {
    let started = Instant::now();
    let (archive_hit, archive_miss) = baremetal_metal::archive_counts();
    let total = shaders.len();
    begin(2, total);
    let (mut made, mut failed, mut completed, mut ended) = (0, 0, 0, false);
    'batches: for batch in shaders.chunks(BATCH) {
        let mut left: Vec<_> = batch.iter().collect();
        while !left.is_empty() {
            let Some((still, m, f)) = super::glue::with_title(|t| t.prepare_compute_round(std::mem::take(&mut left))) else {
                break 'batches;
            };
            (left, made, failed) = (still, made + m, failed + f);
            DONE.store(completed + batch.len() - left.len(), Relaxed);
            baremetal_core::progress::tick();
            if left.is_empty() {
                break;
            }
            if started.elapsed() >= COMPUTE_MOST {
                ended = true;
                break 'batches;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        completed += batch.len();
    }
    let (hit, miss) = baremetal_metal::archive_counts();
    tracing::info!(
        shaders = total,
        made,
        failed,
        left_to_the_title = total - DONE.load(Relaxed),
        out_of_time = ended,
        archive_hit = hit.saturating_sub(archive_hit),
        archive_miss = miss.saturating_sub(archive_miss),
        secs = started.elapsed().as_secs(),
        "compute pipelines made before the title"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_progress_line_says_how_far_and_how_long() {
        assert_eq!(line(0, 5, 10, 0, Duration::from_secs(1)), None);
        assert_eq!(line(1, 0, 1862, 0, Duration::ZERO).as_deref(), Some("Preparing graphics: shaders 0 of 1862"));
        // Too little done for an estimate.
        assert_eq!(line(1, 15, 100, 0, Duration::from_secs(15)).as_deref(), Some("Preparing graphics: shaders 15 of 100"));
        assert_eq!(
            line(1, 20, 100, 2, Duration::from_secs(10)).as_deref(),
            Some("Preparing graphics: shaders 20 of 100 (2 refused), about 40 s left")
        );
        assert_eq!(
            line(2, 100, 400, 0, Duration::from_secs(60)).as_deref(),
            Some("Preparing graphics: compute programs 100 of 400, about 3 min left")
        );
        assert_eq!(line(1, 100, 100, 0, Duration::from_secs(60)).as_deref(), Some("Preparing graphics: shaders 100 of 100"));
        assert_eq!(line(4, 3, 40, 0, Duration::ZERO).as_deref(), Some("Preparing graphics: linked shaders 3 of 40"));
    }

    /// Every one once, or as many as the time allows: the title does not wait longer for the rest.
    #[test]
    fn the_links_end_when_their_time_is_over() {
        let ran = [const { AtomicUsize::new(0) }; 100];
        let one = |i: usize| {
            ran[i].fetch_add(1, Relaxed);
        };
        let none = |_: usize| panic!("no job panicked");
        assert_eq!(run_all(100, 4, || false, one, none), 100);
        assert!(ran.iter().all(|n| n.load(Relaxed) == 1));
        let ended = || ran.iter().map(|n| n.load(Relaxed)).sum::<usize>() >= 110;
        let more = run_all(100, 4, ended, one, none);
        assert!((10..=14).contains(&more), "{more}");
        assert_eq!(run_all(0, 4, || false, one, none), 0);
    }

    /// A shader that makes the translator panic is told and left out; the others are made and the title starts.
    #[test]
    fn a_job_that_panics_does_not_end_the_launch() {
        let gate = Gate::new(NEED);
        let (made, bad) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
        let job = |i: usize| {
            let _room = gate.take(NEED, false);
            assert!(i % 20 != 7, "made up for the test");
            made.fetch_add(1, Relaxed);
        };
        assert_eq!(run_all(40, 4, || false, job, |i| bad.lock().unwrap().push(i)), 40);
        let mut bad = bad.into_inner().unwrap();
        bad.sort_unstable();
        assert_eq!((made.into_inner(), bad), (38, vec![7, 27]));
        // What it held of the memory is given back.
        assert_eq!(*gate.used.lock().unwrap(), (0, 0));
        assert_eq!((unless_it_panics(|| 5), unless_it_panics(|| panic!("made up for the test"))), (Some(5), None));
    }

    #[test]
    fn the_budget_is_half_the_room_within_bounds() {
        assert_eq!(budget(0), BUDGET_LEAST);
        assert_eq!(budget(1 << 30), 512 << 20);
        assert_eq!(budget(8 << 30), BUDGET_MOST);
    }

    #[test]
    fn the_gate_holds_back_what_does_not_fit_and_lets_a_large_one_run_alone() {
        use std::sync::atomic::AtomicBool;
        let gate = Gate::new(100);
        let ran = AtomicBool::new(false);
        std::thread::scope(|s| {
            let first = gate.take(60, false);
            let waiting = s.spawn(|| {
                let _t = gate.take(60, false);
                ran.store(true, Relaxed);
            });
            std::thread::sleep(Duration::from_millis(50));
            assert!(!ran.load(Relaxed), "60 more does not fit beside 60 in 100");
            // What fits goes at once.
            drop(gate.take(40, false));
            drop(first);
            waiting.join().unwrap();
        });
        assert!(ran.load(Relaxed));
        // Larger than the whole budget: it runs, alone.
        drop(gate.take(500, false));
        // Alone: waits for the others, then runs.
        let ran = AtomicBool::new(false);
        std::thread::scope(|s| {
            let other = gate.take(1, false);
            let alone = s.spawn(|| {
                let _t = gate.take(1, true);
                ran.store(true, Relaxed);
            });
            std::thread::sleep(Duration::from_millis(50));
            assert!(!ran.load(Relaxed), "alone waits while another runs");
            drop(other);
            alone.join().unwrap();
        });
        assert!(ran.load(Relaxed));
    }
}
