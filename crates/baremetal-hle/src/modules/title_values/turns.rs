//! Work of the title that it does in every frame and that is done in turns instead: the animation of people
//! far from the camera (`people_every`, `people_from`), and single tasks of its frame (`task:<graph>/<hash>`).
//!
//! People. The title can animate a person in slices: flag 0x40 of the person's detail component. While it is
//! set the pose is worked out anew only in frames in which the component's update bit is set, with all the
//! time since then at once (+0x905e0, +0x4f15230, +0x4ea5ae0), and the person walks on in between. The title
//! gives that bit to eight people a frame, half of them those who were drawn and have waited longest
//! (+0x14ee080). It only takes people who were not drawn for this, unless the flag is among the component's
//! forced ones (+0x132ce30, +0x39af8c0), which its maker sets to 0 (+0xb27030) and nothing else writes. So
//! here the flag is forced for everyone beyond a distance, and whoever was drawn and has waited too long
//! gets the bit that asks for one update (+0x4f15239 takes it away again), which nothing in the title sets either.
//!
//! Tasks. A frame of the title is made of graphs of tasks. It leaves a task out, and goes on with those that
//! come after it, when a value in the task's node differs from the graph's under a mask (+0x63dd1,
//! +0x4e538d6, +0x4e54792, +0x509b8ba). With a mask of 0 that value alone decides: 0 the task runs, 1 not.
//!
//! All of it is the title's data, no code. Everything runs on its render thread between two frames, when no
//! job works and the main thread waits, and it is undone when there is no world, in a loading screen, and
//! before a reset: a load must find every task.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicU8, AtomicU32};

use super::hold::SafeRead;
use super::table::{Item, Place};

/// The pool of the people's detail components, and in it: where they lie, the size of one, how many there is
/// room for, a word for each and the bits that are all set in it while the place is taken.
const COMPONENTS: usize = 0x99A_B060;
const POOL_HEAD: usize = 0x34;
const POOL_BASE: usize = 0;
const POOL_STRIDE: usize = 8;
const POOL_ROOM: usize = 0xC;
const POOL_WORDS: usize = 0x28;
const POOL_MASK: usize = 0x30;
/// The size of a component, and the most of them this module believes in.
const COMPONENT: usize = 0x68;
const ROOM_MOST: u32 = 4096;
/// In a component: its person, the flags in force, those the title asks not to be used (now and in force),
/// the forced ones, the frame since which the person was drawn and waits for an update, and the update bits.
const PERSON: usize = 8;
const FLAGS: usize = 0x10;
const BLOCKED: [usize; 2] = [0x14, 0x1C];
const FORCED: usize = 0x20;
const WAITS_SINCE: usize = 0x58;
const UPDATES: usize = 0x63;
/// The flag for an animation in slices, the one for the lowest detail (which has its own turns), and the bit
/// that asks for an update in the next frame.
const SLICED: u32 = 0x40;
const LOWEST: u32 = 8;
const ONCE: u8 = 1;
/// The people with their distance from the camera, squared, in metres: where the list lies, how many are in
/// it, and the size of an entry. The title makes it anew at the start of a frame (+0x54d3fb0).
const LIST: usize = 0x7C3_2900;
const LISTED: usize = 0x7C3_2908;
const ENTRY: usize = 0x20;
/// The number of the frame.
const FRAME: usize = 0xABB_EF40;
/// Metres from which people are animated in turns when `people_from` is not given.
const FROM: f32 = 25.0;

/// In a graph: how many tasks it has, and where the list of their nodes lies.
const TASKS: usize = 0x3C;
const NODES: usize = 0x40;
const TASKS_MOST: u32 = 4096;
/// In a node: the hash of the task's name, the mask and the value.
const HASH: usize = 0xDC;
const MASK: usize = 0xE1;
const VALUE: usize = 0xE2;
/// Frames to wait after a look for a task that found none.
const LOOK_AGAIN: u32 = 120;

