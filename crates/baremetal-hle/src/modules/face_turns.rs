//! The title's face networks, evaluated in turns (`BAREMETAL_FACE_TURNS`).
//!
//! What the title does (its executable, version 1.0.2.1, image offsets). The fine shape of a face comes
//! from a network the GPU runs once a frame for each character near enough: about 150 dispatches each, some
//! 570 a frame in a room with a few people. An animation job starts one evaluation (+0x6e9390): it prepares
//! and uploads the inputs, tells the face where in the read-back buffer its last result lies, puts the
//! evaluation in one of two lists of 0x400 and keeps a ticket for it, the evaluations handed over so far
//! plus its place in the list (+0x6e9820). Once a frame the lists change places, and the number of
//! evaluations handed over (+0x9930328) goes up by the length of the one the GPU gets now (+0x5590b70). An
//! evaluation whose ticket is less than 0x400 ahead of that number is still under way (+0x6e96d0), and the
//! job then ends at its start: no inputs, no upload, no dispatches. The face goes on reading its last
//! result, whose address and offset it was given and keeps (+0x5238400).
//!
//! Here that number is put 0x200 lower in the frames that are to go without, so that the evaluations of the
//! last frames look as if they were still under way, and put up again by as much afterwards. It is the
//! title's own way past a result that is late, so nothing of the title has to know. A face without an
//! evaluation, or without one for a long time, is not held up: its ticket is far from the number either way.
//! Nothing waits for a ticket (+0x6e96d0 has one caller), and tickets and number are only compared with
//! each other, so a turn leaves nothing behind.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// The test for an evaluation under way, whole, and the instruction that raises the number when the lists
/// change places: both name the number's place, and the first its limit (compared before anything is
/// changed: another build of the title is left alone).
const UNDER_WAY: (usize, [u8; 18]) = (
    0x6E_96D0,
    [0x8b, 0x05, 0x52, 0x6c, 0x24, 0x09, 0x29, 0xc1, 0x81, 0xf9, 0x00, 0x04, 0x00, 0x00, 0x0f, 0x92, 0xc0, 0xc3],
);
const RAISED: (usize, [u8; 7]) = (0x559_0BAB, [0xf0, 0x01, 0x15, 0x76, 0xf7, 0x39, 0x04]);
/// The number of evaluations handed over so far, four bytes.
const HANDED_OVER: usize = 0x993_0328;
/// A ticket less than this ahead of the number is of an evaluation under way.
const AHEAD: u32 = 0x400;
/// How much lower the number is in a frame that goes without: half of it, so that tickets of the last
/// frames and those given meanwhile both fall inside.
const LOWER: u32 = AHEAD / 2;
/// The most frames in a turn.
const LONGEST: u32 = 16;

/// The turn `BAREMETAL_FACE_TURNS` asks for, `<run>/<of>`: the evaluations run in the first `run` of every
/// `of` frames. `1/1` runs them all and leaves the turn to be changed later (`LIVE`).
pub fn parse(raw: Option<&str>) -> Result<Option<(u32, u32)>, String> {
    let Some(raw) = raw.map(str::trim).filter(|r| !matches!(*r, "" | "0" | "off")) else {
        return Ok(None);
    };
    raw.split_once('/')
        .and_then(|(run, of)| Some((run.trim().parse().ok()?, of.trim().parse().ok()?)))
        .filter(|&(run, of): &(u32, u32)| 1 <= run && run <= of && of <= LONGEST)
        .map(Some)
        .ok_or_else(|| {
            format!("BAREMETAL_FACE_TURNS={raw}: expected <run>/<of> with 1 <= run <= of <= {LONGEST}, as 1/2; the face networks run in every frame")
        })
}

/// The turn as it is now, `run | of << 16`, read at each present: a word a tool can change while the title
/// runs, whose address the start line gives.
#[cfg(target_vendor = "apple")]
static LIVE: AtomicU32 = AtomicU32::new(0);

/// Whether the evaluations run in the frame after present `frame`.
fn runs(frame: u64, turn: u32) -> bool {
    let (run, of) = (u64::from(turn & 0xFFFF), u64::from(turn >> 16));
    of == 0 || frame % of < run
}

/// Puts the number of evaluations handed over down for a frame that goes without, up again for one that
/// runs them; `down` says which it is. Not before the first [`AHEAD`] evaluations: the ticket of a face
/// that never had one is all ones, which a number put below zero would come close to.
fn take(number: &AtomicU32, down: &AtomicBool, runs: bool) {
    if runs {
        if down.swap(false, Ordering::Relaxed) {
            number.fetch_add(LOWER, Ordering::SeqCst);
        }
    } else if number.load(Ordering::Relaxed) >= AHEAD && !down.swap(true, Ordering::Relaxed) {
        number.fetch_sub(LOWER, Ordering::SeqCst);
    }
}

