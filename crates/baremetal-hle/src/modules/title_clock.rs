//! The pace of two of the title's loops, set where they ask the host for the time or for a rest
//! (`BAREMETAL_WORLD_STEP_MS`, `BAREMETAL_SOUND_ROUND_MS`).
//!
//! # The world's step
//!
//! Once a frame the title's main thread reads the time through its import of `QueryPerformanceCounter`
//! (+0x22264d0 of its executable, version 1.0.2.1), takes what passed since the last frame, and steps each
//! of its clocks by it (+0x2226040):
//!
//! ```text
//! s = passed < least1 ? least1 : min(1/15, passed)          (seconds; `least1` at +0x6849844)
//! s = s * scale                                             (the slow motion of a story, 1 as a rule)
//! if scale != 1 { s = s < least0 ? least0 : min(1/15, s) }  (`least0` at +0x6847660)
//! ```
//!
//! The 1/15 s keeps a frame that took long from moving the world far, and below 15 frames a second it makes
//! the world slow: three frames a second move it a fifth of a second in each. The constant is read by 63
//! places, so it stays. The two least steps are the title's own words of writable data, read by nothing
//! else, and written by the title at its start and when settings are applied. So when the title asks for the
//! time there, the host works out the same `passed` it will, and for one over 1/15 s puts least steps just
//! above it: the rule then gives `passed` itself, or `passed * scale`. For any other frame the title's own
//! values are there. A frame longer than the longest step asked for is told an earlier time, so that it
//! steps by just that longest step; the time the title keeps for its next frame is a second answer, which is
//! always the true one.
//!
//! Two of the clocks have no 1/15 s (the rule's other branch is `s = passed * scale`) and keep real time in
//! frames of any length: +0xA943788, which the title times its waits by, and +0x74FA558. An earlier time would
//! make them slow, and no two least steps can cut the other clocks at the true time: the rule gives a least
//! step only to a frame shorter than it. So what the earlier time leaves out is put into the part of a
//! millisecond each of the two carries over to its next step (+0x18 of a clock), which the rule adds in the
//! same frame: their time is never behind. The length of their step (+0xc, +0x10, +0x14) is put right at the
//! next time the same thread asks for the time, which the title's loop does (+0x1474e47) before anything it
//! calls by name reads that length.
//!
//! The longest step to ask for is 250 ms, and 100 ms with a game library that has the title's code as it is. A
//! smoothing of the title's (+0x10301f6) goes 18 times the step of the way to its goal, without a limit: from
//! 1/9 s on it lands as far behind the goal as it was before it, or further, and never comes to rest. A library
//! built with `tools/lift-win/step_patch.py` limits that to the whole way and says so with a symbol of its own
//! (`rt_step_most_ms`, the longest step its code was made for); only such a library is asked for more than 100 ms.
//! The title's physics takes the step whole (+0xac6a20).
//!
//! # The rounds of the sound
//!
//! The title's sound thread (+0x25a56f0) works out all its sounds again and again: where each is heard, how
//! loud, through which effects. After each round it sleeps what is left of 15 ms (+0x25a5957). That is up to
//! 66 rounds a second, on every worker the sound has, while the world they follow moves with the frames.
//! Here the rounds start that many milliseconds apart instead. A round takes the time that passed from the
//! mixer's own count of samples, whatever it is; the mixer runs by itself and keeps playing.
//!
//! The title rests with its lock of the sounds held (+0x764B698). Whoever lets sounds go (+0x89a310,
//! +0x89a4d0) says so in a byte, takes that lock, and then asks every 5 ms whether one more round has ended.
//! So the longer rest is taken in short pieces, and it ends when that byte is set or that asking was heard: they
//! wait for rounds as far apart as the title's own.
//!
//! Both answers know who asks by the address the call returns to, so the two imports of the executable are
//! the host's functions with the lifted registers at hand. Another build of the title is left alone.
// Ported from nothing: the offsets were read in the title's executable.

// Outside the phone and the Mac only the tests use what follows: there is no lifted title to answer.
#![cfg_attr(not(any(test, all(target_vendor = "apple", target_arch = "aarch64"))), allow(dead_code))]

use std::sync::atomic::{AtomicU32, Ordering};

/// The place the frame's first reading of the time returns to, after its `call rdi`.
const FRAME_READ: usize = 0x222_66BA;
const FRAME_READ_CALL: [u8; 2] = [0xff, 0xd7];
/// The rule's first instructions (`test r9b, r9b`, `je`, the load of its 1/15 s).
const RULE: usize = 0x222_6040;
const RULE_BYTES: [u8; 13] = [0x45, 0x84, 0xc9, 0x74, 0x51, 0xc5, 0xfa, 0x10, 0x1d, 0x73, 0x3e, 0xf3, 0x03];
/// The time of the last frame, in counts; seconds a count; the scale of the world's time; whether the rule
/// has `least1` (it is `least0` alone when this byte is 0); the two least steps.
const LAST: usize = 0x744_6270;
const PER_COUNT: usize = 0x9E4_F5C0;
const SCALE: usize = 0x6DF_5B80;
const TWO_LEASTS: usize = 0x745_3CC0;
const LEAST0: usize = 0x684_7660;
const LEAST1: usize = 0x684_9844;
/// The title's own longest step (+0x6159ec0).
const OWN_LONGEST: f32 = 1.0 / 15.0;
/// The longest step there is an answer for: at four frames a second the world still keeps real time.
const MOST_STEP_MS: u32 = 250;
/// The longest step for the title's code as it is. Its smoothing of 18 a second (its constant at +0x615d84c)
/// leaves 1 - 18 * step of the way to its goal after a frame, which must stay within -1 and 1: 111 ms.
const MOST_OWN_CODE_MS: u32 = 100;
/// The word of a game library that holds the longest step, in milliseconds, its code was made for
/// (`tools/lift-win/step_patch.h`). A library without it has the title's code as it is.
#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
const LIBRARY_MOST: &std::ffi::CStr = c"rt_step_most_ms";

/// The two clocks whose step has no limit: of real time, and of the world's.
const REAL_CLOCK: usize = 0xA94_3788;
const WORLD_CLOCK: usize = 0x74F_A558;
/// In a clock: its last step in seconds, in whole milliseconds, and one over it; and the part of a millisecond
/// that its count of milliseconds has not had yet.
const STEP: usize = 0xc;
const STEP_MS: usize = 0x10;
const STEPS_A_SECOND: usize = 0x14;
const CARRIED: usize = 0x18;
/// The places the frame's second and third reading of the time return to. The second is the time the title
/// keeps; the third comes just before the step of `WORLD_CLOCK`, and only when the world is not paused.
const KEPT_READ: usize = 0x222_66DE;
const WORLD_READ: usize = 0x222_6769;
const WORLD_READ_CALL: [u8; 6] = [0xff, 0x15, 0xe7, 0xcd, 0x56, 0x04];

/// The place the sound thread's rest returns to, after its `call` of the title's `Sleep`.
const ROUND_REST: usize = 0x25A_595C;
const ROUND_REST_CALL: [u8; 5] = [0xe8, 0x44, 0x93, 0x38, 0xfe];
/// How far apart the title starts its rounds of sound.
const OWN_ROUND_MS: u32 = 15;
/// The longest a round may take: beyond it a new sound is heard late.
const MOST_ROUND_MS: u32 = 100;
/// The byte that says somebody wants the lock the sound thread rests with.
const ROUND_WANTED: usize = 0xAA3_1C1A;
/// Where the rests of those who wait for one more round return to, after their calls of the same `Sleep`.
const ROUND_WAITS: [usize; 2] = [0x89_A3C7, 0x89_A58B];
const ROUND_WAIT_CALLS: [[u8; 5]; 2] = [[0xe8, 0xd9, 0x48, 0x09, 0x00], [0xe8, 0x15, 0x47, 0x09, 0x00]];
/// The pieces a longer rest is taken in, in milliseconds.
const REST_PIECE_MS: u32 = 10;

