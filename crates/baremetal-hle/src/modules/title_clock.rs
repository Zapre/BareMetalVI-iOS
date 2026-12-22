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
//! # The rounds of the sound
//!
//! The title's sound thread (+0x25a56f0) works out all its sounds again and again: where each is heard, how
//! loud, through which effects. After each round it sleeps what is left of 15 ms (+0x25a5957). That is up to
//! 66 rounds a second, on every worker the sound has, while the world they follow moves with the frames.
//! Here the rounds start that many milliseconds apart instead. A round takes the time that passed from the
//! mixer's own count of samples, whatever it is; the mixer runs by itself and keeps playing.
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
/// The longest step there is an answer for: a frame of a second is no frame rate but a stop.
const MOST_STEP_MS: u32 = 1000;

/// The place the sound thread's rest returns to, after its `call` of the title's `Sleep`.
const ROUND_REST: usize = 0x25A_595C;
const ROUND_REST_CALL: [u8; 5] = [0xe8, 0x44, 0x93, 0x38, 0xfe];
/// How far apart the title starts its rounds of sound.
const OWN_ROUND_MS: u32 = 15;
/// The longest a round may take: beyond it a new sound is heard late.
const MOST_ROUND_MS: u32 = 200;

/// The least image these offsets fit in.
const IMAGE_LEAST: usize = PER_COUNT + 4;

/// What is asked for now, in milliseconds; 0 for the title's own.
static LONGEST_MS: AtomicU32 = AtomicU32::new(0);
static ROUND_MS: AtomicU32 = AtomicU32::new(0);

