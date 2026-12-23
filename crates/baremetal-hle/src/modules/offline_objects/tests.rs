//! The decisions, over a made-up title: a piece of memory laid out as the loader's, and a few of its functions.
//! `tools/lift-win/check/objects_check.py` runs the same code with the title's own functions.

use super::*;
use std::cell::{Cell, RefCell};

const LEN: usize = IMAGE_LEAST;
const FIRST: u32 = 0x100;
/// Places past the title's own words, for what the test makes up.
const FREE: u64 = 0x100_0000;
const TABLE: u64 = FREE;
const KIND: u64 = FREE + 0x1000;
const LIST: u64 = FREE + 0x2000;
const MGR: u64 = FREE + 0x1_0000;
const ENTRIES: u64 = FREE + 0x5_0000;
const STACK: u64 = FREE + 0x6_0000;
const HANDLE_LIST: u64 = FREE + 0x7_0000;
const HEAD_BITS: u64 = FREE + 0x8_0000;
const DEVICE_AT: u64 = FREE + 0x9_0000;
const FILE_AT: u64 = FREE + 0x9_1000;
const FILE: u64 = 0x7777;
const CUTS: u64 = FREE + 0x9_2000;
/// The title's methods, by their place in its table.
const OWN: u64 = FREE + 0xA_0000;
const OURS: [u64; 7] = [1, 2, 3, 4, 5, 6, 7];
const LOADED: u16 = 5;

struct Title {
    memory: *mut u8,
    layout: std::alloc::Layout,
    /// What object 0 needs, and what it is a part of.
    needs: RefCell<Vec<u32>>,
    parent: Cell<u32>,
    wanted: Cell<bool>,
    absent: Cell<bool>,
    /// The object is cut into four streams; the title reads it as it is stored.
    cut: Cell<bool>,
    raw: Cell<bool>,
    calls: RefCell<Vec<(u64, u64)>>,
    told: RefCell<Vec<Missing>>,
    locked: Cell<bool>,
}

impl Drop for Title {
    fn drop(&mut self) {
        // SAFETY: allocated in `title` with this layout.
        unsafe { std::alloc::dealloc(self.memory, self.layout) }
    }
}

impl Host for Title {
    fn call(&self, at: u64, args: &[u64]) -> u64 {
        let at = at - self.base();
        self.calls.borrow_mut().push((at, args.get(1).copied().unwrap_or(0)));
        match at {
            LOCK => assert!(!self.locked.replace(true)),
            UNLOCK => assert!(self.locked.replace(false)),
            WANTED => return 0xFF00 | u64::from(self.wanted.get()),
            PARENT => self.put32(args[0], self.parent.get()),
            DEVICE => return self.base() + DEVICE_AT,
            EXTENT => {
                self.put64(args[2], 0x4000);
                return self.base() + FILE_AT;
            }
            IN_FILE => return args[1] + 0x10_0000,
            STORED => return 0x500,
            HAS_RECORD => return 0xFF00 | u64::from(self.cut.get()),
            RECORD => return self.base() + CUTS,
            READ_RAW => return 0xFF00 | u64::from(self.raw.get()),
            COUNTED => {
                // (the entries of what it needs)
                let needs = self.needs.borrow();
                (0..needs.len() as u64).for_each(|i| self.put64(args[0] + 8 + 8 * i, self.entry(1 + i as u32)));
                self.put32(args[0] + 4, needs.len() as u32);
            }
            UNCOUNT => assert!(self.locked.get()),
            _ if at == OWN + Method::Depends as u64 => self.list(args[2]),
            _ if at == OWN + Method::Loaded as u64 => return 0,
            _ if at >= OWN => return 0x55,
            _ => panic!("a call of {at:x}"),
        }
        0
    }
    fn held(&self, range: Range) -> Option<bool> {
        assert!(range == BYTES || self.cut.get() && !self.raw.get(), "{range:?}");
        Some(!self.absent.get())
    }
    fn missing(&self, what: &Missing) {
        self.told.borrow_mut().push(what.clone());
    }
}

const BYTES: Range = Range { file: FILE, offset: 0x10_4000, len: 0x500 };

