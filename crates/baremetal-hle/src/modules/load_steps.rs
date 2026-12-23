//! More steps of the title's object loader in a long frame (`BAREMETAL_LOAD_STEPS`).
//!
//! # Why
//!
//! The title's loader (offsets of its executable, version 1.0.2.1) walks its entries once a frame. A walk takes an
//! object one step on: it asks for what the object needs, then the read is chosen, then what arrived is taken in, and
//! only then can what waited for it go on. An object with nothing below it is there after 2 walks, and every level of
//! things it needs adds 2 (counted with the title's own code, `tools/lift-win/check/steps_check.c`). At 30 frames a
//! second four levels are a third of a second; at three frames a second they are more than three.
//!
//! # What is done
//!
//! The walk of a frame is a graph of jobs the title's main thread starts (+0xca3370) and waits for (+0x5df580), one of
//! the steps in the list of things that thread does in a frame (+0x54267a0). After that wait the host calls the title's
//! own function for a walk in one piece (+0x9d8ec0, which is +0x9d9030 with room for its answer), a few times. In
//! detail:
//!
//! - A frame gets no more walks than the title would have made in that time at 30 frames a second, and no new one
//!   when the time asked for is used up.
//! - There is none while the title's own count of requests that are not there yet (+0x7bd24f8) is 0. The title's
//!   own waits for the loader end on that count (+0x6ed120).
//! - Before each there is a rest of a millisecond for the streaming thread, as in the title's loops.
//! - If two in a row move nothing, that was the last, and the next frames get none for a while (2, 4, 8), or until the
//!   title's own walk moves something: what is left waits for reads or for memory.
//!
//! # Why the title allows it
//!
//! It does the same itself: where it waits for the loader it calls that function again and again with a sleep of a
//! millisecond, on the same thread (+0x2596530, +0x1c82b20, +0x1e10090), and so does a loop of its own outside play
//! (+0x21b7970; three recordings of play on the phone have no sample of it). The function does the steps of the graph
//! in the graph's order, takes the same locks, and says to the streaming thread that there is something new. Nothing
//! in it counts frames: requests that run out do so by a tick (+0x764aa00) that a walk does not move. The most reads
//! under way (512) are counted anew in each walk. The place is the one where the title is sure that no job of a walk
//! runs.
//!
//! The step is found in the title's list by its function and its number, and the pointer in that list becomes the
//! host's; no code is changed. Another build of the title is left alone.
// Ported from nothing: the offsets were read in the title's executable.

// Outside the phone and the Mac only the tests and the check program use what follows.
#![cfg_attr(
    not(all(target_vendor = "apple", target_arch = "aarch64")),
    allow(dead_code)
)]

/// The main thread's wait for the walk of the frame, a step in its list.
const WAIT: usize = 0x5D_F580;
const WAIT_CODE: [u8; 7] = [0x48, 0x83, 0xec, 0x28, 0x48, 0x8b, 0x05];
/// The number of that step.
const WAIT_STEP: u32 = 0x446B_10E6;
/// One walk, in one piece.
const WALK: usize = 0x9D_8EC0;
const WALK_CODE: [u8; 7] = [0x48, 0x81, 0xec, 0xb8, 0x00, 0x00, 0x00];
/// What that calls: a walk of the loader it is given.
const WALK_OF: usize = 0x9D_9030;
const WALK_OF_CODE: [u8; 12] = [
    0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x80,
];
/// Goes through the list: the word at +0x140 of what it is given is the first phase.
const RUN_LIST: usize = 0x542_67A0;
const RUN_LIST_CODE: [u8; 9] = [0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x28];
/// That word of the list of a frame.
const LIST: usize = 0x712_7458 + 0x140;
/// The tables of a step that is a function, and of one that is a list of steps; what each has for its turn (+8).
const TURN_OF_FUNCTION: usize = 0x5EA_6BF0;
const TURN_OF_LIST: usize = 0x5EA_6C00;
/// Requests that are not there yet, as of the last walk.
const PENDING: usize = 0x7BD_24F8;
/// The loader, and what a walk counts in it: objects and bytes by kind and step. The 0x1A0 bytes behind them are the
/// streaming thread's own counts, which the walk copies there: they change while other reads go on and no object moves.
const LOADER: usize = 0x764_B240;
const COUNTED: usize = 0x13A80;
const COUNTED_LEN: usize = 0x2AA8;
/// The image is at least this long (it has every offset here).
const IMAGE_LEAST: usize = PENDING + 8;

