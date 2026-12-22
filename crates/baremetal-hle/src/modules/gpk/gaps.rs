//! What a hole in the offline files may cost.
//!
//! With local files only ([`super::use_local_overlays_only`]) a range the packs lack stays lacking
//! for the whole run, and the title's readers take no failure for an answer. Read from its code:
//! the overlapped loose read (image + 0x314200) gives up for `ERROR_INVALID_HANDLE`, takes
//! `ERROR_HANDLE_EOF` and `ERROR_INVALID_PARAMETER` for "that is all there is", and asks the same
//! again after `Sleep(1)` for every other error; the synchronous one (image + 0x3142e0) asks again
//! at once, whatever the error. Their caller (image + 0x313fc0) holds a lock of the title's over
//! the loop, and does not look at the count that comes back. So no error ends the loop well for a
//! reader of unknown data: "that is all" makes it use whatever its buffer held before.
//! One missing block of a movie was asked for 95,095 times in four minutes that way, with two log
//! lines each time.
//!
//! A hole therefore stays a failed read, but one that costs next to nothing:
//! - a missing range and a failed request have their line in the log once ([`Said`]), with the
//!   words they always had (tools on the PC and the app's verdict on a run read them); what is
//!   asked for again is counted, in a line a minute at most;
//! - while one request keeps failing, its answer is held back, a little longer each time
//!   ([`Asks`]).
//!
//! A movie is the one reader whose data this module understands, and it gets a better answer than a
//! failure: [`super::clips`].
//!
//! `BAREMETAL_OFFLINE_GAPS` chooses ([`Policy`]); without it nothing changes. While the PC is asked for missing ranges none of
//! this applies.

use super::{Error, Pack, Source};
use std::collections::BTreeSet;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// What happens at a hole in the offline files (`BAREMETAL_OFFLINE_GAPS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Policy {
    /// Every refused read fails at once and has its log lines.
    Plain,
    /// The pause, and every line once. Movies are refused like everything else.
    Wait,
    /// That, and a movie with holes plays as a whole one ([`super::clips`]): it ends at a long
    /// hole, or keeps its length and stays dark (`keep_length`).
    Movies { keep_length: bool },
}

impl Policy {
    fn of(value: Option<&str>) -> Policy {
        match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("wait") => Policy::Wait,
            Some("on" | "1") => Policy::Movies { keep_length: false },
            Some("length") => Policy::Movies { keep_length: true },
            _ => Policy::Plain,
        }
    }

    /// As the switch says, read once.
    pub(super) fn set() -> Policy {
        static SET: OnceLock<Policy> = OnceLock::new();
        *SET.get_or_init(|| {
            Policy::of(baremetal_core::switches::OFFLINE_GAPS.var().ok().as_deref())
        })
    }
}

/// A request that fails is answered at once this many times: a fault that has passed by then (or a
/// caller that asks a few times and gives up) never meets a pause.
const AT_ONCE: u32 = 4;
/// The first pause, doubled with every further failure, and the longest one. Four answers a second
/// cost nothing one can measure, and a request that can be answered again waits a quarter of a
/// second for it at most.
const FIRST: Duration = Duration::from_millis(2);
const LONGEST: Duration = Duration::from_millis(250);
/// A request nobody repeated for this long starts over.
const FORGET: Duration = Duration::from_secs(2);
/// Requests followed at a time: one per thread that is stuck, and those are few.
const FOLLOWED: usize = 16;

/// How long to hold back the answer to a request that failed `times` times in a row.
fn pause(times: u32) -> Duration {
    match times.checked_sub(AT_ONCE + 1) {
        None => Duration::ZERO,
        Some(k) => LONGEST.min(FIRST * (1 << k.min(16))),
    }
}

#[derive(Clone, Copy, Debug)]
struct Ask {
    request: (u64, u64, usize),
    times: u32,
    /// When its last answer is given: the end of the pause, not its beginning.
    answered: Instant,
}

/// The requests that fail now, each with how often it did in a row.
struct Asks([Option<Ask>; FOLLOWED]);

impl Asks {
    /// The request (pack, offset, length) failed again at `now`: how often it has in a row, and how
    /// long to hold back the answer.
    fn failed(&mut self, request: (u64, u64, usize), now: Instant) -> (u32, Duration) {
        let known = |a: &&mut Option<Ask>| a.is_some_and(|a| a.request == request);
        let slot = match self.0.iter_mut().find(known) {
            Some(slot) => slot,
            // the one not asked for longest makes room
            None => match self.0.iter_mut().min_by_key(|a| a.map(|a| a.answered)) {
                Some(slot) => slot,
                None => return (1, Duration::ZERO),
            },
        };
        let times = match slot {
            Some(a)
                if a.request == request && now.saturating_duration_since(a.answered) < FORGET =>
            {
                a.times.saturating_add(1)
            }
            _ => 1,
        };
        let pause = pause(times);
        *slot = Some(Ask {
            request,
            times,
            answered: now + pause,
        });
        (times, pause)
    }
}

