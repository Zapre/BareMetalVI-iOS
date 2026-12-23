//! What the phone's wired memory means for us: one reading of it and one rule, for all who give memory back by it.
//!
//! Wired memory is the whole phone's. What was past `BAREMETAL_TEXTURE_WIRED_CEILING_MB` counted as ours to the last byte: the
//! texture budget came down by it, the residency sets gave members away, pipelines made ahead were let go of. On 23
//! December 2026 it rose 13 times by 1.0 to 1.8 GB for 5 to 30 s while our own graphics memory stayed what it was: iOS
//! loads its own language model when a notification arrives. Up to 2,629 textures were cut for it, for 121 MiB.
//!
//! With `BAREMETAL_WIRED_ROOM_MB` what is past the ceiling counts only as far as the phone is short of that room
//! ([`Reading::available`]), and what is past [`BOUND`] always does. Nobody can tell whose memory it is, only how long
//! it stays: after [`LET_BE`] all of it counts, as without the switch. So it does for [`STRICT`] after the GPU failed a
//! command buffer for want of memory, which is taken as a sign of a shortage. The runs behind the numbers:
//! `docs/switches/BAREMETAL_WIRED_ROOM_MB.md`.
//!
//! The system is asked at most twice a second ([`EVERY`]), by whoever comes first.

use std::collections::VecDeque;
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Wired memory of which every byte more counts whatever room there is; also the ceiling of a phone unless one is set.
/// Around the first failures of the GPU in six logs it was 7,735 to 9,107 MiB, and it stood at 8,701 for minutes without one.
pub const BOUND: u64 = 8192 << 20;
/// How long everything past the ceiling counts after the GPU failed a command buffer for want of memory.
const STRICT: Duration = Duration::from_secs(60);
/// How long wired memory may be past the ceiling, without a break of [`OVER`], before all of it counts: what stays is more
/// likely ours. The longest rise of 23 December 2026 stood for 25 s in lines 5 s apart, 36 at the most.
const LET_BE: Duration = Duration::from_secs(60);
/// What the app is to have left of its own limit when the system warns. Of 2,184 warnings with 1,280 MiB or more
/// available on the phone 2,128 came with less than 1,500 left: iOS warns an app at four fifths of its limit too.
pub const OWN: u64 = 1536 << 20;
const EVERY: Duration = Duration::from_millis(500);

/// The phone's memory at one reading, in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reading {
    pub wired: u64,
    /// What it can give at once, free pages and pages of files: about what iOS goes by before it ends an app.
    pub available: u64,
}

impl Reading {
    /// From what `host_statistics64` counts as wired, free, read ahead and of files. What was read ahead is in both the
    /// free pages and those of files.
    pub(crate) fn of([wired, free, ahead, files]: [u64; 4]) -> Self {
        Self { wired, available: free.saturating_sub(ahead) + files }
    }
}

/// Wired memory as it counts for us and the ceiling set for it, in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Wired {
    /// 0: none is set.
    pub ceiling: u64,
    /// The ceiling at the most, and what counts of the rest. `None`: it could not be read.
    pub now: Option<u64>,
    /// It is past the ceiling and nothing of that counts, since the phone has room; or it was less than [`OVER`] ago, and
    /// one low reading does not end that. No time to bring back what was cut: there is no [`Self::room`] either.
    pub hidden: bool,
}

impl Wired {
    /// Bytes past the ceiling.
    pub fn excess(self) -> u64 {
        self.now.filter(|_| self.ceiling != 0).map_or(0, |now| now.saturating_sub(self.ceiling))
    }

    /// Bytes left below the ceiling.
    pub fn room(self) -> u64 {
        self.now.map_or(0, |now| self.ceiling.saturating_sub(now))
    }
}

/// The bytes of wired memory past `ceiling` (0: none) that count, with `room` bytes to stay available on the phone (0:
/// not asked, all count).
fn counted(read: Reading, ceiling: u64, room: u64) -> u64 {
    let past = if ceiling == 0 { 0 } else { read.wired.saturating_sub(ceiling) };
    match room {
        0 => past,
        _ => past.min(room.saturating_sub(read.available).max(read.wired.saturating_sub(BOUND))),
    }
}

/// The bytes that are short when the system warns: what the phone lacks of `room`, or the app, with `left` bytes of its
/// own limit, of [`OWN`]. `None` with wired memory past [`BOUND`]: all that can be given is asked for, as without a room.
fn short(read: Reading, room: u64, left: Option<u64>) -> Option<u64> {
    (read.wired <= BOUND).then(|| room.saturating_sub(read.available).max(left.map_or(0, |left| OWN.saturating_sub(left))))
}