/// The title's number of evaluations handed over, if its image is the build these offsets are of.
#[cfg(target_vendor = "apple")]
fn number() -> Option<&'static AtomicU32> {
    let base = crate::runtime::main_image()?;
    let inside = |at: usize| baremetal_loader::native::seh::unwind::image_base_of(base + at) == Some(base);
    // SAFETY: inside the mapped image (asked of the loader's tables), whose code bytes are only read.
    let same = |at: usize, bytes: &[u8]| unsafe { std::slice::from_raw_parts((base + at) as *const u8, bytes.len()) } == bytes;
    let known = inside(UNDER_WAY.0) && inside(RAISED.0) && inside(HANDED_OVER + 3);
    (known && same(UNDER_WAY.0, &UNDER_WAY.1) && same(RAISED.0, &RAISED.1)).then(|| {
        // SAFETY: an aligned word of the image, which stays mapped; the title changes it with locked
        // instructions, which the lift makes atomic operations.
        unsafe { AtomicU32::from_ptr((base + HANDED_OVER) as *mut u32) }
    })
}

/// Called with each present's number: the frame that starts has its turn or not.
#[cfg(target_vendor = "apple")]
fn presented(frame: u64) {
    static NUMBER: std::sync::OnceLock<Option<&'static AtomicU32>> = std::sync::OnceLock::new();
    static DOWN: AtomicBool = AtomicBool::new(false);
    if let Some(number) = NUMBER.get_or_init(number) {
        take(number, &DOWN, runs(frame, LIVE.load(Ordering::Relaxed)));
    }
}