fn number<const N: usize>(bytes: &[u8], at: usize) -> [u8; N] {
    bytes
        .get(at..)
        .and_then(|b| b.first_chunk())
        .copied()
        .unwrap_or([0; N])
}

fn dword(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(number(bytes, at))
}

fn address(bytes: &[u8], at: usize) -> usize {
    u64::from_le_bytes(number(bytes, at)) as usize
}

/// `N` bytes at an address that may not be mapped.
fn bytes<const N: usize>(read: SafeRead, at: usize) -> Option<[u8; N]> {
    let mut out = [0; N];
    read(at, &mut out).then_some(out)
}

/// What is to be done about one person at a frame's end.
#[derive(Debug, PartialEq, Eq)]
enum Turn {
    /// Nothing: the title's own way.
    Leave,
    /// It was in turns and is not any more.
    End,
    /// In turns; `now`: the next frame has to work its pose out.
    Take { now: bool },
}

/// `component` as it is, its person's squared distance if it is known, and the frame that ends.
fn turn(component: &[u8], distance: Option<f32>, frame: u32, from: f32, every: u32) -> Turn {
    let word = |at: usize| dword(component, at);
    let taken = word(FORCED) & SLICED != 0;
    let blocked = BLOCKED.iter().any(|&at| word(at) & SLICED != 0);
    // A bit that is there already is not ours, though nothing in the title was found that sets it.
    let asked = component.get(UPDATES).is_none_or(|b| b & ONCE != 0) && !taken;
    let far = distance.is_some_and(|d| d >= from * from);
    if !far || blocked || asked || word(FLAGS) & LOWEST != 0 {
        return if taken { Turn::End } else { Turn::Leave };
    }
    // It is drawn and begins to wait in the frame after an update: the one after `every - 1` more is its turn.
    let since = word(WAITS_SINCE);
    let waited = frame.wrapping_add(1).wrapping_sub(since);
    Turn::Take {
        now: since != 0 && waited >= every - 1,
    }
}

/// Has the bits of `mask` at `at` as `on` says, as they are now in `now`.
///
/// # Safety
/// `at` is a mapped and writable byte of the title.
unsafe fn set8(at: usize, now: u8, mask: u8, on: bool) {
    // SAFETY: the caller's byte.
    let byte = unsafe { AtomicU8::from_ptr(at as *mut u8) };
    match (now & mask != 0, on) {
        (false, true) => drop(byte.fetch_or(mask, Relaxed)),
        (true, false) => drop(byte.fetch_and(!mask, Relaxed)),
        _ => {}
    }
}

/// As [`set8`], for four aligned bytes.
///
/// # Safety
/// As [`set8`].
unsafe fn set32(at: usize, now: u32, mask: u32, on: bool) {
    // SAFETY: the caller's word.
    let word = unsafe { AtomicU32::from_ptr(at as *mut u32) };
    match (now & mask != 0, on) {
        (false, true) => drop(word.fetch_or(mask, Relaxed)),
        (true, false) => drop(word.fetch_and(!mask, Relaxed)),
        _ => {}
    }
}

/// The people's animation in turns.
#[derive(Default)]
struct People {
    every: Option<Item>,
    from: Option<Item>,
    /// People may have been taken since the last [`People::rest`].
    taken: bool,
    /// How many were in turns after the last frame, of how many listed.
    count: (usize, usize),
    /// The components and their words as last read, kept for their room.
    components: Vec<u8>,
    words: Vec<u8>,
    list: Vec<u8>,
}

