//! The values while they are held: ours in the title's places, the title's own kept to give back.
//!
//! Everything here runs on the title's render thread, between two of its frames (`super::Frames::answer`),
//! and touches a place with one aligned access, as the title's code does.

use std::fmt::Write as _;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64};

use super::PHASES;
use super::table::{Item, Kind, Place, Rule, parse, put};

/// In the manager: the list of the phases (eight bytes each) and how many there are.
const LIST: usize = 0;
const COUNT: usize = 8;
/// How many phases there can be (this build makes 45). Another number is not the list this module knows.
const COUNTS: std::ops::RangeInclusive<u16> = 30..=60;
/// In a phase: its kind.
const KIND: usize = 8;
/// Frames to wait after a walk over the phases that found nothing.
const WALK_AGAIN: u32 = 120;
/// What the sun shadows are off with, and for how many frames, before a cascade is left out: in such a frame
/// the title clears the whole shadow map (+0xd299f0; it may have two, one for every other frame), and the
/// part of a cascade that is left out is not cleared any more (+0x111c5b9): its last picture would stay.
const NO_SUN: &str = "sun_min=1e9";
const NO_SUN_NAME: &str = "sun_min (off to clear the shadow map)";
const CLEAR_FRAMES: u32 = 4;

/// Fills the buffer from an address that may not be mapped: whether it could be read.
pub(super) type SafeRead = fn(usize, &mut [u8]) -> bool;

/// The title's value at `at`.
///
/// # Safety
/// `at` is a mapped place of that kind, aligned.
unsafe fn read(kind: Kind, at: usize) -> u32 {
    // SAFETY: the caller's place.
    unsafe {
        match kind {
            Kind::U8 => u32::from(AtomicU8::from_ptr(at as *mut u8).load(Relaxed)),
            _ => AtomicU32::from_ptr(at as *mut u32).load(Relaxed),
        }
    }
}

/// # Safety
/// As [`read`], and writable.
unsafe fn write(kind: Kind, at: usize, bits: u32) {
    // SAFETY: the caller's place.
    unsafe {
        match kind {
            Kind::U8 => AtomicU8::from_ptr(at as *mut u8).store(bits as u8, Relaxed),
            _ => AtomicU32::from_ptr(at as *mut u32).store(bits, Relaxed),
        }
    }
}

/// # Safety
/// `at` is eight mapped bytes, aligned.
unsafe fn word(at: usize) -> usize {
    // SAFETY: the caller's place.
    unsafe { AtomicU64::from_ptr(at as *mut u64).load(Relaxed) as usize }
}

/// The drawing phase of one kind, found once for each manager; all 0 while there is none.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Found {
    manager: usize,
    list: usize,
    index: usize,
    phase: usize,
    kind: u32,
}

impl Found {
    /// Whether the title still has the phase where it was found. Every address read here was mapped then, and
    /// the title frees its phases only together with the manager, whose word it clears in the same breath.
    ///
    /// # Safety
    /// `manager` is what [`PHASES`] holds now, on the render thread between two frames.
    unsafe fn stands(&self, manager: usize) -> bool {
        // SAFETY: see above.
        manager == self.manager
            && unsafe {
                word(manager + LIST) == self.list
                    && word(self.list + self.index * 8) == self.phase
                    && read(Kind::U32, self.phase + KIND) == self.kind
            }
    }
}

/// Walks the manager's list for the phase of `kind`, with nothing taken as mapped that was not read.
fn walk(read: SafeRead, manager: usize, kind: u32, byte: usize) -> Result<Found, String> {
    let mut head = [0u8; COUNT + 2];
    if !read(manager, &mut head) {
        return Err(format!(
            "the drawing phases' manager at {manager:#x} is not mapped"
        ));
    }
    let list = head[LIST..]
        .first_chunk()
        .map_or(0, |b| u64::from_le_bytes(*b) as usize);
    let count = u16::from_le_bytes([head[COUNT], head[COUNT + 1]]);
    if !COUNTS.contains(&count) {
        let (least, most) = (COUNTS.start(), COUNTS.end());
        return Err(format!(
            "{count} drawing phases, expected {least} to {most}"
        ));
    }
    let mut phases = vec![0u8; usize::from(count) * 8];
    if !read(list, &mut phases) {
        return Err(format!(
            "the list of {count} drawing phases at {list:#x} is not mapped"
        ));
    }
    for (index, phase) in phases.as_chunks::<8>().0.iter().enumerate() {
        let phase = u64::from_le_bytes(*phase) as usize;
        let (mut has, mut now) = ([0u8; 4], [0u8; 1]);
        if !phase.is_multiple_of(8) || !read(phase.wrapping_add(KIND), &mut has) {
            return Err(format!(
                "drawing phase {index} of {count} at {phase:#x} is not mapped"
            ));
        }
        if u32::from_le_bytes(has) != kind {
            continue;
        }
        if !read(phase + byte, &mut now) || now[0] > 1 {
            return Err(format!(
                "drawing phase {index} at {phase:#x} has no switch at +{byte:#x}"
            ));
        }
        return Ok(Found {
            manager,
            list,
            index,
            phase,
            kind,
        });
    }
    Err(format!(
        "none of {count} drawing phases is of kind {kind:#x}"
    ))
}

