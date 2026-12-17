//! Reads that wait for the source of misses (on the phone: the link to the PC).
//!
//! A fetch that fails on the link does not fail the read that asked: the title would end on it, as it did on
//! mobile data when the link dropped for a while. The read stays pending, as it would on a slow disk, and the
//! fetch is asked again after a pause until it arrives. This file is the policy and the bookkeeping, plain Rust
//! with the clock passed in, so that it is tested on a PC:
//!
//! - **The pause** before a fetch is asked again ([`pause`]): [`FIRST`], doubled with every failure in a row up
//!   to [`LONGEST`], each shortened by up to a quarter by a number of the reader's own so that reads that failed
//!   together do not all ask at the same instant.
//! - **A fetch that arrives ends every pause** ([`Waits::arrived`]): one read finds the link back and the
//!   others ask at once instead of sleeping out their pauses (never sooner than [`SHORTEST`] after their own
//!   failure, so a range that keeps failing while others arrive is not asked for in a loop).
//! - **One line for the screen** ([`Waits::line`]): `waiting for the PC: 3 reads, 42 s`, the reads that wait now
//!   and the age of the oldest; nothing while none waits.
//! - **One log line a minute** while reads wait ([`Waits::failed`] gives it when it is due), with the last
//!   failure's reason; one line when the first read begins to wait and one when the last has its bytes are the
//!   caller's ([`Waits::begin`], [`Waits::end`] say when).

use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

/// The pause after a fetch's first failure.
pub const FIRST: Duration = Duration::from_secs(1);
/// No pause is longer: a link that is back is found within this (sooner when several reads wait, see
/// [`Waits::arrived`]).
pub const LONGEST: Duration = Duration::from_secs(15);
/// A read that failed asks again no sooner than this, whatever arrives meanwhile.
pub const SHORTEST: Duration = Duration::from_millis(300);
/// How often the log says that reads wait.
pub const SAID_EVERY: Duration = Duration::from_secs(60);

/// The pause before a fetch that has failed `tries` times in a row (1 and up) is asked again. `salt` is any
/// number of the reader's own: it shortens the pause by up to a quarter.
pub fn pause(tries: u32, salt: u64) -> Duration {
    let doubled = FIRST.saturating_mul(1u32 << tries.saturating_sub(1).min(16));
    doubled
        .min(LONGEST)
        .mul_f64(0.75 + (salt % 256) as f64 / 1024.0)
}

/// What [`Waits::end`] gives when the last waiting read has ended: how many reads waited since the first began
/// and for how long reads waited in all (first beginning to last end).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Over {
    pub reads: u64,
    pub lasted: Duration,
}

struct State {
    next: u64,
    /// Reads waiting now: an id and since when.
    waiting: Vec<(u64, Instant)>,
    /// When the first of them began (none waited before it), and how many have begun since.
    since: Option<Instant>,
    begun: u64,
    /// When the log last said that reads wait (or the first began).
    said: Option<Instant>,
    /// The last failure's reason.
    why: String,
    /// Counts fetches that arrived while reads waited.
    arrivals: u64,
}

/// The reads that wait for the source now.
pub struct Waits {
    state: Mutex<State>,
    arrival: Condvar,
}

impl Default for Waits {
    fn default() -> Waits {
        Waits::new()
    }
}

