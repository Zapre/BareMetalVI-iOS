//! What the host does in the title's object loader ([`super`]), over the title's memory alone: nothing here
//! needs the runtime or the packs, so the checks run it against the title's own lifted functions on a PC
//! (`tools/lift-win/check/objects_check.py`) and against a small model of them in the tests below.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// The methods of a kind of object that are watched, by their place in the kind's table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// Makes the object of its bytes.
    Place = 0x18,
    /// The object made, or null.
    Pointer = 0x20,
    /// Takes a finished item over; false puts it back on its list.
    Finish = 0x28,
    /// Gives the place in the kind's table back.
    Drop = 0x60,
    /// The object if it is loaded, or null. The one of these the title asks all the time.
    Loaded = 0x68,
    /// Lists what the object needs.
    Depends = 0xa0,
    /// The object made of a map, or null.
    Remade = 0xd0,
}

pub const METHODS: [Method; 7] =
    [Method::Place, Method::Pointer, Method::Finish, Method::Drop, Method::Loaded, Method::Depends, Method::Remade];

/// Where the title's calls of them return to, for the places that matter.
const WALK_LOADED: u64 = 0x258_C667;
const WALK_FINISH: u64 = 0x258_BC45;
const READ_DEPENDS: u64 = 0x259_3D5F;
const READ_PLACE: u64 = 0x259_3E91;
const READ_POINTER: u64 = 0x259_3EAA;
const READ_REMADE: u64 = 0x259_4162;
const REMOVE_DROP: u64 = 0xE_9907;

/// Where an archive device's method for the stored size of an object ([`STORED`], +0x2e0 of its table) returns to
/// when the size is the one an item's decoding is queued with; the first takes the header off it.
const STORED_SLOT: u64 = 0x2E0;
const DECODE_HEADED: u64 = 0x2A8_CBBE;
const DECODE: u64 = 0x2A8_CBD2;
const HEADER: u64 = 0x10;

/// The walk's step of one entry is called from two places; its frame is this far below its return address.
const STEP_FRAME: u64 = 0xB18;
const STEP_OLD: u64 = 0x258_B22C;
const STEP_NEW: u64 = 0x258_BA7E;

/// The title's functions that are called.
const LOCK: u64 = 0xE_8F70;
const UNLOCK: u64 = 0xE_8C30;
const WANTED: u64 = 0x4F8_2ED0;
const COUNTED: u64 = 0x14B_2B40;
const UNCOUNT: u64 = 0x54B_DE90;
const PARENT: u64 = 0x4E7_00F0;
const DEVICE: u64 = 0x4EF_C9F0;
const STORED: u64 = 0x133_0AD0;
const EXTENT: u64 = 0x4F6_0A40;
const HAS_RECORD: u64 = 0x28C_E0A0;
const RECORD: u64 = 0x28C_E0B0;
const IN_FILE: u64 = 0x55B_2780;
/// Whether an object is read as it is stored, in pieces, and decoded by the title's own worker afterwards.
const READ_RAW: u64 = 0x2A8_A870;

/// The title's words.
const MANAGER: u64 = 0x764_B240;
const KINDS: u64 = 0xABC_D210;
const KIND_COUNT: u64 = 0xABC_D208;
const ARCHIVES: u64 = 0x8FD_CE30;
const OWN_SIZE_KIND: u64 = 0x764_A92C;
const HANDLES: u64 = 0xABC_C598;
const HEADED: u64 = 0xABC_C5B0;
const DEVICES: u64 = 0x98D_4B30;
const LOOSE_DEVICE: u64 = 0x7BC_7FC0;
/// The method table of an archive's device, and the record that says how an object is cut into streams.
const ARCHIVE_DEVICE: u64 = 0x62F_D480;
const STREAMS: u64 = 0xE0C1_2D7A_5D48_84C5;

/// The least image these offsets fit in.
pub const IMAGE_LEAST: usize = KINDS as usize + 8;