/// A frame of the title's at its own pace, in microseconds.
const TITLE_FRAME_US: u64 = 33_333;
/// The most walks the host adds to a frame, however long it was.
const MOST_WALKS: u64 = 12;
/// Frames without added walks after one whose walks moved nothing: twice as many each time, up to this.
const MOST_SKIPPED: u32 = 8;
/// The most time to ask for in a frame, in milliseconds.
const MOST_MS: u32 = 100;
/// What `on` asks for.
const ON_MS: u32 = 25;

/// The title, as [`Steps`] needs it.
pub(crate) trait Title {
    fn now_us(&self) -> u64;
    fn pending(&self) -> u32;
    /// A number that is another one when any object is at another step, in the walk that moved it or the next one.
    fn state(&self) -> u64;
    fn rest(&self);
    fn walk(&self);
}

/// What was done, for the log.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub frames: u32,
    /// Frames with requests that were not there yet.
    pub busy: u32,
    pub walks: u32,
    /// Walks after which something was at another step.
    pub moved: u32,
    pub us: u64,
}

/// When to walk again.
#[derive(Default)]
pub(crate) struct Steps {
    last_us: Option<u64>,
    /// The title's state when this was here last.
    seen: u64,
    /// What a walk costs with its rest, going down slowly when there is none.
    walk_us: u64,
    skip: u32,
    skipped: u32,
    pub counts: Counts,
}

impl Steps {
    /// After the frame's own walk, on the thread that waited for it. Returns the walks added.
    pub(crate) fn after_walk(&mut self, title: &impl Title, budget_us: u64) -> u32 {
        let start = title.now_us();
        let Some(last) = self.last_us.replace(start) else {
            return 0;
        };
        self.counts.frames += 1;
        let most = (start.saturating_sub(last) / TITLE_FRAME_US)
            .saturating_sub(1)
            .min(MOST_WALKS);
        self.walk_us -= self.walk_us / 16;
        if title.pending() == 0 {
            (self.skip, self.skipped) = (0, 0);
            return 0;
        }
        self.counts.busy += 1;
        let mut state = title.state();
        if state != std::mem::replace(&mut self.seen, state) {
            (self.skip, self.skipped) = (0, 0);
        }
        if self.skip > 0 {
            self.skip -= 1;
            return 0;
        }
        let (mut walks, mut still, mut moved) = (0, 0, 0);
        let mut at = start;
        while walks < most as u32 && at.saturating_sub(start) + self.walk_us <= budget_us {
            title.rest();
            title.walk();
            walks += 1;
            let now = title.now_us();
            self.walk_us = now.saturating_sub(at).max(self.walk_us - self.walk_us / 4);
            at = now;
            if title.pending() == 0 {
                moved += 1;
                break;
            }
            let next = title.state();
            if next == state {
                still += 1;
                if still == 2 {
                    break;
                }
            } else {
                (state, still) = (next, 0);
                moved += 1;
            }
        }
        if moved > 0 {
            self.skipped = 0;
        } else if walks > 0 {
            self.skipped = (self.skipped * 2).clamp(2, MOST_SKIPPED);
            self.skip = self.skipped;
        }
        self.seen = state;
        self.counts.walks += walks;
        self.counts.moved += moved;
        self.counts.us += at.saturating_sub(start);
        walks
    }
}

/// The switch: milliseconds a frame, 0 for off.
fn parse(raw: Option<&str>) -> Result<u32, String> {
    match raw.map(str::trim).unwrap_or("") {
        "" | "off" => Ok(0),
        "on" => Ok(ON_MS),
        n => n.parse().ok().filter(|&ms| ms <= MOST_MS).ok_or_else(|| {
            format!("BAREMETAL_LOAD_STEPS={n}: expected off, on or the milliseconds a frame may take for it, up to {MOST_MS}; off")
        }),
    }
}