/// The least image these offsets fit in.
const IMAGE_LEAST: usize = ROUND_WANTED + 1;

/// What is asked for now, in milliseconds; 0 for the title's own.
static LONGEST_MS: AtomicU32 = AtomicU32::new(0);
/// The longest step the game library in use takes, in milliseconds.
static LIBRARY_MS: AtomicU32 = AtomicU32::new(MOST_OWN_CODE_MS);
static ROUND_MS: AtomicU32 = AtomicU32::new(0);

/// The longest step while the world comes in (`BAREMETAL_WORLD_STEP_WAITS`), so that it does not go further in a frame
/// than its reads can follow: [`MOST_OWN_CODE_MS`] where more is asked for, else the title's own. From more than `from`
/// waiting reads on, until no more than a [`FEW`]th of that have waited for [`LOADED_FOR`]; `from` is 0 where the
/// switch is off.
///
/// Somebody who drives has a read or two waiting in most frames. Were the world held until there is none for a second,
/// one burst would hold it for a minute; and at four frames a second the title's own step is a quarter of real speed.
#[derive(Debug, Default)]
struct Loading {
    on: bool,
    /// Since when only few reads have waited.
    few: Option<std::time::Duration>,
}

const LOADED_FOR: std::time::Duration = std::time::Duration::from_secs(1);
const FEW: usize = 8;

impl Loading {
    fn longest(&mut self, asked: u32, from: usize, waiting: usize, now: std::time::Duration) -> u32 {
        if from == 0 {
            return asked;
        }
        if waiting > from / FEW {
            self.few = None;
            self.on |= waiting > from;
        } else if self.on && now.saturating_sub(*self.few.get_or_insert(now)) >= LOADED_FOR {
            self.on = false;
        }
        match (self.on, asked > MOST_OWN_CODE_MS) {
            (false, _) => asked,
            (true, true) => MOST_OWN_CODE_MS,
            (true, false) => 0,
        }
    }
}

/// The longest step a game library takes: `said` is the word it says so with ([`LIBRARY_MOST`]), if it has one.
/// Never less than the title's code takes as it is, never more than there is an answer for.
fn library_most(said: Option<u32>) -> u32 {
    said.map_or(MOST_OWN_CODE_MS, |ms| ms.clamp(MOST_OWN_CODE_MS, MOST_STEP_MS))
}

/// The longest step for `asked` milliseconds with a game library that takes `library`: 0 for the title's own.
fn granted(asked: u32, library: u32) -> u32 {
    if asked <= 66 { 0 } else { asked.min(MOST_STEP_MS).min(library) }
}

/// The longest step of the world in one frame, from now on: `ms` milliseconds, 0 for the title's own 66.7. No
/// longer than the game library in use takes.
pub fn set_longest_step(ms: u32) {
    LONGEST_MS.store(granted(ms, LIBRARY_MS.load(Ordering::Relaxed)), Ordering::Relaxed);
}

/// The longest step in force, for those who judge the title's pictures by it ([`baremetal_core::world_step`]): what was
/// granted if the title's reading of the time is answered here (`answered`), else 0 for the title's own.
fn in_force(answered: bool, granted: u32) -> u32 {
    if answered { granted } else { 0 }
}

/// How far apart rounds of the title's sound start, from now on: `ms` milliseconds, 0 for its own 15.
pub fn set_sound_round(ms: u32) {
    ROUND_MS.store(if ms <= OWN_ROUND_MS { 0 } else { ms.min(MOST_ROUND_MS) }, Ordering::Relaxed);
}

/// A switch's number of milliseconds: `title`, `off`, 0 or nothing for the title's own.
fn parse(name: &str, raw: Option<&str>, most: u32) -> Result<u32, String> {
    let raw = raw.map(str::trim).filter(|r| !r.is_empty() && !matches!(*r, "title" | "off")).unwrap_or("0");
    raw.parse::<u32>().ok().filter(|&ms| ms <= most).ok_or_else(|| {
        format!("{name}={raw}: expected milliseconds from 0 to {most}, or title; the title's own stays")
    })
}

/// What the title's words are to be for a frame.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    /// The title's own rule serves this frame.
    Own,
    /// The time to answer, and the two least steps.
    Long { now: u64, least0: f32, least1: f32 },
}

/// The seconds from count `last` to `now`, as the title works them out: the counts as a signed number, in
/// single precision.
fn passed(now: u64, last: u64, per_count: f32) -> f32 {
    now.wrapping_sub(last) as i64 as f32 * per_count
}

/// The step of a frame that began at count `now`, `last` being the title's last: over 1/15 s and up to
/// `longest` seconds it is the time that passed, and beyond `longest`.
fn step(now: u64, last: u64, per_count: f32, scale: f32, longest: f32) -> Step {
    let passed = |now: u64| passed(now, last, per_count);
    // Nothing to go by: the first frame, or numbers that are none.
    if last == 0 || !(per_count > 0.0) || !scale.is_finite() || scale < 0.0 {
        return Step::Own;
    }
    let real = passed(now);
    if !(real > OWN_LONGEST) || !(longest > OWN_LONGEST) {
        return Step::Own;
    }
    let now = if real > longest { last.wrapping_add((f64::from(longest) / f64::from(per_count)) as u64) } else { now };
    // A least step serves a frame that is shorter than it: a few units in the last place are enough.
    let above = |step: f32| step * (1.0 + 1e-6);
    let real = passed(now);
    // A scale so small that the scaled step is below the title's longest needs no least step, and one would
    // be wrong only where it is over the scaled step: just above it is right for every scale.
    Step::Long { now, least0: above(above(real) * scale), least1: above(real) }
}

/// The two least steps of the title: its own values, and what the host last wrote over them.
#[derive(Debug, Default)]
struct Leasts {
    own: [u32; 2],
    written: Option<[u32; 2]>,
}

impl Leasts {
    /// The title's own values, `there` being what its words hold now. A word that is not as the host left it
    /// was written by the title since, and is its own.
    fn own(&mut self, there: [u32; 2]) -> [u32; 2] {
        for i in 0..2 {
            if self.written.is_none_or(|w| w[i] != there[i]) {
                self.own[i] = there[i];
            }
        }
        self.own
    }
}

/// A frame whose steps are cut to the longest one, until the two clocks of real time have what it left out.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Cut {
    /// What passed since the last frame, and what the title was told, in seconds.
    real: f32,
    told: f32,
    scale: f32,
    /// Whether the clock of the world steps in this frame: not while it is paused.
    world: bool,
}

impl Cut {
    /// The milliseconds a clock of `scale` misses.
    fn missing_ms(&self, scale: f32) -> f32 {
        (self.real - self.told) * scale * 1000.0
    }
}

/// The rest of the sound thread: the `own` milliseconds the title asks for, and then until its next round is
/// due, `round` after its last one began, which `spent` tells the time since. Ends early when somebody waits
/// for the round (`wanted`).
fn rest(
    own: u32,
    round: u32,
    spent: impl Fn() -> std::time::Duration,
    wanted: impl Fn() -> bool,
    mut sleep: impl FnMut(u32),
) {
    sleep(own);
    // Each piece is a millisecond at least, so there are no more of them than that.
    for _ in 0..round {
        let left = std::time::Duration::from_millis(u64::from(round)).saturating_sub(spent()).as_millis() as u32;
        if left == 0 || wanted() {
            return;
        }
        sleep(left.min(REST_PIECE_MS));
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
        && is(FRAME_READ - FRAME_READ_CALL.len(), &FRAME_READ_CALL)
        && is(RULE, &RULE_BYTES)
        && is(WORLD_READ - WORLD_READ_CALL.len(), &WORLD_READ_CALL)
        && is(ROUND_REST - ROUND_REST_CALL.len(), &ROUND_REST_CALL)
        && ROUND_WAITS.iter().zip(&ROUND_WAIT_CALLS).all(|(at, call)| is(at - call.len(), call))
}

/// A word of the title's data.
///
/// # Safety
/// `at` is an aligned word inside the mapped image at `base`, which lives as long as the process (or the test).
unsafe fn word(base: usize, at: usize) -> &'static AtomicU32 {
    // SAFETY: the caller's; the title reads and writes these with single instructions.
    unsafe { AtomicU32::from_ptr((base + at) as *mut u32) }
}