/// Finds the phases for [`Holder`], and keeps the one found while the title keeps it.
struct Phases {
    read: SafeRead,
    found: Found,
    /// Frames until the next walk after one that found nothing.
    wait: u32,
    /// Why the last walk found nothing: said once for each manager.
    why: Option<(usize, String)>,
}

impl Phases {
    /// The phase of `kind`.
    ///
    /// # Safety
    /// As [`Found::stands`].
    unsafe fn phase(&mut self, manager: usize, kind: u32, byte: usize) -> Option<usize> {
        // SAFETY: the caller's manager.
        if self.found.kind == kind && unsafe { self.found.stands(manager) } {
            return Some(self.found.phase);
        }
        self.found = Found::default();
        if self.wait > 0 && self.why.as_ref().is_some_and(|(at, _)| *at == manager) {
            self.wait -= 1;
            return None;
        }
        match walk(self.read, manager, kind, byte) {
            Ok(found) => {
                self.found = found;
                self.why = None;
                Some(found.phase)
            }
            Err(why) => {
                if self.why.as_ref().is_none_or(|(at, _)| *at != manager) {
                    tracing::warn!("title values: {why}; a value for a drawing phase waits");
                }
                (self.why, self.wait) = (Some((manager, why)), WALK_AGAIN);
                None
            }
        }
    }
}

/// One value being held.
struct Held {
    item: Item,
    /// Where it was last looked at: 0 before the first time, elsewhere once the title makes its phases anew.
    at: usize,
    /// The title's own value there: what it had before our first write, or wrote since.
    own: u32,
    /// What we wrote there last. Any other value is the title's.
    ours: Option<u32>,
    /// How often the title has put another value in place of ours.
    again: u32,
}

impl Held {
    fn new(item: Item) -> Held {
        Held {
            item,
            at: 0,
            own: 0,
            ours: None,
            again: 0,
        }
    }

    /// The item's value.
    fn asked(&self) -> u32 {
        self.item.bits.unwrap_or(self.own)
    }

    /// The value to have there: the item's, as far as its rule lets it take the place of the title's own.
    fn wanted(&self) -> u32 {
        let (kind, own, asked) = (self.item.kind, self.own, self.asked());
        match self.item.rule {
            Rule::Lower if kind.number(asked) >= kind.number(own) => own,
            Rule::Targets if own != 1 => own,
            Rule::Mask => own & asked,
            _ => asked,
        }
    }

    /// Looks at the place at `at` and has the wanted value there, written only when there is another.
    ///
    /// # Safety
    /// `at` is where the item's place is now: mapped, writable and aligned.
    unsafe fn hold(&mut self, at: usize) -> Left {
        if at != self.at {
            // The first look, or a new phase: what was there before it is gone with the old one.
            (self.at, self.ours) = (at, None);
        }
        // SAFETY: the caller's place.
        let now = unsafe { read(self.item.kind, at) };
        if self.ours != Some(now) {
            self.again += u32::from(self.ours.is_some());
            self.own = now;
        }
        let (kind, bits) = (self.item.kind, self.wanted());
        if now != bits {
            // SAFETY: as above.
            unsafe { write(kind, at, bits) };
            self.ours = Some(bits);
        }
        Left { at, bits, kind }
    }

    /// Puts the title's own value back where ours still stands: whether it had to be written.
    ///
    /// # Safety
    /// As [`Held::hold`], for the place it last looked at.
    unsafe fn give_back(&mut self) -> bool {
        let Some(ours) = self.ours.take() else {
            return false;
        };
        // SAFETY: the caller's place.
        unsafe {
            let ours_stands = read(self.item.kind, self.at) == ours && ours != self.own;
            if ours_stands {
                write(self.item.kind, self.at, self.own);
            }
            ours_stands
        }
    }
}