/// Code that must be there: another build of the title is left alone.
const CODE: [(u64, &[u8]); 28] = [
    (WALK_LOADED - 3, &[0xff, 0x50, 0x68, 0x48, 0x85, 0xc0]),
    (WALK_FINISH - 3, &[0xff, 0x50, 0x28, 0x84, 0xc0]),
    (READ_DEPENDS - 6, &[0xff, 0x90, 0xa0, 0, 0, 0]),
    (READ_PLACE - 3, &[0xff, 0x50, 0x18]),
    (READ_POINTER - 3, &[0xff, 0x50, 0x20, 0x48, 0x85, 0xc0]),
    (READ_REMADE - 6, &[0xff, 0x90, 0xd0, 0, 0, 0]),
    (REMOVE_DROP - 3, &[0xff, 0x50, 0x60]),
    (0x9D_A7C4, &[0xff, 0x50, 0x60]),
    (STEP_OLD - 5, &[0xe8, 0xd4, 0x0b, 0, 0]),
    (STEP_NEW - 5, &[0xe8, 0x82, 0x03, 0, 0]),
    (LOCK, &[0x41, 0x57, 0x41, 0x56]),
    (UNLOCK, &[0x41, 0x56, 0x56, 0x57]),
    (WANTED, &[0x41, 0x56, 0x56, 0x57]),
    (COUNTED, &[0x41, 0x56, 0x56, 0x57]),
    (UNCOUNT, &[0xf7, 0xda, 0x66, 0xf0]),
    (PARENT, &[0x56, 0x57, 0x48, 0x83]),
    (DEVICE, &[0x48, 0x83, 0xec, 0x28]),
    (STORED, &[0x56, 0x57, 0x48, 0x83]),
    (EXTENT, &[0x41, 0x56, 0x56, 0x57]),
    (HAS_RECORD, &[0x48, 0x83, 0xc1, 0x28]),
    (RECORD, &[0x48, 0x83, 0xc1, 0x28]),
    (IN_FILE, &[0x48, 0x8b, 0x49, 0x08]),
    (READ_RAW, &[0x41, 0x56, 0x56, 0x57]),
    (DECODE_HEADED - 6, &[0xff, 0x90, 0xe0, 0x02, 0, 0, 0x48, 0x83, 0xc0, 0xf0]),
    (DECODE - 6, &[0xff, 0x90, 0xe0, 0x02, 0, 0, 0x48, 0x8b, 0x4c, 0x24, 0x20, 0x48, 0x89, 0x41, 0x28]),
    // The worker takes its next job when there is nothing (left) to decode, and stops when the decoder fails.
    (0x19B_4FD1, &[0x48, 0x85, 0xc0, 0x74, 0x59]),
    (0x4EF_C8E0, &[0x81, 0xe1, 0xff, 0xff]),
    (0x258_BE00, &[0x41, 0x57, 0x41, 0x56]),
];

const ID: u32 = 0x0FFF_FFFF;
/// An entry of the loader's tables.
const ENTRY: usize = 0x1C;
const SHARDS: u32 = 503;
/// States of an entry: ready to be read, and given up. The title itself uses the last for objects it holds
/// without a load: no wait counts it, and nothing is read for it.
const READY: u16 = 3;
const HELD: u16 = 6;

/// How many reads must have been where they were worked out to be before that is relied on, of all objects and of
/// those that lie in their archive in the same way (whole, or cut into streams of one of three descriptors).
pub const PROOF: u32 = 32;
const PROOF_OF_LAYOUT: u32 = 8;
const LAYOUTS: usize = 4;
/// Reads that are waited for to prove it, at most.
const EXPECTED: usize = 512;
/// Held entries looked at in one frame.
const SWEEP: usize = 64;

/// Bytes of a storage file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Range {
    /// The host's file object, as the title holds it.
    pub file: u64,
    pub offset: u64,
    pub len: u32,
}

/// Why an object is not loaded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Why {
    /// These of its bytes are not here.
    Bytes(Vec<Range>),
    /// It needs this object, which is not loaded.
    Needs(u32),
}

/// An object that is not loaded, for the record of missing data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Missing {
    pub id: u32,
    pub kind: u8,
    pub why: Why,
    /// The read had failed already: its memory stays taken.
    pub late: bool,
}

/// What the loader needs of the host.
pub trait Host {
    /// Calls the title's function at `at` (its address in memory).
    fn call(&self, at: u64, args: &[u64]) -> u64;
    /// Whether the bytes are here. `None`: this file is not served from a pack, or it cannot be said.
    fn held(&self, range: Range) -> Option<bool>;
    /// Takes note of an object that is not loaded; told once for each.
    fn missing(&self, what: &Missing);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stay {
    /// The entry is in the held state, and counts what it needs.
    Held,
    /// Nobody wants it any more: its entry is ready again, for the walk to drop.
    Freed,
    /// Its read failed after it had started: held for good, its item waiting on the shard's list.
    Late,
}

struct Object {
    stay: Stay,
    /// The entry as it was before it was held.
    entry: [u8; ENTRY],
    /// Sweeps in a row that did not find it.
    gone: u32,
}

#[derive(Default)]
struct State {
    objects: BTreeMap<u32, Object>,
    /// Objects noted, in this run.
    noted: BTreeSet<u32>,
    /// Sources of reads that failed.
    failed: Vec<Range>,
    /// Objects whose raw bytes did not all arrive and were not decoded, by their handle.
    undecoded: BTreeMap<u32, Range>,
    /// The next id a sweep looks at.
    next: u32,
}

/// Reads the loader is about to ask for, to see that they are where they were worked out to be.
#[derive(Default)]
struct Expected {
    /// The range, whether the read must be all of it or may be a part from its start, and the object's layout.
    first: Vec<(Range, bool, usize)>,
}

#[derive(Default)]
struct Kind {
    table: AtomicU64,
    own: [AtomicU64; METHODS.len()],
}

/// Counts for the log.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub held: u32,
    pub freed: u32,
    pub late: u32,
    pub proof: u32,
    pub odd: u32,
}

const KIND_SLOTS: usize = 256;
const SEEN: usize = 4096;