/// Has the face networks take turns if `BAREMETAL_FACE_TURNS` asks for it. Call it once the title's image
/// is mapped, before its code runs.
#[cfg(target_vendor = "apple")]
pub(crate) fn start() {
    let raw = baremetal_core::switches::FACE_TURNS.var().ok();
    let (run, of) = match parse(raw.as_deref()) {
        Ok(None) => return,
        Ok(Some(turn)) => turn,
        Err(why) => return tracing::warn!("{why}"),
    };
    if number().is_none() {
        tracing::warn!("face networks: they run in every frame, the title's code at +{:#x} is not the one expected (another build?)", UNDER_WAY.0);
        return;
    }
    LIVE.store(run | of << 16, Ordering::Relaxed);
    baremetal_gpu::native::set_present_hook(presented);
    tracing::info!(
        live = format_args!("{:#x}", LIVE.as_ptr() as usize),
        "face networks: evaluated in {run} of every {of} frames, faces keep their last shape in between (BAREMETAL_FACE_TURNS; live: run | of << 16, read at each present)"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The title's side as the module docs have it: tickets, two lists and the number handed over.
    struct Title {
        number: AtomicU32,
        down: AtomicBool,
        lists: [u32; 2],
        at: usize,
        tickets: Vec<u32>,
        /// Evaluations started, by face.
        started: Vec<u32>,
    }

    impl Title {
        fn new(faces: usize, number: u32) -> Title {
            Title { number: AtomicU32::new(number), down: AtomicBool::new(false), lists: [0; 2], at: 0, tickets: vec![u32::MAX; faces], started: vec![0; faces] }
        }

        /// The animation job of one face (+0x6e9390).
        fn job(&mut self, face: usize) {
            let number = self.number.load(Ordering::SeqCst);
            if self.tickets[face].wrapping_sub(number) < AHEAD {
                return;
            }
            self.tickets[face] = number.wrapping_add(self.lists[self.at]);
            self.lists[self.at] += 1;
            assert!(self.lists[self.at] <= AHEAD, "the title's list holds no more");
            self.started[face] += 1;
        }

        /// The lists change places (+0x5590b70).
        fn swap(&mut self) {
            self.number.fetch_add(self.lists[self.at], Ordering::SeqCst);
            self.at ^= 1;
            self.lists[self.at] = 0;
        }

        /// One frame: every face's job, with a present after `before` of them, and the swap.
        fn frame(&mut self, frame: u64, turn: u32, before: usize) {
            for face in 0..self.tickets.len() {
                if face == before {
                    self.present(frame, turn);
                }
                self.job(face);
            }
            if before >= self.tickets.len() {
                self.present(frame, turn);
            }
            self.swap();
        }

        fn present(&mut self, frame: u64, turn: u32) {
            take(&self.number, &self.down, runs(frame, turn));
        }
    }

    const fn turn(run: u32, of: u32) -> u32 {
        run | of << 16
    }

    #[test]
    fn each_face_is_evaluated_in_its_turns_only() {
        for (run, of) in [(1, 1), (1, 2), (1, 3), (2, 3), (3, 7)] {
            for faces in [1, 5, 170] {
                // The present falls before, between and after the frame's jobs.
                for before in [0, faces / 2, faces] {
                    let mut title = Title::new(faces, 5000);
                    // The first evaluations are never held up, so they are not counted.
                    title.frame(0, turn(1, 1), 0);
                    title.started.fill(0);
                    let frames = u64::from(of) * 40;
                    for frame in 1..=frames {
                        title.frame(frame, turn(run, of), before);
                    }
                    for (face, &started) in title.started.iter().enumerate() {
                        assert_eq!(started, run * 40, "face {face} of {faces}, {run}/{of}, present after {before} jobs");
                    }
                }
            }
        }
    }

    #[test]
    fn a_new_face_is_evaluated_at_once_and_in_every_frame_that_goes_without() {
        let mut title = Title::new(3, 5000);
        title.frame(0, turn(1, 2), 0);
        assert_eq!(title.started, [1, 1, 1]);
        // Frame 1 goes without: the three keep their results, a fourth face that appears does not wait.
        title.tickets.push(u32::MAX);
        title.started.push(0);
        title.frame(1, turn(1, 2), 0);
        assert_eq!(title.started, [1, 1, 1, 1]);
        title.frame(2, turn(1, 2), 0);
        assert_eq!(title.started, [2, 2, 2, 2]);
    }

    #[test]
    fn a_turn_leaves_the_titles_number_as_it_would_have_been() {
        let mut title = Title::new(4, 5000);
        for frame in 0..9 {
            title.frame(frame, turn(1, 3), 0);
        }
        assert!(title.down.load(Ordering::Relaxed));
        assert_eq!(title.number.load(Ordering::Relaxed), 5000 + 4 * 3 - LOWER);
        // Changed while the title runs: every frame has its evaluations again.
        for frame in 9..12 {
            title.frame(frame, turn(1, 1), 0);
        }
        assert_eq!(title.number.load(Ordering::Relaxed), 5000 + 4 * 6);
        assert_eq!(title.started, [6; 4]);
        // And with no turn at all.
        title.frame(12, 0, 0);
        assert_eq!(title.started, [7; 4]);
    }

    #[test]
    fn nothing_is_held_up_before_the_number_is_large_enough_nor_where_it_wraps() {
        // At the start a face that never had an evaluation must not look as if it had one under way.
        let mut title = Title::new(2, 0);
        for frame in 0..100 {
            title.frame(frame, turn(1, 2), 0);
        }
        assert_eq!(title.started, [100; 2]);
        assert!(!title.down.load(Ordering::Relaxed));
        // Around the largest number tickets and number wrap together.
        let mut title = Title::new(2, u32::MAX - 20);
        title.tickets.fill(u32::MAX / 2);
        for frame in 0..10 {
            title.frame(frame, turn(1, 2), 0);
        }
        assert_eq!(title.started, [5; 2]);
    }

    #[test]
    fn the_switch_names_a_turn() {
        for none in [None, Some(""), Some(" "), Some("0"), Some("off")] {
            assert_eq!(parse(none), Ok(None), "{none:?}");
        }
        assert_eq!(parse(Some("1/2")), Ok(Some((1, 2))));
        assert_eq!(parse(Some(" 2 / 3 ")), Ok(Some((2, 3))));
        assert_eq!(parse(Some("1/1")), Ok(Some((1, 1))));
        assert_eq!(parse(Some("16/16")), Ok(Some((16, 16))));
        for bad in ["1", "0/2", "3/2", "1/17", "1/0", "a/b", "1/2/3", "-1/2"] {
            assert!(parse(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_signatures_name_the_number_and_its_limit() {
        let to = |at: usize, end: usize, bytes: &[u8]| at + end + i32::from_le_bytes(bytes.try_into().unwrap()) as usize;
        assert_eq!(to(UNDER_WAY.0, 6, &UNDER_WAY.1[2..6]), HANDED_OVER);
        assert_eq!(to(RAISED.0, 7, &RAISED.1[3..7]), HANDED_OVER);
        assert_eq!(u32::from_le_bytes(UNDER_WAY.1[10..14].try_into().unwrap()), AHEAD);
    }
}
