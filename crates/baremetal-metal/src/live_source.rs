//! A live source of prebuilt libraries. A host with no converter (`msc::Msc::prebuilt`, a phone)
//! reads every conversion from its library cache and used to refuse what was not there until
//! somebody converted the miss records on a PC and brought the results over. With a source, the
//! backend asks for the library the moment it is missed: the app's function carries the record
//! to the PC, which converts it (`examples/prebake --misses <cache> --only <key>`) and answers
//! with its cache file; the file is checked and stored here, and the pipelines that waited are
//! made at their next use. Meanwhile their conversion fails with [`PENDING`] in its message,
//! which the host takes as "put off", as for a pipeline Metal is still compiling.
//!
//! The source is the app's: it owns the link. Nothing here knows how the PC is reached.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;

pub use baremetal_backend::backend::LIBRARY_PENDING as PENDING;

/// One library asked for: its cache key (64 hex digits), the text of its miss record
/// (`prebuilt::note_miss`'s `.txt`) and the DXIL it is converted from.
pub struct Request<'a> {
    pub key: &'a str,
    pub record: &'a str,
    pub dxil: &'a [u8],
}

/// Why a source has no library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fault {
    /// The PC was not reached, or failed on its own account: asked again ([`TRIES`] times).
    Unreached(String),
    /// The PC cannot convert this one: not asked again in this run.
    Refused(String),
}

/// What the app registers: given a request, the bytes of the PC's cache file for its key,
/// unchanged. Called on the backend's own `library-fetch` threads ([`WORKERS`] of them, so at
/// most that many calls at once) and free to block for as long as the link takes.
pub type Source = dyn Fn(&Request<'_>) -> Result<Vec<u8>, Fault> + Send + Sync;

/// Calls of the source at once.
pub const WORKERS: usize = 2;
/// Times a library is asked for while the PC is not reached, [`RETRY`] apart.
pub const TRIES: u32 = 5;
const RETRY: Duration = Duration::from_secs(2);

/// What became of asking for a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Asked {
    /// No source is registered: the miss is a refusal, as before.
    NoSource,
    /// Asked, or being asked: a later conversion finds it in the cache.
    Pending,
    /// Asked and not had, for the reason given.
    GivenUp(String),
}

#[derive(Clone)]
enum State {
    Waiting,
    /// Stored, and missed again that many times since.
    Stored(u32),
    GivenUp(String),
}

/// What a miss of a key in `state` comes to, and the state after it; `true` when the source is
/// to be asked. A key that was stored and is missed again: the first time it is taken for a
/// conversion that looked before the file was there (nothing is asked, the waiting pipelines are
/// made again); after that the file is there and cannot be used (it holds another stage, or is
/// too short), and asking again would bring the same bytes without end.
fn missed(state: Option<&State>) -> (Asked, State, bool) {
    match state {
        None => (Asked::Pending, State::Waiting, true),
        Some(State::Waiting) => (Asked::Pending, State::Waiting, false),
        Some(State::Stored(0)) => (Asked::Pending, State::Stored(1), false),
        Some(State::Stored(_)) => {
            let why = "the library the PC sent is stored and cannot be used for this conversion".to_owned();
            (Asked::GivenUp(why.clone()), State::GivenUp(why), false)
        }
        Some(State::GivenUp(why)) => (Asked::GivenUp(why.clone()), State::GivenUp(why.clone()), false),
    }
}

struct Job {
    dir: PathBuf,
    key: String,
    record: String,
    dxil: Vec<u8>,
}

#[derive(Default)]
struct Shared {
    states: HashMap<String, State>,
    queue: VecDeque<Job>,
    workers: usize,
}

static SOURCE: OnceLock<Box<Source>> = OnceLock::new();
static SHARED: Mutex<Option<Shared>> = Mutex::new(None);
static WAKE: Condvar = Condvar::new();
static ARRIVALS: AtomicU64 = AtomicU64::new(0);
static STORED: AtomicU64 = AtomicU64::new(0);
static GIVEN_UP: AtomicU64 = AtomicU64::new(0);

/// Registers the app's source, once: a second call is ignored.
pub fn set_source(source: Box<Source>) {
    if SOURCE.set(source).is_ok() {
        tracing::info!(workers = WORKERS, "metal: libraries missing from the prebuilt cache are asked for from the PC as they are missed");
    }
}

/// Whether a source is registered.
pub fn has_source() -> bool {
    SOURCE.get().is_some()
}

/// Changes whenever a library asked for was stored or given up: a host that put pipelines off
/// for their libraries tries them again when this has moved.
pub fn arrivals() -> u64 {
    ARRIVALS.load(Relaxed)
}