static ASKS: Mutex<Asks> = Mutex::new(Asks([None; FOLLOWED]));

/// Seconds between the lines that count what was asked for again.
const COUNT_EVERY: Duration = Duration::from_secs(60);

/// What a line that is written once is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Of {
    /// A range an archive lacks.
    Range,
    /// A `ReadFile` that failed.
    Read,
    /// A DirectStorage request that failed.
    Stream,
}

/// The lines that were written, each with its file and range, and the reads of missing ranges since
/// the last count.
struct Said {
    once: BTreeSet<(Of, u64, u64, u64)>,
    again: u64,
    since: Option<Instant>,
}

impl Said {
    const fn new() -> Said {
        Said {
            once: BTreeSet::new(),
            again: 0,
            since: None,
        }
    }

    /// Whether this line is written now, for the first time.
    fn first(&mut self, of: Of, file: u64, offset: u64, len: u64) -> bool {
        self.once.insert((of, file, offset, len))
    }

    /// A missing range that had its line was asked for again at `now`. Once a minute: how many such
    /// reads there were, in how many seconds.
    fn again(&mut self, now: Instant) -> Option<(u64, u64)> {
        self.again += 1;
        let passed = now.saturating_duration_since(*self.since.get_or_insert(now));
        if passed < COUNT_EVERY {
            return None;
        }
        self.since = Some(now);
        Some((std::mem::take(&mut self.again), passed.as_secs()))
    }
}

static SAID: Mutex<Said> = Mutex::new(Said::new());

fn first(of: Of, file: u64, offset: u64, len: u64) -> bool {
    SAID.lock()
        .unwrap_or_else(|e| e.into_inner())
        .first(of, file, offset, len)
}

/// A read needs `bytes` bytes at `offset` of `archive`, which are missing for good.
pub(super) fn say_missing(archive: &str, offset: u64, bytes: u64) {
    if first(
        Of::Range,
        super::crc32(archive.as_bytes()).into(),
        offset,
        bytes,
    ) {
        // (these words, and nothing behind the numbers: they are searched for)
        tracing::error!(archive = %archive, offset, bytes, "gpk: required range is missing offline");
        return;
    }
    let again = SAID
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .again(Instant::now());
    if let Some((reads, seconds)) = again {
        tracing::warn!(
            reads,
            seconds,
            archive = %archive,
            offset,
            "gpk: missing ranges were asked for again (the last one is named)"
        );
    }
}

/// Whether a failed DirectStorage request for `len` bytes at `offset` of `file` gets its line in
/// the log: with local files only the first time, otherwise always.
#[cfg_attr(not(unix), allow(dead_code))] // DirectStorage is used by the unix hosts only
pub(crate) fn say_failed_request(file: &str, offset: u64, len: u64) -> bool {
    super::LOCAL_OVERLAYS.get().is_none()
        || Policy::set() == Policy::Plain
        || first(
            Of::Stream,
            super::crc32(file.as_bytes()).into(),
            offset,
            len,
        )
}

/// A loose read that failed ([`Pack::read_file`]).
#[derive(Debug)]
#[must_use = "the caller waits, then passes the failure on"]
pub struct Refused {
    pub error: Error,
    pause: Duration,
}

impl Refused {
    /// Sits through the pause before the failure is passed on: none for the first failures of a
    /// request, then a growing one, up to a quarter of a second ([`Asks`]). Call it with no lock
    /// held.
    pub fn wait(self) {
        if !self.pause.is_zero() {
            std::thread::sleep(self.pause);
        }
    }

    /// How long [`Refused::wait`] waits.
    pub fn pause(&self) -> Duration {
        self.pause
    }
}

