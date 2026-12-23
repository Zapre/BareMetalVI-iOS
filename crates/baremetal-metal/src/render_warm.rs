//! Render and mesh pipelines made in the background from the descriptions earlier runs recorded
//! (`render_record`), `BAREMETAL_RENDER_WARM=<threads>` (0, the default: none).
//!
//! A frame that binds a new pipeline waits for it (20 ms, then the draw is put off), and Metal takes
//! some 50 ms to make a render pipeline and 70 ms a mesh pipeline even from the pipeline archive
//! (build 0043's samples). The title's cutscene binds about 1,400 new pipelines in one frame: half a
//! minute or more of objects missing on a warm boot, minutes on a cold one. The compute pipelines
//! of earlier runs are made at boot already (`compute_warm`).
//!
//! From the host's first render pipeline on, the warm-up threads make the recorded descriptions in
//! the order earlier runs first asked for them, through the archive (`Compiler::render`, the
//! compile threads' own path), at low priority. Each pipeline is kept until the host asks for the
//! same description ([`take`]): looked up by `render_key`, the hash of the stages' DXIL and every
//! field of the state, so a pipeline is only ever handed out for exactly the description it was
//! made from. Off by default because what is made and never asked for this run holds memory (at
//! most [`MEMO_MOST`] pipelines). A description the host asked for before the warm-up reached it
//! is skipped, and a copy the warm-up made while the host made its own is dropped. The warm-up
//! stops when wired memory passes [`WIRED_STOP_MIB`], and at a memory warning (or a GPU
//! out-of-memory failure) it also lets go of every pipeline not asked for yet.
//!
//! `BAREMETAL_RENDER_WARM_USED=<runs>` (0, the default: off) makes only what the last runs asked
//! for (`render_used`), about a third of the records, the ones most of them used first, and heeds
//! the app's own room: below 2 GiB nothing more is made, below 1 GiB what waits is let go of.
//! `BAREMETAL_RENDER_WARM_ONCE=1` makes the other records too, after those: each in one run only,
//! for the pipeline archive, and lets go of it at once. The first launch knows nothing and makes
//! every record; those count as made.

use crate::render_record::{self, Hash};
use crate::render_used::{self, Room};
use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// Pipelines made and not yet asked for, at most: past it the warm-up stops.
const MEMO_MOST: usize = 4096;
/// Warm-up threads at most.
const MOST_THREADS: usize = 4;
/// Wired memory past which no more pipelines are made (the phone's ran at 8.5 GB in the world).
const WIRED_STOP_MIB: u64 = 8 * 1024 + 512;
/// All of it counts there, whatever room the phone has.
const _: () = assert!(WIRED_STOP_MIB << 20 >= crate::wired_room::BOUND);

type Made = (crate::gfx::RenderState, Option<crate::gfx::MeshDispatch>);

/// Made and not asked for yet, by `render_key` (Metal's pipeline states may be used from any thread).
fn memo() -> std::sync::MutexGuard<'static, HashMap<Hash, crate::archive::Sendable<Made>>> {
    static MEMO: std::sync::OnceLock<Mutex<HashMap<Hash, crate::archive::Sendable<Made>>>> = std::sync::OnceLock::new();
    MEMO.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// Descriptions the host asked for and made itself: the warm-up does not make them again.
static ASKED: Mutex<BTreeSet<Hash>> = Mutex::new(BTreeSet::new());

static TAKEN: AtomicUsize = AtomicUsize::new(0);

/// [`crate::pressure::raised_so_far`] as last seen: a change lets go of every pipeline waiting and
/// stops the warm-up.
static PRESSURE_SEEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Whether memory was short since last seen (then every pipeline waiting is let go of).
fn memory_short() -> bool {
    let now = crate::pressure::raised_so_far();
    if PRESSURE_SEEN.swap(now, Relaxed) == now {
        return false;
    }
    let dropped = let_go();
    tracing::info!(dropped, "render warm-up: memory warning, pipelines not asked for yet let go of");
    true
}

/// Drops every pipeline waiting, the lock released first; how many.
fn let_go() -> usize {
    let waiting = std::mem::take(&mut *memo());
    waiting.len()
}

/// With `BAREMETAL_RENDER_WARM_USED`: stops the warm-up and lets go of what waits once the app has
/// too little room left. Called with the host's periodic totals, so it holds after the first
/// wave of draws too, when no new pipeline is asked for.
pub(crate) fn check_room(available: Option<usize>) {
    if threads() == 0 || render_used::runs() == 0 || render_used::room(available) != Room::Short || STOPPED.swap(true, Relaxed) {
        return;
    }
    let dropped = let_go();
    tracing::info!(dropped, "render warm-up: little room left, pipelines not asked for yet let go of (BAREMETAL_RENDER_WARM_USED)");
}

