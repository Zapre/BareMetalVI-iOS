//! The view table: every distinct view in use, found by what it is (the threads that record
//! descriptors) and by its place (everything that decodes one). Both take no lock.
//!
//! It was one mutex over a sorted map. On the phone (23 Dec 2026, build 2141) five recording threads
//! and the submitting thread met there 11,300 times a second, and each meeting put a thread to sleep:
//! 8.9% of a core in the kernel, and up to 40 ms of a frame during which the submitting thread waited.
//!
//! # How it stays whole without a lock
//!
//! Everything that changes the table (a new view, a freed one) still goes through one mutex,
//! [`Writer`]. Readers announce themselves ([`Reading`]) and then read:
//!
//! - An entry's *word* holds its generation, whether it is in use, and the sweep period it was last
//!   made in. A freed entry's word changes in one step, so a record of it is stale from then on.
//! - A freed entry's view is written over, and a replaced index is freed, only once every reader that
//!   was there when it was freed has gone ([`Writer::settle`]). A reader that comes later finds the
//!   entry's new word and no way to it in the index, and does not look at the view.
//!   Both sides use sequentially consistent operations: either the writer sees the reader, or the
//!   reader sees what the writer did.
//! - A view made again is marked so in the same word, by compare and swap ([`Table::find`]). A sweep
//!   frees by compare and swap too, from a word that carries no such mark, so one of the two loses
//!   and starts again: no record is written that names an entry a sweep is freeing.

use super::View;
use std::cell::UnsafeCell;
use std::hash::{Hash, Hasher};
use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, Ordering::{Relaxed, SeqCst}};
use std::sync::{Mutex, MutexGuard};

/// An entry's word: its generation in the high half, then these.
const VALID: u64 = 1 << 31;
/// Measuring, a sweep would have freed it ([`super::reclaim`]).
const WOULD: u64 = 1 << 30;
/// The sweep period the entry was last made in.
const PERIOD: u64 = WOULD - 1;

const fn word(generation: u32, low: u64) -> u64 {
    (generation as u64) << 32 | low
}
const fn generation(word: u64) -> u32 {
    (word >> 32) as u32
}

/// Entries of the first chunk; each next chunk is twice as long, so an entry never moves.
const FIRST: usize = 1 << 10;
const CHUNKS: usize = 22;

/// The chunk entry `i` is in, and its place there.
const fn place(i: usize) -> (usize, usize) {
    let n = i / FIRST + 1;
    let chunk = n.ilog2() as usize;
    (chunk, i - ((1 << chunk) - 1) * FIRST)
}

type Cell = UnsafeCell<MaybeUninit<View>>;

/// The index: open addressing over `(what a view hashes to, its entry + 1)`. 0: nothing here and
/// nothing further on. [`GONE`]: nothing here.
struct Slots(Box<[AtomicU64]>);
const GONE: u64 = u32::MAX as u64;

impl Slots {
    fn new(len: usize) -> Self {
        Self((0..len).map(|_| AtomicU64::new(0)).collect())
    }
    fn mask(&self) -> usize {
        self.0.len() - 1
    }
}

/// Readers, counted by thread, each count on cache lines of its own.
#[repr(align(128))]
struct Stripe(AtomicU32);
const STRIPES: usize = 64;

pub(super) struct Table {
    words: [AtomicPtr<AtomicU64>; CHUNKS],
    views: [AtomicPtr<Cell>; CHUNKS],
    len: AtomicU32,
    slots: AtomicPtr<Slots>,
    period: AtomicU32,
    readers: [Stripe; STRIPES],
    writer: Mutex<Writer>,
}

// SAFETY: the views behind the pointers are plain words, written only by the thread that holds
// `writer`, and only while no reader can look at them (the module's notes).
unsafe impl Sync for Table {}
// SAFETY: as above; nothing in it belongs to a thread.
unsafe impl Send for Table {}

/// What only the holder of the table's lock has.
pub(super) struct Writer {
    /// Entries naming each resource.
    pub(super) by_resource: std::collections::BTreeMap<usize, Vec<u32>>,
    /// Entries to use again, last freed first.
    pub(super) free: Vec<u32>,
    /// Freed, but a reader from before may still look at them: those waited for, and those freed since.
    leaving: Vec<u32>,
    left: Vec<u32>,
    /// Indexes that were replaced, likewise.
    #[allow(clippy::vec_box)] // readers hold pointers to them
    old_leaving: Vec<Box<Slots>>,
    #[allow(clippy::vec_box)]
    old_left: Vec<Box<Slots>>,
    /// The stripes seen without a reader since `leaving` was filled.
    seen: u64,
    /// Views in the index, and its slots that are not 0.
    pub(super) live: usize,
    used: usize,
    pub(super) reclaim: super::reclaim::Marks,
}

