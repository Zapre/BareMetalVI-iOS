//! The values while they are held: ours in the title's places, the title's own kept to give back.
//!
//! Everything here runs on the title's render thread, between two of its frames (`super::Frames::answer`),
//! and touches a place with one aligned access, as the title's code does.

use std::fmt::Write as _;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64};

use super::table::{Item, Kind, Place, Rule, budget, parse, put};
use super::turns::Turns;
use super::{MIXER, PHASES, POOL_SIZE, POOL_USED};

/// In the manager: the list of the phases (eight bytes each) and how many there are.
const LIST: usize = 0;
const COUNT: usize = 8;
/// How many phases there can be (this build makes 45). Another number is not the list this module knows.
const COUNTS: std::ops::RangeInclusive<u16> = 30..=60;
/// In a phase: its kind.
const KIND: usize = 8;
/// Frames to wait after a walk over the phases that found nothing.
const WALK_AGAIN: u32 = 120;
/// In the mixer: how many buses it has room for (always [`BUSES`]), how many there are, and where they lie.
/// It makes that room once (+0x43a646a), and a bus is added but none taken away (+0x180e3b7).
const ROOM: usize = 0x10;
const BUSES: u32 = 0x84;
const BUS: usize = 0x820;
/// In a bus: its loudness meter, if it has one. The mixer's own thread makes it when it is asked to
/// (+0x7b9ef); no place in the title asks it to take one away again (+0x7ba3a).
const METER: usize = 0x7B0;
/// In a meter: two pairs of the number of channels it measures. Its maker writes 16 to all four
/// (+0x56a3fda on), nothing else writes them, and with 0 in the second or the fourth it measures none.
const CHANNELS: [usize; 2] = [0x8D80, 0x9890];
const CHANNEL_COUNT: u32 = 16;
/// Frames between two looks for meters: the title makes them at its start and at a load.
const METERS_AGAIN: u32 = 60;
/// The title counts the use of its pool of streamed memory in pages of this size.
const PAGE: u64 = 0x1_0000;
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
unsafe fn read(kind: Kind, at: usize) -> u64 {
    // SAFETY: the caller's place.
    unsafe {
        match kind {
            Kind::U8 => u64::from(AtomicU8::from_ptr(at as *mut u8).load(Relaxed)),
            Kind::U64 => AtomicU64::from_ptr(at as *mut u64).load(Relaxed),
            _ => u64::from(AtomicU32::from_ptr(at as *mut u32).load(Relaxed)),
        }
    }
}

