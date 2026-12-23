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
//!
//! # On a chip that orders memory weakly
//!
//! It was written and stressed on x86, which hides a missing order; the phone's Arm chip does not. So
//! `BAREMETAL_VIEW_TABLE=lock` puts one lock around every use ([`Whole`]), and `=check` has the
//! phone run the stress test itself at launch ([`super::check`]) and puts the lock on if it finds a fault.

use super::View;
use std::cell::UnsafeCell;
use std::hash::{Hash, Hasher};
use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicPtr, AtomicU8, AtomicU32, AtomicU64, Ordering::{Relaxed, SeqCst}};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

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

/// One lock around every use of the table, if it is on: then no two threads are in it at once, whatever
/// the chip does with the order of their reads and writes. The rest goes on underneath as without it, so
/// it can come on at any time. It is for telling a fault of the lock-free table from others, not for speed.
struct Whole {
    /// Whether it is on: 0 not asked yet, else one of these.
    state: AtomicU8,
    /// The thread inside (0: none) and how many uses it has: a use can begin within another.
    inside: Mutex<(usize, u32)>,
    left: Condvar,
    /// Uses that began without it, as they did not get it in time.
    without: AtomicU32,
}
const OPEN: u8 = 1;
const LOCKED: u8 = 2;
/// So long a thread waits for the lock. Then it goes on without: a title that stands still says nothing.
const PATIENCE: Duration = Duration::from_millis(250);

/// A use of the table: the only one there is, if the lock is on.
struct Use<'a>(Option<&'a Whole>);

impl Whole {
    const fn new() -> Self {
        Self { state: AtomicU8::new(0), inside: Mutex::new((0, 0)), left: Condvar::new(), without: AtomicU32::new(0) }
    }

    #[inline]
    fn enter(&self) -> Use<'_> {
        if self.state.load(Relaxed) == OPEN { Use(None) } else { self.take() }
    }

    #[cold]
    fn take(&self) -> Use<'_> {
        if self.state.load(Relaxed) == 0 {
            // Another thread's answer, or a check's, stays.
            let _ = self.state.compare_exchange(0, if super::check::lock_at_first() { LOCKED } else { OPEN }, SeqCst, SeqCst);
            return self.enter();
        }
        let me = me();
        let inside = self.inside.lock().unwrap_or_else(|e| e.into_inner());
        let others = |inside: &mut (usize, u32)| inside.0 != 0 && inside.0 != me;
        let (mut inside, _) = self.left.wait_timeout_while(inside, PATIENCE, others).unwrap_or_else(|e| e.into_inner());
        if others(&mut inside) {
            if self.without.fetch_add(1, Relaxed) == 0 {
                tracing::warn!("view table: its lock was not free for {PATIENCE:?}; this use goes on without it (BAREMETAL_VIEW_TABLE)");
            }
            return Use(None);
        }
        *inside = (me, inside.1 + 1);
        Use(Some(self))
    }

    #[cold]
    fn leave(&self) {
        let mut inside = self.inside.lock().unwrap_or_else(|e| e.into_inner());
        inside.1 -= 1;
        if inside.1 == 0 {
            inside.0 = 0;
            drop(inside);
            self.left.notify_one();
        }
    }
}

impl Drop for Use<'_> {
    #[inline]
    fn drop(&mut self) {
        if let Some(whole) = self.0 {
            whole.leave();
        }
    }
}

/// The calling thread: the address of a variable of its own.
fn me() -> usize {
    thread_local!(static ME: u8 = const { 0 });
    ME.with(|me| std::ptr::from_ref(me) as usize)
}

pub(super) struct Table {
    whole: Whole,
    /// A fault for the tests: a view made again is not marked so.
    #[cfg(test)]
    pub(super) forgetful: std::sync::atomic::AtomicBool,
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
            whole: Whole::new(),
            #[cfg(test)]
            forgetful: std::sync::atomic::AtomicBool::new(false),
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

    /// Whether one lock goes around every use from now on.
    pub(super) fn lock_every_use(&self, lock: bool) {
        self.whole.state.store(if lock { LOCKED } else { OPEN }, SeqCst);
    }

    pub(super) fn locks_every_use(&self) -> bool {
        self.whole.state.load(SeqCst) == LOCKED
    }

    /// Entry `i`'s word; `i` is below [`Self::len`].
    fn word_of(&self, i: usize) -> &AtomicU64 {
        let (chunk, at) = place(i);
        // SAFETY: an entry below `len` is in a chunk that was made before `len` grew, and stays.
        unsafe { &*self.words[chunk].load(SeqCst).add(at) }
    }

