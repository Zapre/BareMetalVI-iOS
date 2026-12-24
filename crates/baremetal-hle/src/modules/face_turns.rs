//! The title's face networks, evaluated in turns (`BAREMETAL_FACE_TURNS`), and what is wrong with their list
//! when it never ends ([`list_report`]).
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
//! # A face must never be in a list twice
//!
//! The list the GPU gets is recorded in rounds until every network in it is at its end (+0x4e7f410), with no
//! limit. How far a network is stands in the network, once, and after a round it is moved on once for each
//! place in the list (+0x4e7f7f0). With the same network in two places a command that needs two passes gets
//! its first pass again and again: the title records dispatches until memory ends. The ticket is what keeps
//! a second request out, so within one list a ticket must stay less than 0x400 ahead of the number.
//!
//! The first form of this module put the number 0x200 lower for the frames that were to go without, and up
//! again after them. A face that was new, or had none for a long time, was let in while it was low; put up
//! again before the lists changed places, the number was past that ticket, and the next request for the
//! same face went into the same list.
//!
//! # What is done
//!
//! The number only ever goes down, by one step ([`step`]) at a present, and only if the lists have changed
//! places since the last step. So a ticket is at most one step ahead of the number while its list is being
//! filled, which is under way, and with every frame it is a step further ahead, until it is 0x400 ahead
//! after as many frames as were asked for, which is not under way: the face has its next evaluation. Each
//! face has its own turn from its first evaluation on. A face without an evaluation, or without one for a
//! long time, is not held up: its ticket is far from the number.
//!
//! Tickets and number are only compared with each other (+0x6e96d0, whose one caller is the job; the other
//! places that touch the number add to it or put it to zero), so where the number stands means nothing.

use std::sync::atomic::{AtomicU32, Ordering};

/// The test for an evaluation under way, whole: it names the number's place and its limit. All of these are
/// compared before anything is changed: another build of the title is left alone.
const UNDER_WAY: (usize, [u8; 18]) = (
    0x6E_96D0,
    [0x8b, 0x05, 0x52, 0x6c, 0x24, 0x09, 0x29, 0xc1, 0x81, 0xf9, 0x00, 0x04, 0x00, 0x00, 0x0f, 0x92, 0xc0, 0xc3],
);
/// Where the lists change places: which one is filled now, and then the number raised by the length of the other.
const CHANGED: (usize, [u8; 8]) = (0x559_0B8E, [0xf0, 0x0f, 0xb1, 0x0d, 0x96, 0xf7, 0x39, 0x04]);
const RAISED: (usize, [u8; 24]) = (
    0x559_0B9A,
    [
        0x48, 0x8d, 0x0d, 0x7f, 0xb7, 0x36, 0x04, 0x83, 0xf0, 0x01, 0x8b, 0x94, 0x91, 0x00, 0x40, 0x03, 0x00, 0xf0, 0x01,
        0x15, 0x76, 0xf7, 0x39, 0x04,
    ],
);
/// Where the list to record is chosen: the one not filled now, its number and its length.
const CHOSEN: (usize, [u8; 36]) = (
    0x4E7_F47A,
    [
        0x8b, 0x05, 0xac, 0x0e, 0xab, 0x04, 0x48, 0x8d, 0x0d, 0x99, 0xce, 0xa7, 0x04, 0x48, 0x83, 0xf0, 0x01, 0x89, 0x05,
        0x9f, 0x0e, 0xab, 0x04, 0x8b, 0x84, 0x81, 0x00, 0x40, 0x03, 0x00, 0x89, 0x05, 0x96, 0x0e, 0xab, 0x04,
    ],
);
/// The two lists, one behind the other, and a place in one.
const LISTS: usize = 0x98F_C320;
const LIST_LEN: usize = 0x1_A000;
const PLACE_LEN: usize = 0x68;
/// Behind them four words of four bytes: the length of each list, the number of evaluations handed over so
/// far, and which list is filled now.
const WORDS: usize = LISTS + 2 * LIST_LEN;
const NUMBER: usize = 2;
const FILLED: usize = 3;
/// And behind those the list being recorded, or recorded last, and its length.
const RECORDED: usize = WORDS + 0x10;
/// A ticket less than this ahead of the number is of an evaluation under way.
const AHEAD: u32 = 0x400;
/// The evaluations a list may hold when the number goes down: the last of them must stay under way.
const ROOM: u32 = AHEAD / 4;
/// Where the number is put, once, from near zero: the ticket of a face that never had an evaluation is all
/// ones, which a number that went below zero would come close to. From here that takes a day of play.
const FAR: u32 = 1 << 31;
/// The most frames in a turn.
const LONGEST: u32 = 16;