impl Table {
    pub(super) const fn new() -> Self {
        Self {
            words: [const { AtomicPtr::new(std::ptr::null_mut()) }; CHUNKS],
            views: [const { AtomicPtr::new(std::ptr::null_mut()) }; CHUNKS],
            len: AtomicU32::new(0),
            slots: AtomicPtr::new(std::ptr::null_mut()),
            period: AtomicU32::new(2),
            readers: [const { Stripe(AtomicU32::new(0)) }; STRIPES],
            writer: Mutex::new(Writer {
                by_resource: std::collections::BTreeMap::new(),
                free: Vec::new(),
                leaving: Vec::new(),
                left: Vec::new(),
                old_leaving: Vec::new(),
                old_left: Vec::new(),
                seen: 0,
                live: 0,
                used: 0,
                reclaim: super::reclaim::Marks::new(),
            }),
        }
    }

    pub(super) fn len(&self) -> usize {
        self.len.load(SeqCst) as usize
    }

    /// Entry `i`'s word; `i` is below [`Self::len`].
    fn word_of(&self, i: usize) -> &AtomicU64 {
        let (chunk, at) = place(i);
        // SAFETY: an entry below `len` is in a chunk that was made before `len` grew, and stays.
        unsafe { &*self.words[chunk].load(SeqCst).add(at) }
    }

    fn cell_of(&self, i: usize) -> &Cell {
        let (chunk, at) = place(i);
        // SAFETY: as `word_of`.
        unsafe { &*self.views[chunk].load(SeqCst).add(at) }
    }

    /// Asks for the memory of entry `i`, which may be any number (`native::table_ahead`).
    pub(super) fn touch(&self, i: usize) {
        use crate::native::table_ahead::{touch, touch_all};
        if i < self.len.load(Relaxed) as usize {
            let (chunk, at) = place(i);
            touch(self.words[chunk].load(Relaxed).wrapping_add(at));
            touch_all(self.views[chunk].load(Relaxed).wrapping_add(at), size_of::<View>());
        }
    }

    /// Entry `i`'s view.
    ///
    /// # Safety
    /// Nothing may write over the entry while the answer is used: the caller holds the lock, or came
    /// ([`Self::read`]) before it found the entry in use.
    unsafe fn view_of(&self, i: usize) -> &View {
        // SAFETY: an entry below `len` was written before `len` grew.
        unsafe { (*self.cell_of(i).get()).assume_init_ref() }
    }

    /// Announces a reader: until it is dropped, no view it can find is written over.
    pub(super) fn read(&'static self) -> Reading {
        let count = &self.readers[stripe()].0;
        count.fetch_add(1, SeqCst);
        Reading { table: self, count, _here: std::marker::PhantomData }
    }

    pub(super) fn lock(&self) -> Locked<'_> {
        Locked { table: self, w: self.writer.lock().unwrap_or_else(|e| e.into_inner()) }
    }

    /// The entry of `view` and its generation; `made`: it was made again just now, which keeps it from
    /// the sweeps as [`Locked::make`] would. `None`: not here, or a sweep is freeing it.
    ///
    /// # Safety
    /// The caller is a reader, or holds the lock.
    unsafe fn find(&self, hash: u32, view: &View, made: bool) -> Option<(u32, u32)> {
        let slots = self.slots.load(SeqCst);
        // SAFETY: an index is freed only once the readers that can hold it have gone.
        let slots = unsafe { slots.as_ref() }?;
        let mut at = hash as usize & slots.mask();
        loop {
            let slot = slots.0[at].load(SeqCst);
            if slot == 0 {
                return None;
            }
            if slot != GONE && (slot >> 32) as u32 == hash {
                let i = slot as u32 - 1;
                // SAFETY: found in the index by a reader (or under the lock).
                if unsafe { self.view_of(i as usize) } == view {
                    return Some((i, self.current(i, made)?));
                }
            }
            at = (at + 1) & slots.mask();
        }
    }

    /// Entry `i`'s generation if it is in use, marked as made in this period if `made`.
    fn current(&self, i: u32, made: bool) -> Option<u32> {
        let at = self.word_of(i as usize);
        let mut now = at.load(SeqCst);
        loop {
            if now & VALID == 0 {
                return None;
            }
            let marked = word(generation(now), VALID | u64::from(self.period.load(SeqCst)));
            // Mostly marked already: then nothing is written, and the threads share the line.
            if !made || now == marked {
                return Some(generation(now));
            }
            match at.compare_exchange_weak(now, marked, SeqCst, SeqCst) {
                Ok(_) => return Some(generation(now)),
                Err(other) => now = other,
            }
        }
    }
}