/// `BAREMETAL_RENDER_WARM`: warm-up threads, 0 (none) to [`MOST_THREADS`].
fn threads() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| threads_from(baremetal_core::switches::RENDER_WARM.var().ok().as_deref()))
}

fn threads_from(value: Option<&str>) -> usize {
    value.and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(0).min(MOST_THREADS)
}

/// The pipeline the warm-up made for description `key`, if any, taken: the host keeps what it
/// gets. Without one the host makes it, and the warm-up skips it. The first call starts the
/// warm-up.
pub(crate) fn take(metal: &crate::metal::Metal, key: &Hash) -> Option<Made> {
    if threads() == 0 {
        render_used::note(key);
        return None;
    }
    start(metal);
    render_used::note(key);
    if memory_short() {
        STOPPED.store(true, Relaxed);
    }
    let made = memo().remove(key).map(|m| m.0);
    match made {
        Some(_) => {
            let n = TAKEN.fetch_add(1, Relaxed) + 1;
            if n.is_power_of_two() {
                tracing::info!(taken = n, "render and mesh pipelines found made by the warm-up (BAREMETAL_RENDER_WARM)");
            }
        }
        None => {
            ASKED.lock().unwrap_or_else(|e| e.into_inner()).insert(*key);
        }
    }
    made
}

/// Pipelines the warm-up made that wait to be asked for, and those taken so far. Metal gives no
/// size for a pipeline state, so a capture (`BAREMETAL_POOL_TRACE`) counts them per frame and the
/// bytes each holds are read off wired memory as the count changes.
pub fn held() -> (usize, usize) {
    (memo().len(), TAKEN.load(Relaxed))
}

/// Description `d` (`key`) made by the host itself: a warm-up copy made meanwhile is dropped,
/// and the description recorded for later runs.
pub(crate) fn made_here(key: &Hash, d: &baremetal_backend::resources::RenderPipelineDesc<'_>) {
    if threads() > 0 {
        memo().remove(key);
    }
    render_record::record(key, d);
}

/// Starts the warm-up threads once, if anything was recorded.
fn start(metal: &crate::metal::Metal) {
    static STARTED: std::sync::Once = std::sync::Once::new();
    if STARTED.is_completed() {
        return;
    }
    STARTED.call_once(|| {
        PRESSURE_SEEN.store(crate::pressure::raised_so_far(), Relaxed);
        let n = threads();
        let Some((records, dxil_dir)) = render_record::files() else { return };
        let Ok(bytes) = std::fs::read(&records) else { return };
        let keys: Vec<Hash> = render_record::records(&bytes).iter().map(|r| r.0).collect();
        let total = keys.len();
        let once_before = render_used::made_once();
        let launch = render_used::launch(&keys, render_used::runs_before(), render_used::runs(), once_before.as_deref());
        if launch.order.is_empty() {
            return;
        }
        let planned = launch.planned;
        let extra = launch.order.len() - planned;
        let shared = std::sync::Arc::new(Shared {
            bytes,
            launch,
            once_before,
            dxil_dir,
            next: AtomicUsize::new(0),
            made: AtomicUsize::new(0),
            missed: AtomicUsize::new(0),
            once: AtomicUsize::new(0),
            running: AtomicUsize::new(n),
            started: std::time::Instant::now(),
        });
        tracing::info!(records = total, planned, once = extra, threads = n, "render and mesh pipelines of earlier runs: warm-up started (BAREMETAL_RENDER_WARM)");
        for i in 0..n {
            let compiler = match metal.compiler() {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!(error = %e, "no render warm-up: the pipeline compiler could not be had");
                    return;
                }
            };
            let shared = shared.clone();
            let _ = std::thread::Builder::new().name(format!("render-warm-{i}")).spawn(move || run(&compiler, &shared));
        }
    });
}

/// What the warm-up threads share: the records file, the next record to make and the counts.
struct Shared {
    bytes: Vec<u8>,
    launch: render_used::Launch,
    /// The keys earlier launches made; `None` without `BAREMETAL_RENDER_WARM_ONCE`.
    once_before: Option<Vec<Hash>>,
    dxil_dir: std::path::PathBuf,
    next: AtomicUsize,
    made: AtomicUsize,
    missed: AtomicUsize,
    once: AtomicUsize,
    running: AtomicUsize,
    started: std::time::Instant,
}

