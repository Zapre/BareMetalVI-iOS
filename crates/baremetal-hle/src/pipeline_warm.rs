//! The host's half of the pipeline warm-up (`baremetal_core::warm`): at boot, the store of
//! pipeline descriptions earlier runs recorded is read; once the GPU side can make pipelines
//! (`baremetal_core::warm::set_maker`) they are made again on background threads in the order
//! first recorded, so that the frames that need them (a phone's first cutscene binds some 1,400
//! new render pipelines) find them made; and what this run records is appended to the store
//! every few seconds.
//!
//! `BAREMETAL_PIPELINE_WARM`: off unless set (the GPU side keeps and warms its render and mesh
//! pipelines itself, `baremetal-metal`'s `render_record` and `render_warm`, and never calls
//! `baremetal_core::warm`: with this on too there would be two warm-ups); `record` only records (no
//! warm-up); any other value both. `BAREMETAL_PIPELINE_WARM_THREADS`: threads that make
//! pipelines, 1 to 4 (2). The threads run at the lowest priority of the default class, below the
//! title's, and stop when the phone's memory is short: what is left is made when a frame asks.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use baremetal_core::warm::{self, Entry, Store, Warmed};

/// The most bytes the store may grow to.
const STORE_MAX: u64 = 64 << 20;
/// How often what this run records is appended to the store.
const FLUSH_EVERY: Duration = Duration::from_secs(5);
/// How long the warm-up waits for the GPU side to say how it makes pipelines.
const WAIT_FOR_MAKER: Duration = Duration::from_secs(600);
/// The warm-up stops when the process may take less than this before the system ends it...
const LEAST_AVAILABLE: u64 = 1 << 30;
/// ...or when the phone's wired memory is above this (memory warnings came from 7.6 GB).
const MOST_WIRED: u64 = 9 << 30;
/// All of it counts there, whatever room the phone has.
const _: () = assert!(MOST_WIRED >= baremetal_gpu::native::wired_room::BOUND);

/// What the switches ask for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Off,
    Record,
    Warm,
}

pub(crate) fn mode_of(raw: Option<&str>) -> Mode {
    match raw.map(str::trim) {
        None | Some("") => Mode::Off,
        Some(v) if v == "0" || v.eq_ignore_ascii_case("off") => Mode::Off,
        Some(v) if v.eq_ignore_ascii_case("record") => Mode::Record,
        Some(_) => Mode::Warm,
    }
}

pub(crate) fn threads_of(raw: Option<&str>) -> usize {
    raw.and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(2).clamp(1, 4)
}

/// Whether the phone's memory is too short to make pipelines ahead of need: `available` is what
/// the process may still take, `wired` the phone's wired memory (bytes; `None`: not known).
pub(crate) fn memory_short(available: Option<u64>, wired: Option<u64>) -> bool {
    available.is_some_and(|a| a < LEAST_AVAILABLE) || wired.is_some_and(|w| w > MOST_WIRED)
}

#[cfg(target_vendor = "apple")]
fn memory_short_now() -> bool {
    use baremetal_platform::mem;
    memory_short(mem::available().map(|a| a as u64), baremetal_gpu::native::wired_room::read().map(|r| r.wired))
}

#[cfg(not(target_vendor = "apple"))]
fn memory_short_now() -> bool {
    false
}

/// Where the store lives under the cache folder.
pub(crate) fn store_path(cache: &Path) -> PathBuf {
    cache.join("pipelines").join("recorded.bin")
}

/// Starts the warm-up and the recording once, as the switches say, with the store at `path`.
pub(crate) fn start(path: PathBuf) {
    static STARTED: std::sync::Once = std::sync::Once::new();
    let mode = mode_of(baremetal_core::switches::PIPELINE_WARM.var().ok().as_deref());
    if mode == Mode::Off {
        return;
    }
    let threads =
        threads_of(baremetal_core::switches::PIPELINE_WARM_THREADS.var().ok().as_deref());
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new()
            .name("pipeline-warm".into())
            .spawn(move || run(&path, mode, threads));
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "pipeline warm-up: no thread");
        }
    });
}

fn lower() {
    #[cfg(target_vendor = "apple")]
    baremetal_platform::thread::lower_priority();
}

fn run(path: &Path, mode: Mode, threads: usize) {
    lower();
    let (mut store, entries) = match Store::open(path, STORE_MAX) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "pipeline warm-up: the store cannot be opened; nothing is kept");
            return;
        }
    };
    warm::known(&entries);
    tracing::info!(
        path = %path.display(),
        descriptions = entries.len(),
        bytes = store.len(),
        warm = mode == Mode::Warm,
        threads,
        "pipeline warm-up: the store of earlier runs' pipelines is read"
    );
    let mut flushed = 0usize;
    let mut flush = |store: &mut Store| match store.append(&warm::take_recorded()) {
        Ok(n) if n > 0 => {
            flushed += n;
            if flushed.is_power_of_two() || flushed % 256 < n {
                tracing::info!(stored = flushed, bytes = store.len(), "pipeline warm-up: pipelines this run made are stored");
            }
        }
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, "pipeline warm-up: the store cannot be written"),
    };
    if mode == Mode::Warm && !entries.is_empty() {
        let started = Instant::now();
        let mut flushed_at = started;
        let mut maker = None;
        while maker.is_none() && started.elapsed() < WAIT_FOR_MAKER {
            maker = warm::maker();
            if maker.is_none() {
                std::thread::sleep(Duration::from_millis(250));
                if flushed_at.elapsed() >= FLUSH_EVERY {
                    flush(&mut store);
                    flushed_at = Instant::now();
                }
            }
        }
        match maker {
            Some(make) => warm_all(entries, make, threads, started),
            None => tracing::info!(
                waited_s = started.elapsed().as_secs(),
                "pipeline warm-up: the GPU side never said how it makes pipelines; none made ahead"
            ),
        }
    }
    loop {
        flush(&mut store);
        std::thread::sleep(FLUSH_EVERY);
    }
}