impl Drop for Table {
    fn drop(&mut self) {
        for chunk in 0..CHUNKS {
            let len = FIRST << chunk;
            let (words, views) = (*self.words[chunk].get_mut(), *self.views[chunk].get_mut());
            if !words.is_null() {
                // SAFETY: made as boxed slices of this length by `Locked::push`.
                unsafe {
                    drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(words, len)));
                    drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(views, len)));
                }
            }
        }
        let slots = *self.slots.get_mut();
        if !slots.is_null() {
            // SAFETY: made by `Box::into_raw` in `Locked::reindex`.
            drop(unsafe { Box::from_raw(slots) });
        }
    }
}

/// A reader of the table (see [`Table::read`]).
pub(super) struct Reading {
    table: &'static Table,
    count: &'static AtomicU32,
    /// Stays on its thread, whose count it is.
    _here: std::marker::PhantomData<*const ()>,
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.count.fetch_sub(1, SeqCst);
    }
}

impl Reading {
    /// The view entry `i` holds at `generation`, and whether a sweep would have freed it.
    pub(super) fn get(&self, i: u32, at: u32) -> Option<(&View, bool)> {
        let now = (i as usize) < self.table.len();
        let now = now.then(|| self.table.word_of(i as usize).load(SeqCst))?;
        // SAFETY: found in use by a reader that came before.
        (now & VALID != 0 && generation(now) == at).then(|| (unsafe { self.table.view_of(i as usize) }, now & WOULD != 0))
    }

    /// The entry of `view`, whose [`hash`] is `hash`, and its generation ([`Table::find`]).
    pub(super) fn find(&self, hash: u32, view: &View, made: bool) -> Option<(u32, u32)> {
        // SAFETY: a reader asks.
        unsafe { self.table.find(hash, view, made) }
    }
}

/// The table with its lock held.
pub(super) struct Locked<'a> {
    pub(super) table: &'a Table,
    pub(super) w: MutexGuard<'a, Writer>,
}