/// Set at a memory warning: no more pipelines are made this run.
static STOPPED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn run(compiler: &crate::metal::Compiler, shared: &Shared) {
    baremetal_platform::thread::lower_priority();
    let records = render_record::records(&shared.bytes);
    let (h0, m0) = crate::archive_counts();
    let mut why = "done";
    loop {
        if memo().len() >= MEMO_MOST {
            why = "most waiting";
            break;
        }
        if STOPPED.load(Relaxed) || memory_short() {
            // What waits was given up too; the host makes those itself when asked.
            STOPPED.store(true, Relaxed);
            why = "memory warning";
            break;
        }
        if shared.next.load(Relaxed).is_multiple_of(16) && crate::wired_room::read().is_some_and(|r| r.wired >> 20 > WIRED_STOP_MIB) {
            why = "wired memory";
            break;
        }
        if render_used::runs() != 0 && render_used::room(baremetal_platform::mem::available()) != Room::Ample {
            why = "little room left";
            break;
        }
        // `BAREMETAL_PREWARM_YIELD`: not while a title thread waits.
        crate::title_wait::give_way();
        let turn = shared.next.fetch_add(1, Relaxed);
        let Some(&(key, desc)) = shared.launch.order.get(turn).and_then(|&at| records.get(at)) else { break };
        let made = objc2::rc::autoreleasepool(|_| warm_one(compiler, &shared.dxil_dir, &key, desc));
        if turn >= shared.launch.planned {
            // Asked for by no run yet: it is in the archive now.
            shared.once.fetch_add(1, Relaxed);
            continue;
        }
        match made {
            Some(made) if !STOPPED.load(Relaxed) => {
                memo().insert(key, crate::archive::Sendable(made));
                shared.made.fetch_add(1, Relaxed);
            }
            Some(_) => {}
            None => {
                shared.missed.fetch_add(1, Relaxed);
            }
        }
    }
    if shared.running.fetch_sub(1, Relaxed) == 1 {
        if let Some(before) = &shared.once_before {
            let keys: Vec<Hash> = records.iter().map(|r| r.0).collect();
            render_used::note_once(&shared.launch, &keys, shared.next.load(Relaxed), before);
        }
        let (h1, m1) = crate::archive_counts();
        tracing::info!(
            made = shared.made.load(Relaxed),
            missed = shared.missed.load(Relaxed),
            once = shared.once.load(Relaxed),
            taken = TAKEN.load(Relaxed),
            waiting = memo().len(),
            archive_hit = h1.saturating_sub(h0),
            compiled = m1.saturating_sub(m0),
            secs = shared.started.elapsed().as_secs(),
            stopped = why,
            "render and mesh pipelines of earlier runs made in the background (BAREMETAL_RENDER_WARM)"
        );
    }
}

/// Makes one recorded description: `None` if the host asked for it already, its DXIL is gone, it
/// decodes to another description than the one recorded (another build), or Metal refused it.
fn warm_one(compiler: &crate::metal::Compiler, dxil_dir: &std::path::Path, key: &Hash, desc: &[u8]) -> Option<Made> {
    if ASKED.lock().unwrap_or_else(|e| e.into_inner()).contains(key) {
        return None;
    }
    let rec = render_record::decode(desc, &|h| render_record::load(dxil_dir, h))?;
    let d = rec.desc();
    if crate::gfx::render_key(&d) != *key {
        return None;
    }
    compiler.render(&d).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_warm_up_is_off_unless_a_thread_count_is_given() {
        assert_eq!(threads_from(None), 0);
        assert_eq!(threads_from(Some("")), 0);
        assert_eq!(threads_from(Some("x")), 0);
        assert_eq!(threads_from(Some("2")), 2);
        assert_eq!(threads_from(Some(" 3 ")), 3);
        assert_eq!(threads_from(Some("64")), MOST_THREADS);
    }

    /// The warm-up hands a pipeline out only for the `render_key` recorded with it: a description
    /// read back from its record has that key.
    #[test]
    fn a_recorded_description_has_the_render_key_it_was_recorded_with() {
        let c = render_record::tests::case();
        let d = render_record::tests::full(&c);
        let mut store: HashMap<Hash, Vec<u8>> = HashMap::new();
        let bytes = render_record::encode(&d, &mut |h, b| drop(store.insert(*h, b.to_vec())));
        let back = render_record::decode(&bytes, &|h| store.get(h).cloned()).expect("decodes");
        assert_eq!(crate::gfx::render_key(&back.desc()), crate::gfx::render_key(&d));
    }
}