/// The turn `BAREMETAL_FACE_TURNS` asks for, `1/<of>`: a face has an evaluation in one of every `of` frames.
pub fn parse(raw: Option<&str>) -> Result<Option<u32>, String> {
    let Some(raw) = raw.map(str::trim).filter(|r| !matches!(*r, "" | "0" | "off" | "1/1")) else {
        return Ok(None);
    };
    raw.split_once('/')
        .and_then(|(one, of)| Some((one.trim().parse::<u32>().ok()?, of.trim().parse::<u32>().ok()?)))
        .filter(|&(one, of)| one == 1 && (2..=LONGEST).contains(&of))
        .map(|(_, of)| Some(of))
        .ok_or_else(|| format!("BAREMETAL_FACE_TURNS={raw}: expected 1/<of> with <of> up to {LONGEST}, as 1/2; the face networks run in every frame"))
}

/// How much further ahead of the number a ticket is after each frame, for a turn of `of` frames: under way
/// after `of - 1` of them, and no longer after `of`, whatever was handed over meanwhile (up to 64 evaluations
/// in the longest turn, 512 in a turn of two; more make a turn longer by a frame).
fn step(of: u32) -> u32 {
    ((AHEAD - 1) / (of - 1)).min(AHEAD - ROOM)
}

/// At a present: puts the number down by `step`, if the lists changed places since it was last put down
/// (`filled` is the list that was filled then). See the module's docs for why not otherwise.
fn take(words: &[AtomicU32; 4], filled: &mut Option<u32>, step: u32) {
    let now = words[FILLED].load(Ordering::SeqCst);
    let held = words[now as usize & 1].load(Ordering::SeqCst);
    let number = &words[NUMBER];
    if number.load(Ordering::SeqCst) < 2 * AHEAD {
        // As the title starts, and as it starts over: no face has an evaluation then. If one has, later.
        if held == 0 {
            number.fetch_add(FAR, Ordering::SeqCst);
        }
        return;
    }
    // (some may be entered between the look at the length and the step)
    if *filled == Some(now) || held + 16 > AHEAD - step {
        return;
    }
    number.fetch_sub(step, Ordering::SeqCst);
    // Read again: if the lists changed places meanwhile, the step may count for the new one.
    *filled = Some(words[FILLED].load(Ordering::SeqCst));
}

/// The title's image, if it is the build these offsets are of.
#[cfg(target_vendor = "apple")]
fn image() -> Option<usize> {
    let base = crate::runtime::main_image()?;
    let inside = |at: usize| baremetal_loader::native::seh::unwind::image_base_of(base + at) == Some(base);
    // SAFETY: inside the mapped image (asked of the loader's tables), whose code bytes are only read.
    let same = |at: usize, bytes: &[u8]| {
        inside(at) && inside(at + bytes.len()) && unsafe { std::slice::from_raw_parts((base + at) as *const u8, bytes.len()) } == bytes
    };
    let known = inside(LISTS)
        && inside(RECORDED + 7)
        && same(UNDER_WAY.0, &UNDER_WAY.1)
        && same(CHANGED.0, &CHANGED.1)
        && same(RAISED.0, &RAISED.1)
        && same(CHOSEN.0, &CHOSEN.1);
    known.then_some(base)
}

/// The step at each present; 0 until [`start`] has looked at the title.
#[cfg(target_vendor = "apple")]
static STEP: AtomicU32 = AtomicU32::new(0);
#[cfg(target_vendor = "apple")]
static IMAGE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Called with each present's number.
#[cfg(target_vendor = "apple")]
fn presented(_: u64) {
    static LAST: std::sync::Mutex<Option<u32>> = std::sync::Mutex::new(None);
    let step = STEP.load(Ordering::Acquire);
    if step == 0 {
        return;
    }
    // SAFETY: aligned words of the image ([`image`] looked), which stays mapped; the title changes them with
    // locked instructions, which the lift makes atomic operations.
    let words = unsafe { &*((IMAGE.load(Ordering::Relaxed) + WORDS) as *const [AtomicU32; 4]) };
    take(words, &mut LAST.lock().unwrap_or_else(|e| e.into_inner()), step);
}