pub struct Loader {
    base: u64,
    /// Whether objects are held, or only noted.
    hold: bool,
    kinds: Box<[Kind]>,
    watched: AtomicU32,
    /// The host's function in the place of the archive device's for a stored size, or 0.
    size: AtomicU64,
    /// Objects whose bytes were found here: the id and the handle, by the id's low bits.
    here: Box<[AtomicU64]>,
    state: Mutex<State>,
    /// Whether `state` has objects, and failed reads.
    any: AtomicBool,
    failed: AtomicBool,
    expected: Mutex<Expected>,
    /// Whether `expected` has any.
    waiting: AtomicBool,
    /// Reads that were where they were worked out to be, and those that were not, by layout.
    proof: [AtomicU32; LAYOUTS],
    wrong: [AtomicU32; LAYOUTS],
    odd: AtomicU32,
    freed: AtomicU32,
    held: AtomicU32,
    late: AtomicU32,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

// Reads and writes of the title's memory: every address comes from the title's own structures, checked for the
// build, or from its stack.
fn r8(at: u64) -> u8 {
    // SAFETY: the note above.
    unsafe { (at as *const u8).read_volatile() }
}
fn r16(at: u64) -> u16 {
    // SAFETY: the note above.
    unsafe { (at as *const u16).read_unaligned() }
}
fn r32(at: u64) -> u32 {
    // SAFETY: the note above.
    unsafe { (at as *const u32).read_unaligned() }
}
fn r64(at: u64) -> u64 {
    // SAFETY: the note above.
    unsafe { (at as *const u64).read_unaligned() }
}
fn w16(at: u64, v: u16) {
    // SAFETY: the note above.
    unsafe { (at as *mut u16).write_unaligned(v) }
}

fn state(entry: u64) -> u16 {
    r16(entry + 0x1A) >> 5 & 0xF
}
fn set_state(entry: u64, to: u16) {
    w16(entry + 0x1A, r16(entry + 0x1A) & !0x1E0 | to << 5);
}

/// Whether the image of `len` bytes at `base` has the code these offsets are of.
///
/// # Safety
/// `len` bytes at `base` are readable.
pub unsafe fn known_code(base: usize, len: usize) -> bool {
    len >= IMAGE_LEAST
        && CODE.iter().all(|(at, bytes)| {
            // SAFETY: inside the image (checked first), whose code bytes are only read.
            (unsafe { std::slice::from_raw_parts((base + *at as usize) as *const u8, bytes.len()) }) == *bytes
        })
}

impl Loader {
    /// `hold`: keep objects whose bytes are not here from being loaded; otherwise they are only noted.
    pub fn new(base: u64, hold: bool) -> Loader {
        Loader {
            base,
            hold,
            kinds: (0..KIND_SLOTS).map(|_| Kind::default()).collect(),
            watched: AtomicU32::new(0),
            size: AtomicU64::new(0),
            here: (0..SEEN).map(|_| AtomicU64::new(0)).collect(),
            state: Mutex::default(),
            any: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            expected: Mutex::default(),
            waiting: AtomicBool::new(false),
            proof: Default::default(),
            wrong: Default::default(),
            odd: AtomicU32::new(0),
            freed: AtomicU32::new(0),
            held: AtomicU32::new(0),
            late: AtomicU32::new(0),
        }
    }

    pub fn counts(&self) -> Counts {
        let of = |c: &AtomicU32| c.load(Ordering::Relaxed);
        Counts { held: of(&self.held), freed: of(&self.freed), late: of(&self.late), proof: self.proof.iter().map(of).sum(), odd: of(&self.odd) + self.wrong.iter().map(of).sum::<u32>() }
    }

    /// Puts `ours` in the place of the watched methods of every kind the title has registered so far, once for
    /// each table. Returns how many tables are watched, or `None` before the title has any.
    ///
    /// # Safety
    /// The image is the known build's and writable; `ours[i]` is a function the title can call for `METHODS[i]`
    /// that answers with [`Loader::on_call`].
    pub unsafe fn watch(&self, ours: &[u64; METHODS.len()]) -> Option<u32> {
        let kinds = r64(self.base + KINDS);
        let count = u32::from(r16(self.base + KIND_COUNT));
        if kinds == 0 || count == 0 {
            return None;
        }
        for k in 0..u64::from(count) {
            let kind = r64(kinds + 8 * k);
            if kind == 0 {
                continue;
            }
            let table = r64(kind);
            if table < self.base || self.kind(table).is_some() {
                continue;
            }
            let Some(slot) = self.free_slot(table) else { break };
            for (own, m) in slot.own.iter().zip(METHODS) {
                own.store(r64(table + m as u64), Ordering::Relaxed);
            }
            slot.table.store(table, Ordering::Release); // found by the calls only once its own methods are there
            for (m, ours) in METHODS.into_iter().zip(ours) {
                // SAFETY: a slot of a method table of the title, aligned; the image is writable (the caller's).
                unsafe { AtomicU64::from_ptr((table + m as u64) as *mut u64) }.store(*ours, Ordering::Release);
            }
            self.watched.fetch_add(1, Ordering::Relaxed);
        }
        Some(self.watched.load(Ordering::Relaxed))
    }

