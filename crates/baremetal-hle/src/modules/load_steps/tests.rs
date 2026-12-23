use super::*;
use std::cell::{Cell, RefCell};

/// The title's loader in small: a chain of objects, each needing the next. The rules are those counted with the title's
/// own code (`tools/lift-win/check/steps_check.c`): a request goes one level down in a walk, and an object that is there
/// lets the one above it go on in the next.
struct Model {
    now: Cell<u64>,
    /// Per level, the top one first: 0 not known, 1 asked for, 2 being read, 3 there.
    steps: RefCell<Vec<u8>>,
    /// When what is being read arrives.
    arrives: Cell<u64>,
    read_us: u64,
    walk_us: u64,
    walks: Cell<u32>,
    /// Never arrives: no memory for it.
    stuck: bool,
}

impl Model {
    fn new(below: usize, read_us: u64, walk_us: u64) -> Model {
        let mut steps = vec![0; below + 1];
        steps[0] = 1;
        Model {
            now: Cell::new(1),
            steps: RefCell::new(steps),
            arrives: Cell::new(0),
            read_us,
            walk_us,
            walks: Cell::new(0),
            stuck: false,
        }
    }
    fn there(&self) -> bool {
        self.steps.borrow()[0] == 3
    }
    /// The frame's own walk, which the title's workers do beside the main thread.
    fn own_walk(&self) {
        self.step();
    }
    fn step(&self) {
        let mut s = self.steps.borrow_mut();
        let was = s.clone();
        for i in 0..s.len() {
            s[i] = match was[i] {
                0 if i > 0 && was[i - 1] > 0 => 1,
                1 if !self.stuck && was.get(i + 1).is_none_or(|&b| b >= 2) => {
                    self.arrives.set(self.now.get() + self.read_us);
                    2
                }
                2 if self.now.get() >= self.arrives.get()
                    && was.get(i + 1).is_none_or(|&b| b == 3) =>
                {
                    3
                }
                other => other,
            };
        }
    }
    /// Frames of `frame_us` until the top object is there.
    fn frames(&self, frame_us: u64, budget_us: u64) -> u32 {
        let mut steps = Steps::default();
        for frame in 1..1000 {
            let start = self.now.get();
            self.own_walk();
            if budget_us > 0 {
                steps.after_walk(self, budget_us);
            }
            if self.there() {
                return frame;
            }
            self.now.set((start + frame_us).max(self.now.get()));
        }
        panic!("never there: {:?}", self.steps.borrow());
    }
}

impl Title for Model {
    fn now_us(&self) -> u64 {
        self.now.get()
    }
    fn pending(&self) -> u32 {
        self.steps
            .borrow()
            .iter()
            .filter(|&&s| s == 1 || s == 2)
            .count() as u32
    }
    fn state(&self) -> u64 {
        hash(0, self.steps.borrow().iter().map(|&s| u64::from(s)))
    }
    fn rest(&self) {
        self.now.set(self.now.get() + 1000);
    }
    fn walk(&self) {
        self.walks.set(self.walks.get() + 1);
        self.step();
        self.now.set(self.now.get() + self.walk_us);
    }
}

const LONG: u64 = 333_000;

#[test]
fn a_long_frame_takes_an_object_several_steps_on() {
    for below in 1..7 {
        let one = Model::new(below, 5_000, 6_000).frames(LONG, 0);
        assert!(
            one > 2 * below as u32,
            "{below} below: {one} frames with a walk in each"
        );
        let more = Model::new(below, 5_000, 6_000).frames(LONG, 50_000);
        assert!(
            more * 2 <= one + 1,
            "{below} below: {more} frames, {one} with a walk in each"
        );
    }
}

#[test]
fn a_short_frame_gets_no_more_walks() {
    for us in [16_667, 33_333, 50_000, 66_000] {
        let m = Model::new(3, 5_000, 6_000);
        m.frames(us, 50_000);
        assert_eq!(m.walks.get(), 0, "{us} us");
    }
    let m = Model::new(3, 5_000, 1);
    m.frames(100_000, 50_000);
    assert!(m.walks.get() > 0);
}

#[test]
fn never_more_walks_than_the_title_makes_in_that_time() {
    // (a walk that costs nothing: only the count of the title's own frames holds it)
    for frames in 2..20u64 {
        let m = Model::new(400, 0, 0);
        let mut s = Steps::default();
        s.after_walk(&m, u64::MAX / 2);
        m.now.set(m.now.get() + frames * TITLE_FRAME_US + 10);
        assert_eq!(
            u64::from(s.after_walk(&m, u64::MAX / 2)),
            (frames - 1).min(MOST_WALKS)
        );
    }
}