impl Locked<'_> {
    pub(super) fn view(&self, i: u32) -> &View {
        assert!((i as usize) < self.table.len());
        // SAFETY: the lock is held.
        unsafe { self.table.view_of(i as usize) }
    }

    /// Entry `i`'s generation, in use or not.
    pub(super) fn generation(&self, i: u32) -> Option<u32> {
        let i = i as usize;
        (i < self.table.len()).then(|| generation(self.table.word_of(i).load(SeqCst)))
    }

    pub(super) fn find(&self, view: &View) -> Option<u32> {
        // SAFETY: the lock is held.
        unsafe { self.table.find(hash(view), view, false) }.map(|(i, _)| i)
    }

    /// The entry of `view`, a new one if there is none, its generation, and whether it is new.
    /// `made`: the sweeps are to know it was made in this period.
    pub(super) fn make(&mut self, hash: u32, view: &View, made: bool) -> (u32, u32, bool) {
        // SAFETY: the lock is held.
        if let Some((i, generation)) = unsafe { self.table.find(hash, view, made) } {
            return (i, generation, false);
        }
        if self.w.free.is_empty() {
            self.settle();
        }
        let i = match self.w.free.pop() {
            Some(i) => i,
            None => self.push(),
        };
        // SAFETY: a new entry, or one no reader can look at any more; the lock is held.
        unsafe { (*self.table.cell_of(i as usize).get()).write(view.clone()) };
        let at = self.table.word_of(i as usize);
        let generation = generation(at.load(SeqCst));
        let period = if made { u64::from(self.table.period.load(SeqCst)) } else { 0 };
        at.store(word(generation, VALID | period), SeqCst);
        for r in view.resources().into_iter().filter(|&r| r != 0) {
            self.w.by_resource.entry(r).or_default().push(i);
        }
        if made {
            self.w.reclaim.live(i);
        }
        self.index(hash, i);
        (i, generation, true)
    }

    /// A new entry at the end, not in use, at the first generation.
    fn push(&mut self) -> u32 {
        let i = self.table.len();
        let (chunk, _) = place(i);
        if self.table.words[chunk].load(SeqCst).is_null() {
            let len = FIRST << chunk;
            // Not written: memory the table does not use yet is not taken.
            // SAFETY: a word of zeroes is one, and a view's cell need not hold one.
            let (words, views) = unsafe { (Box::<[AtomicU64]>::new_zeroed_slice(len).assume_init(), Box::<[Cell]>::new_uninit_slice(len).assume_init()) };
            self.table.words[chunk].store(Box::into_raw(words).cast(), SeqCst);
            self.table.views[chunk].store(Box::into_raw(views).cast(), SeqCst);
        }
        // SAFETY: not below `len` yet, so no reader looks at it. It is written for `view_of`'s sake.
        unsafe { (*self.table.cell_of(i).get()).write(View::Constant(0, 0)) };
        self.table.word_of(i).store(word(1, 0), SeqCst);
        let i = u32::try_from(i).expect("fewer views than an entry number holds");
        self.table.len.store(i + 1, SeqCst);
        i
    }

    /// Frees entry `i` if it is still at `now`: its records are stale from here on, and the entry is
    /// used again once no reader looks at it.
    fn free(&mut self, i: u32, now: u64) -> bool {
        let next = word(generation(now).wrapping_add(1).max(1), 0);
        let at = self.table.word_of(i as usize);
        if at.compare_exchange(now, next, SeqCst, SeqCst).is_err() {
            return false;
        }
        self.unindex(i);
        self.w.left.push(i);
        self.w.reclaim.gone(i);
        true
    }

    /// Frees entry `i`, whatever it was last made for. False: not in use.
    pub(super) fn release(&mut self, i: u32) -> bool {
        loop {
            let now = self.table.word_of(i as usize).load(SeqCst);
            if now & VALID == 0 {
                return false;
            }
            if self.free(i, now) {
                return true;
            }
        }
    }

    /// Begins a sweep: what is made from now on is made in a new period.
    pub(super) fn next_period(&mut self) {
        let next = (u64::from(self.table.period.load(SeqCst)) + 1) & PERIOD;
        self.table.period.store((next as u32).max(2), SeqCst);
    }

    /// Entry `i` was not made since the sweep before this one began, and no sweep would have freed it.
    pub(super) fn idle(&self, i: u32) -> bool {
        self.idle_word(self.table.word_of(i as usize).load(SeqCst))
    }

    fn idle_word(&self, now: u64) -> bool {
        let period = u64::from(self.table.period.load(SeqCst));
        now & VALID != 0 && now & WOULD == 0 && now & PERIOD != period && now & PERIOD != period - 1
    }

    /// A sweep frees entry `i`, unless it was made again meanwhile.
    pub(super) fn sweep_out(&mut self, i: u32) -> bool {
        let now = self.table.word_of(i as usize).load(SeqCst);
        // Changed in between: made again.
        self.idle_word(now) && self.free(i, now)
    }

    /// Measuring, a sweep would free entry `i`: noted, unless it was made again meanwhile.
    pub(super) fn would_go(&self, i: u32) -> bool {
        let at = self.table.word_of(i as usize);
        let now = at.load(SeqCst);
        self.idle_word(now) && at.compare_exchange(now, now | WOULD, SeqCst, SeqCst).is_ok()
    }

    /// Takes back [`Self::would_go`]; whether it was noted.
    pub(super) fn would_stay(&self, i: u32) -> bool {
        self.table.word_of(i as usize).fetch_and(!WOULD, SeqCst) & WOULD != 0
    }

    #[cfg(test)]
    pub(super) fn would(&self, i: u32) -> bool {
        self.table.word_of(i as usize).load(SeqCst) & WOULD != 0
    }

    /// Puts entry `i` into the index. The caller looked: its view is not there.
    fn index(&mut self, hash: u32, i: u32) {
        // SAFETY: only the lock's holder replaces the index.
        let len = unsafe { self.table.slots.load(SeqCst).as_ref() }.map_or(0, |s| s.0.len());
        if (self.w.used + 1) * 2 > len {
            self.reindex();
        }
        // SAFETY: as above; `reindex` left one.
        let slots = unsafe { &*self.table.slots.load(SeqCst) };
        let mut at = hash as usize & slots.mask();
        let before = loop {
            let slot = slots.0[at].load(SeqCst);
            if slot == 0 || slot == GONE {
                break slot;
            }
            at = (at + 1) & slots.mask();
        };
        slots.0[at].store(u64::from(hash) << 32 | u64::from(i + 1), SeqCst);
        self.w.used += usize::from(before == 0);
        self.w.live += 1;
    }

    /// Takes entry `i` out of the index.
    fn unindex(&mut self, i: u32) {
        let hash = hash(self.view(i));
        // SAFETY: only the lock's holder replaces the index; the entry is in one.
        let slots = unsafe { &*self.table.slots.load(SeqCst) };
        let (mask, name) = (slots.mask(), u64::from(hash) << 32 | u64::from(i + 1));
        let mut at = hash as usize & mask;
        loop {
            match slots.0[at].load(SeqCst) {
                0 => unreachable!("an entry in use is in the index"),
                slot if slot == name => break,
                _ => at = (at + 1) & mask,
            }
        }
        self.w.live -= 1;
        slots.0[at].store(GONE, SeqCst);
        // Nothing after it: nothing to go on for, here or before it.
        if slots.0[(at + 1) & mask].load(SeqCst) == 0 {
            while slots.0[at].load(SeqCst) == GONE {
                slots.0[at].store(0, SeqCst);
                self.w.used -= 1;
                at = at.wrapping_sub(1) & mask;
            }
        }
    }

    /// A new index with room for as many views again, without the slots of those that went.
    fn reindex(&mut self) {
        let new = Slots::new(((self.w.live + 1) * 4).next_power_of_two().max(1 << 10));
        let old = self.table.slots.load(SeqCst);
        // SAFETY: only the lock's holder replaces the index.
        for slot in unsafe { old.as_ref() }.into_iter().flat_map(|s| s.0.iter()) {
            let slot = slot.load(SeqCst);
            if slot != 0 && slot != GONE {
                let mut at = (slot >> 32) as usize & new.mask();
                while new.0[at].load(SeqCst) != 0 {
                    at = (at + 1) & new.mask();
                }
                new.0[at].store(slot, SeqCst);
            }
        }
        self.w.used = self.w.live;
        self.table.slots.store(Box::into_raw(Box::new(new)), SeqCst);
        if !old.is_null() {
            // SAFETY: made by `Box::into_raw` here, and no longer in the table.
            self.w.old_left.push(unsafe { Box::from_raw(old) });
            self.settle();
        }
    }

    /// Gives back what no reader can look at any more: freed entries go to the free list in the order
    /// they were freed, replaced indexes go. Never waits; what cannot go yet goes another time.
    pub(super) fn settle(&mut self) {
        let table = self.table;
        let w = &mut *self.w;
        loop {
            if w.leaving.is_empty() && w.old_leaving.is_empty() {
                if w.left.is_empty() && w.old_left.is_empty() {
                    return;
                }
                std::mem::swap(&mut w.leaving, &mut w.left);
                std::mem::swap(&mut w.old_leaving, &mut w.old_left);
                w.seen = 0;
            }
            w.seen |= table.quiet(w.seen);
            if w.seen != u64::MAX {
                return;
            }
            w.free.append(&mut w.leaving);
            w.old_leaving.clear();
        }
    }

    /// Entries freed and not in use again.
    pub(super) fn unused(&self) -> usize {
        self.w.free.len() + self.w.leaving.len() + self.w.left.len()
    }

    /// About how many bytes the table takes.
    #[cfg_attr(not(any(test, target_vendor = "apple")), allow(dead_code))]
    pub(super) fn bytes(&self) -> usize {
        // SAFETY: only the lock's holder replaces the index.
        let slots = unsafe { self.table.slots.load(SeqCst).as_ref() }.map_or(0, |s| s.0.len());
        self.table.len() * (size_of::<Cell>() + 8) + slots * 8
    }
}

