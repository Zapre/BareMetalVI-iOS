//! Whether the title is getting anywhere, and what its threads are waiting for.
//!
//! A title that stops without a fault leaves a log that simply goes quiet. Three small things here let a host say
//! where it stopped (the stall report of `baremetal-hle`):
//!
//! - **Progress.** [`tick`] is called where something the title was waiting for happened: a wait got its object, a
//!   read completed, a thread started or ended, a command list was submitted, a frame was presented. A wait that
//!   times out and a `Sleep` are not progress: a title that polls forever is stalled. The count ([`ticks`]) standing
//!   still is the stall.
//! - **Waits.** A host function that may block notes what it waits for before it does ([`waiting`]) and drops the
//!   note when it returns. [`waits`] lists the notes of every thread, so a report can say "WaitForSingleObject on
//!   handle 0x1a4 for 212 s" for a thread that is parked.
//! - **Reporters.** A subsystem with state of its own that explains a stall (work queued for a compiler, a present
//!   waiting for a drawable) registers a function ([`add_reporter`]) that writes its lines into the report.
//!
//! All of it is a few atomic stores on the paths that use it; nothing allocates or locks except registering a
//! reporter and taking a note slot the first time a thread waits.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

static TICKS: AtomicU64 = AtomicU64::new(0);

/// Something the title was waiting for happened (module docs).
#[inline]
pub fn tick() {
    TICKS.fetch_add(1, Ordering::Relaxed);
}

/// How many times [`tick`] was called.
pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

/// Milliseconds since the first call of anything here that needs the time; never 0.
fn now_ms() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

/// Threads that can hold a note at once. A thread beyond that waits without one.
const SLOTS: usize = 512;

struct Slot {
    /// The thread ([`thread_key`]) that owns the slot; 0 when it is free.
    thread: AtomicUsize,
    /// The wait's name, as the address of a `&'static str` (one word, so it is never read half written), and its
    /// two values.
    what: AtomicUsize,
    a: AtomicU64,
    b: AtomicU64,
    /// [`now_ms`] when the wait began; 0 when the thread is not waiting.
    since: AtomicU64,
}

static NOTES: [Slot; SLOTS] = [const {
    Slot {
        thread: AtomicUsize::new(0),
        what: AtomicUsize::new(0),
        a: AtomicU64::new(0),
        b: AtomicU64::new(0),
        since: AtomicU64::new(0),
    }
}; SLOTS];

/// What names the calling thread in a [`Wait`]: its `pthread_t` on Apple hosts (what a thread listing gives too),
/// elsewhere the address of a thread-local, which is as unique while the thread lives.
pub fn thread_key() -> usize {
    #[cfg(target_vendor = "apple")]
    {
        unsafe extern "C" {
            fn pthread_self() -> usize;
        }
        // SAFETY: no arguments, no failure.
        unsafe { pthread_self() }
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        thread_local!(static HERE: u8 = const { 0 });
        HERE.with(|h| std::ptr::from_ref(h) as usize)
    }
}

/// The calling thread's slot, taken on its first wait and given back when the thread ends.
struct Mine(Option<usize>);

impl Drop for Mine {
    fn drop(&mut self) {
        if let Some(i) = self.0 {
            NOTES[i].since.store(0, Ordering::Release);
            NOTES[i].thread.store(0, Ordering::Release);
        }
    }
}

thread_local!(static MINE: Mine = Mine({
    let me = thread_key();
    (0..SLOTS).find(|&i| NOTES[i].thread.compare_exchange(0, me, Ordering::AcqRel, Ordering::Relaxed).is_ok())
}));

/// A wait in progress: dropping it ends the note. [`Waiting::got`] also counts as progress.
#[must_use = "the note lasts as long as this value"]
pub struct Waiting(Option<usize>);

impl Waiting {
    /// The wait got what it was waiting for (it did not time out): progress.
    pub fn got(self) {
        tick();
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        if let Some(i) = self.0 {
            NOTES[i].since.store(0, Ordering::Release);
        }
    }
}

/// Notes that the calling thread is about to wait: `what` names the wait (the function the title called; written
/// `&"WaitForSingleObject"` at the call), `a` and `b` are what it waits on, as the report should show them (a handle
/// and a timeout, an address). Only the outermost note of a thread counts: a wait made inside another keeps the
/// outer one.
#[inline]
pub fn waiting(what: &'static &'static str, a: u64, b: u64) -> Waiting {
    // A thread that is ending has no slot any more.
    let Some(i) = MINE.try_with(|m| m.0).ok().flatten() else {
        return Waiting(None);
    };
    let slot = &NOTES[i];
    if slot.since.load(Ordering::Relaxed) != 0 {
        return Waiting(None);
    }
    slot.what
        .store(std::ptr::from_ref(what) as usize, Ordering::Relaxed);
    slot.a.store(a, Ordering::Relaxed);
    slot.b.store(b, Ordering::Relaxed);
    slot.since.store(now_ms(), Ordering::Release);
    Waiting(Some(i))
}