impl Title {
    fn base(&self) -> u64 {
        self.memory as u64
    }
    fn put32(&self, at: u64, v: u32) {
        // SAFETY: the test's memory, or a variable whose address the code under test gave.
        unsafe { (at as *mut u32).write_unaligned(v) }
    }
    fn put64(&self, at: u64, v: u64) {
        // SAFETY: as above.
        unsafe { (at as *mut u64).write_unaligned(v) }
    }
    fn list(&self, at: u64) {
        for (i, &n) in self.needs.borrow().iter().enumerate() {
            self.put32(at + 8 + 4 * i as u64, n);
        }
        self.put32(at + 4, self.needs.borrow().len() as u32);
    }
    fn count_of(&self, f: u64) -> usize {
        self.calls.borrow().iter().filter(|c| c.0 == f).count()
    }
    /// Entry `n` of the shard, for object `FIRST + n * SHARDS`: all in one shard.
    fn entry(&self, n: u32) -> u64 {
        self.base() + ENTRIES + u64::from(n) * ENTRY as u64
    }
    fn set(&self, n: u32, to: u16) {
        self.put32(self.entry(n), FIRST + n * SHARDS);
        w16(self.entry(n) + 0x1A, 9);
        set_state(self.entry(n), to);
    }
    fn state(&self, n: u32) -> u16 {
        state(self.entry(n))
    }
    fn counted(&self, n: u32) -> u16 {
        r16(self.entry(n) + 0x14)
    }

    /// The title's call of method `m` for object `n`, from `from`.
    fn method(&self, l: &Loader, m: Method, from: u64, n: u32, list: u64) -> u64 {
        let sp = self.base() + STACK;
        self.put64(sp, self.base() + from);
        l.on_call(self, m, sp, [self.base() + KIND, u64::from(n * SHARDS), list, 0])
    }
    /// The walk's question whether object `n` is there, about an entry it is just adding to its table.
    fn asks_new(&self, l: &Loader, n: u32) -> u64 {
        let walk = self.base() + STACK + 8 + STEP_FRAME + 8;
        self.put64(walk - 8, self.base() + STEP_NEW);
        let table = self.base() + STACK + 0x4000;
        self.put64(walk + 0x38, table);
        self.put32(table + 4, n + 1);
        self.put64(table + 8, self.base() + ENTRIES);
        self.method(l, Method::Loaded, WALK_LOADED, n, 0)
    }
    /// The same about an entry of an earlier walk, which the walk has a copy of; the copy goes to the new table.
    fn asks_old(&self, l: &Loader, n: u32) -> u64 {
        let walk = self.base() + STACK + 8 + STEP_FRAME + 8;
        self.put64(walk - 8, self.base() + STEP_OLD);
        // SAFETY: two places in the test's memory that do not overlap.
        let copy = |from: u64, to: u64| unsafe { std::ptr::copy_nonoverlapping(from as *const u8, to as *mut u8, ENTRY) };
        copy(self.entry(n), walk + 0x50);
        let answer = self.method(l, Method::Loaded, WALK_LOADED, n, 0);
        copy(walk + 0x50, self.entry(n));
        answer
    }
    /// The last step of the object's item: how many needs the title is left to wait for, and what the methods say.
    fn ends(&self, l: &Loader, n: u32) -> (u32, u64, u64) {
        let list = self.base() + LIST;
        self.put64(list, 0x80);
        self.method(l, Method::Depends, READ_DEPENDS, n, list);
        let place = self.method(l, Method::Place, READ_PLACE, n, 0);
        self.put64(self.base() + STACK + 8 + 0x38, self.base() + MGR + 0x20 + u64::from(FIRST % SHARDS) * 0xA0);
        (r32(list + 4), place, self.method(l, Method::Finish, WALK_FINISH, n, 0))
    }
}