impl Table {
    /// The stripes that have no reader, as bits, `seen` ones not looked at.
    fn quiet(&self, seen: u64) -> u64 {
        (0..STRIPES).filter(|&n| seen >> n & 1 == 0 && self.readers[n].0.load(SeqCst) == 0).fold(0, |bits, n| bits | 1 << n)
    }

    /// `f`, once every reader that is there now has gone: what they were about to write into a heap
    /// is there for `f` to read. None if one is still there after `tries` looks, `pause` between.
    pub(super) fn after_readers<R>(&self, tries: usize, pause: impl FnMut(), f: impl FnOnce() -> R) -> Option<R> {
        self.wait_for_readers(tries, pause).then(f)
    }

    fn wait_for_readers(&self, tries: usize, mut pause: impl FnMut()) -> bool {
        let mut seen = 0;
        for n in 0..tries {
            if n != 0 {
                pause();
            }
            seen |= self.quiet(seen);
            if seen == u64::MAX {
                return true;
            }
        }
        false
    }
}

/// The calling thread's stripe: its own while it lives, if there are not more threads than stripes.
fn stripe() -> usize {
    static TAKEN: AtomicU64 = AtomicU64::new(0);
    struct Mine(usize, bool);
    impl Drop for Mine {
        fn drop(&mut self) {
            if self.1 {
                TAKEN.fetch_and(!(1 << self.0), SeqCst);
            }
        }
    }
    thread_local!(static MINE: Mine = {
        let mut taken = TAKEN.load(SeqCst);
        loop {
            let n = taken.trailing_ones() as usize;
            if n == STRIPES {
                break Mine(STRIPES - 1, false);
            }
            match TAKEN.compare_exchange_weak(taken, taken | 1 << n, SeqCst, SeqCst) {
                Ok(_) => break Mine(n, true),
                Err(now) => taken = now,
            }
        }
    });
    // While the thread's own variables go, it shares the last one.
    MINE.try_with(|m| m.0).unwrap_or(STRIPES - 1)
}