/// Whether the image of `len` bytes at `base` has the code these offsets are of.
///
/// # Safety
/// `len` bytes at `base` are readable.
unsafe fn known_code(base: usize, len: usize) -> bool {
    // SAFETY: inside the image (checked first), whose code bytes are only read.
    let is = |at: usize, bytes: &[u8]| unsafe { std::slice::from_raw_parts((base + at) as *const u8, bytes.len()) } == bytes;
    len >= IMAGE_LEAST
        && is(WAIT, &WAIT_CODE)
        && is(WALK, &WALK_CODE)
        && is(WALK_OF, &WALK_OF_CODE)
        && is(RUN_LIST, &RUN_LIST_CODE)
}

/// A word at `at`.
///
/// # Safety
/// `at` is readable and aligned.
unsafe fn word(at: usize) -> usize {
    // SAFETY: the caller's.
    unsafe { (at as *const usize).read_volatile() }
}

/// Where the title's list of a frame keeps the function that waits for the walk: `None` if the list has no such step,
/// or more than one, or is not what it is expected to be.
///
/// # Safety
/// The image at `base` is the known build's, and the calling thread is the one that goes through its list.
unsafe fn find_wait(base: usize) -> Option<usize> {
    /// A step's table, number, next one, and function or first step.
    unsafe fn look(
        base: usize,
        mut step: usize,
        deep: u32,
        left: &mut u32,
        found: &mut Vec<usize>,
    ) -> Option<()> {
        while step != 0 {
            *left = left.checked_sub(1)?;
            if step % 8 != 0 || deep > 4 {
                return None;
            }
            // SAFETY: a step of the title's list, which it made at its start and does not free.
            let (table, number, next, what) = unsafe {
                (
                    word(step),
                    word(step + 8) as u32,
                    word(step + 0x10),
                    word(step + 0x18),
                )
            };
            // SAFETY: a step's table lies in the image (checked).
            let turn = if (base..base + IMAGE_LEAST).contains(&table) {
                unsafe { word(table + 8) }
            } else {
                0
            };
            if turn == base + TURN_OF_LIST {
                // SAFETY: as here.
                unsafe { look(base, what, deep + 1, left, found) }?;
            } else if turn == base + TURN_OF_FUNCTION && what == base + WAIT && number == WAIT_STEP
            {
                found.push(step + 0x18);
            }
            step = next;
        }
        Some(())
    }
    let (mut left, mut found) = (4096, Vec::new());
    // SAFETY: the image's data; then the title's phases: number, first step, next phase.
    unsafe {
        let mut phase = word(base + LIST);
        while phase != 0 {
            left = u32::checked_sub(left, 1)?;
            look(base, word(phase + 8), 0, &mut left, &mut found)?;
            phase = word(phase + 0x10);
        }
    }
    match found[..] {
        [one] => Some(one),
        _ => None,
    }
}

/// FNV-1a over words.
fn hash(mut h: u64, words: impl Iterator<Item = u64>) -> u64 {
    for w in words {
        h = (h ^ w).wrapping_mul(0x100_0000_01b3);
    }
    h
}

/// The number for [`Title::state`]: what the loader at `loader` counted in its last walk. (An object whose read is over
/// is counted at its new step by the walk after the one that took it in; every other step is counted at once.)
///
/// # Safety
/// `loader` is the title's loader, and no walk runs.
pub(crate) unsafe fn counted(loader: usize) -> u64 {
    // (the first word is the title's own and no count)
    let words = (1..COUNTED_LEN / 8).map(|i| {
        // SAFETY: inside the loader, aligned to 8.
        unsafe { ((loader + COUNTED) as *const u64).add(i).read_volatile() }
    });
    hash(0xcbf2_9ce4_8422_2325, words)
}

#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
mod host {
    use super::*;
    use baremetal_rt::Cpu;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    static BUDGET_MS: AtomicU32 = AtomicU32::new(0);
    static BASE: AtomicUsize = AtomicUsize::new(0);
    static OURS: AtomicU64 = AtomicU64::new(0);
    static PLACED: AtomicBool = AtomicBool::new(false);
    static STEPS: Mutex<Option<(Instant, Steps)>> = Mutex::new(None);

    struct Game {
        base: usize,
        began: Instant,
    }