    /// Has `ours` asked for the stored size of objects from the first failed read on: only then can there be raw
    /// bytes that must not be decoded, and until then the title's calls stay its own. False if the table of the
    /// archive's device is not as expected.
    ///
    /// # Safety
    /// As for [`Loader::watch`]; `ours` answers with [`Loader::on_size`].
    pub unsafe fn guard_decoding(&self, ours: u64) -> bool {
        let known = r64(self.base + ARCHIVE_DEVICE + STORED_SLOT) == self.base + STORED;
        if known && self.hold {
            self.size.store(ours, Ordering::Release);
        }
        known
    }

    fn slots(&self, table: u64) -> impl Iterator<Item = &Kind> {
        let from = (table >> 3) as usize;
        (0..KIND_SLOTS).map(move |i| &self.kinds[(from + i) % KIND_SLOTS])
    }
    fn free_slot(&self, table: u64) -> Option<&Kind> {
        self.slots(table).find(|k| k.table.load(Ordering::Relaxed) == 0)
    }
    fn kind(&self, table: u64) -> Option<&Kind> {
        for k in self.slots(table) {
            match k.table.load(Ordering::Acquire) {
                0 => return None,
                t if t == table => return Some(k),
                _ => {}
            }
        }
        None
    }

    /// The title calls method `m` with `a`; `sp` is its stack pointer inside the call (the return address is
    /// there). The answer is the title's own method's, but for the places above.
    pub fn on_call<H: Host>(&self, h: &H, m: Method, sp: u64, a: [u64; 4]) -> u64 {
        let own = match self.kind(r64(a[0])) {
            Some(k) => k.own[METHODS.iter().position(|&x| x == m).unwrap_or(0)].load(Ordering::Relaxed),
            None => return 0, // only watched tables have these functions
        };
        let from = r64(sp).wrapping_sub(self.base);
        let (kind, index) = (a[0], a[1] as u32);
        match (m, from) {
            (Method::Loaded, WALK_LOADED) => {
                let there = h.call(own, &a);
                if there == 0 && self.stays(h, own_depends(self, kind), sp + 8, kind, index) { 1 } else { there }
            }
            (Method::Depends, READ_DEPENDS) => {
                let answer = h.call(own, &a);
                if (self.failed.load(Ordering::Acquire) || self.any.load(Ordering::Acquire)) && self.spoiled(h, kind, index, a[2]) {
                    // SAFETY: the list the title gave: its count. Nothing is waited for.
                    unsafe { ((a[2] + 4) as *mut u32).write_unaligned(0) };
                }
                answer
            }
            (Method::Place, READ_PLACE) | (Method::Pointer, READ_POINTER) | (Method::Remade, READ_REMADE)
                if self.is(ident(kind, index), Stay::Late) =>
            {
                0
            }
            (Method::Finish, WALK_FINISH) if self.is(ident(kind, index), Stay::Late) => {
                self.hold_late(sp + 8, ident(kind, index));
                0
            }
            (Method::Drop, _) => {
                if self.any.load(Ordering::Acquire) {
                    self.dropped(h, ident(kind, index), from == REMOVE_DROP);
                }
                h.call(own, &a)
            }
            _ => h.call(own, &a),
        }
    }

    /// The title asks the archive's device `a[0]` for the stored size of the object with handle `a[1]`.
    ///
    /// An object that is read raw is decoded by a worker (+0x19b4ec0) before the title asks what it needs, and the
    /// worker stops the title when the decoder fails. The size its job is queued with (+0x2a8ca50) is asked for once
    /// the reads are over: if one failed, it is nothing. The worker has a way for that: it decodes nothing and
    /// finishes the job as any other, and the object is not made ([`Loader::spoiled`]).
    pub fn on_size<H: Host>(&self, h: &H, sp: u64, a: [u64; 4]) -> u64 {
        let size = h.call(self.base + STORED, &a);
        let nothing = match r64(sp).wrapping_sub(self.base) {
            DECODE_HEADED => HEADER,
            DECODE => 0,
            _ => return size,
        };
        let handle = a[1] as u32;
        let Some((file, offset, _)) = self.stored(h, a[0], handle, 0) else { return size };
        let Some(whole) = u32::try_from(size).ok().map(|len| Range { file, offset, len }).filter(|&r| self.has_failed(r)) else { return size };
        lock(&self.state).undecoded.insert(handle, whole);
        nothing
    }

    fn is(&self, id: u32, stay: Stay) -> bool {
        self.any.load(Ordering::Acquire) && lock(&self.state).objects.get(&id).is_some_and(|o| o.stay == stay)
    }

    /// The entry the walk's step works on, from the step's frame: the copy the walk keeps on its stack, or the
    /// one it has just added to the shard's new table.
    fn entry_of_step(&self, frame: u64, id: u32) -> Option<(u64, bool)> {
        let walk = frame + STEP_FRAME + 8;
        let (entry, fresh) = match r64(frame + STEP_FRAME).wrapping_sub(self.base) {
            STEP_OLD => (walk + 0x50, false),
            STEP_NEW => {
                let table = r64(walk + 0x38);
                let count = u64::from(r32(table + 4));
                (r64(table + 8) + count.checked_sub(1)? * ENTRY as u64, true)
            }
            _ => return None,
        };
        (r32(entry) & ID == id).then_some((entry, fresh))
    }