/// Puts `ms` more into what the clock at `clock` carries over to the step it is about to take.
///
/// # Safety
/// As for [`word`], on the thread that steps the clock.
unsafe fn carry(base: usize, clock: usize, ms: f32) {
    // SAFETY: the caller's.
    let carried = unsafe { word(base, clock + CARRIED) };
    carried.store((f32::from_bits(carried.load(Ordering::Relaxed)) + ms).to_bits(), Ordering::Relaxed);
}

/// The third reading of the time in a frame that was cut: `WORLD_CLOCK` steps next.
///
/// # Safety
/// As for [`frame_read`].
unsafe fn world_read(base: usize, cut: &mut Cut) {
    cut.world = true;
    // SAFETY: the caller's.
    unsafe { carry(base, WORLD_CLOCK, cut.missing_ms(cut.scale)) };
}

/// After the steps of a frame that was cut: the two clocks of real time tell the step they really took. One
/// that did not step, or was stepped again since, is left alone.
///
/// # Safety
/// As for [`frame_read`], once the title has stepped its clocks.
unsafe fn settle(base: usize, cut: &Cut) {
    for (clock, scale, stepped) in [(REAL_CLOCK, 1.0, true), (WORLD_CLOCK, cut.scale, cut.world)] {
        // SAFETY: the caller's.
        let put = |at: usize, to: u32| unsafe { word(base, clock + at) }.store(to, Ordering::Relaxed);
        // SAFETY: as above.
        let there = unsafe { word(base, clock + STEP) }.load(Ordering::Relaxed);
        if !stepped || there != (cut.told * scale).to_bits() {
            continue;
        }
        // As the rule writes them (+0x22260e1).
        let step = cut.real * scale;
        put(STEP, step.to_bits());
        put(STEP_MS, (step * 1000.0) as i32 as u32);
        put(STEPS_A_SECOND, (1.0 / step).to_bits());
    }
}

/// The answer to the frame's first reading of the time, with the title's least steps set for it; and, if it is
/// an earlier time than the true one, the cut that is still to be made good.
///
/// # Safety
/// `base` is the mapped image of the known build, and the caller is its main thread in the frame's reading.
unsafe fn frame_read(base: usize, now: u64, longest_ms: u32, leasts: &mut Leasts) -> (u64, Option<Cut>) {
    // SAFETY: words of the image's data, aligned.
    let word = |at: usize| unsafe { word(base, at) };
    let float = |at: usize| f32::from_bits(word(at).load(Ordering::Relaxed));
    let there = [LEAST0, LEAST1].map(|at| word(at).load(Ordering::Relaxed));
    let own = leasts.own(there);
    // SAFETY: as above.
    let last = unsafe { ((base + LAST) as *const u64).read_volatile() };
    let step = if longest_ms == 0 {
        Step::Own
    } else {
        step(now, last, float(PER_COUNT), float(SCALE), longest_ms as f32 / 1000.0)
    };
    let (told, want) = match step {
        Step::Own => (now, own),
        Step::Long { now, least0, least1 } => {
            // Without the byte the rule is `least0` alone, before the scale.
            // SAFETY: as above.
            let two = unsafe { ((base + TWO_LEASTS) as *const u8).read_volatile() } != 0;
            // Never less than the title's own: a world that stands still still steps by that.
            let least0 = if two { least0 } else { least1 }.max(f32::from_bits(own[0]));
            (now, [least0.to_bits(), least1.max(f32::from_bits(own[1])).to_bits()])
        }
    };
    leasts.written = (want != own).then_some(want);
    for ((at, want), there) in [LEAST0, LEAST1].into_iter().zip(want).zip(there) {
        if want != there {
            word(at).store(want, Ordering::Relaxed);
        }
    }
    let passed = |now: u64| passed(now, last, float(PER_COUNT));
    let cut = (told != now).then(|| Cut { real: passed(now), told: passed(told), scale: float(SCALE), world: false });
    if let Some(cut) = &cut {
        // This clock steps in every frame, the other only after the third reading.
        // SAFETY: the caller's.
        unsafe { carry(base, REAL_CLOCK, cut.missing_ms(1.0)) };
    }
    (told, cut)
}