fn title(hold: bool, proven: bool) -> (Title, Loader) {
    let layout = std::alloc::Layout::from_size_align(LEN, 0x1_0000).unwrap();
    // SAFETY: the size is not zero.
    let memory = unsafe { std::alloc::alloc_zeroed(layout) };
    assert!(!memory.is_null());
    let t = Title {
        memory,
        layout,
        needs: RefCell::default(),
        parent: Cell::new(ID),
        wanted: Cell::new(true),
        absent: Cell::new(false),
        cut: Cell::new(false),
        raw: Cell::new(false),
        calls: RefCell::default(),
        told: RefCell::default(),
        locked: Cell::new(false),
    };
    let at = |a: u64| t.base() + a;
    for (word, to) in [(KINDS, LIST + 0x800), (LIST + 0x800, KIND), (KIND, TABLE), (MANAGER, MGR), (HANDLES, HANDLE_LIST), (HEADED, HEAD_BITS), (DEVICE_AT, ARCHIVE_DEVICE)] {
        t.put64(at(word), at(to));
    }
    t.put32(at(KIND_COUNT), 1);
    t.put32(at(KIND) + 8, FIRST);
    t.put32(at(KIND) + 0xC, 3);
    t.put32(at(OWN_SIZE_KIND), 0x33);
    t.put64(at(FILE_AT), FILE);
    t.put64(at(ARCHIVE_DEVICE + STORED_SLOT), at(STORED));
    // Four streams of 0x13b bytes in 0x140, in the first form.
    t.put64(at(CUTS), 8 | 4 << 32 | 2 << 56);
    (1..5).for_each(|i| t.put64(at(CUTS + 8 * i), 5 << 0x3A | 0x14 << 0x20));
    for i in 0..0x40 {
        t.put64(at(TABLE + 8 * i), at(OWN + 8 * i));
    }
    for n in 0..4 {
        t.put32(at(HANDLE_LIST) + 4 * u64::from(FIRST + n * SHARDS), 0x3_0001);
    }
    let shard = at(MGR) + 0x20 + u64::from(FIRST % SHARDS) * 0xA0;
    t.put32(shard + 4, 4);
    t.put64(shard + 8, at(ENTRIES));
    let l = Loader::new(t.base(), hold);
    // SAFETY: the made-up title has all that is read.
    assert_eq!(unsafe { (l.watch(&OURS), l.watch(&OURS)) }, (Some(1), Some(1)));
    if proven {
        l.proof[0].store(PROOF, Ordering::Relaxed);
    }
    (t, l)
}

#[test]
fn only_the_known_code_is_taken() {
    let (t, _) = title(true, true);
    // SAFETY: the test's memory has this length.
    let known = || unsafe { known_code(t.base() as usize, LEN) };
    assert!(!known());
    for (at, bytes) in CODE {
        // SAFETY: the test's memory.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), (t.base() + at) as *mut u8, bytes.len()) };
    }
    assert!(known());
    // SAFETY: as above.
    assert!(!unsafe { known_code(t.base() as usize, LEN - 1) });
    t.put32(t.base() + WALK_LOADED - 3, 0);
    assert!(!known());
}

#[test]
fn the_methods_are_the_titles_own_until_something_is_missing() {
    let (t, l) = title(true, true);
    assert_eq!(r64(t.base() + TABLE + Method::Finish as u64), OURS[2]);
    assert_eq!(r64(t.base() + TABLE + 0x30), t.base() + OWN + 0x30);
    t.set(0, READY);
    assert_eq!(t.asks_new(&l, 0), 0);
    assert_eq!(t.ends(&l, 0), (0, 0x55, 0x55));
    assert_eq!(t.method(&l, Method::Drop, 0x9D_A7C7, 0, 0), 0x55);
    assert_eq!((t.state(0), l.counts()), (READY, Counts { proof: PROOF, ..Counts::default() }));
    // The bytes were found once: not worked out again.
    let worked_out = t.count_of(EXTENT);
    assert_eq!((t.asks_new(&l, 0), t.count_of(EXTENT)), (0, worked_out));
}

#[test]
fn an_object_without_its_bytes_is_held_and_told_once() {
    let (t, l) = title(true, true);
    t.absent.set(true);
    t.set(0, READY);
    assert_eq!((t.asks_new(&l, 0), t.state(0)), (1, HELD));
    t.set(0, READY);
    assert_eq!((t.asks_old(&l, 0), t.state(0)), (1, HELD));
    assert_eq!(*t.told.borrow(), [Missing { id: FIRST, kind: 0, why: Why::Bytes(vec![BYTES]), late: false }]);
    // Asked from anywhere else, the title gets its own answer.
    assert_eq!(t.method(&l, Method::Loaded, 0x1234, 0, 0), 0);
}