/// What is known from one reading to the next. Times are since the first.
#[derive(Default)]
struct Watch {
    at: Option<Duration>,
    read: Option<Reading>,
    wired: Wired,
    /// The GPU's failures so far, and when the last one was seen.
    failures: u32,
    failed: Option<Duration>,
    /// Since when wired memory is past the ceiling, and the last reading that found it so.
    past: Option<(Duration, Duration)>,
    /// The last reading at which it was, and nothing of that counted.
    hid: Option<Duration>,
    /// The readings of the last [`OVER`], the oldest first.
    lately: VecDeque<(Duration, Reading)>,
    /// Wired memory at the last [`RECENT`] readings that were not past the ceiling, the oldest first.
    recent: VecDeque<u64>,
    jump: Option<Jump>,
    /// When the log last had a line that begins one.
    said: Option<Duration>,
}

/// What does not count, from the first reading that found some to the line that says it is over.
struct Jump {
    /// How often it came and for how long in all; the last reading of it.
    times: u32,
    lasted: Duration,
    last: Duration,
    /// Wired memory before it and at the most, the least available, and the most that did not count.
    before: u64,
    most: u64,
    least: u64,
    spared: u64,
    graphics: u64,
    /// The log has the line that it began.
    said: bool,
}

const RECENT: usize = 40;
/// It is over after this long without a reading of it: one in thirty finds 700 MiB or more less than those around it.
const OVER: Duration = Duration::from_secs(5);
/// The log has at most one pair of lines in this time.
const APART: Duration = Duration::from_secs(60);

impl Watch {
    /// A reading at `now`, with the GPU's `failures` so far. The line for the log, if one is due.
    fn look(&mut self, now: Duration, read: Option<Reading>, failures: u32, limits: (u64, u64), graphics: impl Fn() -> u64) -> Option<String> {
        let (ceiling, room) = limits;
        self.read = read;
        while self.lately.front().is_some_and(|&(at, _)| now.saturating_sub(at) >= OVER) {
            self.lately.pop_front();
        }
        if std::mem::replace(&mut self.failures, failures) != failures {
            self.failed = Some(now);
        }
        let Some(read) = read else {
            self.wired = Wired { ceiling, ..Wired::default() };
            return None;
        };
        self.lately.push_back((now, read));
        let past = counted(read, ceiling, 0);
        self.past = match self.past {
            Some((since, _)) if past > 0 => Some((since, now)),
            None if past > 0 => Some((now, now)),
            still => still.filter(|&(_, last)| now.saturating_sub(last) < OVER),
        };
        let strict = self.failed.is_some_and(|at| now.saturating_sub(at) < STRICT);
        let stays = self.past.is_some_and(|(since, _)| now.saturating_sub(since) >= LET_BE);
        let counts = counted(read, ceiling, if strict || stays { 0 } else { room });
        if past > 0 {
            self.hid = (counts == 0).then_some(now);
        }
        let hidden = !strict && self.hid.is_some_and(|at| now.saturating_sub(at) < OVER);
        self.wired = Wired { ceiling, now: Some(if hidden { ceiling } else { read.wired - (past - counts) }), hidden };
        let why = match past {
            0 => None,
            _ if strict => Some("the GPU had no memory for a command buffer"),
            _ if stays => Some("it was past the ceiling for 60 s, longer than another program's was so far"),
            _ => Some("the phone is short of memory"),
        };
        self.line(now, read, past - counts, why, limits, graphics)
    }

    /// The worst of the readings of the last [`OVER`] and `read`: at a single low one our own memory is not wired, and
    /// seems to be available.
    fn worst(&self, read: Reading) -> Reading {
        self.lately.iter().fold(read, |worst, (_, read)| Reading {
            wired: worst.wired.max(read.wired),
            available: worst.available.min(read.available),
        })
    }

    /// The line when some of what is past the ceiling (`spared` bytes) begins not to count, and the one when that is over,
    /// with `why` if there still is something past it. One that comes too soon after the last pair is told in one line
    /// once its time has come.
    fn line(&mut self, now: Duration, read: Reading, spared: u64, why: Option<&str>, (ceiling, room): (u64, u64), graphics: impl Fn() -> u64) -> Option<String> {
        let due = self.said.is_none_or(|at| now.saturating_sub(at) >= APART);
        if spared == 0 {
            if why.is_none() {
                self.recent.push_back(read.wired);
            }
            if self.recent.len() > RECENT {
                self.recent.pop_front();
            }
            let jump = self.jump.take_if(|j| now.saturating_sub(j.last) >= OVER && (j.said || due))?;
            if !jump.said {
                self.said = Some(now);
            }
            return Some(format!(
                "foreign memory: over, {} time(s), {:.0} s in all: the phone's wired memory was {} MiB before, {} at the most and is {}; our own graphics memory was {} MiB and is {}; {} MiB were free or in file pages at the least. Without BAREMETAL_WIRED_ROOM_MB up to {} MiB more would have counted as ours{}",
                jump.times,
                jump.lasted.as_secs_f64().ceil(),
                jump.before >> 20,
                jump.most >> 20,
                read.wired >> 20,
                jump.graphics >> 20,
                graphics() >> 20,
                jump.least >> 20,
                jump.spared >> 20,
                why.map_or(String::new(), |why| format!(". It is still past the ceiling and counts again: {why}")),
            ));
        }
        let recent = &self.recent;
        let jump = self.jump.get_or_insert_with(|| {
            let mut before: Vec<u64> = recent.iter().copied().collect();
            before.sort_unstable();
            let before = before.get(before.len() / 2).copied().unwrap_or(read.wired);
            Jump { times: 0, lasted: Duration::ZERO, last: now, before, most: 0, least: u64::MAX, spared: 0, graphics: graphics(), said: false }
        });
        let since = now.saturating_sub(jump.last);
        if jump.times == 0 || since >= OVER {
            jump.times += 1;
            jump.lasted += EVERY;
        } else {
            jump.lasted += since;
        }
        jump.last = now;
        jump.most = jump.most.max(read.wired);
        jump.least = jump.least.min(read.available);
        jump.spared = jump.spared.max(spared);
        if jump.said || !due {
            return None;
        }
        jump.said = true;
        self.said = Some(now);
        Some(format!(
            "foreign memory: the phone's wired memory went from {} to {} MiB, past the ceiling of {}, with {} MiB still free or in file pages ({} are to stay): {} MiB of it are not counted as ours, for {} s at the most. Whose they are the phone does not say; our own graphics memory is {} MiB (BAREMETAL_WIRED_ROOM_MB)",
            jump.before >> 20,
            read.wired >> 20,
            ceiling >> 20,
            read.available >> 20,
            room >> 20,
            spared >> 20,
            LET_BE.as_secs(),
            jump.graphics >> 20,
        ))
    }
}