impl<S: Source> Pack<S> {
    /// `ReadFile` on this pack's file: how many bytes were read, 0 past the file's end.
    ///
    /// With local files only, a movie's holes are filled ([`super::clips`]), and any other hole is
    /// a failure that is said once and answered later and later while the same read is repeated.
    pub fn read_file(&self, offset: u64, out: &mut [u8]) -> Result<usize, Refused> {
        let n = self
            .original_size
            .saturating_sub(offset)
            .min(out.len() as u64) as usize;
        if n == 0 {
            return Ok(0);
        }
        let out = &mut out[..n];
        let policy = self.more.as_ref().map_or(Policy::Plain, |m| m.gaps);
        let read = match policy {
            Policy::Movies { keep_length } => self.read_movies(offset, out, keep_length),
            _ => self.read_plain(offset, out).map(|_| ()),
        };
        let Err(error) = read else { return Ok(n) };
        let (said, pause) = match policy {
            Policy::Plain => (false, Duration::ZERO),
            _ => {
                let mut asks = ASKS.lock().unwrap_or_else(|e| e.into_inner());
                let pause = asks.failed((self.id, offset, n), Instant::now()).1;
                drop(asks);
                (!first(Of::Read, self.id, offset, n as u64), pause)
            }
        };
        if !said {
            tracing::error!(offset, len = n, "ReadFile on a packed file failed: {error}");
        }
        Err(Refused { error, pause })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_names_the_policies() {
        let movies = |keep_length| Policy::Movies { keep_length };
        for (value, policy) in [
            (None, Policy::Plain),
            (Some(""), Policy::Plain),
            (Some("on"), movies(false)),
            (Some("1"), movies(false)),
            (Some(" Length "), movies(true)),
            (Some("wait"), Policy::Wait),
            (Some("0"), Policy::Plain),
            (Some("off"), Policy::Plain),
            (Some("what"), Policy::Plain),
        ] {
            assert_eq!(Policy::of(value), policy, "{value:?}");
        }
    }

    #[test]
    fn the_first_failures_are_answered_at_once_and_the_pause_has_an_end() {
        let ms = |t| pause(t).as_millis();
        assert_eq!((1..=4).map(ms).collect::<Vec<_>>(), [0; 4]);
        let grown: Vec<_> = (5..=13).map(ms).collect();
        assert_eq!(grown, [2, 4, 8, 16, 32, 64, 128, 250, 250]);
        assert_eq!(pause(u32::MAX), LONGEST);
    }

    /// A request that works again after a while is delayed by one pause, which never exceeds the
    /// time it had failed for (and a quarter of a second).
    #[test]
    fn a_retry_that_would_succeed_is_not_held_up() {
        for fault_ms in [0u64, 1, 5, 20, 100, 1000, 60_000] {
            let (mut asks, start) = (Asks([None; FOLLOWED]), Instant::now());
            let (fault, mut at) = (Duration::from_millis(fault_ms), Duration::ZERO);
            while at < fault {
                at += asks.failed((1, 4096, 4096), start + at).1 + Duration::from_millis(1);
            }
            let late = at - fault;
            assert!(
                late <= LONGEST + Duration::from_millis(1),
                "{fault_ms} ms: {late:?}"
            );
            assert!(
                late <= fault + Duration::from_millis(3),
                "{fault_ms} ms: {late:?}"
            );
        }
    }

    #[test]
    fn requests_are_followed_apart_and_forgotten() {
        let (mut asks, start) = (Asks([None; FOLLOWED]), Instant::now());
        for k in 0..20 {
            assert_eq!(asks.failed((1, 0, 4096), start).0, k + 1);
        }
        // another length, offset or pack is another request
        for other in [(1, 0, 8192), (1, 4096, 4096), (2, 0, 4096)] {
            assert_eq!(asks.failed(other, start), (1, Duration::ZERO));
        }
        assert_eq!(asks.failed((1, 0, 4096), start), (21, LONGEST));
        // more requests than are followed: the table stays as large as it is, the oldest go
        for k in 0..100 {
            asks.failed((3, k, 1), start + Duration::from_millis(k));
        }
        assert_eq!(
            asks.failed((3, 99, 1), start + Duration::from_millis(100))
                .0,
            2
        );
        assert_eq!(
            asks.failed((3, 0, 1), start + Duration::from_millis(100)).0,
            1
        );
        // not asked for a while: it starts over
        assert_eq!(asks.failed((3, 99, 1), start + Duration::from_secs(3)).0, 1);
    }

    #[test]
    fn a_line_is_written_once_and_its_repeats_are_counted_once_a_minute() {
        let (mut said, start) = (Said::new(), Instant::now());
        assert!(said.first(Of::Range, 7, 0x4000, 4096));
        assert!(!said.first(Of::Range, 7, 0x4000, 4096));
        // another range, archive, or kind of line is another line
        assert!(said.first(Of::Range, 7, 0x4000, 8192));
        assert!(said.first(Of::Range, 8, 0x4000, 4096));
        assert!(said.first(Of::Read, 7, 0x4000, 4096));
        // four minutes of a thousand reads a second
        let count = |ms| said.again(start + Duration::from_millis(ms));
        let counts: Vec<_> = (0..240_000).filter_map(count).collect();
        assert_eq!(counts.iter().map(|c| c.1).collect::<Vec<_>>(), [60, 60, 60]);
        // every one of them is counted, or waits for the next count
        assert_eq!(
            counts.iter().map(|c| c.0).sum::<u64>() + said.again,
            240_000
        );
    }
}