/// # Safety
/// As [`read`], and writable.
unsafe fn write(kind: Kind, at: usize, bits: u64) {
    // SAFETY: the caller's place.
    unsafe {
        match kind {
            Kind::U8 => AtomicU8::from_ptr(at as *mut u8).store(bits as u8, Relaxed),
            Kind::U64 => AtomicU64::from_ptr(at as *mut u64).store(bits, Relaxed),
            _ => AtomicU32::from_ptr(at as *mut u32).store(bits as u32, Relaxed),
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
                    && read(Kind::U32, self.phase + KIND) == u64::from(self.kind)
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

/// The phases [`Holder`] asks for, one of each kind.
struct Phases {
    read: SafeRead,
    kinds: Vec<Sought>,
}

/// A phase that is asked for: kept while the title keeps it, looked for again otherwise. Each kind waits on
/// its own, so one that is not there keeps no other from being found.
struct Sought {
    kind: u32,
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
        let at = self.kinds.iter().position(|s| s.kind == kind);
        let at = at.unwrap_or_else(|| {
            self.kinds.push(Sought {
                kind,
                found: Found::default(),
                wait: 0,
                why: None,
            });
            self.kinds.len() - 1
        });
        let one = &mut self.kinds[at];
        // SAFETY: the caller's manager.
        if one.found != Found::default() && unsafe { one.found.stands(manager) } {
            return Some(one.found.phase);
        }
        one.found = Found::default();
        if one.wait > 0 && one.why.as_ref().is_some_and(|(at, _)| *at == manager) {
            one.wait -= 1;
            return None;
        }
        match walk(self.read, manager, kind, byte) {
            Ok(found) => {
                one.found = found;
                one.why = None;
                Some(found.phase)
            }
            Err(why) => {
                if one.why.as_ref().is_none_or(|(at, _)| *at != manager) {
                    tracing::warn!("title values: {why}; a value for a drawing phase waits");
                }
                (one.why, one.wait) = (Some((manager, why)), WALK_AGAIN);
                None
            }
        }
    }

    /// Whether the title still has every phase that was found.
    ///
    /// # Safety
    /// As [`Found::stands`].
    unsafe fn stand(&self, manager: usize) -> bool {
        self.kinds.iter().all(|s| {
            // SAFETY: the caller's manager.
            s.found == Found::default() || unsafe { s.found.stands(manager) }
        })
    }
}

/// The title's pool of streamed memory, in the image at this base. Its threads hand memory out of it at any
/// time, so what is in use is read where it is needed and not before.
#[derive(Clone, Copy)]
struct Pool(usize);

impl Pool {
    /// The bytes handed out, in whole pages.
    ///
    /// # Safety
    /// The base is that of the mapped image of the known build.
    unsafe fn used(self) -> u64 {
        // SAFETY: the image's word.
        unsafe { read(Kind::U64, self.0 + POOL_USED) }.next_multiple_of(PAGE)
    }

    /// # Safety
    /// As [`Pool::used`].
    unsafe fn size(self) -> u64 {
        // SAFETY: the image's word.
        unsafe { read(Kind::U64, self.0 + POOL_SIZE) }
    }
}

/// One value being held.
struct Held {
    item: Item,
    /// Where it was last looked at: 0 before the first time, elsewhere once the title makes its phases anew.
    at: usize,
    /// The title's own value there: what it had before our first write, or wrote since.
    own: u64,
    /// What we wrote there last. Any other value is the title's.
    ours: Option<u64>,
    /// How often the title has put another value in place of ours.
    again: u32,
    /// For the budget of streamed memory: what it is at the least, whatever the item says ([`Holder::grow`]).
    least: u64,
}

impl Held {
    fn new(item: Item) -> Held {
        Held {
            item,
            at: 0,
            own: 0,
            ours: None,
            again: 0,
            least: 0,
        }
    }

    /// The item's value.
    fn asked(&self) -> u64 {
        self.item.bits.unwrap_or(self.own)
    }

    /// The value to have there: the item's, as far as its rule lets it take the place of the title's own.
    fn wanted(&self) -> u64 {
        let (kind, own, asked) = (self.item.kind, self.own, self.asked());
        match self.item.rule {
            Rule::Lower if kind.number(asked) >= kind.number(own) => own,
            Rule::Targets if own != 1 => own,
            Rule::Mask => own & asked,
            Rule::Budget => own.max(asked / PAGE * PAGE).max(self.least / PAGE * PAGE),
            _ => asked,
        }
    }

    /// Looks at the place at `at` and has the wanted value there, written only when there is another.
    ///
    /// # Safety
    /// `at` is where the item's place is now: mapped, writable and aligned.
    unsafe fn hold(&mut self, at: usize, pool: Pool) -> Left {
        let first = at != self.at;
        if first {
            // The first look, or a new phase: what was there before it is gone with the old one.
            (self.at, self.ours) = (at, None);
        }
        // SAFETY: the caller's place.
        let now = unsafe { read(self.item.kind, at) };
        if self.item.rule == Rule::Budget {
            // SAFETY: as above.
            let (now, settled) = unsafe { self.hold_budget(first, now, pool) };
            // Nothing the place can have, while it is to be looked at again.
            let bits = if settled { now } else { !now };
            let kind = self.item.kind;
            return Left { at, bits, kind };
        }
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

    /// [`Held::hold`] for the budget of streamed memory, with `now` there: what is there afterwards, and
    /// whether that is all, or the next frame's end has to look again. The title sets its own once
    /// (+0x2479731). A higher one that is not ours is `stream_budget`'s relief at work, which lowers it again
    /// itself; the first look may find that one, and then the title's is what it is lowered to.
    ///
    /// On its way down ours follows the use, frame by frame. The title takes the use from the budget without
    /// a sign (+0x67e4c0, +0x1b2bf4): one below the use reads as room without end.
    ///
    /// # Safety
    /// As [`Held::hold`], for the place it last looked at.
    unsafe fn hold_budget(&mut self, first: bool, now: u64, pool: Pool) -> (u64, bool) {
        let ours = self.ours == Some(now);
        if first || (!ours && now < self.own) {
            self.own = now;
        }
        // SAFETY: the caller's image.
        let used = || unsafe { pool.used() };
        // SAFETY: as above.
        let wanted = self.wanted().min(unsafe { pool.size() }).max(self.own);
        // No budget yet: nothing to go by.
        if self.own == 0 || (!ours && now >= wanted) {
            return (now, true);
        }
        let mut bits = wanted.max(used());
        if bits == now {
            return (now, now == wanted);
        }
        // A hand-out may have come between the look at the use and the new budget: then once more, a few
        // times at the most. One that comes later still is seen at the next frame's end.
        for _ in 0..4 {
            // SAFETY: the caller's place.
            unsafe { write(self.item.kind, self.at, bits) };
            let least = wanted.max(used());
            if least <= bits {
                break;
            }
            bits = least;
        }
        // SAFETY: as above.
        unsafe { write(self.item.kind, self.at, bits) };
        self.ours = Some(bits);
        (bits, false)
    }

    /// Puts the title's own value back where ours still stands: what was written then.
    ///
    /// # Safety
    /// As [`Held::hold`], for the place it last looked at.
    unsafe fn give_back(&mut self) -> Option<u64> {
        let (ours, own) = (self.ours.take()?, self.own);
        // SAFETY: the caller's place.
        unsafe {
            if ours == own || read(self.item.kind, self.at) != ours {
                return None;
            }
            write(self.item.kind, self.at, own);
        }
        Some(own)
    }
}

/// What a place had when a look at it was over: all that the next frame's end needs while nothing changes.
struct Left {
    at: usize,
    bits: u64,
    kind: Kind,
}

/// The loudness meters of the title's sound mixer, all with one number of channels to measure. They are looked
/// for now and then, as the title makes more of them; none goes away while the title runs.
struct Meters {
    read: SafeRead,
    asked: Option<Item>,
    /// Frames until the next look, and how many had the number after the last one.
    wait: u32,
    set: usize,
}

impl Meters {
    /// Takes `item` (or none) in place of what was asked: the number that goes back to the meters.
    ///
    /// # Safety
    /// As [`Holder::frame`].
    unsafe fn change(&mut self, item: Option<Item>, base: usize) -> Option<String> {
        let gone = std::mem::replace(&mut self.asked, item)?;
        self.wait = 0;
        // SAFETY: the caller's image.
        let back = self.asked.is_none() && unsafe { self.put(base, CHANNEL_COUNT) } > 0;
        back.then(|| format!("{}={CHANNEL_COUNT}", gone.name))
    }

    /// A frame's end: every so often, the number asked for goes to the meters that have another.
    ///
    /// # Safety
    /// As [`Holder::frame`].
    unsafe fn frame(&mut self, base: usize) {
        let Some(bits) = self.asked.as_ref().and_then(|item| item.bits) else {
            return;
        };
        if self.wait > 0 {
            self.wait -= 1;
            return;
        }
        self.wait = METERS_AGAIN;
        // SAFETY: the caller's image.
        self.set = unsafe { self.put(base, bits as u32) };
    }

    /// Writes `channels` to every meter that has another number: how many meters there are. What the title
    /// has not made whole yet, or anything that does not look as expected, is left alone: a bus is counted
    /// before its first words are there (+0x180e3b7), so no address is taken as one before it was read.
    ///
    /// # Safety
    /// As [`Holder::frame`].
    unsafe fn put(&self, base: usize, channels: u32) -> usize {
        let pair = |at: usize| {
            let mut pair = [0u8; 8];
            let read = (self.read)(at, &mut pair);
            let pair = u64::from_le_bytes(pair);
            read.then_some((pair as u32, (pair >> 32) as u32))
        };
        // SAFETY: the image's word.
        let mixer = unsafe { word(base + MIXER) };
        let mut list = [0u8; 8];
        let buses = match pair(mixer + ROOM) {
            Some((BUSES, count @ 1..=BUSES)) if (self.read)(mixer + ROOM + 8, &mut list) => count,
            _ => return 0,
        };
        let list = u64::from_le_bytes(list) as usize;
        let mut meters = 0;
        for bus in 0..buses as usize {
            let Some((low, high)) = pair(list + bus * BUS + METER) else {
                break;
            };
            let meter = (u64::from(high) << 32 | u64::from(low)) as usize;
            if meter == 0 || !meter.is_multiple_of(8) || meter >> 48 != 0 {
                continue;
            }
            let Some((CHANNEL_COUNT, now @ 0..=CHANNEL_COUNT)) = pair(meter + CHANNELS[0]) else {
                continue;
            };
            if pair(meter + CHANNELS[1]) != Some((CHANNEL_COUNT, CHANNEL_COUNT)) {
                continue;
            }
            meters += 1;
            if now != channels {
                // SAFETY: a meter of the title, which stays until it quits; the mixer's thread reads this
                // word once a block and only asks whether it is 0.
                unsafe { write(Kind::U32, meter + CHANNELS[0] + 4, channels.into()) };
            }
        }
        meters
    }
}

/// The sun shadow cascades that `items` let the title draw, a bit each.
fn cascades<'a>(mut items: impl Iterator<Item = &'a Item>) -> u64 {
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
    /// The budget of streamed memory after its item has gone, until it is down at the title's own.
    leaving: Option<Held>,
    phases: Phases,
    meters: Meters,
    turns: Turns,
}

impl Holder {
    pub(super) fn new(base: usize, read: SafeRead) -> Holder {
        let phases = Phases {
            read,
            kinds: Vec::new(),
        };
        Holder {
            base,
            held: Vec::new(),
            left: Vec::new(),
            later: None,
            leaving: None,
            phases,
            meters: Meters {
                read,
                asked: None,
                wait: 0,
                set: 0,
            },
            turns: Turns::new(read),
        }
    }

    /// Goes on with the budget whose item has gone: what is there now.
    ///
    /// # Safety
    /// As [`Holder::frame`].
    unsafe fn leave(&mut self) -> Option<u64> {
        let held = self.leaving.as_mut()?;
        // SAFETY: the image's word it was held at. With no value asked for, the title's own is wanted.
        let (left, now) = unsafe {
            let left = held.hold(held.at, Pool(self.base));
            (left, read(held.item.kind, held.at))
        };
        if left.bits == held.own {
            self.leaving = None;
        }
        Some(now)
    }

    /// Has the budget of streamed memory at `asked` bytes at the least from now on (0: no longer), beside an item
    /// that asks for one: the larger counts (`stream_budget::grow`).
    ///
    /// This is not only for a frame's end: it goes for any question of the render thread, those of a loading screen
    /// and one without a renderer included. The title's threads go by the budget at all times, not frame by frame;
    /// and what is taken back at a load has to be gone before the next world is there.
    ///
    /// # Safety
    /// `base` is the mapped image of the known build, and the title's render thread calls this.
    pub(super) unsafe fn grow(&mut self, asked: u64) {
        let named = self.held.iter_mut().find(|h| h.item.rule == Rule::Budget);
        let held = match named {
            Some(held) => held,
            None if asked == 0 && self.leaving.is_none() => return,
            // No item asks for it: it is held as one whose item has gone, down to what is asked for here.
            None => self.leaving.get_or_insert_with(|| Held::new(budget())),
        };
        held.least = asked;
        let Place::Image(at) = held.item.place else {
            return;
        };
        // SAFETY: the image's word, which the title's threads read whole.
        unsafe { held.hold(self.base + at, Pool(self.base)) };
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
            // SAFETY: the caller's promise.
            unsafe { self.turns.rest(self.base) };
            return None;
        }
        let items = self.due(next());
        // SAFETY: the caller's promise.
        unsafe { self.leave() };
        // SAFETY: the caller's promise, with a renderer.
        if items.is_none() && unsafe { self.as_left(manager) } {
            // SAFETY: as above.
            unsafe {
                self.meters.frame(self.base);
                self.turns.frame(self.base);
            }
            return None;
        }
        // SAFETY: as above.
        let back = items.and_then(|items| unsafe { self.change(items, manager) });
        // SAFETY: as above.
        unsafe {
            self.meters.frame(self.base);
            self.turns.frame(self.base);
        }
        let pool = Pool(self.base);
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
                // Not among these (`change`).
                _ => continue,
            };
            // SAFETY: a place of the known build's writable data (`table`), or the phase found above.
            self.left.push(unsafe { held.hold(at, pool) });
        }
        back.map(|back| self.line(&back))
    }

    /// Whether every place still has what the last look left there: so it is in nearly every frame.
    ///
    /// # Safety
    /// As [`Holder::frame`], with the manager that is there now.
    unsafe fn as_left(&self, manager: usize) -> bool {
        // SAFETY: the places the last look was at. A drawing phase's is looked at only while it stands.
        self.left.len() == self.held.len()
            && unsafe { self.phases.stand(manager) }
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
        let held = self.held.iter().map(|h| &h.item);
        let held = held.chain(&self.meters.asked).chain(self.turns.items());
        let mut first: Vec<Item> = held.cloned().collect();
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
        gone.extend(self.leaving.take());
        let mut meters = None;
        let (turns, items): (Vec<_>, Vec<_>) = items.into_iter().partition(Turns::takes);
        for item in items {
            if item.place == Place::Meters {
                meters = Some(item);
                continue;
            }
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
        // SAFETY: the caller's promise.
        let (meters, turns) = unsafe {
            let meters = self.meters.change(meters, self.base);
            (meters, self.turns.change(turns, self.base))
        };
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
                _ => false,
            };
            if !stands {
                continue;
            }
            if held.item.rule == Rule::Budget {
                // SAFETY: the place it was held at.
                let was = unsafe { read(held.item.kind, held.at) };
                let (name, said) = (held.item.name.clone(), held.item.bits.take().is_some());
                self.leaving = Some(held);
                // SAFETY: the caller's promise.
                let now = unsafe { self.leave() };
                back.extend(
                    now.filter(|&now| said && now != was)
                        .map(|now| format!("{name}={now}")),
                );
                continue;
            }
            // SAFETY: the place it was held at, which still stands.
            if let Some(own) = unsafe { held.give_back() } {
                let Item { name, kind, .. } = &held.item;
                back.push(format!("{name}={}", kind.show(own)));
            }
        }
        back.extend(meters);
        back.extend(turns);
        let held = &self.held;
        self.phases.kinds.retain(|s| {
            held.iter()
                .any(|h| matches!(h.item.place, Place::Phase { kind, .. } if kind == s.kind))
        });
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
        // SAFETY: the caller's promise.
        unsafe { self.rest() };
    }

    /// Nothing is done in turns until the next frame's end: the title is about to load, or loads.
    ///
    /// # Safety
    /// `base` is the mapped image of the known build.
    pub(super) unsafe fn rest(&mut self) {
        // SAFETY: the caller's image.
        unsafe { self.turns.rest(self.base) };
    }

    /// What is held and what the title had there, for the log.
    fn line(&self, back: &[String]) -> String {
        let mut line = String::new();
        for held in &self.held {
            let sep = if line.is_empty() { "" } else { ", " };
            let show = |bits: u64| held.item.kind.show(bits);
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
        if let Some(meters) = &self.meters.asked {
            let sep = if line.is_empty() { "" } else { ", " };
            let asked = meters.kind.show(meters.bits.unwrap_or_default());
            let _ = write!(
                line,
                "{sep}{}={asked} (in {} so far)",
                meters.name, self.meters.set
            );
        }
        let turns = self.turns.line();
        for turn in &turns {
            let sep = if line.is_empty() { "" } else { ", " };
            let _ = write!(line, "{sep}{turn}");
        }
        let meters = usize::from(self.meters.asked.is_some());
        let held = match self.held.len() + meters + turns.len() {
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
    fn the_budget_of_streamed_memory_only_grows_and_never_goes_below_its_use() {
        const BUDGET: usize = 0x9C3_E060;
        const MIB: u64 = 1 << 20;
        let mut title = Title::new();
        title.world(45, 0);
        let base = title.base();
        title.put(base + BUDGET, 2048 * MIB);
        title.put(base + POOL_USED, 2000 * MIB);
        title.put(base + POOL_SIZE, 3977 * MIB);
        let mut h = holder(&mut title);
        // SAFETY: the mock image's word.
        let has = || unsafe { word(base + BUDGET) } as u64;
        let ask = |mib: u64| format!("tex_budget={}", mib * MIB);
        // Lower than there is: nothing.
        let line = frame(&mut h, Some(&ask(1800))).unwrap();
        assert!(
            line.contains("not 1887436800 (the title's 2147483648)"),
            "{line}"
        );
        assert_eq!(has(), 2048 * MIB);
        // Up, in whole pages.
        frame(&mut h, Some(&format!("tex_budget={}", 2304 * MIB + 5)));
        assert_eq!(has(), 2304 * MIB);
        // Relief raises it further and lowers it to where it was: neither is undone.
        for (relief, now) in [(2816, 2816), (2500, 2500), (2304, 2304)] {
            title.put(base + BUDGET, relief * MIB);
            frame(&mut h, None);
            assert_eq!(has(), now * MIB);
        }
        // Down again, as far as the use lets it; the part of a page counts as one.
        title.put(base + POOL_USED, 2200 * MIB + 1);
        frame(&mut h, Some(&ask(2100)));
        assert_eq!(has(), 2200 * MIB + PAGE);
        title.put(base + POOL_USED, 2150 * MIB);
        assert_eq!(
            frame(&mut h, Some("")).as_deref(),
            Some("none held; given back: tex_budget=2254438400")
        );
        assert_eq!(has(), 2150 * MIB);
        // With room: the title's own.
        title.put(base + BUDGET, 2048 * MIB);
        title.put(base + POOL_USED, 2000 * MIB);
        frame(&mut h, Some(&ask(3000)));
        assert_eq!(has(), 3000 * MIB);
        frame(&mut h, Some(""));
        assert_eq!(has(), 2048 * MIB);
        // Never past the pool, and nothing while the title has none.
        title.put(base + POOL_SIZE, 2560 * MIB);
        frame(&mut h, Some(&ask(3000)));
        assert_eq!(has(), 2560 * MIB);
        frame(&mut h, Some(""));
        title.put(base + POOL_SIZE, 0);
        frame(&mut h, Some(&ask(3000)));
        assert_eq!(has(), 2048 * MIB);
    }

    /// The mock image's three words of the streamed memory, in MiB.
    struct Stream(usize);

    impl Stream {
        const BUDGET: usize = 0x9C3_E060;
        const MIB: u64 = 1 << 20;

        fn new(title: &mut Title) -> Stream {
            title.world(45, 0);
            let stream = Stream(title.base());
            stream.set(POOL_SIZE, 3977);
            stream.set(Self::BUDGET, 2048);
            stream
        }

        fn word(&self, at: usize) -> &AtomicU64 {
            // SAFETY: an aligned word of the mock image, which outlives this.
            unsafe { AtomicU64::from_ptr((self.0 + at) as *mut u64) }
        }

        fn set(&self, at: usize, mib: u64) {
            self.word(at).store(mib * Self::MIB, Relaxed);
        }

        fn budget(&self) -> u64 {
            self.word(Self::BUDGET).load(Relaxed) / Self::MIB
        }

        fn ask(mib: u64) -> String {
            format!("tex_budget={}", mib * Self::MIB)
        }
    }

    /// What the title holds above a budget that is lowered goes little by little: the budget follows it, or
    /// the memory of the higher one would be kept until the title quits.
    #[test]
    fn a_lowered_budget_follows_the_use_down() {
        let mut title = Title::new();
        let stream = Stream::new(&mut title);
        let mut h = holder(&mut title);
        frame(&mut h, Some(&Stream::ask(3000)));
        stream.set(POOL_USED, 2900);
        frame(&mut h, Some(&Stream::ask(2304)));
        assert_eq!(stream.budget(), 2900);
        for (used, budget) in [(2600, 2600), (2700, 2700), (2100, 2304), (2200, 2304)] {
            stream.set(POOL_USED, used);
            frame(&mut h, None);
            assert_eq!(stream.budget(), budget, "with {used} in use");
        }
        // The same once the item has gone, down to the title's own.
        frame(&mut h, Some(&Stream::ask(3000)));
        stream.set(POOL_USED, 2900);
        frame(&mut h, Some(""));
        assert_eq!(stream.budget(), 2900);
        for (used, budget) in [(2600, 2600), (1900, 2048), (1000, 2048)] {
            stream.set(POOL_USED, used);
            frame(&mut h, None);
            assert_eq!(stream.budget(), budget, "with {used} in use, given back");
        }
        // It comes again on the way down: the title's own is still known.
        frame(&mut h, Some(&Stream::ask(3000)));
        stream.set(POOL_USED, 2900);
        frame(&mut h, Some("lod0=0.5"));
        frame(&mut h, Some("lod0=0.6"));
        let line = frame(&mut h, Some(&Stream::ask(3100))).unwrap();
        assert!(line.contains("(the title's 2147483648)"), "{line}");
        assert_eq!(stream.budget(), 3100);
        // Relief at work while the item goes: what it leaves behind goes down as well.
        stream.set(Stream::BUDGET, 3500);
        frame(&mut h, Some(""));
        frame(&mut h, None);
        assert_eq!(stream.budget(), 3500);
        stream.set(POOL_USED, 1000);
        stream.set(Stream::BUDGET, 3100);
        frame(&mut h, None);
        assert_eq!(stream.budget(), 2048);
    }

    /// The budget found at the first look can be one that `stream_budget`'s relief holds up for a while.
    #[test]
    fn a_budget_found_raised_by_relief_is_not_taken_for_the_titles() {
        let mut title = Title::new();
        let stream = Stream::new(&mut title);
        stream.set(Stream::BUDGET, 2816);
        stream.set(POOL_USED, 2000);
        let mut h = holder(&mut title);
        frame(&mut h, Some(&Stream::ask(2304)));
        assert_eq!(stream.budget(), 2816);
        // Relief is over.
        stream.set(Stream::BUDGET, 2048);
        frame(&mut h, None);
        assert_eq!(stream.budget(), 2304);
        frame(&mut h, Some(""));
        assert_eq!(stream.budget(), 2048);
    }

    /// The budget that grows (`stream_budget::grow`) beside one asked for by name, and beside relief's.
    #[test]
    fn the_larger_of_the_grown_budget_and_the_one_by_name_counts() {
        let mut title = Title::new();
        let stream = Stream::new(&mut title);
        stream.set(POOL_USED, 2040);
        let mut h = holder(&mut title);
        // SAFETY: the mock image, on the only thread.
        let grow = |h: &mut Holder, mib: u64| unsafe { h.grow(mib * Stream::MIB) };
        // Nothing asked for: nothing is looked at.
        grow(&mut h, 0);
        assert!(h.leaving.is_none() && stream.budget() == 2048);
        // Alone: at once, and it stays through the frames and through changes of other values.
        grow(&mut h, 2176);
        assert_eq!(stream.budget(), 2176);
        for next in [
            None,
            Some("lod0=0.5"),
            Some("lod0=0.6 lod1=0.5"),
            None,
            Some(""),
        ] {
            let line = frame(&mut h, next);
            assert!(!line.is_some_and(|l| l.contains("tex_budget")), "{next:?}");
            assert_eq!(stream.budget(), 2176, "{next:?}");
        }
        // A larger one by name, to any size; a smaller one changes nothing. The title's own is still known.
        let line = frame(&mut h, Some(&Stream::ask(3500))).unwrap();
        assert!(
            line.contains("tex_budget=3670016000 (the title's 2147483648)"),
            "{line}"
        );
        assert_eq!(stream.budget(), 3500);
        grow(&mut h, 2304);
        assert_eq!(stream.budget(), 3500);
        stream.set(POOL_USED, 2100);
        frame(&mut h, Some(&Stream::ask(1900)));
        assert_eq!(stream.budget(), 2304);
        grow(&mut h, 2432);
        frame(&mut h, None);
        assert_eq!(stream.budget(), 2432);
        // The one by name goes, and the grown one is still there.
        frame(&mut h, Some(""));
        assert_eq!(stream.budget(), 2432);
        // Relief raises it for a frame that stands, and lowers it to where it was.
        for relief in [2944, 2432] {
            stream.set(Stream::BUDGET, relief);
            grow(&mut h, 2432);
            frame(&mut h, None);
            assert_eq!(stream.budget(), relief);
        }
        // Never past the pool.
        stream.set(POOL_SIZE, 2500);
        grow(&mut h, 3072);
        assert_eq!(stream.budget(), 2500);
        // Taken back: down with the use, and the title's own in the end, with nothing left to look at.
        stream.set(POOL_USED, 2300);
        grow(&mut h, 0);
        assert_eq!(stream.budget(), 2300);
        stream.set(POOL_USED, 2000);
        grow(&mut h, 0);
        assert_eq!(stream.budget(), 2048);
        frame(&mut h, None);
        assert!(h.leaving.is_none());
    }

    thread_local! {
        /// Runs at every checked read: what other threads of the title do meanwhile.
        static MEANWHILE: std::cell::Cell<Option<(usize, u64)>> = const { std::cell::Cell::new(None) };
    }

    fn mapped_while_streaming(at: usize, out: &mut [u8]) -> bool {
        if let Some((word, value)) = MEANWHILE.get() {
            // SAFETY: a word of the mock image.
            unsafe { AtomicU64::from_ptr(word as *mut u64) }.store(value, Relaxed);
        }
        mapped(at, out)
    }

    /// The look for meters asks the kernel hundreds of times, and the title's streaming threads go on.
    #[test]
    fn the_use_is_read_when_the_budget_is_written_not_before_the_meters() {
        let mut title = Title::new();
        let stream = Stream::new(&mut title);
        stream.set(POOL_USED, 2000);
        let mut h = Holder::new(title.base(), mapped_while_streaming);
        frame(&mut h, Some(&format!("meters=0 {}", Stream::ask(3000))));
        MEANWHILE.set(Some((title.base() + POOL_USED, 2900 * Stream::MIB)));
        frame(&mut h, Some(""));
        MEANWHILE.set(None);
        assert_eq!(stream.budget(), 2900);
    }

    /// The title's hand-outs run beside a budget that goes up and down: at rest it is never below the use
    /// (+0x67e4c0 takes the one from the other without a sign).
    #[test]
    fn a_budget_lowered_beside_hand_outs_is_not_left_below_the_use() {
        use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
        let mut title = Title::new();
        let stream = Stream::new(&mut title);
        let mut h = holder(&mut title);
        for round in 0..300u64 {
            stream.set(POOL_USED, 2000);
            frame(&mut h, Some(&Stream::ask(3000)));
            let stop = AtomicBool::new(false);
            let start = std::sync::Barrier::new(2);
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    start.wait();
                    while !stop.load(SeqCst) {
                        let used = stream.word(POOL_USED).load(SeqCst);
                        if used + PAGE <= stream.word(Stream::BUDGET).load(SeqCst) {
                            stream.word(POOL_USED).store(used + PAGE, SeqCst);
                        }
                    }
                });
                start.wait();
                for _ in 0..round * 10 {
                    std::hint::spin_loop();
                }
                frame(
                    &mut h,
                    Some(if round % 2 == 0 {
                        ""
                    } else {
                        "tex_budget=1879048192"
                    }),
                );
                stop.store(true, SeqCst);
            });
            // The hand-out that was on its way is over: the next frame's end sees it.
            frame(&mut h, None);
            let (used, budget) = (stream.word(POOL_USED), stream.word(Stream::BUDGET));
            assert!(used.load(SeqCst) <= budget.load(SeqCst), "round {round}");
        }
    }

    /// Any run of changes, writes of the title, resets and new renderers: the title always gets back what it
    /// wrote last, finds its targets' switch on at a reset, and never more than it has room for.
    #[test]
    fn whatever_comes_the_title_gets_its_own_back() {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut random = move |below: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % below
        };
        const NAMES: [&str; 5] = ["lod0", "sun_min", "cascades", "voices", "reflections"];
        let numbers = |name: &str| -> &[u32] {
            match name {
                "cascades" => &[0xFF, 0xF7, 0xFB, 0xFD],
                "voices" => &[235, 32, 100, 8],
                "reflections" => &[1, 0],
                // None of them is an item's: the title's own is never taken for ours.
                _ => &[1, 2, 3],
            }
        };
        let mut title = Title::new();
        let mut own = NAMES.map(|name| numbers(name)[0]);
        for (name, own) in NAMES.iter().zip(own) {
            title.set(&format!("{name}={own}"));
        }
        title.world(45, 3);
        let mut h = holder(&mut title);
        for step in 0..20_000 {
            match random(8) {
                0 | 1 => {
                    let mut asked = String::from("rt_off=1");
                    for name in NAMES {
                        asked += &match (random(2), name) {
                            (0, _) => continue,
                            (_, "lod0" | "sun_min") => format!(" {name}=0.{}", 5 + random(4)),
                            (_, "cascades") => {
                                format!(" {name}={}", [0xF1, 0xF3][random(2) as usize])
                            }
                            (_, "voices") => format!(" {name}={}", [31, 99][random(2) as usize]),
                            _ => format!(" {name}=0"),
                        };
                    }
                    frame(&mut h, Some(&asked));
                }
                2 => {
                    let which = random(4) as usize;
                    let all = numbers(NAMES[which]);
                    own[which] = all[random(all.len() as u64) as usize];
                    title.set(&format!("{}={}", NAMES[which], own[which]));
                }
                3 => {
                    // SAFETY: the mock image.
                    unsafe { h.before_reset() };
                    assert!(title.has("reflections=1"), "step {step}");
                }
                4 if random(20) == 0 => {
                    title.no_world();
                    frame(&mut h, Some(""));
                    title.world(30 + random(31) as usize, 5);
                }
                5 if random(4) == 0 => {
                    frame(&mut h, Some(""));
                    for (name, own) in NAMES.iter().zip(own) {
                        assert!(
                            title.has(&format!("{name}={own}")),
                            "step {step}: {name}={own}"
                        );
                    }
                }
                _ => {
                    frame(&mut h, None);
                }
            }
            let voices = Kind::I32;
            // SAFETY: the mock image's word.
            let voices = unsafe { read(voices, title.base() + 0x9CE_1118) };
            assert!(voices <= u64::from(own[3]), "step {step}");
        }
    }

    #[test]
    fn the_loudness_meters_are_found_and_only_they_are_written() {
        let mut title = Title::new();
        title.world(45, 0);
        let mut h = holder(&mut title);
        // No mixer yet.
        let line = frame(&mut h, Some("meters=0")).unwrap();
        assert_eq!(line, "1 held: meters=0 (in 0 so far)");
        let mixer = title.block(0x20 / 8);
        let list = title.block(BUSES as usize * BUS / 8);
        let base = title.base();
        title.put(base + MIXER, mixer as u64);
        let count = |title: &mut Title, n: u32| {
            title.put(mixer + ROOM, u64::from(n) << 32 | u64::from(BUSES));
        };
        count(&mut title, 5);
        title.put(mixer + ROOM + 8, list as u64);
        const BOTH: u64 = 16 << 32 | 16;
        let meter = |title: &mut Title, bus: usize| {
            let meter = title.block(0xADD0 / 8);
            for at in CHANNELS {
                title.put(meter + at, BOTH);
            }
            title.put(list + bus * BUS + METER, meter as u64);
            meter
        };
        let has = |meter: usize| {
            // SAFETY: a meter of the mock heap.
            CHANNELS.map(|at| unsafe { word(meter + at) } as u64)
        };
        let (off, on) = ([16, BOTH], [BOTH; 2]);
        // Two with a meter; one that is something else; one that is not whole yet; one that is no address.
        let (first, second) = (meter(&mut title, 0), meter(&mut title, 3));
        let other = meter(&mut title, 1);
        title.put(other + CHANNELS[1], 16);
        title.put(list + 2 * BUS + METER, 0xdead_0000);
        title.put(list + 4 * BUS + METER, 0x7fff_1234_5673);
        let look =
            |h: &mut Holder| (0..=METERS_AGAIN).for_each(|_| assert_eq!(frame(h, None), None));
        look(&mut h);
        assert_eq!(
            (has(first), has(second), has(other)),
            (off, off, [BOTH, 16])
        );
        // A new bus, and one that lies past the count.
        let (new, past) = (meter(&mut title, 5), meter(&mut title, 6));
        count(&mut title, 6);
        look(&mut h);
        assert_eq!((has(new), has(past)), (off, on));
        // They stay while other values change, and get their number back when the item goes.
        let line = frame(&mut h, Some("lod0=0.5 meters=0")).unwrap();
        assert_eq!(
            line,
            "2 held: lod0=0.5 (the title's 0), meters=0 (in 3 so far)"
        );
        let line = frame(&mut h, Some("lod0=0.5")).unwrap();
        assert!(line.ends_with("given back: meters=16"), "{line}");
        assert_eq!([first, second, new, past].map(has), [on; 4]);
        look(&mut h);
        assert_eq!(has(first), on);
        // A mixer that does not look as expected is left alone.
        for (at, value) in [
            (mixer + ROOM, 6 << 32 | 0x85),
            (mixer + ROOM, 0x85 << 32 | 0x84),
            (mixer + ROOM, 0x84),
            (mixer + ROOM + 8, 0x10),
            (base + MIXER, 0x10),
        ] {
            // SAFETY: a word of the mock image or heap.
            let was = unsafe { word(at) } as u64;
            title.put(at, value);
            let line = frame(&mut h, Some("meters=0")).unwrap();
            assert!(line.contains("(in 0 so far)"), "{line}");
            assert_eq!(has(first), on);
            title.put(at, was);
            frame(&mut h, Some(""));
        }
        // As the title leaves out a cascade first, the meters stay off.
        frame(&mut h, Some("meters=0"));
        assert_eq!(has(first), off);
        frame(&mut h, Some("meters=0 cascades=0xF1"));
        assert_eq!(has(first), off);
        settled(&mut h);
        assert_eq!(has(first), off);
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
    fn phases_of_several_kinds_are_held_each_by_itself() {
        let mut title = Title::new();
        // SAFETY: a phase of the mock heap.
        let byte = |phase: usize, at: usize| unsafe { read(Kind::U8, phase + at) };
        let scan = title.world(45, 7);
        // SAFETY: the mock image's manager, its list and a phase in it.
        let other =
            |t: &mut Title, i: usize| unsafe { word(word(word(t.base() + PHASES) + LIST) + i * 8) };
        let light = other(&mut title, 20);
        title.put(light + KIND, 0x1);
        title.put(light + 0x750, 0x0100_0000);
        let mut h = holder(&mut title);
        let line = frame(&mut h, Some("rt_off=1 lighting=0 sun_maps_off=1")).unwrap();
        assert!(line.contains("lighting=0 (the title's 1)"), "{line}");
        assert!(
            line.contains("sun_maps_off=1 (waits for its drawing phase)"),
            "{line}"
        );
        assert_eq!((byte(scan, 0x751), byte(light, 0x753)), (1, 0));
        // The one that was not there comes later; the title sets the lighting's byte itself.
        let sun = other(&mut title, 30);
        title.put(sun + KIND, 0x16);
        title.put(light + 0x750, 0x0100_0000);
        for _ in 0..=WALK_AGAIN {
            frame(&mut h, None);
        }
        assert_eq!((byte(sun, 0x751), byte(light, 0x753)), (1, 0));
        // One goes, the others stay held; at last every byte is the title's own again.
        frame(&mut h, Some("rt_off=1"));
        assert_eq!(
            (byte(scan, 0x751), byte(light, 0x753), byte(sun, 0x751)),
            (1, 1, 0)
        );
        frame(&mut h, Some(""));
        assert_eq!(byte(scan, 0x751), 0);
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
            while h.phases.kinds[0].wait > 0 {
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
            let named = named.filter(|n| !["rt_off", "cascades", "tex_budget"].contains(n));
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
            assert_eq!(h.held.len() + usize::from(h.meters.asked.is_some()), n);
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
                                let found = &h.phases.kinds[0].found;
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