/// Whether `error`, a conversion's answer, is a [`PENDING`] that may be out of date: a library
/// was stored or given up since [`arrivals`] was `seen`, before the conversion looked for it.
/// An off-lock compile's answer is collected later; one given before its library came must not
/// be waited on (build 0214, launch 1797549914): the pipeline is made again instead.
pub fn stale_pending(error: &str, seen: u64) -> bool {
    error.contains(PENDING) && arrivals() != seen
}

/// The most a compute pipeline's compile waits, on its own `pipeline-compile` thread, for a
/// library on its way from the PC ([`while_pending`]). The fetches of launch 1797609684 took 0.2
/// to 12.8 s, most under 3.
pub const COMPILE_WAITS: Duration = Duration::from_secs(10);

/// Waits up to `most` for a library to be stored or given up after `seen` ([`arrivals`]),
/// looking every 5 ms; whether one was.
pub fn wait_for_arrival(seen: u64, most: Duration) -> bool {
    let started = std::time::Instant::now();
    loop {
        if arrivals() != seen {
            return true;
        }
        let left = most.saturating_sub(started.elapsed());
        if left.is_zero() {
            return false;
        }
        std::thread::sleep(left.min(Duration::from_millis(5)));
    }
}

/// `make` (a conversion and its compile) made again each time a library arrives
/// ([`arrivals`]) while its answer is [`PENDING`], for up to `most` in all (`wait` waits for an
/// arrival after a count, up to a time: [`wait_for_arrival`]). Its last answer, with the count of
/// arrivals as it was when that make began, for [`stale_pending`].
///
/// A compute pipeline's compile runs this on its `pipeline-compile` thread when its wait is
/// handed to the recording thread (`metal::compute_offlock`). Before, the bind waited for the
/// library under the title lock up to a second at a time (`compute_hold`): a phone held its frames
/// for about a second at each of 50 first binds in a new area (launch 1797609684).
pub fn while_pending<T>(
    most: Duration,
    arrivals: impl Fn() -> u64,
    wait: impl Fn(u64, Duration) -> bool,
    mut make: impl FnMut() -> Result<T, String>,
) -> (u64, Result<T, String>) {
    let started = std::time::Instant::now();
    loop {
        let seen = arrivals();
        let made = make();
        let pending = matches!(&made, Err(e) if e.contains(PENDING));
        let left = most.saturating_sub(started.elapsed());
        if !pending || left.is_zero() || !wait(seen, left) {
            return (seen, made);
        }
    }
}

/// Libraries stored and given up so far, and those still asked for.
pub fn counts() -> (u64, u64, usize) {
    let waiting = SHARED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map_or(0, |s| s.states.values().filter(|s| matches!(s, State::Waiting)).count());
    (STORED.load(Relaxed), GIVEN_UP.load(Relaxed), waiting)
}

/// Asks the source for the library of `key` (not found in `dir`), unless it was asked already.
pub(crate) fn ask(dir: &Path, key: &str, dxil: &[u8], record: impl FnOnce() -> String) -> Asked {
    if SOURCE.get().is_none() {
        return Asked::NoSource;
    }
    let mut guard = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    let shared = guard.get_or_insert_with(Shared::default);
    let (asked, state, fetch) = missed(shared.states.get(key));
    let stored_before = matches!(state, State::Stored(_));
    let gave_up_now = matches!(state, State::GivenUp(_)) && !matches!(shared.states.get(key), Some(State::GivenUp(_)));
    shared.states.insert(key.to_owned(), state);
    if !fetch {
        drop(guard);
        if stored_before || gave_up_now {
            // The pipelines that wait are tried again: they find the file, or their refusal.
            if gave_up_now {
                GIVEN_UP.fetch_add(1, Relaxed);
                tracing::warn!(key = &key[..key.len().min(16)], "metal: a library fetched from the PC is stored and still cannot be used; its pipelines are refused");
            }
            ARRIVALS.fetch_add(1, Relaxed);
        }
        return asked;
    }
    shared.queue.push_back(Job { dir: dir.to_owned(), key: key.to_owned(), record: record(), dxil: dxil.to_vec() });
    if shared.workers < WORKERS {
        shared.workers += 1;
        let n = shared.workers;
        let spawned = std::thread::Builder::new().name(format!("library-fetch-{n}")).spawn(work);
        if spawned.is_err() {
            shared.workers -= 1;
        }
    }
    drop(guard);
    WAKE.notify_one();
    Asked::Pending
}