/// What a view is found by.
pub(super) fn hash(view: &View) -> u32 {
    /// Multiplies 16 bytes at a time and folds the two halves of the product together.
    struct Fold(u64);
    impl Fold {
        fn mix(&mut self, a: u64, b: u64) {
            let n = u128::from(self.0 ^ a ^ 0x9e37_79b9_7f4a_7c15) * u128::from(b ^ 0xd1b5_4a32_d192_ed03);
            self.0 = (n as u64 ^ (n >> 64) as u64).rotate_left(23);
        }
    }
    impl Hasher for Fold {
        fn finish(&self) -> u64 {
            self.0
        }
        fn write(&mut self, bytes: &[u8]) {
            let (pairs, rest) = bytes.as_chunks::<16>();
            for p in pairs {
                let half = |at: usize| u64::from_ne_bytes(p[at..at + 8].try_into().expect("half"));
                self.mix(half(0), half(8));
            }
            if !rest.is_empty() {
                let mut last = [0u8; 16];
                last[..rest.len()].copy_from_slice(rest);
                let half = |at: usize| u64::from_ne_bytes(last[at..at + 8].try_into().expect("half"));
                self.mix(half(0), half(8));
            }
        }
        fn write_u8(&mut self, n: u8) {
            self.mix(u64::from(n), 0);
        }
        fn write_u32(&mut self, n: u32) {
            self.mix(u64::from(n), 0);
        }
        fn write_u64(&mut self, n: u64) {
            self.mix(n, 0);
        }
        fn write_usize(&mut self, n: usize) {
            self.mix(n as u64, 0);
        }
    }
    let mut state = Fold(0);
    view.hash(&mut state);
    let n = state.finish();
    (n ^ n >> 32) as u32
}

#[cfg(test)]
mod tests {
    use super::super::reclaim::tests::sweep_named;
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    use std::time::{Duration, Instant};