fn warm_all(entries: Vec<Entry>, make: warm::Maker, threads: usize, since_boot: Instant) {
    let entries = Arc::new(entries);
    let next = Arc::new(AtomicUsize::new(0));
    let short = Arc::new(AtomicBool::new(false));
    let started = Instant::now();
    let work = |entries: Arc<Vec<Entry>>, next: Arc<AtomicUsize>, short: Arc<AtomicBool>| {
        move || -> Warmed {
            lower();
            let looked = std::cell::Cell::new(0u32);
            let stop = || {
                if short.load(Ordering::Relaxed) {
                    return true;
                }
                // A look at the memory every 16 descriptions of this thread is enough.
                looked.set(looked.get().wrapping_add(1));
                if looked.get() % 16 == 1 && memory_short_now() {
                    short.store(true, Ordering::Relaxed);
                    return true;
                }
                false
            };
            warm::warm(&entries, &next, &|kind, bytes| make(kind, bytes), &stop)
        }
    };
    let helpers: Vec<_> = (1..threads)
        .filter_map(|i| {
            std::thread::Builder::new()
                .name(format!("pipeline-warm-{i}"))
                .spawn(work(entries.clone(), next.clone(), short.clone()))
                .ok()
        })
        .collect();
    let mut total = work(entries.clone(), next.clone(), short.clone())();
    for h in helpers {
        if let Ok(w) = h.join() {
            total.made += w.made;
            total.known += w.known;
            total.skipped += w.skipped;
            total.failed += w.failed;
            total.first_problem = total.first_problem.or(w.first_problem);
        }
    }
    total.left = entries.len().saturating_sub(next.load(Ordering::Relaxed).min(entries.len()));
    tracing::info!(
        made = total.made,
        already = total.known,
        skipped = total.skipped,
        failed = total.failed,
        left = total.left,
        stopped_for_memory = short.load(Ordering::Relaxed),
        seconds = started.elapsed().as_secs(),
        waited_for_gpu_s = started.duration_since(since_boot).as_secs(),
        first_problem = total.first_problem.as_deref().unwrap_or(""),
        "pipeline warm-up: done"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switches_parse() {
        assert_eq!(mode_of(None), Mode::Off);
        assert_eq!(mode_of(Some(" ")), Mode::Off);
        assert_eq!(mode_of(Some("0")), Mode::Off);
        assert_eq!(mode_of(Some("OFF")), Mode::Off);
        assert_eq!(mode_of(Some("record")), Mode::Record);
        assert_eq!(mode_of(Some("1")), Mode::Warm);
        assert_eq!(threads_of(None), 2);
        assert_eq!(threads_of(Some("9")), 4);
        assert_eq!(threads_of(Some("0")), 1);
    }

    #[test]
    fn memory_is_short_below_a_gib_available_or_above_nine_wired() {
        assert!(!memory_short(None, None));
        assert!(!memory_short(Some(2 << 30), Some(8 << 30)));
        assert!(memory_short(Some(512 << 20), None));
        assert!(memory_short(None, Some(10 << 30)));
    }

    #[test]
    fn the_store_is_in_the_cache_folder() {
        assert_eq!(store_path(Path::new("/c")), Path::new("/c/pipelines/recorded.bin"));
    }

    static MADE: AtomicUsize = AtomicUsize::new(0);

    fn fake(kind: warm::Kind, bytes: &[u8]) -> warm::Made {
        MADE.fetch_add(1, Ordering::SeqCst);
        if kind == 9 {
            warm::Made::Skipped(format!("kind 9, {} bytes", bytes.len()))
        } else {
            warm::Made::Made
        }
    }

    #[test]
    fn stored_descriptions_are_made_on_two_threads_and_new_ones_stored() {
        let dir = tempfile::tempdir().unwrap();
        let path = store_path(dir.path());
        let (mut store, _) = Store::open(&path, STORE_MAX).unwrap();
        let entries: Vec<Entry> = (0..50u32)
            .map(|i| Entry::new(if i == 7 { 9 } else { 801 }, i.to_le_bytes().to_vec()))
            .collect();
        store.append(&entries).unwrap();
        drop(store);
        let (_, got) = Store::open(&path, STORE_MAX).unwrap();
        assert_eq!(got.len(), 50);
        warm::known(&got);
        warm_all(got, fake, 2, Instant::now());
        assert_eq!(MADE.load(Ordering::SeqCst), 50);
        // A stored description made again is not new; a new one is, and goes in at the next flush.
        assert!(!warm::record(801, &3u32.to_le_bytes()));
        assert!(warm::record(801, b"fresh"));
        let fresh: Vec<_> = warm::take_recorded().into_iter().filter(|e| e.kind == 801).collect();
        let (mut store, _) = Store::open(&path, STORE_MAX).unwrap();
        assert_eq!(store.append(&fresh).unwrap(), 1);
        drop(store);
        assert_eq!(Store::open(&path, STORE_MAX).unwrap().1.len(), 51);
    }
}