#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
mod imports {
    use super::*;
    use baremetal_rt::Cpu;
    use baremetal_rt::reg::{RAX, RCX, RSP};
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize};
    use std::sync::{Mutex, PoisonError};
    use std::time::Instant;

    /// The image, and the place of the frame's first reading in it (0 while nothing is watched).
    static BASE: AtomicUsize = AtomicUsize::new(0);
    static FRAME: AtomicU64 = AtomicU64::new(0);
    static LEASTS: Mutex<Leasts> = Mutex::new(Leasts { own: [0; 2], written: None });
    /// The registers of the thread whose frame was cut (its `Cpu`, one a thread), until that frame's clocks are
    /// right; 0 otherwise, and always without a longest step. The cut itself.
    static CUTTING: AtomicUsize = AtomicUsize::new(0);
    static CUT: Mutex<Option<Cut>> = Mutex::new(None);
    /// Whether somebody waits for one more round of the sound.
    static WAITED_FOR: AtomicBool = AtomicBool::new(false);
    /// `BAREMETAL_WORLD_STEP_WAITS`, and the state of what it asks for.
    static WAITS: AtomicUsize = AtomicUsize::new(0);
    static LOADING: Mutex<(Option<Instant>, Loading)> = Mutex::new((None, Loading { on: false, few: None }));

    /// The longest step of this frame.
    fn longest() -> u32 {
        let (asked, from) = (LONGEST_MS.load(Ordering::Relaxed), WAITS.load(Ordering::Relaxed));
        if from == 0 {
            return asked;
        }
        let mut held = LOADING.lock().unwrap_or_else(PoisonError::into_inner);
        let now = held.0.get_or_insert_with(Instant::now).elapsed();
        let was = held.1.on;
        let longest = held.1.longest(asked, from, crate::modules::dstorage::waiting(), now);
        if held.1.on != was {
            tracing::info!(loading = held.1.on, longest_ms = longest, "title clock: the world's longest step (BAREMETAL_WORLD_STEP_WAITS)");
        }
        longest
    }
    /// When the sound thread's last rest ended.
    static RESTED: Mutex<Option<Instant>> = Mutex::new(None);

    /// The address the title's call returns to.
    ///
    /// # Safety
    /// The Cpu of a call of an import: its stack holds the return address.
    unsafe fn caller(cpu: &Cpu) -> u64 {
        // SAFETY: the caller's.
        unsafe { (cpu.r[RSP] as *const u64).read() }
    }

    /// The executable's `QueryPerformanceCounter`.
    unsafe extern "C" fn counter(cpu: *mut Cpu) {
        let thread = cpu as usize;
        // SAFETY: the Cpu of the call, handed to us by the runtime.
        let cpu = unsafe { &mut *cpu };
        let mut now = baremetal_gpu::clock::counter();
        // SAFETY: the Cpu of this call.
        let caller = unsafe { caller(cpu) };
        if caller == FRAME.load(Ordering::Relaxed) {
            let mut leasts = LEASTS.lock().unwrap_or_else(PoisonError::into_inner);
            let cut;
            // SAFETY: the frame's reading, in the image of the known build (checked before the import was ours).
            (now, cut) =
                unsafe { frame_read(BASE.load(Ordering::Relaxed), now, longest(), &mut leasts) };
            CUTTING.store(if cut.is_some() { thread } else { 0 }, Ordering::Relaxed);
            *CUT.lock().unwrap_or_else(PoisonError::into_inner) = cut;
            drop(leasts);
            // (the one place the host knows for a frame's start on the title's main thread)
            crate::modules::offline_objects::frame();
            crate::modules::load_steps::frame();
        } else if CUTTING.load(Ordering::Relaxed) == thread {
            cut_read(caller);
        }
        // SAFETY: the title passes a valid pointer.
        unsafe { (cpu.r[RCX] as *mut u64).write_unaligned(now) };
        cpu.r[RAX] = 1;
    }

    /// A reading of the time by the thread whose frame was cut, after the frame's first.
    #[cold]
    fn cut_read(caller: u64) {
        let base = BASE.load(Ordering::Relaxed);
        let mut held = CUT.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(cut) = held.as_mut() else { return };
        match (caller as usize).wrapping_sub(base) {
            KEPT_READ => {}
            // SAFETY: the known build, on the thread that steps the clocks, just before it does.
            WORLD_READ => unsafe { world_read(base, cut) },
            _ => {
                // SAFETY: as above; the thread has left the function that steps them, which has no other reading.
                unsafe { settle(base, cut) };
                *held = None;
                CUTTING.store(0, Ordering::Relaxed);
            }
        }
    }

    /// The executable's `Sleep`.
    unsafe extern "C" fn sleep(cpu: *mut Cpu) {
        // SAFETY: the Cpu of the call, handed to us by the runtime.
        let cpu = unsafe { &*cpu };
        let ms = cpu.r[RCX] as u32;
        let round = ROUND_MS.load(Ordering::Relaxed);
        if round == 0 {
            return crate::host_posix::Sleep(ms);
        }
        let base = BASE.load(Ordering::Relaxed);
        // SAFETY: the Cpu of this call.
        let caller = (unsafe { caller(cpu) } as usize).wrapping_sub(base);
        if caller != ROUND_REST {
            if ROUND_WAITS.contains(&caller) {
                WAITED_FOR.store(true, Ordering::Relaxed);
            }
            return crate::host_posix::Sleep(ms);
        }
        let mut rested = RESTED.lock().unwrap_or_else(PoisonError::into_inner);
        let began = rested.unwrap_or_else(Instant::now);
        let wanted = || {
            // SAFETY: a byte of the title's data, in the image of the known build.
            let lock = unsafe { ((base + ROUND_WANTED) as *const u8).read_volatile() } != 0;
            WAITED_FOR.swap(false, Ordering::Relaxed) || lock
        };
        rest(ms, round, || began.elapsed(), wanted, |ms| {
            crate::host_posix::Sleep(ms);
        });
        *rested = Some(Instant::now());
    }

    /// Once the main image's imports are bound, before the title starts: its executable's two imports are
    /// the functions above, if this is the build they are for.
    pub(crate) fn watch(image: &baremetal_loader::native::NativeImage) {
        let read = |name: &str, raw: Option<String>, most| {
            parse(name, raw.as_deref(), most).unwrap_or_else(|why| {
                tracing::warn!("{why}");
                0
            })
        };
        use baremetal_core::switches::{SOUND_ROUND_MS, WORLD_STEP_MS, WORLD_STEP_WAITS};
        WAITS.store(WORLD_STEP_WAITS.var().ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0), Ordering::Relaxed);
        // SAFETY: the word of the game library attached for this image: a `const unsigned int`, mapped for good.
        let said = baremetal_rt::unit_symbol(image.base(), LIBRARY_MOST).map(|at| unsafe { at.cast::<u32>().as_ptr().read() });
        let library = library_most(said);
        LIBRARY_MS.store(library, Ordering::Relaxed);
        let asked = read("BAREMETAL_WORLD_STEP_MS", WORLD_STEP_MS.var().ok(), MOST_STEP_MS);
        set_longest_step(asked);
        if granted(asked, MOST_STEP_MS) > library {
            tracing::warn!(
                "title clock: BAREMETAL_WORLD_STEP_MS={asked} is cut to {library} ms: the game library {} (a library built with tools/lift-win/step_patch.py takes up to {MOST_STEP_MS}; over 111 ms the title's smoothing of 18 a second never comes to rest)",
                said.map_or("has the title's code as it is".to_owned(), |ms| format!("says its code takes {ms} ms"))
            );
        }
        set_sound_round(read("BAREMETAL_SOUND_ROUND_MS", SOUND_ROUND_MS.var().ok(), MOST_ROUND_MS));
        let base = image.base();
        // SAFETY: the mapped image, readable for its length.
        if !unsafe { known_code(base, image.len()) } {
            tracing::warn!("title clock: the world's step and the rounds of the sound stay the title's: its code is not the one expected (another build?)");
            return;
        }
        BASE.store(base, Ordering::Relaxed);
        FRAME.store((base + FRAME_READ) as u64, Ordering::Relaxed);
        let mut ours = Vec::new();
        for (name, function) in [("QueryPerformanceCounter", counter as unsafe extern "C" fn(*mut Cpu)), ("Sleep", sleep)] {
            let Some(rva) = super::slot(&image.info().imports, name) else {
                tracing::warn!("title clock: the executable imports no {name}: left as it is");
                continue;
            };
            let slot = base + rva as usize;
            match baremetal_rt::import_thunk(&format!("{name} (title clock)"), baremetal_rt::Binding::Raw(function)) {
                Ok(thunk) if slot % 8 == 0 => {
                    // SAFETY: an IAT slot of the mapped image, aligned and writable (images are not made read-only);
                    // the title has not started.
                    unsafe { AtomicU64::from_ptr(slot as *mut u64) }.store(thunk, Ordering::Release);
                    ours.push(name);
                }
                Ok(_) => tracing::warn!("title clock: the slot of {name} is not aligned: left as it is"),
                Err(e) => tracing::warn!("title clock: no thunk for {name}: {e:#}"),
            }
        }
        let step = in_force(ours.contains(&"QueryPerformanceCounter"), LONGEST_MS.load(Ordering::Relaxed));
        baremetal_core::world_step::say(step);
        let own = |ms: u32| if ms == 0 { "the title's own".to_owned() } else { format!("{ms} ms") };
        tracing::info!(
            "title clock: the world's longest step in a frame is {}, the sound's rounds are {} apart (the executable's {} are watched; BAREMETAL_WORLD_STEP_MS, BAREMETAL_SOUND_ROUND_MS)",
            own(step),
            own(ROUND_MS.load(Ordering::Relaxed)),
            ours.join(" and ")
        );
    }
}

#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
pub(crate) use imports::watch;