    /// An object is about to be asked for: whether it stays unloaded.
    fn stays<H: Host>(&self, h: &H, depends: u64, frame: u64, kind: u64, index: u32) -> bool {
        let id = ident(kind, index);
        let Some((entry, fresh)) = self.entry_of_step(frame, id).filter(|&(e, _)| state(e) == READY) else {
            self.odd.fetch_add(1, Ordering::Relaxed);
            return false;
        };
        let Some(why) = self.lacks(h, depends, entry, kind, index) else {
            // (an object that was held and can be loaded now holds nothing else back)
            if self.any.load(Ordering::Acquire) {
                self.forget(id);
            }
            return false;
        };
        let missing = Missing { id, kind: r8(entry + 0x16), why, late: false };
        if !self.hold {
            self.note(h, &missing);
            return false;
        }
        // An entry nobody wants stays ready: the walk drops it next, with all it counts.
        if !fresh && h.call(self.base + WANTED, &[entry]) & 0xFF == 0 {
            return true;
        }
        let mut before = [0; ENTRY];
        // SAFETY: the entry, found above.
        unsafe { std::ptr::copy_nonoverlapping(entry as *const u8, before.as_mut_ptr(), ENTRY) };
        {
            let mut s = lock(&self.state);
            s.objects.insert(id, Object { stay: Stay::Held, entry: before, gone: 0 });
            self.any.store(true, Ordering::Release);
        }
        set_state(entry, HELD);
        self.held.fetch_add(1, Ordering::Relaxed);
        self.note(h, &missing);
        true
    }

    fn forget(&self, id: u32) -> Option<Object> {
        let mut s = lock(&self.state);
        let gone = s.objects.remove(&id);
        self.any.store(!s.objects.is_empty(), Ordering::Release);
        gone
    }

    /// The object that `id` is a part of, or [`ID`] for none.
    fn parent<H: Host>(&self, h: &H, id: u32) -> u32 {
        let mut parent = [ID; 2];
        h.call(self.base + PARENT, &[parent.as_mut_ptr() as u64, u64::from(id)]);
        parent[0] & ID
    }

    fn note<H: Host>(&self, h: &H, missing: &Missing) {
        if lock(&self.state).noted.insert(missing.id) {
            h.missing(missing);
        }
    }

    /// What keeps the object of `entry` from being loaded: something it needs, or its own bytes.
    fn lacks<H: Host>(&self, h: &H, depends: u64, entry: u64, kind: u64, index: u32) -> Option<Why> {
        let id = r32(entry) & ID;
        if self.any.load(Ordering::Acquire) {
            let parent = self.parent(h, id);
            let mut needs = [0u32; 2 + 0x100];
            needs[0] = 0x80;
            h.call(depends, &[kind, u64::from(index), needs.as_mut_ptr() as u64, 0]);
            let count = (needs[1] as usize).min(0x80);
            let s = lock(&self.state);
            // (an entry given back keeps nothing loaded: it is as good as held)
            if let Some(&need) = needs[2..2 + count].iter().chain(&[parent]).find(|&&n| s.objects.contains_key(&(n & ID))) {
                return Some(Why::Needs(need & ID));
            }
        }
        // An object without a file of its own.
        if r8(entry + 0x18) & 1 != 0 {
            return None;
        }
        let handle = self.handle(id)?;
        let seen = &self.here[id as usize % SEEN];
        let mark = u64::from(id) << 32 | u64::from(handle);
        let failed = self.failed.load(Ordering::Acquire);
        if !failed && seen.load(Ordering::Relaxed) == mark {
            return None;
        }
        let (ranges, layout) = self.ranges(h, id, kind, r8(entry + 0x16), handle)?;
        let lacking: Vec<Range> = ranges.iter().copied().filter(|&r| h.held(r) == Some(false) || failed && self.has_failed(r)).collect();
        if !self.proven_for(layout) {
            self.expect(&ranges, layout);
            return None;
        }
        if lacking.is_empty() {
            seen.store(mark, Ordering::Relaxed);
            return None;
        }
        Some(Why::Bytes(lacking))
    }

    /// The object's handle in its archive.
    fn handle(&self, id: u32) -> Option<u32> {
        let handles = r64(self.base + HANDLES);
        if handles == 0 || id == ID {
            return None;
        }
        Some(r32(handles + 4 * u64::from(id))).filter(|h| h & 0xFFFF != 0xFFFF)
    }