#[test]
fn nothing_is_held_before_the_places_are_proven_or_when_only_listing() {
    for (hold, proven, told) in [(true, false, 0), (false, true, 1)] {
        let (t, l) = title(hold, proven);
        t.absent.set(true);
        t.set(0, READY);
        assert_eq!((t.asks_new(&l, 0), t.state(0), t.told.borrow().len()), (0, READY, told));
        l.read_failed(FILE, BYTES.offset, 0x100);
        // The safety net does not need the proof, and is not there when objects are only listed.
        assert_eq!(t.ends(&l, 0).1, if hold { 0 } else { 0x55 });
    }
}

#[test]
fn an_entry_nobody_wants_is_left_for_the_walk_to_drop() {
    let (t, l) = title(true, true);
    t.absent.set(true);
    t.wanted.set(false);
    t.set(0, READY);
    assert_eq!((t.asks_old(&l, 0), t.state(0), l.counts().held), (1, READY, 0));
}

#[test]
fn what_needs_a_held_object_is_held() {
    let (t, l) = title(true, true);
    t.absent.set(true);
    t.set(0, READY);
    t.asks_new(&l, 0);
    t.absent.set(false);
    t.needs.replace(vec![FIRST]);
    t.set(1, READY);
    assert_eq!((t.asks_new(&l, 1), t.state(1)), (1, HELD));
    t.needs.replace(vec![]);
    t.parent.set(FIRST);
    t.set(2, READY);
    assert_eq!((t.asks_new(&l, 2), t.state(2)), (1, HELD));
    assert_eq!(t.told.borrow()[1..].iter().map(|m| m.why.clone()).collect::<Vec<_>>(), [Why::Needs(FIRST), Why::Needs(FIRST)]);
    t.parent.set(ID);
    t.set(3, READY);
    assert_eq!(t.asks_new(&l, 3), 0);
}

#[test]
fn an_object_whose_read_failed_is_not_made() {
    let (t, l) = title(true, true);
    t.set(0, 4);
    t.needs.replace(vec![FIRST + SHARDS]);
    l.read_failed(FILE, BYTES.offset + BYTES.len as u64, 0x10); // another's
    assert_eq!(t.ends(&l, 0), (1, 0x55, 0x55));
    l.read_failed(FILE, BYTES.offset + 0x40, 0x10);
    // It waits for nothing, is not made, and stays with one count of its own.
    assert_eq!((t.ends(&l, 0), t.state(0), t.counted(0)), ((0, 0, 0), HELD, 1));
    assert_eq!((t.ends(&l, 0), t.counted(0), l.counts().late), ((0, 0, 0), 1, 1));
    assert!(t.told.borrow()[0].late);
    // What needs it, or is a part of it, and was already being read, is not made either.
    t.set(1, 4);
    t.needs.replace(vec![FIRST]);
    assert_eq!((t.ends(&l, 1), t.state(1)), ((0, 0, 0), HELD));
    t.set(2, 4);
    t.needs.replace(vec![]);
    t.parent.set(FIRST);
    assert_eq!((t.ends(&l, 2), t.state(2)), ((0, 0, 0), HELD));
    // Nothing gives it up.
    t.wanted.set(false);
    l.frame(&t);
    assert_eq!(t.state(0), HELD);
}

#[test]
fn a_held_entry_nobody_wants_is_made_ready_between_walks() {
    let (t, l) = title(true, true);
    t.absent.set(true);
    t.set(0, READY);
    t.asks_new(&l, 0);
    l.frame(&t);
    assert_eq!(t.state(0), HELD);
    t.wanted.set(false);
    t.put32(t.base() + MGR + 0x10, 1);
    l.frame(&t);
    assert_eq!(t.state(0), HELD); // a walk is running
    t.put32(t.base() + MGR + 0x10, 0);
    l.frame(&t);
    assert_eq!((t.state(0), t.locked.get()), (READY, false));
    // The walk drops it, and gives its place back later: then it is forgotten.
    assert_eq!(t.asks_old(&l, 0), 1);
    assert_eq!(t.method(&l, Method::Drop, 0x9D_A7C7, 0, 0), 0x55);
    assert_eq!((l.counts().freed, t.count_of(UNCOUNT)), (1, 0));
    assert!(!l.any.load(Ordering::Relaxed));
}

#[test]
fn an_object_held_again_before_its_old_place_is_given_back_stays_held() {
    let (t, l) = title(true, true);
    t.absent.set(true);
    t.set(0, READY);
    t.asks_new(&l, 0);
    t.wanted.set(false);
    l.frame(&t);
    t.wanted.set(true);
    assert_eq!((t.asks_new(&l, 0), t.state(0)), (1, HELD));
    t.method(&l, Method::Drop, 0x9D_A7C7, 0, 0);
    assert!(l.is(FIRST, Stay::Held));
}