fn work() {
    loop {
        let job = {
            let mut guard = SHARED.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(job) = guard.as_mut().and_then(|s| s.queue.pop_front()) {
                    break job;
                }
                guard = WAKE.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
        };
        let Some(source) = SOURCE.get() else { return };
        let ask = || source(&Request { key: &job.key, record: &job.record, dxil: &job.dxil });
        let outcome = fetch(ask, |bytes| store(&job.dir, &job.key, bytes), |_| std::thread::sleep(RETRY));
        let state = match &outcome {
            Ok(()) => {
                STORED.fetch_add(1, Relaxed);
                State::Stored(0)
            }
            Err(why) => {
                let n = GIVEN_UP.fetch_add(1, Relaxed) + 1;
                if n <= 16 || n.is_power_of_two() {
                    tracing::warn!(key = &job.key[..job.key.len().min(16)], %why, given_up = n, "metal: a library asked for from the PC did not come; its pipelines are refused");
                }
                State::GivenUp(why.clone())
            }
        };
        if let Some(shared) = SHARED.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            shared.states.insert(job.key.clone(), state);
        }
        let stored = STORED.load(Relaxed);
        if outcome.is_ok() && (stored <= 4 || stored.is_power_of_two()) {
            tracing::info!(stored, given_up = GIVEN_UP.load(Relaxed), "metal: libraries fetched from the PC so far");
        }
        ARRIVALS.fetch_add(1, Relaxed);
    }
}

/// Asks until an answer is stored: again after `pause` while the PC is not reached, [`TRIES`]
/// times in all; a refusal, or bytes that are no cache file, end it at once.
fn fetch(
    ask: impl Fn() -> Result<Vec<u8>, Fault>,
    store: impl Fn(&[u8]) -> Result<(), String>,
    pause: impl Fn(u32),
) -> Result<(), String> {
    let mut last = String::new();
    for attempt in 1..=TRIES {
        match ask() {
            Ok(bytes) => return store(&bytes),
            Err(Fault::Refused(why)) => return Err(format!("the PC could not convert it: {why}")),
            Err(Fault::Unreached(why)) => last = why,
        }
        if attempt < TRIES {
            pause(attempt);
        }
    }
    Err(format!("the PC was not reached in {TRIES} tries: {last}"))
}

/// Stores the PC's cache file for `key` in `dir` if it is one (`disk::store_file`).
fn store(dir: &Path, key: &str, bytes: &[u8]) -> Result<(), String> {
    if crate::disk::store_file(dir, key, bytes) {
        Ok(())
    } else {
        Err(format!("the PC's answer of {} bytes is not a library cache file, or could not be written", bytes.len()))
    }
}

#[cfg(test)]
mod tests {
    /// A compile whose library is on its way is made again when one arrives, and ends with its
    /// pipeline; with none arriving it ends pending after its time, with the count it began at.
    #[test]
    fn a_compile_waits_for_its_library_and_is_made_again_when_it_comes() {
        use std::cell::Cell;
        let arrivals = Cell::new(7u64);
        let makes = Cell::new(0);
        // Pending twice, then made: each wait sees an arrival.
        let (seen, made) = super::while_pending(
            Duration::from_secs(10),
            || arrivals.get(),
            |seen, _| {
                assert_eq!(seen, arrivals.get(), "waits from the count its make began at");
                arrivals.set(arrivals.get() + 1);
                true
            },
            || {
                makes.set(makes.get() + 1);
                if makes.get() < 3 { Err(format!("not yet: {}", super::PENDING)) } else { Ok("pipeline") }
            },
        );
        assert_eq!((seen, made, makes.get()), (9, Ok("pipeline"), 3));
        // No arrival: pending once, then given back as pending (the caller may collect it later).
        let waited = Cell::new(Duration::ZERO);
        let (seen, made) = super::while_pending(
            Duration::from_secs(10),
            || 4,
            |_, left| {
                waited.set(left);
                false
            },
            || Err::<(), _>(super::PENDING.to_owned()),
        );
        assert_eq!(seen, 4);
        assert!(made.is_err_and(|e| e.contains(super::PENDING)));
        assert!(waited.get() > Duration::from_secs(9), "waited for what was left of its time");
        // Not pending: made once, no wait.
        let (_, made) = super::while_pending(Duration::from_secs(10), || 0, |_, _| unreachable!("no wait"), || Err::<(), _>("refused".to_owned()));
        assert_eq!(made, Err("refused".to_owned()));
        // No time: made once.
        let (_, made) = super::while_pending(Duration::ZERO, || 0, |_, _| unreachable!("no time"), || Err::<(), _>(super::PENDING.to_owned()));
        assert!(made.is_err());
    }