    fn rng(seed: u64) -> impl FnMut(u64) -> u64 {
        let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        move |n| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 8) % n
        }
    }

    const VIEWS: u64 = 1 << 10;
    /// View `n`: memory, constants, or one of 64 resources'.
    fn some(n: u64) -> View {
        match n % 4 {
            0 => View::Constant(n * 256, 256),
            1 => View::Shader(0x1000 + (n / 4 % 64) as usize, Some([n as u32; 10])),
            // What tells them apart is far into the view, as an address is.
            _ => View::Placed(n % 4 == 3, [2; 14], std::array::from_fn(|w| if w == 10 { n as u32 } else { 7 })),
        }
    }
    fn swept(view: &View) -> bool {
        matches!(view, View::Constant(..) | View::Placed(..))
    }

    /// A thread that found a view again, but has not written its record yet, is waited for before a
    /// sweep reads the heaps; one that does not go ends the sweep instead.
    #[test]
    fn a_sweep_reads_the_heaps_after_the_records_of_views_made_again() {
        let table: &'static Table = Box::leak(Box::new(Table::new()));
        let view = View::Constant(256, 256);
        let i = table.lock().make(hash(&view), &view, true).0;
        let (record, asked) = (AtomicU64::new(0), AtomicU64::new(0));
        let (tell, there) = std::sync::mpsc::channel();
        std::thread::scope(|s| {
            s.spawn(|| {
                let reading = table.read();
                tell.send(()).unwrap();
                let from = std::time::Instant::now();
                while asked.load(SeqCst) < 3 && from.elapsed().as_millis() < 500 {
                    std::thread::yield_now();
                }
                record.store(u64::from(i) + 1, SeqCst);
                drop(reading);
            });
            there.recv().unwrap();
            let seen = table.after_readers(usize::MAX, || { asked.fetch_add(1, SeqCst); std::thread::yield_now(); }, || record.load(SeqCst));
            assert_eq!(seen, Some(u64::from(i) + 1));
        });
        let _here = table.read();
        assert_eq!(table.after_readers(3, || (), || ()), None);
    }

    #[test]
    fn an_entry_keeps_its_place_and_chunks_double() {
        assert_eq!((place(0), place(FIRST - 1)), ((0, 0), (0, FIRST - 1)));
        assert_eq!((place(FIRST), place(3 * FIRST - 1), place(3 * FIRST)), ((1, 0), (1, 2 * FIRST - 1), (2, 0)));
        let table = Table::new();
        for n in 0..5000 {
            assert_eq!(table.lock().make(hash(&some(n)), &some(n), false), (n as u32, 1, true));
        }
        for n in 0..5000 {
            let t = table.lock();
            assert_eq!((t.find(&some(n)), t.view(n as u32)), (Some(n as u32), &some(n)));
        }
    }

    /// A freed entry is not used again while someone who came before looks at the table, and is as
    /// soon as they have gone.
    #[test]
    fn an_entry_is_not_written_over_while_it_may_be_read() {
        let table: &'static Table = Box::leak(Box::new(Table::new()));
        let (a, b, c) = (some(2), some(6), some(10));
        let (i, generation, _) = table.lock().make(hash(&a), &a, true);
        let reading = table.read();
        let (seen, _) = reading.get(i, generation).unwrap();
        std::thread::scope(|s| {
            s.spawn(|| {
                assert!(table.lock().release(i));
                assert_ne!(table.lock().make(hash(&b), &b, true).0, i, "still looked at");
                assert_eq!(table.lock().unused(), 1);
            });
        });
        assert_eq!(seen, &a);
        assert!(reading.get(i, generation).is_none(), "freed all the same");
        drop(reading);
        assert_eq!(table.lock().make(hash(&c), &c, true), (i, generation + 1, true));
    }

    /// Views come and go until the index is made anew many times; it always finds what is there.
    #[test]
    fn the_index_finds_what_is_there_through_churn() {
        let table = Table::new();
        let mut next = rng(7);
        let mut there = std::collections::HashMap::new();
        for _ in 0..200_000 {
            let n = next(6000);
            let view = some(n);
            let mut t = table.lock();
            assert_eq!(t.find(&view), there.get(&n).copied());
            if next(2) == 0 {
                there.insert(n, t.make(hash(&view), &view, false).0);
            } else if let Some(i) = there.remove(&n) {
                assert!(t.release(i));
                t.settle();
            }
        }
        assert_eq!(table.lock().w.live, there.len());
    }

    /// Threads record views and write their records into a heap, one decodes what the heap holds, one
    /// releases resources and one sweeps, all at once. A record always reads as the view it was made
    /// for; one of memory or constants that is in the heap is never stale.
    #[test]
    fn records_name_their_views_while_views_come_and_go_and_sweeps_run() {
        let table: &'static Table = Box::leak(Box::new(Table::new()));
        // A record: generation, entry, view.
        let pack = |i: u32, g: u32, n: u64| u64::from(g) << 32 | u64::from(i) << 10 | n;
        let heap: Vec<AtomicU64> = (0..200).map(|_| AtomicU64::new(0)).collect();
        // The title does not make a view of a resource it is releasing.
        let resources: Vec<std::sync::RwLock<()>> = (0..64).map(|_| std::sync::RwLock::new(())).collect();
        let stop = AtomicBool::new(false);
        // Every view is left alone for a few sweeps in each eight, but for a rare one made at any
        // time: some go idle however long a sweep takes, and come back while sweeps free them.
        let sweeps = AtomicU64::new(0);
        let resting = |n: u64| (n + sweeps.load(Relaxed)) % 8 < 4;
        let (made, decoded, stale, freed, released) = <(AtomicU64, AtomicU64, AtomicU64, AtomicU64, AtomicU64)>::default();
        let run = Duration::from_millis(std::env::var("BAREMETAL_TABLE_TEST_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(1500));
        std::thread::scope(|s| {
            for thread in 0..4 {
                let (heap, resources, stop, made, resting) = (&heap, &resources, &stop, &made, &resting);
                s.spawn(move || {
                    let mut next = rng(100 + thread);
                    while !stop.load(Relaxed) {
                        let n = 1 + next(VIEWS - 1);
                        if resting(n) && next(4096) != 0 {
                            continue;
                        }
                        let view = some(n);
                        let _held = view.resources().iter().find(|&&r| r != 0).map(|r| resources[r - 0x1000].read().unwrap());
                        let mut reading = table.read();
                        let (i, g) = match reading.find(hash(&view), &view, swept(&view)) {
                            Some(found) => found,
                            None => {
                                drop(reading);
                                let mut t = table.lock();
                                let (i, g, _) = t.make(hash(&view), &view, swept(&view));
                                reading = table.read();
                                (i, g)
                            }
                        };
                        assert_eq!(reading.get(i, g).map(|(v, _)| v), Some(&view), "just made");
                        if next(64) == 0 {
                            std::thread::yield_now();
                        }
                        heap[next(heap.len() as u64) as usize].store(pack(i, g, n), SeqCst);
                        drop(reading);
                        made.fetch_add(1, Relaxed);
                    }
                });
            }
            for thread in 0..2 {
                let (heap, stop, decoded, stale) = (&heap, &stop, &decoded, &stale);
                s.spawn(move || {
                    let mut next = rng(200 + thread);
                    while !stop.load(Relaxed) {
                        let reading = table.read();
                        for _ in 0..next(40) {
                            let at = &heap[next(heap.len() as u64) as usize];
                            let record = at.load(SeqCst);
                            if record == 0 {
                                continue;
                            }
                            let (i, g, view) = (record as u32 >> 10, (record >> 32) as u32, some(record & 0x3ff));
                            match reading.get(i, g) {
                                Some((v, _)) => {
                                    // Twice: it is not written over while it is looked at.
                                    for _ in 0..2 {
                                        assert_eq!(v, &view, "entry {i} at {g}");
                                        std::hint::spin_loop();
                                    }
                                    decoded.fetch_add(1, Relaxed);
                                }
                                None => {
                                    assert!(!swept(&view) || at.load(SeqCst) != record, "a sweep freed entry {i} at {g}, which the heap names");
                                    stale.fetch_add(1, Relaxed);
                                }
                            }
                        }
                        // A thread that always reads lets no sweep begin; the real ones read in short bursts.
                        drop(reading);
                        std::thread::yield_now();
                    }
                });
            }
            let (heap, resources, stop, freed, released, sweeps) = (&heap, &resources, &stop, &freed, &released, &sweeps);
            s.spawn(move || {
                let mut next = rng(300);
                while !stop.load(Relaxed) {
                    let r = next(64) as usize;
                    let _held = resources[r].write().unwrap();
                    let mut t = table.lock();
                    for i in t.w.by_resource.remove(&(0x1000 + r)).unwrap_or_default() {
                        released.fetch_add(u64::from(t.view(i).resources()[0] == 0x1000 + r && t.release(i)), Relaxed);
                    }
                    t.settle();
                }
            });
            s.spawn(move || {
                while !stop.load(Relaxed) {
                    if !table.wait_for_readers(1000, std::thread::yield_now) {
                        continue;
                    }
                    let named: Vec<(u32, u32)> = heap.iter().map(|r| r.load(SeqCst)).filter(|&r| r != 0).map(|r| (r as u32 >> 10, (r >> 32) as u32)).collect();
                    freed.fetch_add(sweep_named(table, &named), Relaxed);
                    sweeps.fetch_add(1, Relaxed);
                }
            });
            let started = Instant::now();
            // On a busy machine sweeps are few: on until there were enough to say something.
            let enough = || freed.load(Relaxed) > 100 && released.load(Relaxed) > 100 && made.load(Relaxed) > 1000 && decoded.load(Relaxed) > 1000;
            while (started.elapsed() < run || !enough() && started.elapsed() < run * 20) && !std::thread::panicking() {
                std::thread::sleep(Duration::from_millis(5));
            }
            stop.store(true, Relaxed);
        });
        let n = |c: &AtomicU64| c.load(Relaxed);
        eprintln!("made {}, decoded {}, stale {}, freed by {} sweeps {}, released {}, entries {}", n(&made), n(&decoded), n(&stale), n(&sweeps), n(&freed), n(&released), table.len());
        assert!(n(&made) > 1000 && n(&decoded) > 1000 && n(&freed) > 100 && n(&released) > 100);
        assert!(table.len() < 1 << 17, "entries are used again: {}", table.len());
    }
}