#[test]
fn removing_a_held_entry_takes_back_what_it_counted() {
    let (t, l) = title(true, true);
    t.absent.set(true);
    t.needs.replace(vec![FIRST + SHARDS, FIRST + 2 * SHARDS]);
    t.set(0, READY);
    t.asks_new(&l, 0);
    // (removed: its entry is no longer in the table)
    t.put32(t.entry(0), ID);
    t.calls.borrow_mut().clear();
    assert_eq!(t.method(&l, Method::Drop, REMOVE_DROP, 0, 0), 0x55);
    assert_eq!((t.count_of(UNCOUNT), t.locked.get(), l.counts().odd), (2, false, 0));
    // Once only, and never for an entry that is there again.
    t.method(&l, Method::Drop, REMOVE_DROP, 0, 0);
    assert_eq!(t.count_of(UNCOUNT), 2);
    t.set(0, READY);
    t.asks_new(&l, 0);
    t.method(&l, Method::Drop, REMOVE_DROP, 0, 0);
    assert_eq!((t.count_of(UNCOUNT), l.counts().odd), (2, 1));
    assert!(l.is(FIRST, Stay::Held));
}

#[test]
fn an_object_whose_bytes_are_there_again_holds_nothing_back() {
    let (t, l) = title(true, true);
    t.absent.set(true);
    t.set(0, READY);
    t.asks_new(&l, 0);
    t.absent.set(false);
    t.set(0, READY);
    assert_eq!((t.asks_new(&l, 0), l.is(FIRST, Stay::Held)), (0, false));
}

#[test]
fn the_places_are_proven_by_the_titles_own_reads() {
    let l = Loader::new(0, true);
    let at = |i: u32| Range { file: 1, offset: u64::from(i) << 20, len: 0x1000 };
    for i in 0..PROOF {
        assert!(!l.proven());
        l.expect(&[at(i)], 0);
        l.read(1, at(i).offset + 0x20, 0x20); // another reader of the same file
        l.read(2, at(i).offset, 0x1000);
        l.read(1, at(i).offset, 0x800);
        l.read(1, at(i).offset, 0x800); // counted once
    }
    assert!(l.proven() && l.proven_for(0) && !l.proven_for(2));
    for i in 0..PROOF_OF_LAYOUT {
        l.expect(&[at(i), at(i + 1000)], 2);
        l.read(1, at(i).offset, 0x1000);
    }
    assert!(l.proven_for(2) && !l.proven_for(1));
    let l = Loader::new(0, true);
    for i in 0..2 * PROOF {
        l.expect(&[at(i), at(i + 1000)], 1);
        l.read(1, at(i).offset, 0x800); // streams are read whole
    }
    assert!(!l.proven_for(1) && l.counts().odd > 0);
}

#[test]
fn a_stream_is_as_long_as_its_descriptor_says() {
    assert_eq!(stream(5 << 0x3A | 0x12 << 0x20, 2), Some((0x120 - 5, 0x120)));
    assert_eq!(stream((0x1_0000 - 0x123) << 16, 3), Some((0x123, 0x130)));
    assert_eq!(stream(5 << 0x34 | 0x12 << 0x1C, 4), Some((0x120 - 5, 0x120)));
    assert_eq!(stream(0, 5), None);
}

/// The title asks for the stored size of object 0, from `from`.
fn stored_size(t: &Title, l: &Loader, from: u64) -> u64 {
    let sp = t.base() + STACK;
    t.put64(sp, t.base() + from);
    l.on_size(t, sp, [t.base() + DEVICE_AT, 0x3_0001, 0, 0])
}