impl Waits {
    pub const fn new() -> Waits {
        Waits {
            state: Mutex::new(State {
                next: 0,
                waiting: Vec::new(),
                since: None,
                begun: 0,
                said: None,
                why: String::new(),
                arrivals: 0,
            }),
            arrival: Condvar::new(),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A read begins to wait. `now` is when its age counts from: the caller may give the time the read began,
    /// when its first fetch tried for a while before it failed. Gives its id for [`Waits::end`], and whether it
    /// is the first (none waited).
    pub fn begin(&self, now: Instant) -> (u64, bool) {
        let mut st = self.state();
        let first = st.waiting.is_empty();
        if first {
            (st.since, st.said, st.begun) = (Some(now), Some(now), 0);
        }
        st.begun += 1;
        st.next += 1;
        let id = st.next;
        st.waiting.push((id, now));
        (id, first)
    }

    /// A read waits no more (it has its bytes, or it failed for good). `Some` when it was the last one waiting.
    pub fn end(&self, id: u64, now: Instant) -> Option<Over> {
        let mut st = self.state();
        st.waiting.retain(|w| w.0 != id);
        if !st.waiting.is_empty() {
            return None;
        }
        let since = st.since.take()?;
        st.said = None;
        Some(Over {
            reads: st.begun,
            lasted: now.saturating_duration_since(since),
        })
    }

    /// How many reads wait now, and for how long the oldest has.
    pub fn now(&self, now: Instant) -> Option<(usize, Duration)> {
        let st = self.state();
        let oldest = st.waiting.iter().map(|w| w.1).min()?;
        Some((st.waiting.len(), now.saturating_duration_since(oldest)))
    }

    /// The line for the screen while reads wait: `waiting for the PC: 3 reads, 42 s`.
    pub fn line(&self, now: Instant) -> Option<String> {
        self.now(now).map(|(reads, oldest)| line(reads, oldest))
    }

    /// A waiting read's fetch failed again, and why. Gives the log line when a minute has passed since the last
    /// one (or since the first read began to wait).
    pub fn failed(&self, why: &str, now: Instant) -> Option<String> {
        let mut st = self.state();
        why.clone_into(&mut st.why);
        let oldest = st.waiting.iter().map(|w| w.1).min()?;
        if now.saturating_duration_since(st.said?) < SAID_EVERY {
            return None;
        }
        st.said = Some(now);
        Some(format!(
            "{}; the last failure: {}",
            line(st.waiting.len(), now.saturating_duration_since(oldest)),
            st.why
        ))
    }

    /// The count [`Waits::pause`] compares with: take it before the fetch is asked.
    pub fn arrivals(&self) -> u64 {
        self.state().arrivals
    }

    /// A fetch arrived: the source answers, so every read that pauses asks again now.
    pub fn arrived(&self) {
        let mut st = self.state();
        if !st.waiting.is_empty() {
            st.arrivals += 1;
            drop(st);
            self.arrival.notify_all();
        }
    }

    /// Ends every pause without an arrival: the host knows something changed (another source, the link back).
    pub fn ask_again(&self) {
        self.state().arrivals += 1;
        self.arrival.notify_all();
    }

    /// Pauses for `long`, or until a fetch has arrived since `arrivals` was taken, but never for less than
    /// [`SHORTEST`] (or `long`, if that is less).
    pub fn pause(&self, arrivals: u64, long: Duration) {
        let started = Instant::now();
        let st = self.state();
        drop(
            self.arrival
                .wait_timeout_while(st, long, |st| st.arrivals == arrivals)
                .unwrap_or_else(|e| e.into_inner()),
        );
        if let Some(rest) = SHORTEST.min(long).checked_sub(started.elapsed()) {
            std::thread::sleep(rest);
        }
    }
}

fn line(reads: usize, oldest: Duration) -> String {
    format!(
        "waiting for the PC: {reads} read{}, {} s",
        if reads == 1 { "" } else { "s" },
        oldest.as_secs()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn the_pause_doubles_to_its_limit_and_is_spread() {
        // the longest a pause of each try can be (salt 255), and the shortest (salt 0)
        let top: Vec<u128> = (1..=8).map(|t| pause(t, 255).as_millis()).collect();
        assert_eq!(top, [999, 1998, 3996, 7992, 14985, 14985, 14985, 14985]);
        let low: Vec<u128> = (1..=6).map(|t| pause(t, 0).as_millis()).collect();
        assert_eq!(low, [750, 1500, 3000, 6000, 11250, 11250]);
        for tries in [0, 1, 5, 40, u32::MAX] {
            for salt in [0, 1, 255, 256, u64::MAX] {
                let p = pause(tries, salt);
                assert!(
                    p <= LONGEST && p >= FIRST.mul_f64(0.75),
                    "{tries} {salt}: {p:?}"
                );
            }
        }
        // readers that failed together do not all ask at the same instant
        let mut seen: Vec<Duration> = (0..256).map(|salt| pause(3, salt)).collect();
        seen.dedup();
        assert_eq!(seen.len(), 256);
    }

    #[test]
    fn the_line_counts_the_reads_that_wait_and_the_oldest() {
        let waits = Waits::new();
        let t = Instant::now();
        assert_eq!(waits.line(t), None);
        assert_eq!(waits.now(t), None);
        let (a, first) = waits.begin(t);
        assert!(first);
        assert_eq!(
            waits.line(t).as_deref(),
            Some("waiting for the PC: 1 read, 0 s")
        );
        let (b, first) = waits.begin(t + s(30));
        assert!(!first);
        let (c, _) = waits.begin(t + s(40));
        assert_eq!(
            waits.line(t + s(42)).as_deref(),
            Some("waiting for the PC: 3 reads, 42 s")
        );
        // the oldest has its bytes: the age is the next one's
        assert_eq!(waits.end(a, t + s(50)), None);
        assert_eq!(
            waits.line(t + s(52)).as_deref(),
            Some("waiting for the PC: 2 reads, 22 s")
        );
        assert_eq!(waits.end(c, t + s(60)), None);
        // the last one: the wait is over, and says how many waited and for how long
        assert_eq!(
            waits.end(b, t + s(75)),
            Some(Over {
                reads: 3,
                lasted: s(75)
            })
        );
        assert_eq!(waits.line(t + s(76)), None);
        // ending one twice, or one that never began, changes nothing
        assert_eq!(waits.end(b, t + s(77)), None);
        assert_eq!(waits.end(99, t + s(77)), None);
        // the next wait counts from its own start
        let (d, first) = waits.begin(t + s(100));
        assert!(first);
        assert_eq!(
            waits.end(d, t + s(101)),
            Some(Over {
                reads: 1,
                lasted: s(1)
            })
        );
    }

    #[test]
    fn the_log_gets_one_line_a_minute_while_reads_wait() {
        let waits = Waits::new();
        let t = Instant::now();
        // nobody waits: a failure is no line
        assert_eq!(waits.failed("x", t), None);
        let (a, _) = waits.begin(t);
        let (b, _) = waits.begin(t + s(5));
        // failures inside the first minute: no line (the caller logs the beginning itself)
        for at in [1, 10, 30, 59] {
            assert_eq!(
                waits.failed("the PC does not answer", t + s(at)),
                None,
                "{at}"
            );
        }
        // one line once the minute is over, with the last reason, and not again for a minute
        assert_eq!(
            waits.failed("connection timed out", t + s(61)).as_deref(),
            Some("waiting for the PC: 2 reads, 61 s; the last failure: connection timed out")
        );
        for at in [62, 90, 120] {
            assert_eq!(
                waits.failed("connection timed out", t + s(at)),
                None,
                "{at}"
            );
        }
        assert_eq!(waits.end(a, t + s(121)), None);
        assert_eq!(
            waits.failed("no route", t + s(122)).as_deref(),
            Some("waiting for the PC: 1 read, 117 s; the last failure: no route")
        );
        assert_eq!(
            waits.end(b, t + s(130)),
            Some(Over {
                reads: 2,
                lasted: s(130)
            })
        );
        // a new wait has its own minute
        let (c, _) = waits.begin(t + s(200));
        assert_eq!(waits.failed("x", t + s(259)), None);
        assert!(waits.failed("x", t + s(260)).is_some());
        waits.end(c, t + s(261));
    }

    #[test]
    fn an_arrival_ends_the_pauses_of_the_reads_that_wait() {
        let waits = std::sync::Arc::new(Waits::new());
        // nobody waits: an arrival is not counted (a pause taken later must not end on it)
        waits.arrived();
        assert_eq!(waits.arrivals(), 0);
        let (id, _) = waits.begin(Instant::now());
        let seen = waits.arrivals();
        let pausing = {
            let waits = std::sync::Arc::clone(&waits);
            std::thread::spawn(move || {
                let started = Instant::now();
                waits.pause(seen, s(30));
                started.elapsed()
            })
        };
        std::thread::sleep(Duration::from_millis(50));
        waits.arrived();
        let paused = pausing.join().unwrap();
        // ended by the arrival, and not before the shortest pause
        assert!(paused >= SHORTEST && paused < s(10), "{paused:?}");
        // an arrival between the fetch's start and its pause is not lost: the pause is the shortest one
        let started = Instant::now();
        waits.pause(seen, s(30));
        assert!(started.elapsed() >= SHORTEST && started.elapsed() < s(10));
        // nothing arrives: the pause lasts as long as asked
        let (seen, started) = (waits.arrivals(), Instant::now());
        waits.pause(seen, Duration::from_millis(400));
        assert!(started.elapsed() >= Duration::from_millis(400));
        // a pause shorter than the shortest is not made longer
        let started = Instant::now();
        waits.pause(waits.arrivals(), Duration::from_millis(20));
        assert!(started.elapsed() < SHORTEST);
        // the host can end the pauses itself
        let seen = waits.arrivals();
        waits.ask_again();
        assert_ne!(waits.arrivals(), seen);
        waits.end(id, Instant::now());
    }
}