    impl Title for Game {
        fn now_us(&self) -> u64 {
            self.began.elapsed().as_micros() as u64
        }
        fn pending(&self) -> u32 {
            // SAFETY: a word of the known build's data.
            unsafe { AtomicU32::from_ptr((self.base + PENDING) as *mut u32) }
                .load(Ordering::Relaxed)
        }
        fn state(&self) -> u64 {
            // SAFETY: the known build; the loader is there while requests are (asked for before), and the frame's walk is over.
            unsafe { counted(word(self.base + LOADER)) }
        }
        fn rest(&self) {
            std::thread::sleep(Duration::from_millis(1));
        }
        fn walk(&self) {
            baremetal_rt::call_guest((self.base + WALK) as u64, &[], 0);
        }
    }

    /// The step of the title's list: its own function, then more walks.
    unsafe extern "C" fn waited(_: *mut Cpu) {
        let base = BASE.load(Ordering::Relaxed);
        baremetal_rt::call_guest((base + WAIT) as u64, &[], 0);
        let budget = BUDGET_MS.load(Ordering::Relaxed);
        if budget == 0 {
            return;
        }
        // (a walk may come here again only if the title waited inside a walk, which it does not)
        let Ok(mut held) = STEPS.try_lock() else {
            return;
        };
        let (began, steps) = held.get_or_insert_with(|| (Instant::now(), Steps::default()));
        steps.after_walk(
            &Game {
                base,
                began: *began,
            },
            u64::from(budget) * 1000,
        );
        if steps.counts.frames >= 256 {
            let c = std::mem::take(&mut steps.counts);
            if c.busy > 0 {
                tracing::info!(
                    frames = c.frames,
                    waiting = c.busy,
                    walks = c.walks,
                    moved = c.moved,
                    ms = c.us / 1000,
                    "load steps"
                );
            }
        }
    }

    /// Once the main image's imports are bound, before the title starts.
    pub(crate) fn watch(image: &baremetal_loader::native::NativeImage) {
        let ms = parse(baremetal_core::switches::LOAD_STEPS.var().ok().as_deref()).unwrap_or_else(
            |why| {
                tracing::warn!("{why}");
                0
            },
        );
        if ms == 0 {
            return;
        }
        // SAFETY: the mapped image, readable for its length.
        if !unsafe { known_code(image.base(), image.len()) } {
            tracing::warn!(
                "load steps: one walk a frame as ever: the title's code is not the one expected (another build?)"
            );
            return;
        }
        match baremetal_rt::import_thunk(
            "the wait for the loader's walk (load steps)",
            baremetal_rt::Binding::Raw(waited),
        ) {
            Ok(thunk) => {
                BASE.store(image.base(), Ordering::Relaxed);
                BUDGET_MS.store(ms, Ordering::Relaxed);
                OURS.store(thunk, Ordering::Release);
                tracing::info!(
                    "load steps: up to {ms} ms more of the title's loader in a frame that is longer than its own (BAREMETAL_LOAD_STEPS)"
                );
            }
            Err(e) => tracing::warn!("load steps: no thunk: {e:#}"),
        }
    }

    /// Once a frame, on the title's main thread, outside its list: puts the host's function into the list.
    pub(crate) fn frame() {
        static TRIES: AtomicU32 = AtomicU32::new(0);
        let ours = OURS.load(Ordering::Acquire);
        if ours == 0 || PLACED.load(Ordering::Relaxed) {
            return;
        }
        // SAFETY: the known build, on the thread that goes through the list, which has left it.
        match unsafe { find_wait(BASE.load(Ordering::Relaxed)) } {
            Some(at) => {
                // SAFETY: the aligned word of the step; the thunk outlives the title.
                unsafe { AtomicU64::from_ptr(at as *mut u64) }.store(ours, Ordering::Release);
                PLACED.store(true, Ordering::Relaxed);
                tracing::info!("load steps: in the title's list");
            }
            // (the list is made before the first frame; a few tries, then it is another list)
            None if TRIES.fetch_add(1, Ordering::Relaxed) == 600 => {
                tracing::warn!(
                    "load steps: one walk a frame as ever: the title's list has no such step"
                );
                OURS.store(0, Ordering::Relaxed);
            }
            None => {}
        }
    }
}

#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
pub(crate) use host::{frame, watch};

#[cfg(test)]
#[path = "load_steps/tests.rs"]
mod tests;