impl People {
    /// Reads the pool afresh: where the first component lies. `None` unless it is as expected.
    ///
    /// # Safety
    /// `base` is the mapped image of the known build.
    unsafe fn pool(&mut self, read: SafeRead, base: usize) -> Option<usize> {
        let pool = address(&bytes::<8>(read, base + COMPONENTS)?, 0);
        let head: [u8; POOL_HEAD] = bytes(read, pool)?;
        let (first, room) = (address(&head, POOL_BASE), dword(&head, POOL_ROOM));
        let known = dword(&head, POOL_STRIDE) as usize == COMPONENT;
        if !known || first == 0 || first % 8 != 0 || !(1..=ROOM_MOST).contains(&room) {
            return None;
        }
        self.components.resize(room as usize * COMPONENT, 0);
        self.words.resize(room as usize * 4, 0);
        let mask = dword(&head, POOL_MASK);
        let whole =
            read(first, &mut self.components) && read(address(&head, POOL_WORDS), &mut self.words);
        // Which are free: their person is taken out, so that nothing below looks at them.
        for (component, word) in self
            .components
            .chunks_exact_mut(COMPONENT)
            .zip(self.words.as_chunks::<4>().0)
        {
            if !u32::from_le_bytes(*word) & mask != 0 {
                component.fill(0);
            }
        }
        whole.then_some(first)
    }

    /// The squared distances by person.
    fn distances(&mut self, read: SafeRead, base: usize) -> Option<HashMap<usize, f32>> {
        let list = address(&bytes::<8>(read, base + LIST)?, 0);
        let listed = u16::from_le_bytes(bytes(read, base + LISTED)?);
        self.list.resize(usize::from(listed) * ENTRY, 0);
        if listed > 0 && !read(list, &mut self.list) {
            return None;
        }
        let entry = |e: &[u8]| (address(e, 0), f32::from_bits(dword(e, 8)));
        Some(self.list.chunks_exact(ENTRY).map(entry).collect())
    }

    /// The end of a frame: gives everyone their turn.
    ///
    /// # Safety
    /// `base` is the mapped image of the known build, between two frames of its render thread.
    unsafe fn frame(&mut self, read: SafeRead, base: usize) {
        let bits = |item: &Option<Item>| item.as_ref().and_then(|i| i.bits);
        let every = bits(&self.every).unwrap_or(1) as u32;
        let from = bits(&self.from).map_or(FROM, |b| f32::from_bits(b as u32));
        if every < 2 {
            return;
        }
        // SAFETY: the caller's image.
        let Some(first) = (unsafe { self.pool(read, base) }) else {
            return;
        };
        let Some(far) = self.distances(read, base) else {
            return;
        };
        let Some(frame) = bytes(read, base + FRAME).map(u32::from_le_bytes) else {
            return;
        };
        self.count = (0, far.len());
        for (i, component) in self.components.chunks_exact(COMPONENT).enumerate() {
            let person = address(component, PERSON) & !0xF;
            if person == 0 {
                continue;
            }
            let (on, now) = match turn(component, far.get(&person).copied(), frame, from, every) {
                Turn::Leave => continue,
                Turn::End => (false, false),
                Turn::Take { now } => (true, now),
            };
            self.taken |= on;
            self.count.0 += usize::from(on);
            // SAFETY: a taken place of the pool, read whole just now; the title never frees the pool.
            unsafe { put(first + i * COMPONENT, component, on, now) };
        }
    }

    /// Nobody is in turns any more: whether anybody was.
    ///
    /// # Safety
    /// `base` is the mapped image of the known build.
    unsafe fn rest(&mut self, read: SafeRead, base: usize) -> bool {
        if !std::mem::take(&mut self.taken) {
            return false;
        }
        // SAFETY: the caller's image.
        let Some(first) = (unsafe { self.pool(read, base) }) else {
            return false;
        };
        for (i, component) in self.components.chunks_exact(COMPONENT).enumerate() {
            if dword(component, FORCED) & SLICED != 0 {
                // SAFETY: as in `frame`.
                unsafe { put(first + i * COMPONENT, component, false, false) };
            }
        }
        true
    }
}