    /// The bytes the title reads for an object, as its own functions give them. `None` where it reads something
    /// else than the object's stored bytes, or from something else than a plain archive file.
    fn ranges<H: Host>(&self, h: &H, id: u32, kind: u64, number: u8, handle: u32) -> Option<(Vec<Range>, usize)> {
        // An archive is read up to the end of its list of files, and one kind has sizes of its own.
        if kind == r64(self.base + ARCHIVES) || u32::from(number) == r32(self.base + OWN_SIZE_KIND) {
            return None;
        }
        let at = |f: u64| self.base + f;
        let device = h.call(at(DEVICE), &[r64(at(DEVICES)), u64::from(handle)]);
        if device == 0 || device == r64(at(LOOSE_DEVICE)) || r64(device) != at(ARCHIVE_DEVICE) {
            return None;
        }
        let headed = r32(r64(at(HEADED)) + u64::from(id >> 5) * 4) >> (id & 31) & 1 != 0;
        let skip = if headed { HEADER } else { 0 };
        let (file, start, size) = self.stored(h, device, handle, skip)?;
        let args = [device, STREAMS, u64::from(handle)];
        // An object the title decodes itself is read as it is stored, also if it is cut. (The title does not ask
        // this for archives and the kind with sizes of its own, which are left out above.)
        if h.call(at(HAS_RECORD), &args) & 0xFF == 0 || h.call(at(READ_RAW), &[u64::from(handle)]) & 0xFF != 0 {
            return Some((vec![Range { file, offset: start, len: u32::try_from(size).ok()? }], 0));
        }
        let record = h.call(at(RECORD), &args);
        if record == 0 {
            return None;
        }
        let list = record + u64::from(r32(record));
        let (count, form) = (r16(record + 4), r8(record + 7));
        let mut offset = start;
        let mut out = Vec::with_capacity(usize::from(count));
        for i in 0..u64::from(count) {
            let (len, step) = stream(r64(list + 8 * i), form)?;
            out.push(Range { file, offset, len });
            offset += u64::from(step);
        }
        // Streams that do not fill the object are not understood.
        (!out.is_empty() && offset <= start + size.next_multiple_of(16)).then(|| (out, usize::from(form) - 1))
    }

    /// Where an object is stored, without the first `skip` bytes: the host's file, the offset and the size.
    fn stored<H: Host>(&self, h: &H, device: u64, handle: u32, skip: u64) -> Option<(u64, u64, u64)> {
        let at = |f: u64| self.base + f;
        let mut within = 0u64;
        let file = h.call(at(EXTENT), &[device, u64::from(handle), &raw mut within as u64]);
        // A file object of the title's storage layer: the host's file, its size, and a table when it is itself
        // packed in blocks (then offsets in it are not the file's).
        if file == 0 || file == u64::MAX || r64(file + 0x20) != 0 {
            return None;
        }
        // SAFETY: `within` was written by the title's function through its address.
        let within = unsafe { (&raw const within).read_volatile() };
        let start = h.call(at(IN_FILE), &[device, skip]).wrapping_add(within);
        let size = h.call(at(STORED), &[device, u64::from(handle)]).checked_sub(skip).filter(|&n| n != 0)?;
        Some((r64(file), start, size))
    }

    /// Whether reads have been where they were worked out to be often enough. (Others read parts of the same
    /// files, so one read elsewhere in an expected range proves nothing by itself.)
    pub fn proven(&self) -> bool {
        self.proof.iter().map(|p| p.load(Ordering::Relaxed)).sum::<u32>() >= PROOF
    }

    /// The same for objects of one layout.
    fn proven_for(&self, layout: usize) -> bool {
        let proof = self.proof[layout].load(Ordering::Relaxed);
        self.proven() && proof >= PROOF_OF_LAYOUT && self.wrong[layout].load(Ordering::Relaxed) <= proof / 16
    }

    fn expect(&self, ranges: &[Range], layout: usize) {
        let mut e = lock(&self.expected);
        for r in ranges.iter().take(4) {
            if e.first.iter().any(|(x, ..)| x == r) {
                continue;
            }
            if e.first.len() == EXPECTED {
                e.first.remove(0);
            }
            e.first.push((*r, ranges.len() > 1, layout));
            self.waiting.store(true, Ordering::Release);
        }
    }

    /// A read of the storage layer, as the title asked for it.
    pub fn read(&self, file: u64, offset: u64, len: u32) {
        if !self.waiting.load(Ordering::Acquire) {
            return;
        }
        let mut e = lock(&self.expected);
        let Some(i) = e.first.iter().position(|(r, ..)| r.file == file && r.offset <= offset && offset < r.offset + u64::from(r.len)) else { return };
        let (r, whole, layout) = e.first[i];
        // A stream is read whole; an object that is not cut is read from its start, in the parts it is made of.
        let as_expected = r.offset == offset && if whole { r.len == len } else { len <= r.len.next_multiple_of(16) };
        if as_expected || whole {
            // (either way it is answered: one object counts once, however often it is read)
            e.first.swap_remove(i);
            self.waiting.store(!e.first.is_empty(), Ordering::Release);
        }
        if as_expected {
            self.proof[layout].fetch_add(1, Ordering::Relaxed);
        } else if whole {
            self.wrong[layout].fetch_add(1, Ordering::Relaxed);
        }
    }