/// A thread's wait, as [`waits`] reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wait {
    /// [`thread_key`] of the waiting thread.
    pub thread: usize,
    pub what: &'static str,
    pub a: u64,
    pub b: u64,
    /// For how long it has waited, in milliseconds.
    pub ms: u64,
}

/// The waits in progress now, in no particular order. A wait that begins or ends while this runs may be missed or
/// reported with the values of the one before it on that thread: this is a diagnostic, read without stopping anyone.
pub fn waits() -> Vec<Wait> {
    let now = now_ms();
    NOTES
        .iter()
        .filter_map(|slot| {
            let since = slot.since.load(Ordering::Acquire);
            let thread = slot.thread.load(Ordering::Acquire);
            let at = slot.what.load(Ordering::Relaxed);
            if since == 0 || thread == 0 || at == 0 {
                return None;
            }
            // SAFETY: the only values ever stored are addresses of `&'static str`s (`waiting`).
            let what = unsafe { *(at as *const &'static str) };
            Some(Wait {
                thread,
                what,
                a: slot.a.load(Ordering::Relaxed),
                b: slot.b.load(Ordering::Relaxed),
                ms: now.saturating_sub(since),
            })
        })
        .collect()
}

/// Writes a subsystem's lines into a stall report, one call of the sink per line.
pub type Reporter = fn(&mut dyn FnMut(&str));

static REPORTERS: Mutex<Vec<(&'static str, Reporter)>> = Mutex::new(Vec::new());

/// Has `report` write its lines whenever a stall is reported, under `name` (module docs). It runs on a thread of
/// the report's ([`run_reporters`]) while the title's threads are parked or spinning: it must not wait for any of
/// them.
pub fn add_reporter(name: &'static str, report: Reporter) {
    let mut all = REPORTERS.lock().unwrap_or_else(|e| e.into_inner());
    if !all.iter().any(|(n, _)| *n == name) {
        all.push((name, report));
    }
}

/// The registered reporters, in the order they were added.
pub fn reporters() -> Vec<(&'static str, Reporter)> {
    REPORTERS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// How a report's run of the reporters ([`run_reporters`]) ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Reported {
    /// Every reporter returned in time.
    Done,
    /// One had not returned when the time was up; it is left running.
    Late,
    /// None ran: one of an earlier report's has not returned yet.
    EarlierStillRunning,
}

/// Runs the registered reporters on a thread of their own and gives their lines to `line` (with the reporter's
/// name) as they come, for at most `wait`. A reporter reads title memory, and the kernel can hold a page of it
/// for good (a page the GPU's stuck submission keeps): on a phone (launch 1797605634) report 1 stopped at the
/// title's job rings and no report came after it. Now the report ends, and the next one comes, while a reporter
/// that does not return is left running; no other is started until it does.
pub fn run_reporters(wait: std::time::Duration, line: &mut dyn FnMut(&str, &str)) -> Reported {
    static RUNNING: AtomicBool = AtomicBool::new(false);
    run_these(reporters(), wait, &RUNNING, line)
}

fn run_these(
    reporters: Vec<(&'static str, Reporter)>,
    wait: std::time::Duration,
    running: &'static AtomicBool,
    line: &mut dyn FnMut(&str, &str),
) -> Reported {
    use std::sync::mpsc::{RecvTimeoutError, channel};
    if running.swap(true, Ordering::AcqRel) {
        return Reported::EarlierStillRunning;
    }
    let (tx, rx) = channel::<(&'static str, String)>();
    let list = reporters.clone();
    /// Clears the flag when the thread is done, also when a reporter panics.
    struct Clear(&'static AtomicBool);
    impl Drop for Clear {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }
    let spawned = std::thread::Builder::new().name("stall-reporters".into()).spawn(move || {
        let _clear = Clear(running);
        for (name, report) in list {
            report(&mut |l| {
                let _ = tx.send((name, l.to_owned()));
            });
        }
    });
    if spawned.is_err() {
        // No thread: here, as before, with no time limit.
        for (name, report) in reporters {
            report(&mut |l| line(name, l));
        }
        running.store(false, Ordering::Release);
        return Reported::Done;
    }
    let until = Instant::now() + wait;
    loop {
        match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok((name, l)) => line(name, &l),
            Err(RecvTimeoutError::Disconnected) => return Reported::Done,
            Err(RecvTimeoutError::Timeout) => return Reported::Late,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wait_is_listed_while_it_lasts_and_only_the_outer_one() {
        let me = thread_key();
        let mine = || {
            waits()
                .into_iter()
                .filter(|w| w.thread == me)
                .collect::<Vec<_>>()
        };
        assert!(mine().is_empty());
        let outer = waiting(&"WaitForSingleObject", 0x1a4, 5000);
        let inner = waiting(&"Sleep", 1, 0);
        let now = mine();
        assert_eq!(now.len(), 1);
        assert_eq!(
            (now[0].what, now[0].a, now[0].b),
            ("WaitForSingleObject", 0x1a4, 5000)
        );
        drop(inner);
        assert_eq!(
            mine().len(),
            1,
            "ending the inner wait leaves the outer note"
        );
        drop(outer);
        assert!(mine().is_empty());
    }

    #[test]
    fn a_wait_that_got_its_object_is_progress_and_a_dropped_one_is_not() {
        let before = ticks();
        drop(waiting(&"Sleep", 1, 0));
        // Other tests may tick; this thread's dropped wait must not have.
        let after_drop = ticks();
        waiting(&"WaitForSingleObject", 1, 0).got();
        assert!(ticks() > after_drop);
        assert!(after_drop >= before);
    }

    #[test]
    fn a_thread_gives_its_slot_back_when_it_ends() {
        let key = std::thread::spawn(|| {
            let w = waiting(&"WaitOnAddress", 7, 0);
            let key = thread_key();
            assert!(
                waits()
                    .iter()
                    .any(|w| w.thread == key && w.what == "WaitOnAddress")
            );
            drop(w);
            key
        })
        .join()
        .unwrap();
        assert!(!waits().iter().any(|w| w.thread == key));
    }

    #[test]
    fn a_reporter_is_registered_once_per_name() {
        fn lines(sink: &mut dyn FnMut(&str)) {
            sink("one line");
        }
        add_reporter("test-reporter", lines);
        add_reporter("test-reporter", lines);
        let mine: Vec<_> = reporters()
            .into_iter()
            .filter(|(n, _)| *n == "test-reporter")
            .collect();
        assert_eq!(mine.len(), 1);
        let mut got = Vec::new();
        (mine[0].1)(&mut |l| got.push(l.to_owned()));
        assert_eq!(got, ["one line"]);
    }

    fn two_lines(sink: &mut dyn FnMut(&str)) {
        sink("first");
        sink("second");
    }

    fn one_line(sink: &mut dyn FnMut(&str)) {
        sink("third");
    }

    /// Held shut by the test that uses [`stuck`]: a reporter that does not return, as one whose read of
    /// title memory the kernel holds.
    static GATE: (Mutex<bool>, std::sync::Condvar) = (Mutex::new(false), std::sync::Condvar::new());

    fn stuck(sink: &mut dyn FnMut(&str)) {
        sink("before the read");
        let mut open = GATE.0.lock().unwrap();
        while !*open {
            open = GATE.1.wait(open).unwrap();
        }
    }

    fn panics(sink: &mut dyn FnMut(&str)) {
        sink("before the panic");
        panic!("a reporter's own fault");
    }

    fn run(reporters: &[(&'static str, Reporter)], wait_ms: u64, running: &'static AtomicBool) -> (Reported, Vec<String>) {
        let mut got = Vec::new();
        let ended = run_these(reporters.to_vec(), std::time::Duration::from_millis(wait_ms), running, &mut |name, l| {
            got.push(format!("[{name}] {l}"))
        });
        (ended, got)
    }

    #[test]
    fn the_reporters_lines_come_in_order() {
        static RUNNING: AtomicBool = AtomicBool::new(false);
        let (ended, got) = run(&[("a", two_lines), ("b", one_line)], 5000, &RUNNING);
        assert_eq!(ended, Reported::Done);
        assert_eq!(got, ["[a] first", "[a] second", "[b] third"]);
        assert!(!RUNNING.load(Ordering::Acquire));
    }

    #[test]
    fn a_reporter_that_does_not_return_ends_the_wait_and_holds_off_the_next_run_until_it_does() {
        static RUNNING: AtomicBool = AtomicBool::new(false);
        let asked = Instant::now();
        // Long enough for the reporters' thread to get a processor on a PC that is fully loaded.
        let (ended, got) = run(&[("a", two_lines), ("title", stuck), ("b", one_line)], 1500, &RUNNING);
        assert_eq!(ended, Reported::Late);
        assert!(asked.elapsed() < std::time::Duration::from_secs(4), "{:?}", asked.elapsed());
        assert_eq!(got, ["[a] first", "[a] second", "[title] before the read"]);
        // The next report runs none while that one is stuck: another would get stuck behind the same page.
        assert_eq!(run(&[("b", one_line)], 200, &RUNNING), (Reported::EarlierStillRunning, Vec::new()));
        *GATE.0.lock().unwrap() = true;
        GATE.1.notify_all();
        let free = Instant::now();
        while RUNNING.load(Ordering::Acquire) {
            assert!(free.elapsed() < std::time::Duration::from_secs(5), "the stuck reporter's thread never ended");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(run(&[("b", one_line)], 5000, &RUNNING), (Reported::Done, vec!["[b] third".to_owned()]));
    }

    #[test]
    fn a_reporter_that_panics_ends_its_run_and_not_the_next() {
        static RUNNING: AtomicBool = AtomicBool::new(false);
        let (ended, got) = run(&[("p", panics), ("b", one_line)], 5000, &RUNNING);
        assert_eq!(ended, Reported::Done);
        assert_eq!(got, ["[p] before the panic"]);
        assert_eq!(run(&[("b", one_line)], 5000, &RUNNING), (Reported::Done, vec!["[b] third".to_owned()]));
    }
}