#[test]
fn raw_bytes_that_did_not_all_arrive_are_not_decoded() {
    const SLOT: u64 = ARCHIVE_DEVICE + STORED_SLOT;
    const OUR_SIZE: u64 = 0x99;
    let (t, l) = title(true, true);
    t.raw.set(true);
    t.set(0, 4);
    // SAFETY: the made-up title has the table.
    assert!(unsafe { l.guard_decoding(OUR_SIZE) });
    // Until a read fails the title's calls are its own.
    assert_eq!(r64(t.base() + SLOT), t.base() + STORED);
    l.read_failed(FILE, BYTES.offset + 0x500, 0x100); // another's
    assert_eq!(r64(t.base() + SLOT), OUR_SIZE);
    assert_eq!((stored_size(&t, &l, DECODE), stored_size(&t, &l, DECODE_HEADED)), (0x500, 0x500));
    l.read_failed(FILE, BYTES.offset + 0x400, 0x100);
    // Only the decoder's job is queued with nothing in it (the title takes the header off in one case).
    assert_eq!((stored_size(&t, &l, DECODE), stored_size(&t, &l, DECODE_HEADED), stored_size(&t, &l, 0x2B_80A6)), (0, 0x10, 0x500));
    assert_eq!((t.ends(&l, 0), t.state(0), l.counts().late), ((0, 0, 0), HELD, 1));
    assert_eq!(t.told.borrow()[0].why, Why::Bytes(vec![BYTES]));
    assert!(lock(&l.state).undecoded.is_empty());
}

#[test]
fn what_was_not_decoded_is_not_made_even_if_its_streams_say_nothing() {
    let (t, l) = title(true, true);
    t.set(0, 4);
    // (a kind whose ranges are not worked out)
    t.put32(t.base() + OWN_SIZE_KIND, 3);
    l.read_failed(FILE, BYTES.offset, 0x100);
    assert_eq!(stored_size(&t, &l, DECODE), 0);
    assert_eq!((t.ends(&l, 0), t.state(0)), ((0, 0, 0), HELD));
}

#[test]
fn the_size_is_left_alone_when_only_listing_or_in_another_table() {
    let (t, l) = title(false, true);
    // SAFETY: the made-up title has the table.
    assert!(unsafe { l.guard_decoding(0x99) });
    l.read_failed(FILE, BYTES.offset, 0x100);
    assert_eq!(r64(t.base() + ARCHIVE_DEVICE + STORED_SLOT), t.base() + STORED);
    let (t, l) = title(true, true);
    t.put64(t.base() + ARCHIVE_DEVICE + STORED_SLOT, 0x1234);
    // SAFETY: as above.
    assert!(!unsafe { l.guard_decoding(0x99) });
    l.read_failed(FILE, BYTES.offset, 0x100);
    assert_eq!(r64(t.base() + ARCHIVE_DEVICE + STORED_SLOT), 0x1234);
}

#[test]
fn a_cut_object_that_is_read_raw_is_expected_as_it_is_stored() {
    let (t, l) = title(true, false);
    t.cut.set(true);
    t.set(0, READY);
    // Read in streams, it is expected in streams.
    assert_eq!(t.asks_new(&l, 0), 0);
    let first = |l: &Loader| lock(&l.expected).first.clone();
    assert_eq!(first(&l), (0..4).map(|i| (Range { file: FILE, offset: BYTES.offset + 0x140 * i, len: 0x13B }, true, 1)).collect::<Vec<_>>());
    // Read raw, it is one piece, and its reads prove that and undo nothing.
    let (t, l) = title(true, false);
    (t.cut.set(true), t.raw.set(true));
    t.set(0, READY);
    assert_eq!(t.asks_new(&l, 0), 0);
    assert_eq!(first(&l), [(BYTES, false, 0)]);
    (0..5).for_each(|i| l.read(FILE, BYTES.offset + 0x100 * i, 0x100));
    assert_eq!((l.proof[0].load(Ordering::Relaxed), l.counts().odd), (1, 0));
}

#[test]
fn an_unexpected_read_counts_once_for_each_object() {
    let l = Loader::new(0, true);
    let at = |i: u64| Range { file: 1, offset: i << 20, len: 0x1000 };
    l.expect(&[at(0), at(1)], 1);
    (0..6).for_each(|_| l.read(1, 0, 0x800));
    assert_eq!(l.counts().odd, 1);
}