/// Has the component at `at`, which was `now` just before, in turns or not, and updated in the next frame or
/// not.
///
/// # Safety
/// `at` is a component of the title.
unsafe fn put(at: usize, now: &[u8], on: bool, update: bool) {
    // SAFETY: two words of the caller's component.
    unsafe {
        set32(at + FORCED, dword(now, FORCED), SLICED, on);
        set8(at + UPDATES, number::<1>(now, UPDATES)[0], ONCE, update);
    }
}

/// One task of the title's frame, done in one of every few frames.
struct Task {
    item: Item,
    /// Its node, once it was found, and where it stands: the graph and the place in the list.
    found: Option<(usize, usize, usize)>,
    /// Frames until the next look for it, and why the last one found nothing: said once.
    wait: u32,
    why: Option<String>,
    /// Its value is ours: the next frame leaves it out.
    out: bool,
}

impl Task {
    fn names(&self) -> (usize, u32) {
        match self.item.place {
            Place::Task { graph, hash } => (graph, hash),
            _ => (0, 0),
        }
    }

    /// Looks for the node: exactly one of the hash, which the title itself never leaves out.
    fn look(&self, read: SafeRead, base: usize) -> Result<(usize, usize, usize), String> {
        let (graph, hash) = self.names();
        let at = bytes(read, base + graph).map_or(0, u64::from_le_bytes) as usize;
        let none = || format!("no graph of tasks at +{graph:#x}");
        let head: [u8; NODES + 8] = bytes(read, at).ok_or_else(none)?;
        let tasks = dword(&head, TASKS);
        if !(1..=TASKS_MOST).contains(&tasks) {
            return Err(none());
        }
        let mut nodes = vec![0u8; tasks as usize * 8];
        if !read(address(&head, NODES), &mut nodes) {
            return Err(none());
        }
        let has = |&(_, node): &(usize, usize)| {
            node % 8 == 0
                && bytes(read, node.wrapping_add(HASH)).map(u32::from_le_bytes) == Some(hash)
        };
        let nodes = nodes.as_chunks::<8>().0.iter();
        let mut found = nodes
            .map(|n| u64::from_le_bytes(*n) as usize)
            .enumerate()
            .filter(has);
        let (Some((index, node)), None) = (found.next(), found.next()) else {
            return Err(format!(
                "not exactly one of {tasks} tasks at +{graph:#x} is {hash:#010x}"
            ));
        };
        match bytes(read, node + MASK) {
            Some([0, 0]) => Ok((at, index, node)),
            _ => Err(format!(
                "the title itself decides when the task {hash:#010x} runs"
            )),
        }
    }

    /// Whether the node is still where it was found.
    fn stands(&self, read: SafeRead, base: usize) -> Option<usize> {
        let (graph, hash) = self.names();
        let (at, index, node) = self.found?;
        let word = |at: usize| bytes(read, at).map(|b| u64::from_le_bytes(b) as usize);
        let same = word(base + graph)? == at
            && word(word(at + NODES)?.wrapping_add(index * 8))? == node
            && u32::from_le_bytes(bytes(read, node + HASH)?) == hash;
        same.then_some(node)
    }

    /// Has the task left out of the next frame, or not.
    ///
    /// # Safety
    /// `base` is the mapped image of the known build.
    unsafe fn leave_out(&mut self, read: SafeRead, base: usize, out: bool) {
        if self.out == out {
            return;
        }
        self.out = out;
        if let Some(node) = self.stands(read, base) {
            // SAFETY: the node, which was read just now; the title reads this byte and writes it never.
            unsafe { AtomicU8::from_ptr((node + VALUE) as *mut u8) }.store(u8::from(out), Relaxed);
        } else {
            (self.found, self.out) = (None, false);
        }
    }