/// The RVA of the IAT slot of an image's import `name`, from whichever DLL, if there is exactly one.
#[cfg(any(test, all(target_vendor = "apple", target_arch = "aarch64")))]
fn slot<'a>(modules: impl IntoIterator<Item = &'a baremetal_pe::ImportModule>, name: &str) -> Option<u32> {
    let mut found = modules
        .into_iter()
        .flat_map(|m| &m.entries)
        .filter(|e| matches!(&e.symbol, baremetal_pe::ImportSymbol::Name { name: n, .. } if n == name))
        .map(|e| e.iat_slot_rva);
    found.next().filter(|_| found.next().is_none())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// The title's rule for one clock (+0x2226040), instruction for instruction.
    fn rule(passed: f32, scale: f32, two: bool, least0: f32, least1: f32) -> f32 {
        let longest = f32::from_bits(0x3d88_8889);
        let min = |a: f32, b: f32| if a < b { a } else { b };
        if !two {
            return if passed < least0 { least0 } else { min(longest, passed) } * scale;
        }
        let s = if passed < least1 { least1 } else { min(longest, passed) } * scale;
        if scale == 1.0 {
            return s;
        }
        if s < least0 { least0 } else { min(longest, s) }
    }

    /// The title's words, in a stand-in for its image.
    struct Title {
        image: Vec<u64>,
        leasts: Leasts,
    }

    const NS: f32 = 1e-9;

    impl Title {
        fn new() -> Title {
            let mut title = Title { image: vec![0; IMAGE_USED / 8 + 1], leasts: Leasts::default() };
            title.put(LEAST0, 0x39ae_c33e_u32);
            title.put(LEAST1, (1.0f32 / 30.0).to_bits());
            title.put(PER_COUNT, NS.to_bits());
            title.put(SCALE, 1f32.to_bits());
            title.bytes(TWO_LEASTS, &[1]);
            title.bytes(FRAME_READ - 2, &FRAME_READ_CALL);
            title.bytes(RULE, &RULE_BYTES);
            title.bytes(WORLD_READ - 6, &WORLD_READ_CALL);
            title.bytes(ROUND_REST - 5, &ROUND_REST_CALL);
            for (at, call) in ROUND_WAITS.iter().zip(&ROUND_WAIT_CALLS) {
                title.bytes(at - 5, call);
            }
            title
        }
        fn base(&self) -> usize {
            self.image.as_ptr() as usize
        }
        fn bytes(&mut self, at: usize, bytes: &[u8]) {
            // SAFETY: inside the buffer.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), (self.base() + at) as *mut u8, bytes.len()) };
        }
        fn put(&mut self, at: usize, word: u32) {
            self.bytes(at, &word.to_le_bytes());
        }
        fn float(&self, at: usize) -> f32 {
            // SAFETY: inside the buffer.
            f32::from_bits(unsafe { ((self.base() + at) as *const u32).read_volatile() })
        }
        fn word(&self, at: usize) -> u32 {
            self.float(at).to_bits()
        }
        /// The title's step of the clock at `clock` (+0x2226040); `limited` is its `r9b`.
        fn step(&mut self, clock: usize, passed: f32, scale: f32, limited: bool) -> f32 {
            // SAFETY: inside the buffer.
            let two = unsafe { ((self.base() + TWO_LEASTS) as *const u8).read_volatile() } != 0;
            let step = if limited {
                rule(passed, scale, two, self.float(LEAST0), self.float(LEAST1))
            } else {
                scale * passed
            };
            let ms = self.float(clock + CARRIED).mul_add(0.001, step) * 1000.0;
            self.put(clock + CARRIED, (ms - ms.trunc()).to_bits());
            self.put(clock + STEP, step.to_bits());
            self.put(clock + STEP_MS, (step * 1000.0) as i32 as u32);
            self.put(clock + STEPS_A_SECOND, (1.0 / step).to_bits());
            let [count, frames] = [0, 4].map(|at| self.word(clock + at));
            self.put(clock + 8, count);
            self.put(clock, count.wrapping_add(ms as i32 as u32));
            self.put(clock + 4, frames.wrapping_add(1));
            step
        }
        /// One frame of the title that began `passed` after the last, as +0x22264d0 goes about it: the steps of
        /// a clock of the world's scale and of one that has none, both with the limit.
        fn frame(&mut self, passed: Duration, longest_ms: u32) -> [f32; 2] {
            self.frame_of(passed, longest_ms, false)
        }
        fn frame_of(&mut self, passed: Duration, longest_ms: u32, paused: bool) -> [f32; 2] {
            let last = 77_000_000_000u64;
            self.bytes(LAST, &last.to_le_bytes());
            let now = last + passed.as_nanos() as u64;
            // SAFETY: the stand-in for the image, which this test alone uses.
            let (told, mut cut) = unsafe { frame_read(self.base(), now, longest_ms, &mut self.leasts) };
            let passed = super::passed(told, last, self.float(PER_COUNT));
            let scale = self.float(SCALE);
            let world = self.step(WORLD, passed, scale, true);
            if !paused {
                if let Some(cut) = &mut cut {
                    // SAFETY: as above.
                    unsafe { world_read(self.base(), cut) };
                }
                self.step(WORLD_CLOCK, passed, scale, false);
            }
            self.step(REAL_CLOCK, passed, 1.0, false);
            let plain = self.step(PLAIN, passed, 1.0, true);
            if let Some(cut) = &cut {
                // SAFETY: as above.
                unsafe { settle(self.base(), cut) };
            }
            [world, plain]
        }
    }

    /// Two of the title's clocks that have the limit: of the world's scale, and of none.
    const WORLD: usize = 0xABB_EF40;
    const PLAIN: usize = 0xA95_8380;
    const IMAGE_USED: usize = WORLD + 0x20;

    fn near(got: f32, want: f32) -> bool {
        (got - want).abs() <= want.abs() * 1e-5
    }

    /// The step is the title's own from the first long queue on until few reads have waited for a second.
    #[test]
    fn the_world_steps_as_the_titles_own_while_it_comes_in() {
        let ms = std::time::Duration::from_millis;
        let mut l = Loading::default();
        let steps = [(0, 0), (90, 100), (400, 200), (30, 300), (0, 400), (15, 900), (0, 1000), (0, 1900), (0, 2000), (90, 2100)]
            .map(|(waiting, at)| l.longest(100, 100, waiting, ms(at)));
        assert_eq!(steps, [100, 100, 0, 0, 0, 0, 0, 0, 100, 100]);
        let mut off = Loading::default();
        assert_eq!(off.longest(100, 0, 4000, ms(0)), 100, "off: whatever waits");
    }

    /// Asked for more than the title's code takes as it is, a world that comes in steps by that much: never slower
    /// than it went before there was more. And the few reads of a drive do not hold it once the burst is over.
    #[test]
    fn a_world_at_real_speed_slows_to_100_ms_while_it_comes_in_and_no_longer() {
        let ms = std::time::Duration::from_millis;
        for asked in [101, 150, 200, MOST_STEP_MS] {
            let mut l = Loading::default();
            // A frame each 250 ms: a burst, and then a dozen reads or fewer in every frame.
            let steps: Vec<u32> = [90, 700, 300, 13, 12, 1, 0, 7, 2, 12, 101, 0]
                .into_iter()
                .enumerate()
                .map(|(i, waiting)| l.longest(asked, 100, waiting, ms(i as u64 * 250)))
                .collect();
            let (real, slow) = (asked, MOST_OWN_CODE_MS);
            assert_eq!(steps, [real, slow, slow, slow, slow, slow, slow, slow, real, real, slow, slow]);
        }
        // Up to that, the title's own as before.
        let mut l = Loading::default();
        assert_eq!([l.longest(100, 100, 101, ms(0)), l.longest(67, 100, 101, ms(250))], [0, 0]);
    }

    #[test]
    fn a_long_frame_moves_the_world_by_the_time_it_took() {
        let mut title = Title::new();
        for ms in [67u64, 80, 120, 199, 250, 366, 499] {
            for scale in [1.0f32, 0.9995, 0.5, 0.2, 0.02, 2.0] {
                title.put(SCALE, scale.to_bits());
                for two in [1, 0] {
                    title.bytes(TWO_LEASTS, &[two]);
                    let [world, plain] = title.frame(Duration::from_millis(ms), 500);
                    let real = ms as f32 / 1000.0;
                    assert!(near(world, real * scale), "{ms} ms at {scale}, {two}: {world}");
                    assert!(near(plain, real), "{ms} ms, {two}: {plain}");
                }
            }
        }
    }

    #[test]
    fn a_frame_over_the_longest_step_moves_the_world_by_that() {
        let mut title = Title::new();
        for ms in [251u64, 400, 5_000, 600_000] {
            for scale in [1.0f32, 0.3] {
                title.put(SCALE, scale.to_bits());
                let [world, plain] = title.frame(Duration::from_millis(ms), 250);
                assert!(near(world, 0.25 * scale) && near(plain, 0.25), "{ms} ms at {scale}: {world} {plain}");
            }
        }
    }

    #[test]
    fn other_frames_are_the_titles_own() {
        let mut title = Title::new();
        let own = [title.float(LEAST0), title.float(LEAST1)];
        // Without a longest step asked for, and for frames the title's rule serves as they are.
        for (ms, longest) in [(400u64, 0u32), (10, 400), (40, 400), (66, 400)] {
            let real = ms as f32 / 1000.0;
            let [world, plain] = title.frame(Duration::from_millis(ms), longest);
            let want = if ms == 400 { OWN_LONGEST } else { real.max(1.0 / 30.0) };
            assert!(near(world, want) && near(plain, want), "{ms} ms: {world}");
            assert_eq!([title.float(LEAST0), title.float(LEAST1)], own);
        }
        // A long frame in between leaves nothing behind.
        title.frame(Duration::from_millis(300), 400);
        assert_ne!(title.float(LEAST1), own[1]);
        title.frame(Duration::from_millis(30), 400);
        assert_eq!([title.float(LEAST0), title.float(LEAST1)], own);
        // Nor does switching it off.
        title.frame(Duration::from_millis(300), 400);
        title.frame(Duration::from_millis(300), 0);
        assert_eq!([title.float(LEAST0), title.float(LEAST1)], own);
    }

    #[test]
    fn a_least_step_the_title_sets_meanwhile_is_kept() {
        let mut title = Title::new();
        title.frame(Duration::from_millis(300), 400);
        // The settings are applied: a frame limit of 60 in place of 30.
        title.put(LEAST1, (1.0f32 / 60.0).to_bits());
        title.frame(Duration::from_millis(300), 400);
        title.frame(Duration::from_millis(20), 400);
        assert_eq!(title.float(LEAST1), 1.0 / 60.0);
        assert_eq!(title.float(LEAST0).to_bits(), 0x39ae_c33e);
    }

    #[test]
    fn a_world_that_stands_still_keeps_the_titles_least_step() {
        let mut title = Title::new();
        title.put(SCALE, 0);
        let own = title.float(LEAST0);
        let [world, plain] = title.frame(Duration::from_millis(300), 400);
        assert_eq!(world, own);
        assert!(near(plain, 0.3));
    }

    #[test]
    fn numbers_that_are_none_leave_the_rule_alone() {
        assert_eq!(step(5_000_000_000, 0, NS, 1.0, 0.4), Step::Own);
        assert_eq!(step(1, 5_000_000_000, NS, 1.0, 0.4), Step::Own);
        for per in [0.0, -1.0, f32::NAN] {
            assert_eq!(step(6_000_000_000, 5_000_000_000, per, 1.0, 0.4), Step::Own);
        }
        for scale in [f32::NAN, f32::INFINITY, -1.0] {
            assert_eq!(step(6_000_000_000, 5_000_000_000, NS, scale, 0.4), Step::Own);
        }
        assert_eq!(step(6_000_000_000, 5_000_000_000, NS, 1.0, 0.05), Step::Own);
    }

    #[test]
    fn the_clocks_of_real_time_keep_it_in_a_frame_that_is_cut() {
        for (scale, most) in [1.0f32, 0.3, 1.5, 0.0].into_iter().flat_map(|s| [(s, MOST_OWN_CODE_MS), (s, MOST_STEP_MS)]) {
            let (mut own, mut cut) = (Title::new(), Title::new());
            for title in [&mut own, &mut cut] {
                title.put(SCALE, scale.to_bits());
            }
            let frames = [400u64, 1500, 90, 30, 100, 101, 399, 5_000, 400, 66, 250, 251, 249, 200, 112];
            for (i, ms) in frames.into_iter().enumerate() {
                // The world is paused now and then: its clock then stands still, and nothing is put by for it.
                let paused = i % 4 == 3 || i == 7;
                let passed = Duration::from_micros(ms * 1000 + 357);
                let alone = own.frame_of(passed, 0, paused);
                let [world, plain] = cut.frame_of(passed, most, paused);
                if ms < 67 {
                    assert_eq!([world, plain], alone, "{ms} ms at {scale}");
                } else {
                    let longest = passed.as_secs_f32().min(most as f32 / 1000.0);
                    assert!(near(plain, longest), "{ms} ms at {scale}: {plain}");
                    assert!(scale == 0.0 || near(world, longest * scale), "{ms} ms at {scale}: {world}");
                }
                for clock in [REAL_CLOCK, WORLD_CLOCK] {
                    for at in [4, STEP, STEP_MS, STEPS_A_SECOND] {
                        assert_eq!(cut.word(clock + at), own.word(clock + at), "{ms} ms at {scale}: +{:#x}", clock + at);
                    }
                    let time = |t: &Title| f64::from(t.word(clock)) + f64::from(t.float(clock + CARRIED));
                    assert!((time(&cut) - time(&own)).abs() < 0.01, "{ms} ms at {scale}: {} {}", time(&cut), time(&own));
                }
            }
            assert_eq!(own.word(REAL_CLOCK), 9153);
        }
    }

    /// Four frames a second, and five: the world goes at the speed of real time with the longest step there is, and
    /// at four tenths of it with the longest the title's code takes as it is.
    #[test]
    fn the_world_keeps_real_time_down_to_four_frames_a_second() {
        for (frame_ms, most, speed) in [(250u64, MOST_STEP_MS, 1.0f32), (200, MOST_STEP_MS, 1.0), (250, MOST_OWN_CODE_MS, 0.4), (300, MOST_STEP_MS, 250.0 / 300.0)] {
            let mut title = Title::new();
            let frames = 40;
            let moved: f32 = (0..frames).map(|_| title.frame(Duration::from_millis(frame_ms), most)[0]).sum();
            let real = (frames * frame_ms) as f32 / 1000.0;
            assert!(near(moved / real, speed), "{frame_ms} ms frames, longest {most}: {}", moved / real);
        }
    }

    /// Over 100 ms only a game library that says so is asked for; whatever is asked for.
    #[test]
    fn a_library_with_the_titles_code_as_it_is_gets_no_step_over_100_ms() {
        assert_eq!(MOST_STEP_MS, 250);
        let unchanged = library_most(None);
        assert_eq!(unchanged, 100);
        for (asked, want) in [(0, 0), (1, 0), (66, 0), (67, 67), (100, 100), (101, 100), (111, 100), (112, 100), (150, 100), (250, 100), (9999, 100)] {
            assert_eq!(granted(asked, unchanged), want, "{asked}");
        }
        let changed = library_most(Some(250));
        for (asked, want) in [(0, 0), (66, 0), (67, 67), (100, 100), (111, 111), (112, 112), (150, 150), (200, 200), (250, 250), (251, 250), (9999, 250)] {
            assert_eq!(granted(asked, changed), want, "{asked}");
        }
        // A library made for less, or for more than there is an answer for, and one whose word is no number of
        // milliseconds.
        assert_eq!(granted(250, library_most(Some(150))), 150);
        assert_eq!(granted(250, library_most(Some(100_000))), 250);
        assert_eq!(granted(250, library_most(Some(0))), 100);
        assert_eq!(granted(250, library_most(Some(1))), 100);
        // The setter goes by the library in use: until one has said otherwise, that is the title's code.
        set_longest_step(250);
        assert_eq!(LONGEST_MS.swap(0, Ordering::Relaxed), 100);
    }

    /// The smoothing's limits go by the step that is there, not by the one that was asked for: 200 with the title's
    /// code as it is are 100, and none where the title's clock is not answered.
    #[test]
    fn what_is_said_of_the_step_is_what_is_in_force() {
        for (asked, said, answered, want) in [
            (200, Some(250), true, 200),
            (200, None, true, 100),
            (200, Some(250), false, 0),
            (60, Some(250), true, 0),
            (0, None, true, 0),
        ] {
            assert_eq!(in_force(answered, granted(asked, library_most(said))), want, "{asked} {said:?} {answered}");
        }
    }

    #[test]
    fn a_clock_that_was_stepped_again_keeps_its_step() {
        let mut title = Title::new();
        title.put(REAL_CLOCK + STEP, 0.03f32.to_bits());
        title.put(WORLD_CLOCK + STEP, 0.1f32.to_bits());
        // SAFETY: the stand-in for the image.
        unsafe { settle(title.base(), &Cut { real: 0.4, told: 0.1, scale: 1.0, world: false }) };
        assert_eq!(title.float(REAL_CLOCK + STEP), 0.03);
        assert_eq!(title.float(WORLD_CLOCK + STEP), 0.1);
    }

    /// The title's smoothing of a point (+0x10301f6): 18 times the step of the way, then no further than 0.75
    /// from the goal. `limited`: the whole way at most, as a changed library has it (`tools/lift-win/step_patch.h`).
    fn smoothed(limited: bool, step: f32, frames: usize) -> f32 {
        let share = if limited { (step * 18.0).min(1.0) } else { step * 18.0 };
        (0..frames).fold(1.0f32, |off, _| (off - off * share).clamp(-0.75, 0.75)).abs()
    }

    #[test]
    fn the_longest_step_leaves_the_titles_fastest_smoothing_at_rest() {
        let after = |step: f32, frames: usize| smoothed(false, step, frames);
        assert!(after(OWN_LONGEST, 40) < 1e-3);
        assert!(after(MOST_OWN_CODE_MS as f32 / 1000.0, 40) < 1e-3);
        // What a longer one would do: it swings from side to side without end.
        for step in [0.15, 0.2, MOST_STEP_MS as f32 / 1000.0, 0.35] {
            assert_eq!(after(step, 1000), 0.75);
        }
    }

    /// A changed library's smoothing is the title's below 1/18 s, bit for bit, and at rest after one frame from
    /// there on: so it is asked for up to 250 ms.
    #[test]
    fn a_changed_librarys_smoothing_rests_at_every_step() {
        for step in [0.01, 1.0 / 30.0, 0.05, 0.055, 1.0 / 18.0] {
            for frames in 1..8 {
                assert_eq!(smoothed(true, step, frames).to_bits(), smoothed(false, step, frames).to_bits(), "{step}");
            }
        }
        for ms in (56..=MOST_STEP_MS).chain([1000]) {
            assert_eq!(smoothed(true, ms as f32 / 1000.0, 1), 0.0, "{ms}");
        }
        assert_eq!(granted(MOST_STEP_MS, library_most(Some(MOST_STEP_MS))), MOST_STEP_MS);
    }

    /// The rests the sound thread takes, and how long they were, with somebody waiting from `wanted` on.
    fn rests(own: u32, round: u32, spent: u32, wanted: u32) -> (Vec<u32>, u32) {
        let now = std::cell::Cell::new(spent);
        let mut taken = Vec::new();
        rest(own, round, || Duration::from_millis(u64::from(now.get())), || now.get() >= wanted, |ms| {
            taken.push(ms);
            now.set(now.get() + ms);
        });
        (taken, now.get() - spent)
    }

    #[test]
    fn the_sound_rests_until_its_next_round_is_due() {
        let never = u32::MAX;
        // Its own rounds are 15 ms: it asks for what is left of them.
        assert_eq!(rests(9, 50, 6, never), (vec![9, 10, 10, 10, 5], 44));
        assert_eq!(rests(0, 50, 35, never), (vec![0, 10, 5], 15));
        // A round that took longer than that is followed by the next at once, as the title's are.
        assert_eq!(rests(0, 50, 70, never), (vec![0], 0));
        // Never a shorter rest than the title's.
        assert_eq!(rests(15, 16, 5, never), (vec![15], 15));
        // A clock that stands still ends it too.
        let mut taken = 0;
        rest(0, 100, || Duration::ZERO, || false, |_| taken += 1);
        assert_eq!(taken, 101);
    }

    #[test]
    fn whoever_waits_for_a_round_waits_no_longer_than_for_the_titles_own() {
        for round in [30, 50, MOST_ROUND_MS] {
            for spent in [0, 6, 14] {
                let own = OWN_ROUND_MS - spent;
                // Already waiting: the title's own rest. During the rest: one piece more at most.
                assert_eq!(rests(own, round, spent, 0), (vec![own], own));
                for wanted in 0..round {
                    let (_, took) = rests(own, round, spent, wanted);
                    assert!(spent + took <= OWN_ROUND_MS.max(wanted + REST_PIECE_MS), "{round} {spent} {wanted}: {took}");
                }
            }
        }
    }

    #[test]
    fn the_switches_are_milliseconds_or_the_titles_own() {
        for own in [None, Some(""), Some("title"), Some(" off "), Some("0")] {
            assert_eq!(parse("X", own, 1000), Ok(0), "{own:?}");
        }
        assert_eq!(parse("X", Some(" 250 "), 1000), Ok(250));
        for bad in ["1001", "-1", "0.2", "fast"] {
            assert!(parse("X", Some(bad), 1000).is_err(), "{bad}");
        }
        // The world's step: 1 to 250.
        for ms in [1, 67, 100, 111, 112, 200, 250] {
            assert_eq!(parse("X", Some(&ms.to_string()), MOST_STEP_MS), Ok(ms));
        }
        assert!(parse("X", Some("251"), MOST_STEP_MS).is_err());
    }

    #[test]
    fn only_the_known_build_is_touched() {
        let mut title = Title::new();
        // SAFETY: the stand-in for the image, of that length.
        unsafe {
            assert!(known_code(title.base(), IMAGE_LEAST));
            assert!(!known_code(title.base(), IMAGE_LEAST - 1));
        }
        for at in [FRAME_READ, WORLD_READ, ROUND_REST, ROUND_WAITS[0], ROUND_WAITS[1]] {
            let was = title.word(at - 4);
            title.bytes(at - 1, &[0x11]);
            // SAFETY: as above.
            assert!(!unsafe { known_code(title.base(), IMAGE_LEAST) }, "+{at:#x}");
            title.put(at - 4, was);
        }
        // SAFETY: as above.
        assert!(unsafe { known_code(title.base(), IMAGE_LEAST) });
    }

    #[test]
    fn an_import_is_found_by_its_name_when_it_is_there_once() {
        let entry = |name: &str, iat_slot_rva| baremetal_pe::ImportEntry {
            symbol: baremetal_pe::ImportSymbol::Name { hint: 0, name: name.to_owned() },
            iat_slot_rva,
        };
        let module = |dll: &str, entries| baremetal_pe::ImportModule { dll: dll.to_owned(), entries };
        let modules = [module("a.dll", vec![entry("Sleep", 8), entry("Twice", 16)]), module("b.dll", vec![entry("Twice", 24)])];
        assert_eq!(slot(&modules, "Sleep"), Some(8));
        assert_eq!(slot(&modules, "Twice"), None);
        assert_eq!(slot(&modules, "None"), None);
    }

    /// The same frames through the title's own code, on a Windows PC with the executable at hand:
    /// `TITLE_EXE=<path> cargo test --lib -p baremetal-hle the_titles_own_code -- --ignored`.
    #[cfg(all(windows, target_arch = "x86_64"))]
    mod own_code {
        use super::*;
        use std::cell::RefCell;

        const FRAME: usize = 0x222_64D0;
        /// The import slot of `QueryPerformanceCounter`.
        const COUNTER: usize = 0x679_3550;
        /// What the function calls besides the rule: the lock and the unlock of its table of pauses, and what
        /// follows the reading it keeps. They need threads of the title, and the clocks do not need them.
        const LEFT_OUT: [usize; 3] = [0x4B40, 0x4D9_DAB0, 0x48_EB80];
        /// The byte that pauses the world.
        const PAUSED: usize = 0xABB_E2E0;
        const LIMITED: [(usize, bool); 7] = [
            (0xAB5_D010, true),
            (0xABB_EF40, true),
            (0xA94_3768, false),
            (0x856_C6B4, true),
            (0xA95_8358, false),
            (0xA95_8380, false),
            (0xAB7_3138, false),
        ];

        unsafe extern "system" {
            fn VirtualAlloc(at: *mut u8, size: usize, kind: u32, protect: u32) -> *mut u8;
        }

        /// What the host answers the next reading with, and what it keeps between them.
        struct Host {
            base: usize,
            now: u64,
            longest: u32,
            leasts: Leasts,
            cut: Option<Cut>,
        }
        thread_local! {
            static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
        }

        extern "system" fn counter(out: *mut u64, caller: usize) -> i32 {
            HOST.with_borrow_mut(|host| {
                let host = host.as_mut().unwrap();
                let mut now = host.now;
                match caller - host.base {
                    // SAFETY: the mapped image, on the only thread that uses it.
                    FRAME_READ => (now, host.cut) = unsafe { frame_read(host.base, now, host.longest, &mut host.leasts) },
                    KEPT_READ => {}
                    WORLD_READ => {
                        if let Some(cut) = &mut host.cut {
                            // SAFETY: as above.
                            unsafe { world_read(host.base, cut) };
                        }
                    }
                    other => panic!("a reading at +{other:#x}"),
                }
                // SAFETY: the title's pointer.
                unsafe { out.write(now) };
            });
            1
        }

        /// The executable, mapped where there is room, with its clocks as the title sets them up.
        fn map(file: &[u8]) -> usize {
            let u16_at = |at: usize| usize::from(u16::from_le_bytes(file[at..at + 2].try_into().unwrap()));
            let u32_at = |at: usize| u32::from_le_bytes(file[at..at + 4].try_into().unwrap()) as usize;
            let pe = u32_at(0x3c);
            let size = u32_at(pe + 24 + 56);
            // SAFETY: new memory, committed and for everything, never given back.
            let base = unsafe { VirtualAlloc(std::ptr::null_mut(), size + 4096, 0x3000, 0x40) } as usize;
            assert_ne!(base, 0);
            let copy = |at: usize, bytes: &[u8]| {
                assert!(at + bytes.len() <= size + 4096);
                // SAFETY: inside the new memory.
                unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), (base + at) as *mut u8, bytes.len()) };
            };
            for section in 0..u16_at(pe + 6) {
                let header = pe + 24 + u16_at(pe + 20) + 40 * section;
                let [room, at, held, from] = [8, 12, 16, 20].map(|o| u32_at(header + o));
                copy(at, &file[from..from + held.min(room)]);
            }
            // SAFETY: the memory just mapped.
            assert!(unsafe { known_code(base, size) });
            for at in LEFT_OUT {
                copy(at, &[0xc3]);
            }
            // `mov rdx, [rsp]`, `mov rax, counter`, `jmp rax`: the reading, with the place it returns to.
            let mut ask = vec![0x48, 0x8b, 0x14, 0x24, 0x48, 0xb8];
            ask.extend((counter as *const () as u64).to_le_bytes());
            ask.extend([0xff, 0xe0]);
            copy(size, &ask);
            copy(COUNTER, &((base + size) as u64).to_le_bytes());
            copy(TWO_LEASTS, &[1]);
            for (at, value) in [(LEAST0, f32::from_bits(0x39ae_c33e)), (LEAST1, 1.0 / 30.0), (PER_COUNT, NS)] {
                copy(at, &value.to_le_bytes());
            }
            base
        }

        #[test]
        #[ignore = "needs the title's executable: TITLE_EXE"]
        fn the_titles_own_code_keeps_its_clocks_right() {
            let file = std::fs::read(std::env::var_os("TITLE_EXE").expect("TITLE_EXE names the executable")).unwrap();
            let images = [map(&file), map(&file)];
            let float = |base: usize, at: usize| f32::from_bits(unsafe { word(base, at) }.load(Ordering::Relaxed));
            let count = |base: usize, at: usize| unsafe { word(base, at) }.load(Ordering::Relaxed);
            let mut last = 77_000_000_000u64;
            for base in images {
                // SAFETY: the mapped image.
                unsafe { ((base + LAST) as *mut u64).write(last) };
            }
            let mut leasts = [Leasts::default(), Leasts::default()];
            let mut cuts = 0;
            for i in 0..800usize {
                let ms = [400u64, 1500, 90, 30, 100, 101, 399, 5_000, 400, 66, 16, 250, 251, 200, 112, 249][i % 16];
                let scale = [1.0f32, 0.3, 1.5, 0.0][i / 16 % 4];
                let paused = i % 7 == 3;
                // The longest step: the title's code as it is, then all there is an answer for.
                let most = if i < 400 { MOST_OWN_CODE_MS } else { MOST_STEP_MS };
                last += ms * 1_000_000 + 357_000;
                for (base, longest, leasts) in
                    images.into_iter().zip([0, most]).zip(&mut leasts).map(|((b, l), s)| (b, l, s))
                {
                    // The scale is the least of six the title keeps (+0x6dd88f0).
                    for at in 0..7 {
                        unsafe { word(base, 0x6DD_88F0 + 4 * at) }.store(scale.to_bits(), Ordering::Relaxed);
                    }
                    // SAFETY: the mapped image.
                    unsafe { ((base + PAUSED) as *mut u8).write(u8::from(paused)) };
                    let host = Host { base, now: last, longest, leasts: std::mem::take(leasts), cut: None };
                    HOST.set(Some(host));
                    // SAFETY: the title's function takes nothing; what it calls is there or left out.
                    unsafe { std::mem::transmute::<usize, extern "system" fn()>(base + FRAME)() };
                    let host = HOST.take().unwrap();
                    *leasts = host.leasts;
                    if let Some(cut) = &host.cut {
                        cuts += 1;
                        // SAFETY: the mapped image.
                        unsafe { settle(base, cut) };
                    }
                }
                let what = format!("frame {i}: {ms} ms at {scale}, paused {paused}");
                let [own, cut] = images;
                let real = (ms * 1000 + 357) as f32 / 1e6;
                for clock in [REAL_CLOCK, WORLD_CLOCK] {
                    for at in [4, STEP, STEP_MS, STEPS_A_SECOND] {
                        assert_eq!(count(cut, clock + at), count(own, clock + at), "{what}: +{:#x}", clock + at);
                    }
                    let time = |base| f64::from(count(base, clock)) + f64::from(float(base, clock + CARRIED));
                    assert!((time(cut) - time(own)).abs() < 0.1, "{what}: {} {}", time(cut), time(own));
                }
                if !paused {
                    for (clock, scaled) in LIMITED {
                        let scale = if scaled { scale } else { 1.0 };
                        let (own, cut) = (float(own, clock + STEP), float(cut, clock + STEP));
                        if real < OWN_LONGEST {
                            assert_eq!(cut, own, "{what}: +{clock:#x}");
                        } else if scale > 0.0 {
                            assert!(near(cut, real.min(most as f32 / 1000.0) * scale), "{what}: +{clock:#x} {cut}");
                            assert!(near(own, OWN_LONGEST * scale.min(1.0)), "{what}: +{clock:#x} {own}");
                        }
                    }
                }
                // The time the title keeps is the true one.
                assert_eq!(unsafe { ((cut + LAST) as *const u64).read() }, last);
            }
            assert!(cuts > 300, "{cuts}");
        }
    }
}