/// The longest step of the world in one frame, from now on: `ms` milliseconds, 0 for the title's own 66.7.
pub fn set_longest_step(ms: u32) {
    LONGEST_MS.store(if ms <= 66 { 0 } else { ms.min(MOST_STEP_MS) }, Ordering::Relaxed);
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

/// The step of a frame that began at count `now`, `last` being the title's last: over 1/15 s and up to
/// `longest` seconds it is the time that passed, and beyond `longest`.
fn step(now: u64, last: u64, per_count: f32, scale: f32, longest: f32) -> Step {
    // As the title works it out: the counts as a signed number, in single precision.
    let passed = |now: u64| now.wrapping_sub(last) as i64 as f32 * per_count;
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

/// How long the sound thread rests: `own` milliseconds as the title asks, or as long as it takes for its
/// next round to start `round` after its last one did, `spent` ago.
fn rest(own: u32, round: u32, spent: std::time::Duration) -> std::time::Duration {
    let own = std::time::Duration::from_millis(u64::from(own));
    std::time::Duration::from_millis(u64::from(round)).saturating_sub(spent).max(own)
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
        && is(ROUND_REST - ROUND_REST_CALL.len(), &ROUND_REST_CALL)
}

/// The answer to the frame's reading of the time, with the title's least steps set for it.
///
/// # Safety
/// `base` is the mapped image of the known build, and the caller is its main thread in the frame's reading.
unsafe fn frame_read(base: usize, now: u64, longest_ms: u32, leasts: &mut Leasts) -> u64 {
    // SAFETY: words of the image's data, aligned, that the title reads and writes with single instructions.
    let word = |at: usize| unsafe { AtomicU32::from_ptr((base + at) as *mut u32) };
    let float = |at: usize| f32::from_bits(word(at).load(Ordering::Relaxed));
    let there = [LEAST0, LEAST1].map(|at| word(at).load(Ordering::Relaxed));
    let own = leasts.own(there);
    let step = if longest_ms == 0 {
        Step::Own
    } else {
        // SAFETY: as above.
        let last = unsafe { ((base + LAST) as *const u64).read_volatile() };
        step(now, last, float(PER_COUNT), float(SCALE), longest_ms as f32 / 1000.0)
    };
    let (now, want) = match step {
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
    now
}

#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
mod imports {
    use super::*;
    use baremetal_rt::Cpu;
    use baremetal_rt::reg::{RAX, RCX, RSP};
    use std::sync::atomic::{AtomicU64, AtomicUsize};
    use std::sync::{Mutex, PoisonError};
    use std::time::Instant;

    /// The image, and the two places in it (0 while nothing is watched).
    static BASE: AtomicUsize = AtomicUsize::new(0);
    static FRAME: AtomicU64 = AtomicU64::new(0);
    static ROUND: AtomicU64 = AtomicU64::new(0);
    static LEASTS: Mutex<Leasts> = Mutex::new(Leasts { own: [0; 2], written: None });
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
        // SAFETY: the Cpu of the call, handed to us by the runtime.
        let cpu = unsafe { &mut *cpu };
        let mut now = baremetal_gpu::clock::counter();
        // SAFETY: the Cpu of this call.
        if unsafe { caller(cpu) } == FRAME.load(Ordering::Relaxed) {
            let mut leasts = LEASTS.lock().unwrap_or_else(PoisonError::into_inner);
            // SAFETY: the frame's reading, in the image of the known build (checked before the import was ours).
            now = unsafe { frame_read(BASE.load(Ordering::Relaxed), now, LONGEST_MS.load(Ordering::Relaxed), &mut leasts) };
            drop(leasts);
            // (the one place the host knows for a frame's start on the title's main thread)
            crate::modules::offline_objects::frame();
        }
        // SAFETY: the title passes a valid pointer.
        unsafe { (cpu.r[RCX] as *mut u64).write_unaligned(now) };
        cpu.r[RAX] = 1;
    }

    /// The executable's `Sleep`.
    unsafe extern "C" fn sleep(cpu: *mut Cpu) {
        // SAFETY: the Cpu of the call, handed to us by the runtime.
        let cpu = unsafe { &*cpu };
        let ms = cpu.r[RCX] as u32;
        let round = ROUND_MS.load(Ordering::Relaxed);
        // SAFETY: the Cpu of this call.
        if round == 0 || unsafe { caller(cpu) } != ROUND.load(Ordering::Relaxed) {
            return crate::host_posix::Sleep(ms);
        }
        let mut rested = RESTED.lock().unwrap_or_else(PoisonError::into_inner);
        let spent = rested.map_or(std::time::Duration::ZERO, |last| last.elapsed());
        let rest = rest(ms, round, spent);
        crate::host_posix::Sleep(rest.as_millis().min(u128::from(MOST_ROUND_MS)) as u32);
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
        use baremetal_core::switches::{SOUND_ROUND_MS, WORLD_STEP_MS};
        set_longest_step(read("BAREMETAL_WORLD_STEP_MS", WORLD_STEP_MS.var().ok(), MOST_STEP_MS));
        set_sound_round(read("BAREMETAL_SOUND_ROUND_MS", SOUND_ROUND_MS.var().ok(), MOST_ROUND_MS));
        let base = image.base();
        // SAFETY: the mapped image, readable for its length.
        if !unsafe { known_code(base, image.len()) } {
            tracing::warn!("title clock: the world's step and the rounds of the sound stay the title's: its code is not the one expected (another build?)");
            return;
        }
        BASE.store(base, Ordering::Relaxed);
        FRAME.store((base + FRAME_READ) as u64, Ordering::Relaxed);
        ROUND.store((base + ROUND_REST) as u64, Ordering::Relaxed);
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
        let own = |ms: u32| if ms == 0 { "the title's own".to_owned() } else { format!("{ms} ms") };
        tracing::info!(
            "title clock: the world's longest step in a frame is {}, the sound's rounds are {} apart (the executable's {} are watched; BAREMETAL_WORLD_STEP_MS, BAREMETAL_SOUND_ROUND_MS)",
            own(LONGEST_MS.load(Ordering::Relaxed)),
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
            let mut title = Title { image: vec![0; IMAGE_LEAST / 8 + 1], leasts: Leasts::default() };
            title.put(LEAST0, 0x39ae_c33e_u32);
            title.put(LEAST1, (1.0f32 / 30.0).to_bits());
            title.put(PER_COUNT, NS.to_bits());
            title.put(SCALE, 1f32.to_bits());
            title.bytes(TWO_LEASTS, &[1]);
            title.bytes(FRAME_READ - 2, &FRAME_READ_CALL);
            title.bytes(RULE, &RULE_BYTES);
            title.bytes(ROUND_REST - 5, &ROUND_REST_CALL);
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
        /// One frame of the title that began `passed` after the last: the steps of a clock of the world's
        /// scale and of one that has none.
        fn frame(&mut self, passed: Duration, longest_ms: u32) -> [f32; 2] {
            let last = 77_000_000_000u64;
            self.bytes(LAST, &last.to_le_bytes());
            let now = last + passed.as_nanos() as u64;
            // SAFETY: the stand-in for the image, which this test alone uses.
            let told = unsafe { frame_read(self.base(), now, longest_ms, &mut self.leasts) };
            let passed = told.wrapping_sub(last) as i64 as f32 * self.float(PER_COUNT);
            // SAFETY: inside the buffer.
            let two = unsafe { ((self.base() + TWO_LEASTS) as *const u8).read_volatile() } != 0;
            [self.float(SCALE), 1.0].map(|scale| rule(passed, scale, two, self.float(LEAST0), self.float(LEAST1)))
        }
    }

    fn near(got: f32, want: f32) -> bool {
        (got - want).abs() <= want.abs() * 1e-5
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
    fn the_sound_rests_until_its_next_round_is_due() {
        let ms = Duration::from_millis;
        // Its own rounds are 15 ms: it asks for what is left of them.
        assert_eq!(rest(9, 50, ms(6)), ms(44));
        assert_eq!(rest(0, 50, ms(35)), ms(15));
        // A round that took longer than that is followed by the next at once, as the title's are.
        assert_eq!(rest(0, 50, ms(70)), ms(0));
        // Never a shorter rest than the title's.
        assert_eq!(rest(15, 16, ms(5)), ms(15));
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
    }

    #[test]
    fn only_the_known_build_is_touched() {
        let mut title = Title::new();
        // SAFETY: the stand-in for the image, of that length.
        unsafe {
            assert!(known_code(title.base(), IMAGE_LEAST));
            assert!(!known_code(title.base(), IMAGE_LEAST - 1));
        }
        title.bytes(ROUND_REST - 1, &[0xff]);
        // SAFETY: as above.
        assert!(!unsafe { known_code(title.base(), IMAGE_LEAST) });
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
}