    /// The end of the frame before the `turn`th.
    ///
    /// # Safety
    /// As [`People::frame`].
    unsafe fn frame(&mut self, read: SafeRead, base: usize, turn: u32) {
        if self.found.is_none() {
            if self.wait > 0 {
                self.wait -= 1;
                return;
            }
            match self.look(read, base) {
                Ok(found) => (self.found, self.why) = (Some(found), None),
                Err(why) => {
                    if self.why.is_none() {
                        tracing::warn!("title values: {}: {why}; it waits", self.item.name);
                    }
                    (self.why, self.wait) = (Some(why), LOOK_AGAIN);
                    return;
                }
            }
        }
        let every = self.item.bits.unwrap_or(1) as u32;
        // SAFETY: the caller's image.
        unsafe { self.leave_out(read, base, every == 0 || !turn.is_multiple_of(every)) };
    }
}

/// Everything that is done in turns.
pub(super) struct Turns {
    read: SafeRead,
    people: People,
    tasks: Vec<Task>,
    turn: u32,
}

impl Turns {
    pub(super) fn new(read: SafeRead) -> Turns {
        Turns {
            read,
            people: People::default(),
            tasks: Vec::new(),
            turn: 0,
        }
    }

    /// Whether an item is one of these.
    pub(super) fn takes(item: &Item) -> bool {
        matches!(
            item.place,
            Place::PeopleEvery | Place::PeopleFrom | Place::Task { .. }
        )
    }

    pub(super) fn items(&self) -> impl Iterator<Item = &Item> {
        let people = self.people.every.iter().chain(&self.people.from);
        people.chain(self.tasks.iter().map(|t| &t.item))
    }

    /// Takes `items` in place of what was asked: what went back to the title's own way, by name.
    ///
    /// # Safety
    /// As [`People::frame`].
    pub(super) unsafe fn change(&mut self, items: Vec<Item>, base: usize) -> Vec<String> {
        let before: Vec<Item> = self.items().cloned().collect();
        if before == items {
            return Vec::new();
        }
        // SAFETY: the caller's promise. The next frame starts from the title's own.
        unsafe { self.rest(base) };
        (self.people.every, self.people.from) = (None, None);
        self.tasks.clear();
        for item in items {
            match item.place {
                Place::PeopleEvery => self.people.every = Some(item),
                Place::PeopleFrom => self.people.from = Some(item),
                _ => self.tasks.push(Task {
                    item,
                    found: None,
                    wait: 0,
                    why: None,
                    out: false,
                }),
            }
        }
        let gone = before
            .iter()
            .filter(|b| !self.items().any(|i| i.place == b.place));
        gone.map(|b| b.name.to_string()).collect()
    }

    /// The end of a frame.
    ///
    /// # Safety
    /// As [`People::frame`].
    pub(super) unsafe fn frame(&mut self, base: usize) {
        self.turn = self.turn.wrapping_add(1);
        // SAFETY: the caller's promise.
        unsafe {
            self.people.frame(self.read, base);
            for task in &mut self.tasks {
                task.frame(self.read, base, self.turn);
            }
        }
    }

    /// Everything is the title's own until the next frame's end. For the people that is a bit in each
    /// component and for a task one byte, so it does no harm while jobs run.
    ///
    /// # Safety
    /// `base` is the mapped image of the known build.
    pub(super) unsafe fn rest(&mut self, base: usize) {
        // SAFETY: the caller's image.
        unsafe {
            self.people.rest(self.read, base);
            for task in &mut self.tasks {
                task.leave_out(self.read, base, false);
            }
        }
    }

    /// Each item with its state, for the log.
    pub(super) fn line(&self) -> Vec<String> {
        let mut all = Vec::new();
        for item in self.items() {
            let mut line = format!(
                "{}={}",
                item.name,
                item.kind.show(item.bits.unwrap_or_default())
            );
            let task = self.tasks.iter().find(|t| t.item.place == item.place);
            let _ = match task {
                Some(task) if task.found.is_none() => write!(line, " (waits for its task)"),
                None if item.place == Place::PeopleEvery => {
                    let (taken, listed) = self.people.count;
                    write!(line, " ({taken} of {listed} people in turns)")
                }
                _ => Ok(()),
            };
            all.push(line);
        }
        all
    }
}

#[cfg(test)]
mod tests;