    /// A read failed: the bytes never arrived.
    pub fn read_failed(&self, file: u64, offset: u64, len: u32) {
        let r = Range { file, offset, len };
        let mut s = lock(&self.state);
        if !s.failed.contains(&r) {
            s.failed.push(r);
        }
        let size = self.size.load(Ordering::Acquire);
        if size != 0 {
            // SAFETY: a slot of a method table of the title, aligned, in the image that `guard_decoding` was told
            // is writable. The title sees that this read is over only after it.
            unsafe { AtomicU64::from_ptr((self.base + ARCHIVE_DEVICE + STORED_SLOT) as *mut u64) }.store(size, Ordering::Release);
        }
        self.failed.store(true, Ordering::Release);
    }

    fn has_failed(&self, r: Range) -> bool {
        let end = |r: &Range| r.offset + u64::from(r.len);
        lock(&self.state).failed.iter().any(|f| f.file == r.file && f.offset < end(&r) && r.offset < end(f))
    }

    /// An object's reads are over and it is about to be made: whether that must not happen, because one of them
    /// failed or something it needs is not loaded. (Asked before the title waits for what it needs.)
    fn spoiled<H: Host>(&self, h: &H, kind: u64, index: u32, needs: u64) -> bool {
        let id = ident(kind, index);
        if !self.hold {
            return false;
        }
        if self.is(id, Stay::Late) {
            return true;
        }
        let handle = self.handle(id);
        let undecoded = handle.and_then(|n| lock(&self.state).undecoded.remove(&n));
        let count = r32(needs + 4).min(0x80);
        // (The title's first step passes once its parent has been made, or was given up at the same place.)
        let parent = self.parent(h, id);
        let need = {
            let s = lock(&self.state);
            (0..u64::from(count)).map(|i| r32(needs + 8 + 4 * i) & ID).chain([parent]).find(|n| s.objects.contains_key(n))
        };
        let number = number(kind);
        let why = need.map(Why::Needs).or_else(|| undecoded.map(|r| Why::Bytes(vec![r]))).or_else(|| {
            if !self.failed.load(Ordering::Acquire) {
                return None;
            }
            let (ranges, _) = self.ranges(h, id, kind, number, handle?)?;
            let failed: Vec<Range> = ranges.into_iter().filter(|&r| self.has_failed(r)).collect();
            (!failed.is_empty()).then_some(Why::Bytes(failed))
        });
        let Some(why) = why else { return false };
        {
            let mut s = lock(&self.state);
            s.objects.insert(id, Object { stay: Stay::Late, entry: [0; ENTRY], gone: 0 });
            self.any.store(true, Ordering::Release);
        }
        self.late.fetch_add(1, Ordering::Relaxed);
        self.note(h, &Missing { id, kind: number, why, late: true });
        true
    }

    /// The item of an object that was not made is on its shard's list: it goes back there, and its entry is held
    /// for as long as the title runs, counted once so that the title never removes it. (The walk looks for the
    /// entry of every item on the list without an end to its search.)
    fn hold_late(&self, walk: u64, id: u32) {
        let table = r64(walk + 0x38);
        let entry = find_in(table, id);
        if let Some(entry) = entry.filter(|&e| state(e) != HELD) {
            // SAFETY: the entry's count, which the title changes with locked instructions.
            unsafe { std::sync::atomic::AtomicU16::from_ptr((entry + 0x14) as *mut u16) }.fetch_add(1, Ordering::Relaxed);
            set_state(entry, HELD);
        }
    }

    /// The title gives the object's place back.
    ///
    /// In its walk (`removed` false) it does so some time after it dropped the entry, and only for one that
    /// [`Loader::frame`] let go of: by then the same object may have been asked for and held again, and that hold
    /// stays. When it removed a held entry itself, what the object needs is still counted: the title takes an
    /// entry of that state for one that never counted anything.
    fn dropped<H: Host>(&self, h: &H, id: u32, removed: bool) {
        match lock(&self.state).objects.get(&id).map(|o| o.stay) {
            None | Some(Stay::Late) => return,
            Some(Stay::Held) if !removed => return,
            _ => {}
        }
        self.freed.fetch_add(1, Ordering::Relaxed);
        if !removed {
            self.forget(id);
            return;
        }
        self.locked(h, || {
            if find(r64(self.base + MANAGER), id).is_some_and(|e| state(e) == HELD) {
                // Held again since the removal. A count too many keeps a thing loaded, one too few would free it.
                self.odd.fetch_add(1, Ordering::Relaxed);
                return;
            }
            let Some(o) = self.forget(id).filter(|o| o.stay == Stay::Held) else { return };
            let mut list = [0u64; 1 + 0x81];
            list[0] = 0x80;
            let entry = o.entry; // in its state before: ready, with all it needs counted
            h.call(self.base + COUNTED, &[list.as_mut_ptr() as u64, entry.as_ptr() as u64]);
            let count = (r32(list.as_ptr() as u64 + 4) as usize).min(0x80);
            for &need in list[1..1 + count].iter().filter(|&&n| n != 0) {
                h.call(self.base + UNCOUNT, &[need, 1]);
            }
        });
    }