/// A switch's MiB in bytes: `unset` bytes when it is not set, none when it is no number.
fn bytes(var: Option<&str>, unset: u64) -> u64 {
    var.map_or(unset, |v| v.trim().parse::<u64>().map_or(0, |mib| mib << 20))
}

/// The ceiling (`BAREMETAL_TEXTURE_WIRED_CEILING_MB`; unset: [`BOUND`] on a phone, none elsewhere) and the room
/// (`BAREMETAL_WIRED_ROOM_MB`; unset: not asked) in bytes. None without Metal.
fn limits() -> (u64, u64) {
    use baremetal_core::switches::{TEXTURE_WIRED_CEILING_MB, WIRED_ROOM_MB};
    static LIMITS: OnceLock<(u64, u64)> = OnceLock::new();
    *LIMITS.get_or_init(|| match cfg!(target_vendor = "apple") {
        true => (
            bytes(TEXTURE_WIRED_CEILING_MB.var().ok().as_deref(), if cfg!(target_os = "ios") { BOUND } else { 0 }),
            bytes(WIRED_ROOM_MB.var().ok().as_deref(), 0),
        ),
        false => (0, 0),
    })
}

fn memory_now() -> Option<Reading> {
    #[cfg(target_vendor = "apple")]
    return crate::memory_trace::pages().map(Reading::of);
    #[cfg(not(target_vendor = "apple"))]
    None
}

fn graphics_now() -> u64 {
    #[cfg(target_vendor = "apple")]
    return baremetal_platform::mem::vm_counts().graphics as u64;
    #[cfg(not(target_vendor = "apple"))]
    0
}

/// What the app has left of its own limit; `None` where the system sets none.
fn left_now() -> Option<u64> {
    #[cfg(target_vendor = "apple")]
    return baremetal_platform::mem::available().map(|left| left as u64);
    #[cfg(not(target_vendor = "apple"))]
    None
}

/// What `of` says after a reading that is at most [`EVERY`] old.
fn watched<T>(of: impl FnOnce(&Watch) -> T) -> T {
    static WATCH: LazyLock<(Instant, Mutex<Watch>)> = LazyLock::new(|| (Instant::now(), Mutex::default()));
    let mut watch = WATCH.1.lock().unwrap_or_else(|e| e.into_inner());
    let now = WATCH.0.elapsed();
    let mut line = None;
    if watch.at.is_none_or(|at| now.saturating_sub(at) >= EVERY) {
        watch.at = Some(now);
        line = watch.look(now, memory_now(), crate::pressure::gpu_failures_so_far(), limits(), graphics_now);
    }
    let said = of(&watch);
    drop(watch);
    if let Some(line) = line {
        tracing::info!("{line}");
    }
    said
}

/// Wired memory as it counts for whoever gives memory back by it.
pub fn wired() -> Wired {
    watched(|w| w.wired)
}

/// The phone's memory as it is: for the log, and for what stops at a limit of its own past [`BOUND`].
pub fn read() -> Option<Reading> {
    watched(|w| w.read)
}

/// The bytes that are short, read now, for a warning of the system. `None`: all that can be given is asked for, since no
/// room is set, it cannot be read, or wired memory is past [`BOUND`].
pub fn missing() -> Option<u64> {
    let (_, room) = limits();
    let read = if room == 0 { None } else { memory_now() }?;
    short(watched(|w| w.worst(read)), room, left_now())
}

#[cfg(test)]
#[path = "wired_room_tests.rs"]
mod tests;