/// What a place had when a look at it was over: all that the next frame's end needs while nothing changes.
struct Left {
    at: usize,
    bits: u32,
    kind: Kind,
}

/// The sun shadow cascades that `items` let the title draw, a bit each.
fn cascades<'a>(mut items: impl Iterator<Item = &'a Item>) -> u32 {
    items
        .find(|i| i.rule == Rule::Mask)
        .and_then(|i| i.bits)
        .unwrap_or(!0)
        & 0xF
}

/// The values held in the image at `base`.
pub(super) struct Holder {
    base: usize,
    held: Vec<Held>,
    /// The same places as the last look left them, without those that wait for their drawing phase.
    left: Vec<Left>,
    /// The values that come once the title has cleared its shadow map, and the frames until then.
    later: Option<(u32, Vec<Item>)>,
    phases: Phases,
}

impl Holder {
    pub(super) fn new(base: usize, read: SafeRead) -> Holder {
        let phases = Phases {
            read,
            found: Found::default(),
            wait: 0,
            why: None,
        };
        Holder {
            base,
            held: Vec::new(),
            left: Vec::new(),
            later: None,
            phases,
        }
    }

    /// The end of a frame: has every value in its place, writing only those that differ. `next` gives the
    /// values to hold from now on when they have changed; the line for the log comes back then.
    ///
    /// Nothing is read or written while the title has no renderer.
    ///
    /// # Safety
    /// `base` is the mapped image of the known build, and the title's render thread calls this between two
    /// frames.
    pub(super) unsafe fn frame(
        &mut self,
        next: impl FnOnce() -> Option<Vec<Item>>,
    ) -> Option<String> {
        // SAFETY: the image's word.
        let manager = unsafe { word(self.base + PHASES) };
        if manager == 0 {
            return None;
        }
        let items = self.due(next());
        // SAFETY: the caller's promise, with a renderer.
        if items.is_none() && unsafe { self.as_left(manager) } {
            return None;
        }
        // SAFETY: as above.
        let back = items.and_then(|items| unsafe { self.change(items, manager) });
        self.left.clear();
        for held in &mut self.held {
            let at = match held.item.place {
                Place::Image(at) => self.base + at,
                Place::Phase { kind, at } => {
                    // SAFETY: the manager as it is now, between two frames.
                    let phase = unsafe { self.phases.phase(manager, kind, at) };
                    let Some(phase) = phase else { continue };
                    phase + at
                }
            };
            // SAFETY: a place of the known build's writable data (`table`), or the phase found above.
            self.left.push(unsafe { held.hold(at) });
        }
        back.map(|back| self.line(&back))
    }

    /// Whether every place still has what the last look left there: so it is in nearly every frame.
    ///
    /// # Safety
    /// As [`Holder::frame`], with the manager that is there now.
    unsafe fn as_left(&self, manager: usize) -> bool {
        let found = &self.phases.found;
        // SAFETY: the places the last look was at. A drawing phase's is looked at only while it stands.
        self.left.len() == self.held.len()
            && (*found == Found::default() || unsafe { found.stands(manager) })
            && self
                .left
                .iter()
                .all(|l| unsafe { read(l.kind, l.at) } == l.bits)
    }

    /// The values to change to at this frame's end, if any: `next`, or the ones that waited until now.
    fn due(&mut self, next: Option<Vec<Item>>) -> Option<Vec<Item>> {
        let Some(items) = next else {
            let (frames, items) = self.later.take()?;
            if frames > 1 {
                self.later = Some((frames - 1, items));
                return None;
            }
            return Some(items);
        };
        self.later = None;
        if cascades(self.held.iter().map(|h| &h.item)) & !cascades(items.iter()) == 0 {
            return Some(items);
        }
        // A cascade that was drawn until now is left out: what was held stays for a while, without a sun.
        let mut first: Vec<Item> = self.held.iter().map(|h| h.item.clone()).collect();
        for mut sun in parse(NO_SUN).items {
            sun.name = NO_SUN_NAME.into();
            put(&mut first, sun);
        }
        self.later = Some((CLEAR_FRAMES, items));
        Some(first)
    }