    /// Runs `f` with the loader's tables to itself, as the title's own removal does.
    fn locked<H: Host>(&self, h: &H, f: impl FnOnce()) {
        let mut held = [0u64; 4];
        h.call(self.base + LOCK, &[held.as_mut_ptr() as u64, 3]);
        f();
        h.call(self.base + UNLOCK, &[held.as_mut_ptr() as u64]);
    }

    /// Once a frame on the title's main thread: held entries nobody wants any more are made ready again, so that
    /// the loader's next walk drops them as it drops any other, with everything they count.
    pub fn frame<H: Host>(&self, h: &H) {
        if !self.any.load(Ordering::Acquire) {
            return;
        }
        let manager = r64(self.base + MANAGER);
        // Never waits for a walk: the next frame does as well.
        if manager == 0 || r32(manager + 0x10) != 0 {
            return;
        }
        let ids: Vec<u32> = {
            let mut s = lock(&self.state);
            let look = |o: &Object| o.stay != Stay::Late;
            let mut ids: Vec<u32> = s.objects.range(s.next..).filter(|(_, o)| look(o)).map(|(&id, _)| id).take(SWEEP).collect();
            if ids.len() < SWEEP {
                let next = s.next;
                ids.extend(s.objects.range(..next).filter(|(_, o)| look(o)).map(|(&id, _)| id).take(SWEEP - ids.len()));
            }
            s.next = ids.last().map_or(0, |id| id + 1);
            ids
        };
        if ids.is_empty() {
            return;
        }
        self.locked(h, || {
            for id in ids {
                let entry = find(manager, id);
                let mut s = lock(&self.state);
                let Some(o) = s.objects.get_mut(&id) else { continue };
                let Some(entry) = entry else {
                    // Removed: the title gives its place back in a moment, or did before it was held again.
                    o.gone += 1;
                    if o.gone > 600 {
                        s.objects.remove(&id);
                        self.any.store(!s.objects.is_empty(), Ordering::Release);
                        self.odd.fetch_add(1, Ordering::Relaxed);
                    }
                    continue;
                };
                o.gone = 0;
                if state(entry) != HELD {
                    continue;
                }
                // The title's own test, on a copy that is ready and has not been wanted in the last walk.
                let mut copy = [0u8; ENTRY];
                // SAFETY: the entry, under the title's lock.
                unsafe { std::ptr::copy_nonoverlapping(entry as *const u8, copy.as_mut_ptr(), ENTRY) };
                let at = copy.as_mut_ptr() as u64;
                set_state(at, READY);
                // SAFETY: the copy.
                unsafe { ((at + 0x18) as *mut u8).write(r8(at + 0x18) & !4) };
                drop(s);
                if h.call(self.base + WANTED, &[at]) & 0xFF == 0 {
                    set_state(entry, READY);
                    if let Some(o) = lock(&self.state).objects.get_mut(&id) {
                        o.stay = Stay::Freed;
                    }
                }
            }
        });
    }
}

/// The title's own method that lists what an object of `kind` needs.
fn own_depends(l: &Loader, kind: u64) -> u64 {
    let i = METHODS.iter().position(|&m| m == Method::Depends).unwrap_or(0);
    l.kind(r64(kind)).map_or(0, |k| k.own[i].load(Ordering::Relaxed))
}

/// The id of object `index` of a kind.
fn ident(kind: u64, index: u32) -> u32 {
    r32(kind + 8).wrapping_add(index & 0x3F_FFFF) & ID
}
fn number(kind: u64) -> u8 {
    r32(kind + 0xC) as u8
}

/// The entry of `id` in one of a shard's tables.
fn find_in(table: u64, id: u32) -> Option<u64> {
    let entries = r64(table + 8);
    (0..u64::from(r32(table + 4))).map(|i| entries + i * ENTRY as u64).find(|&e| r32(e) & ID == id)
}
/// The entry of `id` in the loader's current tables.
fn find(manager: u64, id: u32) -> Option<u64> {
    let shard = manager + 0x20 + u64::from(id % SHARDS) * 0xA0;
    find_in(shard + 16 * u64::from(r32(manager + 0x14)), id)
}

/// The stored size of a stream and the space it takes, from its descriptor (`+0x550db40` of the title).
pub fn stream(d: u64, form: u8) -> Option<(u32, u32)> {
    let (pad, space) = match form {
        2 => ((d >> 0x3A) as u32 & 0xF, (d >> 0x1C) as u32 & 0xFFF_FFF0),
        3 => {
            let len = 0x1_0000 - (d as u32 >> 16);
            let pad = d as u32 >> 16 & 0xF;
            (pad, len + pad)
        }
        4 => ((d >> 0x34) as u32 & 0xF, (d >> 0x18) as u32 & 0xFFF_FFF0),
        _ => return None,
    };
    space.checked_sub(pad).filter(|&n| n != 0).map(|n| (n, space))
}

#[path = "waiting.rs"]
mod waiting;
#[allow(unused_imports, reason = "the check program has no use for them")]
pub use waiting::{Late, Look, Waits};

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