    #[test]
    fn a_count_that_moved_ends_the_wait_at_once() {
        // Other tests of this process move the count; it never reaches u64::MAX.
        let started = std::time::Instant::now();
        assert!(super::wait_for_arrival(u64::MAX, Duration::from_secs(5)));
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    use super::*;
    use std::cell::{Cell, RefCell};

    #[test]
    fn an_answer_is_stored_at_once_and_a_refusal_ends_the_asking() {
        let stored = RefCell::new(Vec::new());
        let keep = |b: &[u8]| {
            stored.borrow_mut().push(b.to_vec());
            Ok(())
        };
        assert_eq!(fetch(|| Ok(vec![1, 2, 3]), keep, |_| panic!("no pause")), Ok(()));
        assert_eq!(*stored.borrow(), [vec![1, 2, 3]]);
        let asked = Cell::new(0);
        let refused = fetch(
            || {
                asked.set(asked.get() + 1);
                Err(Fault::Refused("a 64-bit atomic".into()))
            },
            |_| panic!("nothing to store"),
            |_| panic!("no pause"),
        );
        assert_eq!(refused, Err("the PC could not convert it: a 64-bit atomic".into()));
        assert_eq!(asked.get(), 1);
    }

    #[test]
    fn a_pc_that_is_not_reached_is_asked_again_and_then_given_up() {
        let (asked, paused) = (Cell::new(0u32), Cell::new(0u32));
        // Reached at the third try.
        let third = fetch(
            || {
                asked.set(asked.get() + 1);
                if asked.get() < 3 { Err(Fault::Unreached("no route".into())) } else { Ok(vec![7]) }
            },
            |b| if b == [7] { Ok(()) } else { Err("other bytes".into()) },
            |_| paused.set(paused.get() + 1),
        );
        assert_eq!((third, asked.get(), paused.get()), (Ok(()), 3, 2));
        // Never reached: every try, a pause between two, the last reason kept.
        let (asked, paused) = (Cell::new(0u32), Cell::new(0u32));
        let never = fetch(
            || {
                asked.set(asked.get() + 1);
                Err(Fault::Unreached(format!("try {}", asked.get())))
            },
            |_| panic!("nothing to store"),
            |_| paused.set(paused.get() + 1),
        );
        assert_eq!(never, Err(format!("the PC was not reached in {TRIES} tries: try {TRIES}")));
        assert_eq!((asked.get(), paused.get()), (TRIES, TRIES - 1));
    }

    #[test]
    fn bytes_that_are_no_cache_file_are_not_stored() {
        let stored = fetch(|| Ok(b"not a library".to_vec()), |b| store(Path::new("."), "00", b), |_| panic!("no pause"));
        assert!(stored.is_err_and(|e| e.contains("not a library cache file")));
    }

    /// A key is asked for once. Missed again after its file was stored, it is not asked for
    /// again: once it is taken for a conversion that looked too early, then it is given up.
    #[test]
    fn a_stored_library_that_is_missed_again_is_not_fetched_without_end() {
        let (asked, state, fetch) = missed(None);
        assert!(asked == Asked::Pending && fetch && matches!(state, State::Waiting));
        let (asked, _, fetch) = missed(Some(&State::Waiting));
        assert!(asked == Asked::Pending && !fetch);
        let (asked, state, fetch) = missed(Some(&State::Stored(0)));
        assert!(asked == Asked::Pending && !fetch && matches!(state, State::Stored(1)));
        let (asked, state, fetch) = missed(Some(&state));
        assert!(matches!(asked, Asked::GivenUp(_)) && !fetch && matches!(state, State::GivenUp(_)));
        let (asked, _, fetch) = missed(Some(&state));
        assert!(matches!(asked, Asked::GivenUp(_)) && !fetch);
    }

    /// A "pending" answer is out of date once a library arrives after the conversion began;
    /// other answers, and pending ones with no arrival since, stand.
    #[test]
    fn a_pending_answer_given_before_a_library_arrived_is_out_of_date() {
        let pending = format!("not in the prebuilt library cache ({PENDING})");
        let seen = arrivals();
        assert!(!stale_pending(&pending, seen));
        ARRIVALS.fetch_add(1, Relaxed);
        assert!(stale_pending(&pending, seen));
        assert!(!stale_pending("the converter refused it", seen));
        assert!(!stale_pending(&pending, arrivals()));
    }

    #[test]
    fn without_a_source_a_miss_stays_a_refusal() {
        // No test registers a source: the static is the process's.
        assert_eq!(ask(Path::new("."), "00", &[], || unreachable!("no record is made")), Asked::NoSource);
    }
}