/// An object that was asked for and does not come is told once, with where its bytes are, and again when it is there.
#[test]
fn an_object_that_does_not_come_is_listed_with_its_place() {
    use std::time::Duration;
    let (t, l) = title(true, true);
    let secs = Duration::from_secs;
    let kind = |n: u32| unsafe { ((t.entry(n) + 0x16) as *mut u8).write(3) };
    (0..4).for_each(|n| t.set(n, [LOADED, READY, 4, HELD][n as usize]));
    (0..4).for_each(kind);
    let mut waits = Waits::default();
    let first = l.look(&t, &mut waits, secs(0), secs(20)).unwrap();
    assert_eq!((first.entries, first.late, first.new.len()), (4, 0, 0));
    assert_eq!((first.states[3], first.states[4], first.states[5], first.states[6]), (1, 1, 1, 1));
    // The third comes in time; the second does not.
    t.set(2, LOADED);
    let look = l.look(&t, &mut waits, secs(20), secs(20)).unwrap();
    assert_eq!(look.new, [Late { id: FIRST + SHARDS, kind: 3, state: READY, waited: secs(20), asks: 1, place: Some((BYTES, 0x500)) }]);
    assert!(look.came.is_empty());
    let again = l.look(&t, &mut waits, secs(25), secs(20)).unwrap();
    assert_eq!((again.late, again.new.len()), (1, 0), "told once");
    t.set(1, LOADED);
    let there = l.look(&t, &mut waits, secs(31), secs(20)).unwrap();
    assert_eq!((there.late, there.came), (0, vec![(FIRST + SHARDS, secs(31))]));
    // Asked for anew: the wait starts again.
    t.set(1, READY);
    assert_eq!(l.look(&t, &mut waits, secs(40), secs(20)).unwrap().late, 0);
    // Never while the title walks its entries.
    t.put32(t.base() + MGR + 0x10, 1);
    assert_eq!(l.look(&t, &mut waits, secs(99), secs(20)), None);
}

/// An object the title drops while it waits for it, and asks for again, is waited for from the first time on.
#[test]
fn an_object_that_is_dropped_and_asked_for_again_is_listed_too() {
    use std::time::Duration;
    let secs = Duration::from_secs;
    let life = |there: &dyn Fn(u64) -> bool| {
        let (t, l) = title(true, true);
        t.set(0, READY);
        let count = t.base() + MGR + 0x20 + u64::from(FIRST % SHARDS) * 0xA0 + 4;
        let (mut waits, mut told, mut most) = (Waits::default(), Vec::new(), 0);
        for look in 0..120 {
            t.put32(count, u32::from(there(look)));
            let look = l.look(&t, &mut waits, secs(5 * look), secs(20)).unwrap();
            most = most.max(look.dropped);
            told.extend(look.new.iter().map(|o| (o.id, o.waited, o.asks)));
        }
        (told, most)
    };
    // Its entry is missing at every fourth look: never 20 s in one piece, wanted for ten minutes.
    assert_eq!(life(&|look| look % 4 != 3), (vec![(FIRST, secs(20), 2)], 1));
    // Dropped for good, or for longer than it is remembered: not waited for.
    assert_eq!(life(&|look| look < 3), (vec![], 1));
    assert_eq!(life(&|look| look % 20 < 3), (vec![], 1));
}

/// The line's numbers add up to the entries, whatever their states.
#[test]
fn the_states_of_a_look_add_up_to_the_entries() {
    use std::time::Duration;
    let (t, l) = title(true, true);
    (0..4).for_each(|n| t.set(n, [0, LOADED, 0, 9][n as usize]));
    let look = l.look(&t, &mut Waits::default(), Duration::ZERO, Duration::from_secs(20)).unwrap();
    assert_eq!((look.entries, look.by_state()), (4, [2, 0, 0, 0, 0, 1, 0, 1]));
}

/// Looks a walk is in the way of are counted, and said when there was none for a while.
#[test]
fn looks_that_could_not_be_made_are_said() {
    use std::time::Duration;
    let (t, l) = title(true, true);
    let (secs, mut waits) = (Duration::from_secs, Waits::default());
    let look = |waits: &mut Waits, at: u64| l.look(&t, waits, secs(at), secs(20)).map(|look| look.skipped);
    assert_eq!(look(&mut waits, 0), Some(0));
    t.put32(t.base() + MGR + 0x10, 1);
    let said: Vec<_> = (1..70).filter_map(|at| { assert_eq!(look(&mut waits, at), None); Some((at, waits.silent(secs(at))?)) }).collect();
    assert_eq!(said, [(30, 30), (60, 60)]);
    t.put32(t.base() + MGR + 0x10, 0);
    assert_eq!((look(&mut waits, 70), look(&mut waits, 75)), (Some(69), Some(0)));
}