/// Has the face networks take turns if `BAREMETAL_FACE_TURNS` asks for it, and has the GPU side's word on a
/// list without an end say where the title is and what its face networks' list holds. Call it once the
/// title's image is mapped, before its code runs.
#[cfg(target_vendor = "apple")]
pub(crate) fn start() {
    baremetal_gpu::native::runaway::set_where(title_is);
    let raw = baremetal_core::switches::FACE_TURNS.var().ok();
    let of = match parse(raw.as_deref()) {
        Ok(None) => return,
        Ok(Some(of)) => of,
        Err(why) => return tracing::warn!("{why}"),
    };
    let Some(base) = image() else {
        tracing::warn!("face networks: they run in every frame, the title's code at +{:#x} is not the one expected (another build?)", UNDER_WAY.0);
        return;
    };
    IMAGE.store(base, Ordering::Relaxed);
    STEP.store(step(of), Ordering::Release);
    baremetal_gpu::native::set_present_hook(presented);
    tracing::info!("face networks: evaluated in 1 of every {of} frames, each face in its own turn, faces keep their last shape in between (BAREMETAL_FACE_TURNS)");
}

/// The title's calls on this thread, and [`list_report`].
#[cfg(target_vendor = "apple")]
fn title_is() -> String {
    let faces = image().and_then(|base| list_report(base as u64, crate::guest_stack::read_words));
    format!("called from {}; {}", super::command_pages::callers(), faces.unwrap_or_else(|| "the face networks' list cannot be read".into()))
}