#[test]
fn the_time_asked_for_is_kept() {
    let mut s = Steps::default();
    let m = Model::new(400, 0, 9_000);
    s.after_walk(&m, 25_000);
    for frame in 0..50 {
        let start = m.now.get() + LONG;
        m.now.set(start);
        let walks = s.after_walk(&m, 25_000);
        // the first walk's cost is not known yet
        assert!(
            m.now.get() - start <= 25_000 && walks == 2,
            "frame {frame}: {walks} walks, {} us",
            m.now.get() - start
        );
    }
    // a walk that costs more than is asked for is tried again only now and then
    let m = Model::new(400, 0, 60_000);
    let mut s = Steps::default();
    let mut tried = 0;
    for _ in 0..200 {
        m.now.set(m.now.get() + LONG);
        tried += s.after_walk(&m, 25_000);
    }
    assert!((1..=200 / 12).contains(&tried), "{tried}");
}

#[test]
fn nothing_waits_nothing_is_walked() {
    let m = Model::new(2, 0, 6_000);
    m.steps.borrow_mut().fill(3);
    let mut s = Steps::default();
    for _ in 0..100 {
        m.now.set(m.now.get() + LONG);
        assert_eq!(s.after_walk(&m, 50_000), 0);
    }
    assert_eq!((m.walks.get(), s.counts.busy, s.counts.frames), (0, 0, 99));
}

#[test]
fn what_waits_for_memory_costs_little() {
    let m = Model {
        stuck: true,
        ..Model::new(0, 0, 6_000)
    };
    let mut s = Steps::default();
    for _ in 0..900 {
        m.now.set(m.now.get() + LONG);
        s.after_walk(&m, 50_000);
    }
    // two walks in nine frames at last
    assert!(m.walks.get() <= 210, "{}", m.walks.get());
    // and when the title's own walk moves something, that very frame gets its walks
    let free = Model::new(5, 0, 6_000);
    free.now.set(m.now.get());
    for frame in 0..3 {
        free.now.set(free.now.get() + LONG);
        free.own_walk();
        assert!(
            s.after_walk(&free, 50_000) >= 3 || free.there(),
            "frame {frame}"
        );
    }
    assert!(free.there());
}

#[test]
fn the_switch_is_off_unless_asked_for() {
    assert_eq!(parse(None), Ok(0));
    assert_eq!(parse(Some("")), Ok(0));
    assert_eq!(parse(Some("0")), Ok(0));
    assert_eq!(parse(Some("off")), Ok(0));
    assert_eq!(parse(Some(" on ")), Ok(ON_MS));
    assert_eq!(parse(Some("40")), Ok(40));
    for wrong in ["-1", "101", "fast", "2.5"] {
        assert!(parse(Some(wrong)).is_err(), "{wrong}");
    }
}

/// A stand-in for the image and the title's list in it. (Zeroed by the system: only what is written costs memory.)
struct Image(Vec<u64>);

impl Image {
    fn new() -> Image {
        let mut i = Image(vec![0; IMAGE_LEAST / 8 + 0x1000]);
        i.bytes(WAIT, &WAIT_CODE);
        i.bytes(WALK, &WALK_CODE);
        i.bytes(WALK_OF, &WALK_OF_CODE);
        i.bytes(RUN_LIST, &RUN_LIST_CODE);
        i.put(FUNCTION + 8, i.base() + TURN_OF_FUNCTION);
        i.put(STEPS_OF + 8, i.base() + TURN_OF_LIST);
        i
    }
    fn base(&self) -> usize {
        self.0.as_ptr() as usize
    }
    fn bytes(&mut self, at: usize, bytes: &[u8]) {
        assert!(at + bytes.len() <= self.0.len() * 8);
        // SAFETY: inside the buffer.
        unsafe {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                self.0.as_mut_ptr().cast::<u8>().add(at),
                bytes.len(),
            )
        };
    }
    fn put(&mut self, at: usize, word: usize) {
        self.0[at / 8] = word as u64;
    }
    /// A step at `at` of table, number, next (0 for none) and function or first step.
    fn step(&mut self, at: usize, table: usize, number: u32, next: usize, what: usize) {
        let base = self.base();
        let there = |at: usize| if at == 0 { 0 } else { base + at };
        for (i, w) in [there(table), number as usize, there(next), there(what)]
            .into_iter()
            .enumerate()
        {
            self.put(at + 8 * i, w);
        }
    }
}