    /// Entry `i`'s word, if there is such an entry. For a record's number: it is found through the number
    /// alone. A look at `len` first would be another read, which an Arm chip may do before the one of the
    /// record: a record of a view just made would then name nothing. (0: not in use, or not an entry yet.)
    fn word_named(&self, i: usize) -> Option<&AtomicU64> {
        let (chunk, at) = place(i);
        let words = self.words.get(chunk)?.load(SeqCst);
        // SAFETY: a chunk is whole, and zero but for what was made in it, when it is put here, and stays.
        (!words.is_null()).then(|| unsafe { &*words.add(at) })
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
        let within = self.whole.enter();
        let count = &self.readers[stripe()].0;
        count.fetch_add(1, SeqCst);
        Reading { table: self, count, _within: within, _here: std::marker::PhantomData }
    }

    pub(super) fn lock(&self) -> Locked<'_> {
        let within = self.whole.enter();
        Locked { table: self, w: self.writer.lock().unwrap_or_else(|e| e.into_inner()), _within: within }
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
        #[cfg(test)]
        let made = made && !self.forgetful.load(Relaxed);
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
    /// Ends after the count is taken back.
    _within: Use<'static>,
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
        let now = self.table.word_named(i as usize)?.load(SeqCst);
        // SAFETY: found in use by a reader that came before, and its view was written before the word said so.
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
    /// Ends last.
    _within: Use<'a>,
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

    pub(super) fn wait_for_readers(&self, tries: usize, mut pause: impl FnMut()) -> bool {
        // With the lock on nobody is reading once it is had.
        let _within = self.whole.enter();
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
    use super::super::check::{rng, some};
    use super::*;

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

    /// With the lock on a thread has the table to itself, however it uses it, and can use it again within a
    /// use; without the lock nobody waits.
    #[test]
    fn with_the_lock_on_one_thread_uses_the_table_at_a_time() {
        for lock in [false, true] {
            let table: &'static Table = Box::leak(Box::new(Table::new()));
            table.lock_every_use(lock);
            let view = some(3);
            let (i, generation, _) = table.lock().make(hash(&view), &view, true);
            let uses: [fn(&'static Table); 3] = [|t| drop(t.read()), |t| drop(t.lock()), |t| assert!(t.wait_for_readers(usize::MAX, || std::thread::sleep(Duration::from_millis(1))))];
            for (n, other) in uses.into_iter().enumerate() {
                // As a new view is recorded: the use that made it ends after the one that writes its record began.
                let first = table.lock();
                let reading = table.read();
                drop(first);
                let (tell, came) = std::sync::mpsc::channel();
                std::thread::scope(|s| {
                    s.spawn(move || {
                        other(table);
                        tell.send(()).unwrap();
                    });
                    // The last one waits for this reader in any case. One that need not wait gets long enough to
                    // come up on a busy machine; had it waited for the lock instead, `without` would say so below.
                    let waits = lock || n == 2;
                    let alone = came.recv_timeout(if waits { PATIENCE / 5 } else { Duration::from_secs(20) }).is_err();
                    assert_eq!(alone, waits, "use {n}, lock {lock}");
                    assert_eq!(reading.get(i, generation).map(|(v, _)| v), Some(&view));
                    drop(reading);
                    assert!(!alone || came.recv_timeout(Duration::from_secs(20)).is_ok(), "its turn comes");
                });
            }
            assert_eq!(table.whole.without.load(Relaxed), 0);
        }
    }

    /// Whoever holds the table and waits for one that wants it does not stop both for good.
    #[test]
    fn a_thread_does_not_wait_for_the_lock_for_ever() {
        let table: &'static Table = Box::leak(Box::new(Table::new()));
        table.lock_every_use(true);
        let reading = table.read();
        std::thread::scope(|s| {
            s.spawn(|| drop(table.read())).join().unwrap();
        });
        assert_eq!(table.whole.without.load(Relaxed), 1);
        drop(reading);
        std::thread::scope(|s| {
            s.spawn(|| drop(table.read())).join().unwrap();
        });
        assert_eq!(table.whole.without.load(Relaxed), 1, "free again");
    }

    /// A number no entry has names nothing, also where the chunk is there.
    #[test]
    fn a_record_with_a_number_no_entry_has_names_nothing() {
        let table: &'static Table = Box::leak(Box::new(Table::new()));
        assert!(table.read().get(0, 1).is_none(), "no chunk");
        let view = some(3);
        assert_eq!(table.lock().make(hash(&view), &view, true), (0, 1, true));
        for i in [1, FIRST as u32 - 1, FIRST as u32, u32::MAX - 1024, u32::MAX] {
            for generation in [0, 1] {
                assert!(table.read().get(i, generation).is_none(), "{i} at {generation}");
            }
        }
        assert_eq!(table.read().get(0, 1).map(|(v, _)| v), Some(&view));
    }
}