    /// Takes `items` in place of what was held. A place that is no longer among them gets the title's own
    /// value back; these come back by name, or nothing at all while more is to come.
    ///
    /// # Safety
    /// As [`Holder::frame`], with a renderer.
    unsafe fn change(&mut self, items: Vec<Item>, manager: usize) -> Option<Vec<String>> {
        let mut gone = std::mem::take(&mut self.held);
        for item in items {
            let same = |h: &Held| h.item.place == item.place && h.item.kind == item.kind;
            let held = match gone.iter().position(same) {
                Some(at) => Held {
                    item,
                    ..gone.swap_remove(at)
                },
                None => Held::new(item),
            };
            self.held.push(held);
        }
        let mut back = Vec::new();
        for mut held in gone {
            let stands = match held.item.place {
                Place::Image(_) => held.at != 0,
                // SAFETY: the manager as it is now, between two frames.
                Place::Phase { kind, at } => unsafe {
                    self.phases
                        .phase(manager, kind, at)
                        .is_some_and(|p| p + at == held.at)
                },
            };
            // SAFETY: the place it was held at, which still stands.
            if stands && unsafe { held.give_back() } {
                back.push(format!(
                    "{}={}",
                    held.item.name,
                    held.item.kind.show(held.own)
                ));
            }
        }
        let phase = |h: &Held| matches!(h.item.place, Place::Phase { .. });
        if !self.held.iter().any(phase) {
            self.phases.found = Found::default();
        }
        self.later.is_none().then_some(back)
    }

    /// The title makes its frame's resources anew once this returns: the switches it makes targets by are its
    /// own again until the next frame's end.
    ///
    /// # Safety
    /// As [`Holder::frame`].
    pub(super) unsafe fn before_reset(&mut self) {
        for held in self
            .held
            .iter_mut()
            .filter(|h| h.item.rule == Rule::Targets)
        {
            // SAFETY: a place of the image that was held before.
            unsafe { held.give_back() };
        }
    }