/// What the title's face networks' list that is being recorded, or was recorded last, holds: which networks
/// stand in it more than once (it never ends then), and which command of its program each unfinished one is
/// at. A command goes on until its passes are done, and the pass is one byte: a command that needs more than
/// 255 never ends either. `read` fills words from title memory if it can.
fn list_report(base: u64, read: impl Fn(u64, &mut [u64]) -> bool) -> Option<String> {
    /// In a network: its command, the passes that needs, and the pass it is at.
    const COMMAND: u64 = 0xA8;
    const PASSES: u64 = 0xB8;
    const PASS: u64 = 0xC8;
    let word = |at: u64| {
        let mut out = [0];
        read(at, &mut out).then_some(out[0])
    };
    let recorded = word(base + RECORDED as u64)?;
    let (list, len) = (recorded & 1, (recorded >> 32).min(u64::from(AHEAD)));
    let networks: Vec<u64> = (0..len).map(|i| word(base + (LISTS as u64) + list * LIST_LEN as u64 + i * PLACE_LEN as u64)).collect::<Option<_>>()?;
    let mut places = std::collections::BTreeMap::<u64, Vec<usize>>::new();
    for (i, &network) in networks.iter().enumerate().filter(|n| *n.1 != 0) {
        places.entry(network).or_default().push(i);
    }
    let twice: Vec<String> = places.iter().filter(|p| p.1.len() > 1).take(4).map(|(n, at)| format!("{n:#x} at {at:?}")).collect();
    let state = |network: u64| {
        let command = word(network + COMMAND)?;
        let (first, size) = (word(command)?, word(command + 0x10)?);
        let (passes, pass) = (word(network + PASSES)? as u32, (word(network + PASS)? >> 16) as u8);
        // (0 is the end of a program)
        (first as u8 != 0).then(|| format!("{network:#x} command {:#x} size {} pass {pass} of {passes}", first as u8, size >> 32))
    };
    let unfinished: Vec<String> = places.keys().filter_map(|&n| state(n)).take(4).collect();
    Some(format!(
        "face networks' list {list}: {len} places, {} networks; more than once: {}; not finished: {}",
        places.len(),
        if twice.is_empty() { "none".into() } else { format!("{} (such a list never ends)", twice.join(", ")) },
        if unfinished.is_empty() { "none".into() } else { unfinished.join(", ") },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The title's side as the module docs have it: tickets, two lists and the number handed over.
    struct Title {
        words: [AtomicU32; 4],
        filled: Option<u32>,
        tickets: Vec<u32>,
        /// The faces in the list that is filled now.
        list: Vec<usize>,
        /// Evaluations started, by face.
        started: Vec<u32>,
    }

    impl Title {
        /// The title as it starts, with one present before there is any face.
        fn new(faces: usize, of: u32) -> Title {
            let mut title = Title { words: Default::default(), filled: None, tickets: vec![u32::MAX; faces], list: Vec::new(), started: vec![0; faces] };
            title.present(of);
            title
        }

        fn number(&self) -> u32 {
            self.words[NUMBER].load(Ordering::SeqCst)
        }

        /// The animation job of one face (+0x6e9390).
        fn job(&mut self, face: usize) {
            if self.tickets[face].wrapping_sub(self.number()) < AHEAD {
                return;
            }
            let at = self.words[FILLED].load(Ordering::SeqCst) as usize;
            let place = self.words[at].fetch_add(1, Ordering::SeqCst);
            assert!(place < AHEAD, "the title's list holds no more");
            self.tickets[face] = self.number().wrapping_add(place);
            assert!(!self.list.contains(&face), "face {face} is in the list twice: the title would record it without end");
            self.list.push(face);
            self.started[face] += 1;
        }

        /// The lists change places (+0x5590b70).
        fn swap(&mut self) {
            let old = self.words[FILLED].fetch_xor(1, Ordering::SeqCst) as usize;
            self.words[NUMBER].fetch_add(self.words[old].load(Ordering::SeqCst), Ordering::SeqCst);
            self.words[old ^ 1].store(0, Ordering::SeqCst);
            self.list.clear();
        }

        fn present(&mut self, of: u32) {
            take(&self.words, &mut self.filled, step(of));
        }

        /// One frame: every face's job, with a present after `before` of them, and the swap.
        fn frame(&mut self, of: u32, before: usize) {
            for face in 0..self.tickets.len() {
                if face == before {
                    self.present(of);
                }
                self.job(face);
            }
            if before >= self.tickets.len() {
                self.present(of);
            }
            self.swap();
        }
    }

    /// The crash of 24 December 2026: a face that is new in a frame that goes without, a present, and a second
    /// request for it before the lists change places.
    #[test]
    fn a_new_face_asked_for_again_after_a_present_is_not_in_the_list_twice() {
        for presents in 1..4 {
            for frames in 0..6 {
                let mut title = Title::new(1, 2);
                for _ in 0..frames {
                    title.frame(2, 0);
                }
                title.tickets.push(u32::MAX);
                title.started.push(0);
                title.job(1);
                for _ in 0..presents {
                    title.present(2);
                    title.job(1);
                }
                assert_eq!(title.started[1], 1);
            }
        }
    }

    /// Jobs, presents and swaps in any order, faces that go away for a while and come back.
    #[test]
    fn no_order_of_requests_and_presents_puts_a_face_in_a_list_twice() {
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut roll = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 20) % n
        };
        for of in [2, 3, 5, LONGEST] {
            let mut title = Title::new(40, of);
            let mut near = 40;
            for _ in 0..200_000 {
                match roll(24) {
                    0 => title.swap(),
                    1 | 2 => title.present(of),
                    3 => near = 1 + roll(40),
                    // (the job looks for the face in the list)
                    _ => title.job(roll(near) as usize),
                }
            }
            assert!(title.started.iter().all(|&n| n > 0));
        }
    }

    #[test]
    fn each_face_is_evaluated_once_in_a_turn() {
        for of in [2, 3, 4, 7, LONGEST] {
            for faces in [1, 5, 60] {
                // The present falls before, between and after the frame's jobs.
                for before in [0, faces / 2, faces] {
                    let mut title = Title::new(faces, of);
                    for _ in 0..of * 40 {
                        title.frame(of, before);
                    }
                    for (face, &started) in title.started.iter().enumerate() {
                        assert_eq!(started, 40, "face {face} of {faces}, 1/{of}, present after {before} jobs");
                    }
                }
            }
        }
    }

    #[test]
    fn a_new_face_is_evaluated_at_once() {
        let mut title = Title::new(3, 2);
        title.frame(2, 0);
        assert_eq!(title.started, [1, 1, 1]);
        // The three keep their results, a fourth face that appears does not wait and has its own turn.
        title.tickets.push(u32::MAX);
        title.started.push(0);
        title.frame(2, 0);
        assert_eq!(title.started, [1, 1, 1, 1]);
        title.frame(2, 0);
        assert_eq!(title.started, [2, 2, 2, 1]);
        title.frame(2, 0);
        assert_eq!(title.started, [2, 2, 2, 2]);
    }

    #[test]
    fn a_face_that_never_had_an_evaluation_does_not_look_as_if_it_had() {
        // As the title starts, and as it puts lists and number to zero to start over.
        let mut title = Title::new(1, 2);
        for _ in 0..2 {
            for _ in 0..100 {
                title.frame(2, 0);
            }
            title.words.iter().for_each(|w| w.store(0, Ordering::SeqCst));
            (title.tickets, title.started) = (vec![u32::MAX], vec![0]);
            title.present(2);
            title.job(0);
            assert_eq!(title.started, [1]);
            title.swap();
        }
        // With evaluations in the list the number stays where it is until there are none.
        let mut title = Title { words: Default::default(), filled: None, tickets: vec![u32::MAX], list: Vec::new(), started: vec![0] };
        title.job(0);
        title.present(2);
        title.job(0);
        assert_eq!((title.number(), title.started[0]), (0, 1));
    }

    #[test]
    fn a_list_too_long_for_a_step_waits_for_the_next() {
        let mut title = Title::new(400, 2);
        title.frame(2, 0);
        for face in 0..400 {
            title.tickets[face] = u32::MAX;
            title.job(face);
        }
        let number = title.number();
        title.present(2);
        assert_eq!(title.number(), number);
        (0..400).for_each(|face| title.job(face));
    }

    #[test]
    fn the_switch_names_a_turn() {
        for none in [None, Some(""), Some(" "), Some("0"), Some("off"), Some("1/1")] {
            assert_eq!(parse(none), Ok(None), "{none:?}");
        }
        assert_eq!(parse(Some("1/2")), Ok(Some(2)));
        assert_eq!(parse(Some(" 1 / 3 ")), Ok(Some(3)));
        assert_eq!(parse(Some("1/16")), Ok(Some(16)));
        for bad in ["1", "0/2", "2/3", "3/2", "1/17", "1/0", "a/b", "1/2/3", "-1/2"] {
            assert!(parse(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_signatures_name_the_words_and_the_limit() {
        let to = |at: usize, end: usize, bytes: &[u8]| at + end + i32::from_le_bytes(bytes.try_into().unwrap()) as usize;
        let word = |i: usize| WORDS + 4 * i;
        assert_eq!(to(UNDER_WAY.0, 6, &UNDER_WAY.1[2..6]), word(NUMBER));
        assert_eq!(u32::from_le_bytes(UNDER_WAY.1[10..14].try_into().unwrap()), AHEAD);
        assert_eq!(to(CHANGED.0, 8, &CHANGED.1[4..8]), word(FILLED));
        assert_eq!(to(RAISED.0, 7, &RAISED.1[3..7]), LISTS);
        assert_eq!(LISTS + u32::from_le_bytes(RAISED.1[13..17].try_into().unwrap()) as usize, WORDS);
        assert_eq!(to(RAISED.0, 24, &RAISED.1[20..24]), word(NUMBER));
        assert_eq!(to(CHOSEN.0, 6, &CHOSEN.1[2..6]), word(FILLED));
        assert_eq!(to(CHOSEN.0, 23, &CHOSEN.1[19..23]), RECORDED);
        assert_eq!(to(CHOSEN.0, 36, &CHOSEN.1[32..36]), RECORDED + 4);
    }

    #[test]
    fn the_report_names_a_network_that_stands_twice_and_where_each_one_is() {
        let mut memory = std::collections::HashMap::<u64, u64>::new();
        const BASE: u64 = 0x1_4000_0000;
        let place = |i: u64| BASE + (LISTS + LIST_LEN) as u64 + i * PLACE_LEN as u64;
        // List 1 with four places: two networks, the first of them in places 0 and 2, and one at its end.
        memory.insert(BASE + RECORDED as u64, 4 << 32 | 1);
        for (i, network) in [0x1000, 0x2000, 0x1000, 0x3000].into_iter().enumerate() {
            memory.insert(place(i as u64), network);
        }
        for (network, command, passes, pass) in [(0x1000, 0x9000, 2, 0u64), (0x2000, 0x9100, 4, 3), (0x3000, 0x9200, 0, 0)] {
            memory.insert(network + 0xA8, command);
            memory.insert(network + 0xB8, passes);
            memory.insert(network + 0xC8, 0x0101 | pass << 16);
        }
        for (command, code, size) in [(0x9000, 0x2E, 200u64), (0x9100, 0x01, 700), (0x9200, 0, 0)] {
            memory.insert(command, 0x0300 | code);
            memory.insert(command + 0x10, size << 32);
        }
        let read = |memory: &std::collections::HashMap<u64, u64>| {
            list_report(BASE, |at, out: &mut [u64]| memory.get(&at).is_some_and(|&w| (out[0] = w) == ()))
        };
        assert_eq!(
            read(&memory).unwrap(),
            "face networks' list 1: 4 places, 3 networks; more than once: 0x1000 at [0, 2] (such a list never ends); \
             not finished: 0x1000 command 0x2e size 200 pass 0 of 2, 0x2000 command 0x1 size 700 pass 3 of 4"
        );
        memory.insert(place(2), 0x3000);
        memory.insert(place(3), 0);
        assert!(read(&memory).unwrap().contains("more than once: none;"));
        memory.remove(&place(1));
        assert_eq!(read(&memory), None);
    }
}