/// Tables of the two sorts of steps, and room for steps, in places of the image that are free here.
const FUNCTION: usize = 0x618_DEC0;
const STEPS_OF: usize = 0x618_DED0;
const ROOM: usize = 0x700_0000;

/// Two phases; the second has a list of steps with the wait third in it, as the title makes it.
fn list(wait: usize, number: u32) -> Image {
    let mut i = Image::new();
    let at = |n: usize| ROOM + n * 0x20;
    let base = i.base();
    i.put(LIST, base + at(0));
    // phases: number, first step, next
    i.put(at(0), 1);
    i.put(at(0) + 8, base + at(2));
    i.put(at(0) + 0x10, base + at(1));
    i.put(at(1), 2);
    i.put(at(1) + 8, base + at(3));
    i.step(at(2), FUNCTION, 7, 0, 0x4380);
    i.step(at(3), FUNCTION, 8, at(4), 0x4380);
    i.step(at(4), STEPS_OF, 9, at(8), at(5));
    i.step(at(5), FUNCTION, 10, at(6), 0xCA_3370);
    i.step(at(6), FUNCTION, 11, at(7), 0x4380);
    i.step(at(7), FUNCTION, number, 0, wait);
    i.step(at(8), FUNCTION, 12, 0, 0x4380);
    i
}

#[test]
fn the_step_that_waits_for_the_walk_is_found() {
    let i = list(WAIT, WAIT_STEP);
    // SAFETY: the stand-in has the code's bytes and a whole list.
    unsafe {
        assert!(known_code(i.base(), IMAGE_LEAST));
        assert!(!known_code(i.base(), IMAGE_LEAST - 1));
        assert_eq!(find_wait(i.base()), Some(i.base() + ROOM + 7 * 0x20 + 0x18));
    }
}

#[test]
fn another_list_is_left_alone() {
    // SAFETY: as above.
    let found = |i: &Image| unsafe { find_wait(i.base()) };
    assert_eq!(found(&list(WAIT + 8, WAIT_STEP)), None);
    assert_eq!(found(&list(WAIT, WAIT_STEP + 1)), None);
    assert_eq!(found(&Image::new()), None, "the list is not made yet");
    let at = |n: usize| ROOM + n * 0x20;
    // the step twice
    let mut two = list(WAIT, WAIT_STEP);
    two.step(at(8), FUNCTION, WAIT_STEP, 0, WAIT);
    assert_eq!(found(&two), None);
    // the host's function is there already
    let mut ours = list(WAIT, WAIT_STEP);
    ours.put(at(7) + 0x18, 0x1234);
    assert_eq!(found(&ours), None);
    // a ring
    let mut ring = list(WAIT, WAIT_STEP);
    ring.step(at(8), FUNCTION, 12, at(3), 0x4380);
    assert_eq!(found(&ring), None);
    // a step at an odd place
    let mut odd = list(WAIT, WAIT_STEP);
    odd.put(at(8) + 0x10, odd.base() + at(9) + 4);
    assert_eq!(found(&odd), None);
}

#[test]
fn another_build_is_left_alone() {
    for at in [WAIT, WALK, WALK_OF, RUN_LIST] {
        let mut i = Image::new();
        i.bytes(at + 3, &[0xcc]);
        // SAFETY: inside the stand-in.
        assert!(!unsafe { known_code(i.base(), IMAGE_LEAST) }, "+{at:#x}");
    }
}

#[test]
fn what_a_walk_counts_tells_a_step() {
    let mut loader = vec![0u64; 0x17000 / 8];
    let of = |l: &Vec<u64>| unsafe { counted(l.as_ptr() as usize) };
    let was = of(&loader);
    loader[COUNTED / 8] = 5; // the title's own word, no count
    assert_eq!(of(&loader), was);
    for at in [
        COUNTED + 8,
        COUNTED + 0x28,
        COUNTED + COUNTED_LEN / 2,
        COUNTED + COUNTED_LEN - 8,
    ] {
        loader[at / 8] += 1;
        assert_ne!(of(&loader), was, "+{at:#x}");
        loader[at / 8] -= 1;
    }
    // (from +0x16528 to +0x166C8 the streaming thread's counts: no object is at another step when they change)
    for at in [COUNTED - 8, COUNTED + COUNTED_LEN, 0x16528, 0x165F8, 0x166C0] {
        loader[at / 8] += 1;
        assert_eq!(of(&loader), was, "+{at:#x}");
    }
}