    /// What is held and what the title had there, for the log.
    fn line(&self, back: &[String]) -> String {
        let mut line = String::new();
        for held in &self.held {
            let sep = if line.is_empty() { "" } else { ", " };
            let show = |bits: u32| held.item.kind.show(bits);
            let (name, asked, wanted) = (&held.item.name, show(held.asked()), show(held.wanted()));
            let _ = match held.at {
                0 => write!(line, "{sep}{name}={asked} (waits for its drawing phase)"),
                _ if asked == wanted => {
                    write!(line, "{sep}{name}={asked} (the title's {})", show(held.own))
                }
                _ => write!(
                    line,
                    "{sep}{name}={wanted}, not {asked} (the title's {})",
                    show(held.own)
                ),
            };
            if held.again > 0 {
                let _ = write!(line, " [written by the title {} times since]", held.again);
            }
        }
        let held = match self.held.len() {
            0 => "none held".to_owned(),
            n => format!("{n} held: {line}"),
        };
        match back {
            [] => held,
            back => format!("{held}; given back: {}", back.join(", ")),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::super::table::{DATA, parse};
    use super::*;

    thread_local! {
        /// The mock heap's blocks, by address and length: what [`mapped`] lets be read.
        static BLOCKS: RefCell<Vec<(usize, usize)>> = const { RefCell::new(Vec::new()) };
    }

    /// Reads what lies whole in one of [`BLOCKS`], as the kernel would answer for mapped memory.
    fn mapped(at: usize, out: &mut [u8]) -> bool {
        let inside = |&(start, len): &(usize, usize)| at >= start && at + out.len() <= start + len;
        if !BLOCKS.with_borrow(|b| b.iter().any(inside)) {
            return false;
        }
        // SAFETY: inside a live block of the test.
        unsafe { std::ptr::copy_nonoverlapping(at as *const u8, out.as_mut_ptr(), out.len()) };
        true
    }

    /// A mapped image of the known build's size, all zero (pages nobody touches cost nothing), and the title's
    /// objects on a heap of its own.
    struct Title {
        image: Vec<u64>,
        heap: Vec<Vec<u64>>,
    }

    impl Title {
        fn new() -> Title {
            BLOCKS.with_borrow_mut(Vec::clear);
            Title {
                image: vec![0; DATA.end / 8 + 1],
                heap: Vec::new(),
            }
        }

        fn base(&mut self) -> usize {
            self.image.as_mut_ptr() as usize
        }

        /// The title writes one of its values.
        fn set(&mut self, item: &str) {
            let item = parse(item).items.remove(0);
            let Place::Image(at) = item.place else {
                panic!("a place of the image")
            };
            // SAFETY: inside the mock image.
            unsafe { write(item.kind, self.base() + at, item.bits.unwrap()) };
        }

        fn has(&mut self, item: &str) -> bool {
            let item = parse(item).items.remove(0);
            let Place::Image(at) = item.place else {
                panic!("a place of the image")
            };
            // SAFETY: inside the mock image.
            unsafe { read(item.kind, self.base() + at) == item.bits.unwrap() }
        }

        fn block(&mut self, words: usize) -> usize {
            self.heap.push(vec![0; words]);
            let at = self.heap.last().unwrap().as_ptr() as usize;
            BLOCKS.with_borrow_mut(|b| b.push((at, words * 8)));
            at
        }

        fn put(&mut self, at: usize, value: u64) {
            // SAFETY: a word of the mock image or heap.
            unsafe { (at as *mut u64).write(value) };
        }

        /// The title makes `count` phases, the one of kind 0x13 at `index`, and their manager: that phase.
        fn world(&mut self, count: usize, index: usize) -> usize {
            let list = self.block(count);
            let mut wanted = 0;
            for i in 0..count {
                let phase = self.block(0x5000 / 8);
                let kind = if i == index { 0x13 } else { 0x100 + i as u64 };
                self.put(phase + KIND, kind);
                self.put(list + i * 8, phase as u64);
                if i == index {
                    wanted = phase;
                }
            }
            let manager = self.block(0x60 / 8);
            self.put(manager + LIST, list as u64);
            self.put(manager + COUNT, count as u64);
            let at = self.base() + PHASES;
            self.put(at, manager as u64);
            wanted
        }

        fn no_world(&mut self) {
            let at = self.base() + PHASES;
            self.put(at, 0);
        }
    }

    fn items(text: &str) -> Vec<Item> {
        let asked = parse(text);
        assert_eq!(asked.bad, Vec::<String>::new());
        asked.items
    }

    fn holder(title: &mut Title) -> Holder {
        Holder::new(title.base(), mapped)
    }

    /// A frame's end, with these values from now on if any are given.
    fn frame(holder: &mut Holder, next: Option<&str>) -> Option<String> {
        // SAFETY: the mock image and its heap.
        unsafe { holder.frame(|| next.map(items)) }
    }

    /// Frames until the values that wait for a cleared shadow map are held: the line of that change.
    fn settled(holder: &mut Holder) -> String {
        (0..CLEAR_FRAMES)
            .find_map(|_| frame(holder, None))
            .expect("held once the shadow map is clear")
    }

    #[test]
    fn values_are_held_and_given_back() {
        let mut title = Title::new();
        for own in ["sun_min=0.0005", "lod0=1", "cascades=255", "traffic=1"] {
            title.set(own);
        }
        title.world(45, 0);
        let mut h = holder(&mut title);
        assert_eq!(
            frame(&mut h, Some("sun_min=1e9 lod0=0.5 cascades=0xF1")),
            None
        );
        assert_eq!(
            settled(&mut h),
            "3 held: sun_min=1000000000 (the title's 0.0005), lod0=0.5 (the title's 1), \
             cascades=241 (the title's 255)"
        );
        for ours in ["sun_min=1e9", "lod0=0.5", "cascades=0xF1", "traffic=1"] {
            assert!(title.has(ours), "{ours}");
        }
        assert_eq!(frame(&mut h, None), None);
        // One changes, one goes, one is new. The value before is ours, not the title's.
        let line = frame(&mut h, Some("lod0=0.65 cascades=0xF1 traffic=0.5")).unwrap();
        assert_eq!(
            line,
            "3 held: lod0=0.65 (the title's 1), cascades=241 (the title's 255), \
             traffic=0.5 (the title's 1); given back: sun_min=0.0005"
        );
        for now in [
            "sun_min=0.0005",
            "lod0=0.65",
            "cascades=0xF1",
            "traffic=0.5",
        ] {
            assert!(title.has(now), "{now}");
        }
        // All go.
        let line = frame(&mut h, Some("")).unwrap();
        assert!(
            line.starts_with("none held; given back: ") && line.contains("traffic=1"),
            "{line}"
        );
        for own in ["sun_min=0.0005", "lod0=1", "cascades=255", "traffic=1"] {
            assert!(title.has(own), "{own}");
        }
    }

    #[test]
    fn a_value_the_title_writes_is_its_own_from_then_on() {
        let mut title = Title::new();
        title.set("sun_min=0.0005");
        title.world(45, 0);
        let mut h = holder(&mut title);
        frame(&mut h, Some("sun_min=1e9 lod0=0.5"));
        // A level load: the title's own is another one now, and ours is back at the next frame's end.
        title.set("sun_min=0.002");
        frame(&mut h, None);
        assert!(title.has("sun_min=1e9"));
        // It reads ours back as it saves its own: nothing changes.
        title.set("sun_min=1e9");
        frame(&mut h, None);
        let line = frame(&mut h, Some("")).unwrap();
        assert_eq!(line, "none held; given back: sun_min=0.002, lod0=0");
        assert!(title.has("sun_min=0.002"));
        // The title wrote it just before it goes: that stays.
        frame(&mut h, Some("sun_min=1e9"));
        title.set("sun_min=0.003");
        assert_eq!(frame(&mut h, Some("")).as_deref(), Some("none held"));
        assert!(title.has("sun_min=0.003"));
        // How often is said with the next change.
        frame(&mut h, Some("sun_min=1e9"));
        for own in ["sun_min=1", "sun_min=2"] {
            title.set(own);
            frame(&mut h, None);
        }
        let line = frame(&mut h, Some("sun_min=1e8")).unwrap();
        assert_eq!(
            line,
            "1 held: sun_min=100000000 (the title's 2) [written by the title 2 times since]"
        );
    }

    #[test]
    fn nothing_is_written_without_a_renderer() {
        let mut title = Title::new();
        title.set("lod0=1");
        let mut h = holder(&mut title);
        // The values wait where they are until then.
        let mut asked = false;
        // SAFETY: the mock image.
        let line = unsafe {
            h.frame(|| {
                asked = true;
                None
            })
        };
        assert!(line.is_none() && !asked);
        title.world(45, 0);
        frame(&mut h, Some("lod0=0.5"));
        assert!(title.has("lod0=0.5"));
        title.no_world();
        title.set("lod0=1");
        assert_eq!(frame(&mut h, Some("")), None);
        assert!(title.has("lod0=1"));
    }

    #[test]
    fn target_switches_only_go_from_one_to_nought_and_are_one_at_a_reset() {
        let mut title = Title::new();
        title.world(45, 0);
        let mut h = holder(&mut title);
        // The title has not made these targets (or has them off itself): they stay as they are.
        let line = frame(&mut h, Some("reflections=0 indirect=1")).unwrap();
        assert!(line.contains("indirect=0, not 1 (the title's 0)"), "{line}");
        assert!(title.has("reflections=0") && title.has("indirect=0"));
        // Now it has.
        title.set("reflections=1");
        title.set("indirect=1");
        frame(&mut h, None);
        assert!(title.has("reflections=0") && title.has("indirect=1"));
        // A reset finds them on, and the frame after it takes the one away again.
        // SAFETY: the mock image.
        unsafe { h.before_reset() };
        assert!(title.has("reflections=1") && title.has("indirect=1"));
        frame(&mut h, None);
        assert!(title.has("reflections=0") && title.has("indirect=1"));
        // Two resets on end, and one after the item has gone.
        for _ in 0..2 {
            // SAFETY: the mock image.
            unsafe { h.before_reset() };
            assert!(title.has("reflections=1"));
        }
        frame(&mut h, None);
        let line = frame(&mut h, Some("indirect=0")).unwrap();
        assert!(line.ends_with("given back: reflections=1"), "{line}");
        assert!(title.has("reflections=1") && title.has("indirect=0"));
        // Asking for 1 gives it back too.
        frame(&mut h, Some("indirect=1"));
        assert!(title.has("indirect=1"));
    }

    #[test]
    fn a_number_the_title_has_room_for_is_only_lowered() {
        let mut title = Title::new();
        title.set("cascade_limit=4");
        title.set("@9CE1118:i32=100");
        title.world(45, 0);
        let mut h = holder(&mut title);
        let line = frame(&mut h, Some("cascade_limit=2 voices=200")).unwrap();
        assert!(
            line.contains("voices=100, not 200 (the title's 100)"),
            "{line}"
        );
        assert!(title.has("cascade_limit=2") && title.has("voices=100"));
        // The title takes ours for its own at its next load, then sets a lower one of its own.
        title.set("voices=230");
        frame(&mut h, None);
        assert!(title.has("voices=200"));
        title.set("voices=50");
        frame(&mut h, None);
        assert!(title.has("voices=50"));
        frame(&mut h, Some(""));
        assert!(title.has("cascade_limit=4") && title.has("voices=50"));
    }

    #[test]
    fn a_cascade_is_left_out_once_the_shadow_map_is_clear() {
        let mut title = Title::new();
        for own in ["sun_min=0.0005", "cascades=255", "lod0=1"] {
            title.set(own);
        }
        title.world(45, 0);
        let mut h = holder(&mut title);
        let mut change = |next: &str, waits: bool, line: &str| {
            let mut said = frame(&mut h, Some(next));
            if waits {
                // What was held stays, and there is no sun, until the map is clear.
                for _ in 0..CLEAR_FRAMES {
                    assert_eq!(said, None, "{next}");
                    assert!(
                        title.has("sun_min=1e9") && !title.has("cascades=0xF1"),
                        "{next}"
                    );
                    said = frame(&mut h, None);
                }
            }
            assert_eq!(said.as_deref(), Some(line), "{next}");
            assert!(title.has("sun_min=0.0005"));
        };
        let lod = "lod0=0.5 (the title's 1)";
        let sun = format!("{NO_SUN_NAME}=0.0005");
        change("lod0=0.5", false, &format!("1 held: {lod}"));
        let near = "cascades=241 (the title's 255)";
        change(
            "cascades=0xF1 lod0=0.5",
            true,
            &format!("2 held: {near}, {lod}; given back: {sun}"),
        );
        // Nothing to clear when no other is left out, nor when they come back.
        change(
            "cascades=0xF1",
            false,
            &format!("1 held: {near}; given back: lod0=1"),
        );
        change(
            "cascades=0xF3",
            false,
            "1 held: cascades=243 (the title's 255)",
        );
        change(
            "cascades=0xF1",
            true,
            &format!("1 held: {near}; given back: {sun}"),
        );
        change("", false, "none held; given back: cascades=255");

        // Another change while the map is being cleared takes the place of the first.
        frame(&mut h, Some("cascades=0xF1"));
        frame(&mut h, None);
        let line = frame(&mut h, Some("lod0=0.5")).unwrap();
        assert_eq!(line, format!("1 held: {lod}; given back: {sun}"));
        assert!(title.has("sun_min=0.0005") && title.has("cascades=255"));

        // A cutscene of the title leaves out some itself: those stay out.
        frame(&mut h, Some("cascades=0xF3"));
        settled(&mut h);
        title.set("cascades=0xF5");
        frame(&mut h, None);
        assert!(title.has("cascades=0xF1"));
        let line = frame(&mut h, Some("cascades=0xF3 lod0=0.5")).unwrap();
        assert!(
            line.contains("cascades=241, not 243 (the title's 245) [written by the title 1 times"),
            "{line}"
        );
    }

    #[test]
    fn the_phase_that_scans_for_ray_tracing_is_found_and_followed() {
        let mut title = Title::new();
        // SAFETY: a phase of the mock heap.
        let off = |phase: usize| unsafe { read(Kind::U8, phase + 0x751) };
        for (count, index) in [(30, 0), (45, 7), (60, 59)] {
            let phase = title.world(count, index);
            let mut h = holder(&mut title);
            let line = frame(&mut h, Some("rt_off=1")).unwrap();
            assert_eq!(line, "1 held: rt_off=1 (the title's 0)");
            assert_eq!(off(phase), 1);
            // A new renderer has new phases. The old one is not touched again.
            title.put(phase + 0x750, 0);
            let new = title.world(45, 3);
            frame(&mut h, None);
            assert_eq!((off(phase), off(new)), (0, 1));
            frame(&mut h, Some(""));
            assert_eq!((off(phase), off(new)), (0, 0));
        }
    }

    #[test]
    fn a_phase_list_that_is_not_as_expected_is_left_alone() {
        type Break<'a> = &'a dyn Fn(&mut Title, usize);
        let broken: [(&str, Break); 7] = [
            ("29 drawing phases", &|t, manager| {
                t.put(manager + COUNT, 29)
            }),
            ("61 drawing phases", &|t, manager| {
                t.put(manager + COUNT, 61)
            }),
            (
                "list of 45 drawing phases at 0x10 is not mapped",
                &|t, manager| {
                    t.put(manager + LIST, 0x10);
                },
            ),
            (
                "drawing phase 0 of 45 at 0x0 is not mapped",
                &|t, manager| {
                    // SAFETY: the mock manager's list.
                    let list = unsafe { word(manager + LIST) };
                    t.put(list, 0);
                },
            ),
            (
                "drawing phase 3 of 45 at 0xdead0000 is not mapped",
                &|t, manager| {
                    // SAFETY: as above.
                    let list = unsafe { word(manager + LIST) };
                    t.put(list + 24, 0xdead_0000);
                },
            ),
            (
                "none of 45 drawing phases is of kind 0x13",
                &|t, manager| {
                    // SAFETY: as above.
                    let phase = unsafe { word(word(manager + LIST) + 40) };
                    t.put(phase + KIND, 0x14);
                },
            ),
            ("has no switch at +0x751", &|t, manager| {
                // SAFETY: as above.
                let phase = unsafe { word(word(manager + LIST) + 40) };
                t.put(phase + 0x750, 0x700);
            }),
        ];
        for (expected, break_it) in broken {
            let mut title = Title::new();
            title.set("lod0=1");
            let phase = title.world(45, 5);
            let at = title.base() + PHASES;
            // SAFETY: the mock image's word.
            let manager = unsafe { word(at) };
            break_it(&mut title, manager);
            let why = walk(mapped, manager, 0x13, 0x751).unwrap_err();
            assert!(why.contains(expected), "{why} for {expected}");
            // SAFETY: a phase of the mock heap.
            let before = unsafe { read(Kind::U8, phase + 0x751) };
            let mut h = holder(&mut title);
            let line = frame(&mut h, Some("rt_off=1 lod0=0.5")).unwrap();
            assert!(
                line.contains("rt_off=1 (waits for its drawing phase)"),
                "{line}"
            );
            assert!(title.has("lod0=0.5"));
            // SAFETY: as above.
            assert_eq!(unsafe { read(Kind::U8, phase + 0x751) }, before);
            // It is looked for again now and then, and at once when the renderer is another one.
            let mut frames = 0;
            while h.phases.wait > 0 {
                frame(&mut h, None);
                frames += 1;
                assert!(frames <= WALK_AGAIN);
            }
            assert_eq!(frames, WALK_AGAIN);
            let new = title.world(45, 5);
            frame(&mut h, None);
            // SAFETY: as above.
            assert_eq!(unsafe { read(Kind::U8, new + 0x751) }, 1, "{expected}");
        }
        assert!(
            walk(mapped, 0x1000, 0x13, 0x751)
                .unwrap_err()
                .contains("manager at 0x1000")
        );
    }

    /// Has the next read of the 64 bytes at `at` come from memory, as after a frame's worth of other work.
    fn forget(at: usize) {
        #[cfg(target_arch = "x86_64")]
        // SAFETY: a mapped place; its bytes stay as they are. No later read comes before the fence.
        unsafe {
            std::arch::x86_64::_mm_clflush(at as *const u8);
            std::arch::x86_64::_mm_mfence();
        }
        #[cfg(not(target_arch = "x86_64"))]
        let _ = at;
    }

    /// `cargo test --release ... title_values::hold::tests::cost -- --ignored --nocapture`
    #[test]
    #[ignore = "a measurement"]
    fn cost() {
        // `rt_off` and as many of the other names; the last case fills up with places without one.
        let some = |n: usize| {
            let named = super::super::table::NAMED.iter().map(|n| n.name);
            let named = named.filter(|n| !["rt_off", "cascades"].contains(n));
            let named = std::iter::once("rt_off").chain(named);
            let named = named.map(|n| format!("{n}={}", if n == "cascade_limit" { 2 } else { 1 }));
            let more = (0..).map(|i| format!("@{:X}:f32=1", 0xA95_E000 + 64 * i));
            named.chain(more).take(n).collect::<Vec<_>>().join(" ")
        };
        for n in [1, 25, 64] {
            let mut title = Title::new();
            title.world(45, 0);
            let mut h = holder(&mut title);
            frame(&mut h, Some(&some(n)));
            assert_eq!(h.held.len(), n);
            // The median of many frames' ends. `written`: the title's own is back in every place.
            let mut median = |cold: bool, written: bool| {
                let mut each: Vec<f64> = (0..2000)
                    .map(|_| {
                        const FRAMES: u32 = 20;
                        let mut spent = std::time::Duration::ZERO;
                        for _ in 0..FRAMES {
                            for held in &h.held {
                                if written {
                                    // SAFETY: a place held in the mock image or heap.
                                    unsafe { write(held.item.kind, held.at, 7) };
                                }
                                if cold {
                                    forget(held.at);
                                    forget(&raw const *held as usize);
                                }
                            }
                            if cold {
                                let found = &h.phases.found;
                                let entry = found.list + found.index * 8;
                                let phase = found.phase + KIND;
                                for at in [h.base + PHASES, found.manager, entry, phase] {
                                    forget(at);
                                }
                                for left in &h.left {
                                    forget(&raw const *left as usize);
                                }
                            }
                            let start = std::time::Instant::now();
                            frame(&mut h, None);
                            spent += start.elapsed();
                        }
                        spent.as_nanos() as f64 / f64::from(FRAMES)
                    })
                    .collect();
                each.sort_by(f64::total_cmp);
                each[each.len() / 2]
            };
            println!(
                "{n} values: {:.0} ns a frame, {:.0} from memory, {:.0} from memory and all written",
                median(false, false),
                median(true, false),
                median(true, true)
            );
        }
    }
}
