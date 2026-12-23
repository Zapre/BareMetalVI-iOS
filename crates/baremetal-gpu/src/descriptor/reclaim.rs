//! `BAREMETAL_VIEWS_RECLAIM` (#53): frees unnamed memory/constant views after two sweeps in a row.
//! Details: `docs/switches/BAREMETAL_VIEWS_RECLAIM.md`.

use super::table::Locked;
use super::{VIEW_TAG, View};
use std::sync::atomic::{AtomicU64, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

const SWEEP_EVERY: u64 = 1 << 16;
const MIN_GAP: Duration = Duration::from_secs(2);
const CHUNK: usize = 1 << 20;
const STEP: usize = 32;
/// A sweep holds the view table's lock this long at most (and [`LOOK`] items more), lets go,
/// waits [`GAP`] for the threads that wait for the table, and comes back.
const HOLD: Duration = Duration::from_millis(1);
const LOOK: usize = 256;
const GAP: Duration = Duration::from_micros(200);

/// What sweeps do: nothing (off), count what they would free and free nothing (`measure`), or free.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Off,
    Measure,
    Free,
}

/// `BAREMETAL_VIEWS_RECLAIM`'s raw value (`None`: unset): unset or `0`, off; `measure`, measure;
/// anything else, free (as the switch's set-and-not-0 rule always read it).
pub(super) fn mode_of(raw: Option<&str>) -> Mode {
    match raw {
        None | Some("0") => Mode::Off,
        Some(v) if v.trim().eq_ignore_ascii_case("measure") => Mode::Measure,
        Some(_) => Mode::Free,
    }
}

pub(crate) fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let raw = baremetal_core::switches::VIEWS_RECLAIM.var_os();
        let mode = mode_of(raw.as_deref().map(|v| v.to_str().unwrap_or("1")));
        match mode {
            Mode::Free => tracing::info!("views reclaim on (BAREMETAL_VIEWS_RECLAIM, #53)"),
            Mode::Measure => tracing::info!("views reclaim measures: sweeps count what they would free and free nothing (BAREMETAL_VIEWS_RECLAIM=measure, #53)"),
            Mode::Off => {}
        }
        mode
    })
}

/// Whether sweeps run (to free or to measure): heaps are followed and records counted.
pub(super) fn on() -> bool {
    mode() != Mode::Off
}

pub(super) fn reclaimable(view: &View) -> bool {
    matches!(view, View::Constant(..) | View::Placed(..))
}

/// What the sweeps keep of the entries, as bits: the last sweep's candidates, and the entries that
/// hold a memory or constant view (set as one is made, cleared as it is freed), so that a sweep
/// looks at these and not at all entries. When an entry was last made, and whether a sweep would
/// have freed it, is in its word ([`super::table`]).
#[derive(Clone)]
pub(super) struct Marks {
    candidates: Vec<u64>,
    kind: Vec<u64>,
}

impl Marks {
    pub(super) const fn new() -> Self {
        Self { candidates: Vec::new(), kind: Vec::new() }
    }
    /// Entry `i`, of a memory or constant view, was made.
    pub(super) fn live(&mut self, i: u32) {
        set(&mut self.kind, i as usize);
    }
    /// Entry `i` was freed.
    pub(super) fn gone(&mut self, i: u32) {
        clear(&mut self.kind, i as usize);
    }
}

/// Live view heaps `(start, bytes, placed)` and change counter.
type HeapEntry = (u64, u64, bool);
type HeapList = (Vec<HeapEntry>, u64);
static HEAPS: Mutex<HeapList> = Mutex::new((Vec::new(), 0));
/// `HEAPS`' change counter, to look at without its lock.
static CHANGES: AtomicU64 = AtomicU64::new(0);
static LAST: Mutex<Option<Instant>> = Mutex::new(None);
static MADE: AtomicU64 = AtomicU64::new(0);
/// A sweep asked of the sweeping thread.
static WAKE: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());
/// Trace stats: 0 sweeps, 1 freed, 2 given up, 3 last us, 4 longest us, 5 written outside view
/// heaps; measuring, 6 entries sweeps would have freed, 7 of those a later sweep found named in a
/// view heap (freed, their records there would have read as the null view), 8 records decoded for
/// the host of entries a sweep would have freed; 9 stale records decoded (any mode); 10 the
/// longest hold of the view table's lock by a sweep, us, 11 the last sweep's read of the view
/// heaps, us, and 12 its holds.
static STATS: [AtomicU64; 13] = [const { AtomicU64::new(0) }; 13];

/// A record of entry `i` was decoded: `view` is what it names and whether a sweep would have freed it, `None` if stale (freed by a sweep
/// or with its resource). Measuring, a record of an entry a sweep would have freed counts, as it
/// would have read as the null view; the first few are logged. Exact, where the sweeps' late count
/// only sees records still in a view heap at the next sweep.
pub(super) fn decoded(i: u32, view: Option<(&View, bool)>) {
    let Some((view, would)) = view else {
        STATS[9].fetch_add(1, Relaxed);
        return;
    };
    if would && STATS[8].fetch_add(1, Relaxed) < 4 {
        tracing::info!(entry = i, ?view, "views reclaim measures: a record of an entry a sweep would have freed was decoded (#53)");
    }
}

fn heaps() -> std::sync::MutexGuard<'static, HeapList> {
    HEAPS.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn heap_made(start: u64, bytes: u64, placed: bool) {
    if on() {
        let mut h = heaps();
        h.0.push((start, bytes, placed));
        h.1 += 1;
        CHANGES.store(h.1, Release);
    }
}

fn remove_heap(list: &mut Vec<HeapEntry>, start: u64, bytes: u64) {
    if let Some(at) = list.iter().position(|&(s, b, _)| (s, b) == (start, bytes)) {
        list.swap_remove(at);
    }
}

pub(super) fn heap_released(start: u64, bytes: u64) {
    if on() {
        let mut h = heaps();
        remove_heap(&mut h.0, start, bytes);
        h.1 += 1;
        CHANGES.store(h.1, Release);
    }
}

/// Counts a descriptor written outside the view heaps. Asked for every memory and constant view
/// made: each thread keeps its own copy of the list and takes the lock only when it changed.
pub(super) fn note_handle(handle: u64) {
    thread_local!(static SEEN: std::cell::RefCell<HeapList> = const { std::cell::RefCell::new((Vec::new(), 0)) });
    SEEN.with_borrow_mut(|seen| {
        if seen.1 != CHANGES.load(Acquire) {
            seen.clone_from(&heaps());
        }
        if !seen.0.iter().any(|&(s, b, _)| handle.wrapping_sub(s) < b) {
            STATS[5].fetch_add(1, Relaxed);
        }
    });
}

pub(super) fn made() -> bool {
    let n = MADE.fetch_add(1, Relaxed) + 1;
    n >= SWEEP_EVERY && n.is_multiple_of(1024)
}

/// Asks the sweeping thread for a sweep. The thread that made the view goes on: it neither reads
/// the view heaps nor waits for the table while a sweep runs.
pub(super) fn sweep() {
    static SWEEPER: OnceLock<bool> = OnceLock::new();
    let spawn = || std::thread::Builder::new().name("baremetal views reclaim".into()).spawn(sweeper).is_ok();
    if *SWEEPER.get_or_init(spawn) {
        *WAKE.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
        WAKE.1.notify_one();
    }
}

fn sweeper() {
    loop {
        let mut due = WAKE.0.lock().unwrap_or_else(|e| e.into_inner());
        while !*due {
            due = WAKE.1.wait(due).unwrap_or_else(|e| e.into_inner());
        }
        *due = false;
        drop(due);
        sweep_now();
    }
}

/// One sweep, on the sweeping thread: the view heaps are read without a lock, then the table is
/// held for [`HOLD`] at a time ([`hold`]) to mark what the records name, to decide what goes, and
/// to free it.
fn sweep_now() {
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.is_some_and(|t| t.elapsed() < MIN_GAP) {
        return;
    }
    MADE.store(0, Relaxed);
    let started = Instant::now();
    *last = Some(started);
    // Whoever made a view again before now has written the descriptor when the heaps are read.
    let read = super::VIEWS.after_readers(100, || std::thread::sleep(GAP), || {
        let (list, changes) = {
            let h = heaps();
            (h.0.clone(), h.1)
        };
        read_records(&list).map(|named| (named, changes))
    });
    let Some((named, changes)) = read.flatten() else {
        STATS[2].fetch_add(1, Relaxed);
        return;
    };
    STATS[11].store(started.elapsed().as_micros() as u64, Relaxed);
    let measure = mode() == Mode::Measure;
    let mut holds = 0;
    let Some(mut sweep) = hold(&mut holds, |views| (heaps().1 == changes).then(|| Sweep::begin(views, measure))) else {
        STATS[2].fetch_add(1, Relaxed);
        return;
    };
    sweep.steps(&named, |step| hold(&mut holds, step));
    let us = started.elapsed().as_micros() as u64;
    STATS[0].fetch_add(1, Relaxed);
    STATS[if measure { 6 } else { 1 }].fetch_add(sweep.freed, Relaxed);
    STATS[7].fetch_add(sweep.late, Relaxed);
    STATS[3].store(us, Relaxed);
    STATS[4].fetch_max(us, Relaxed);
    STATS[12].store(holds, Relaxed);
}

/// `f` with the view table, held; the hold is timed (without the wait for the lock) and counted
/// in `holds`, and the threads waiting for the table get it before the sweep comes back.
fn hold<R>(holds: &mut u64, f: impl FnOnce(&mut Locked) -> R) -> R {
    let mut views = super::VIEWS.lock();
    let held = Instant::now();
    let r = f(&mut views);
    let us = held.elapsed().as_micros() as u64;
    drop(views);
    STATS[10].fetch_max(us, Relaxed);
    *holds += 1;
    std::thread::sleep(GAP);
    r
}

fn read_records(heaps: &[HeapEntry]) -> Option<Vec<(u32, u32)>> {
    let mut named = Vec::new();
    let mut buffer = vec![0u8; CHUNK];
    for &(start, bytes, placed) in heaps {
        let mut at = 0u64;
        while at < bytes {
            let n = (bytes - at).min(CHUNK as u64) as usize;
            if !read_chunk(start + at, placed, &mut buffer[..n]) {
                return None;
            }
            records_in(&buffer[..n], &mut named);
            at += n as u64;
        }
    }
    Some(named)
}

fn read_chunk(addr: u64, placed: bool, buf: &mut [u8]) -> bool {
    #[cfg(target_vendor = "apple")]
    match copy(addr, buf) {
        Some(true) => true,
        // Placed heaps may be partially committed or unmapped; scan readable spans, zero holes.
        Some(false) if placed => usize::try_from(addr).is_ok_and(|b| {
            use baremetal_platform::mem::{Protect, next_region};
            let reg =
                |at| next_region(at).map(|r| (r.base, r.len, r.protect.0 & Protect::READ.0 != 0));
            read_partial(b, buf, |a, dst| copy(a, dst) == Some(true), reg)
        }),
        _ => false,
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        let _ = (addr, placed, buf);
        false
    }
}

#[cfg(any(target_vendor = "apple", test))]
fn read_partial(
    base: usize,
    buf: &mut [u8],
    mut read: impl FnMut(u64, &mut [u8]) -> bool,
    mut region_at: impl FnMut(usize) -> Option<(usize, usize, bool)>,
) -> bool {
    let Some(end) = base.checked_add(buf.len()) else {
        return false;
    };
    buf.fill(0);
    let mut cur = base;
    while cur < end {
        let Some((rb, rl, readable)) = region_at(cur) else {
            break;
        };
        let (s, e) = (cur.max(rb), end.min(rb.saturating_add(rl)));
        if s >= e {
            break;
        }
        if readable && !read(s as u64, &mut buf[s - base..e - base]) {
            return false;
        }
        cur = e;
    }
    true
}

fn records_in(slots: &[u8], out: &mut Vec<(u32, u32)>) {
    for slot in slots.as_chunks::<STEP>().0 {
        let word = |n: usize| u32::from_le_bytes(slot[n * 4..][..4].try_into().expect("word"));
        if word(0) == VIEW_TAG {
            out.push((word(1), word(2)));
        }
    }
}

/// `Some(true)` on full copy, `Some(false)` on unmapped/protected range, `None` on other errors.
#[cfg(target_vendor = "apple")]
fn copy(addr: u64, out: &mut [u8]) -> Option<bool> {
    unsafe extern "C" {
        static mach_task_self_: u32;
        fn vm_read_overwrite(t: u32, a: usize, n: usize, d: usize, got: *mut usize) -> i32;
    }
    let (a, p, n, mut got) = (addr as usize, out.as_mut_ptr() as usize, out.len(), 0usize);
    // SAFETY: kernel validates source range and writes at most `out.len()` bytes into `out`.
    let kr = unsafe { vm_read_overwrite(mach_task_self_, a, n, p, &mut got) };
    match kr {
        0 if got == n => Some(true),
        1 | 2 => Some(false), // KERN_INVALID_ADDRESS | KERN_PROTECTION_FAILURE
        _ => None,
    }
}

#[cfg(test)]
fn sweep_table(views: &mut Locked, named: &[(u32, u32)]) -> u64 {
    sweep_with(views, named, false).0
}

/// One sweep in one hold, with the records `named` found in view heaps: the entries freed or
/// that would have been, and, measuring, the entries a sweep would have freed that are named in a
/// view heap now ([`Sweep`]).
#[cfg(test)]
fn sweep_with(views: &mut Locked, named: &[(u32, u32)], measure: bool) -> (u64, u64) {
    let mut sweep = Sweep::begin(views, measure);
    sweep.mark(views, named);
    assert!(sweep.decide(views, || false));
    assert!(sweep.free(views, || false));
    (sweep.freed, sweep.late)
}

/// One sweep, kept between its holds of the table. It frees the entries of memory and constant
/// views two sweeps in a row found unnamed with nothing made between them, or, measuring, frees
/// nothing and keeps them as entries it would have freed, and counts those a later sweep finds
/// named in a view heap (freed, those records would have read as the null view). An entry made
/// while the sweep runs stays.
struct Sweep {
    measure: bool,
    /// The entries records name (those made since the last sweep say so themselves).
    marked: Vec<u64>,
    /// [`Self::decide`]'s: the last sweep's unnamed (taken as it starts), the next sweep's, and
    /// the word it goes on from.
    previous: Option<Vec<u64>>,
    next: Vec<u64>,
    word: usize,
    /// The entries to free, from [`Self::decide`], and how many [`Self::free`] looked at.
    freeing: Vec<u32>,
    at: usize,
    freed: u64,
    late: u64,
}

impl Sweep {
    fn begin(views: &mut Locked, measure: bool) -> Self {
        views.next_period();
        Sweep { measure, marked: Vec::new(), previous: None, next: Vec::new(), word: 0, freeing: Vec::new(), at: 0, freed: 0, late: 0 }
    }

    /// The steps after [`Self::begin`], each run by `hold` with the table held until it says it is
    /// done, for about [`HOLD`] at a time: mark what `named` names, decide, free.
    fn steps(&mut self, named: &[(u32, u32)], mut hold: impl FnMut(&mut dyn FnMut(&mut Locked) -> bool) -> bool) {
        let mut rest = named;
        while !hold(&mut |views| {
            let held = Instant::now();
            while !rest.is_empty() && held.elapsed() < HOLD {
                let (now, after) = rest.split_at(rest.len().min(LOOK));
                self.mark(views, now);
                rest = after;
            }
            rest.is_empty()
        }) {}
        while !hold(&mut |views| {
            let (held, mut n) = (Instant::now(), 0);
            self.decide(views, || {
                n += 1;
                n % LOOK == 0 && held.elapsed() >= HOLD
            })
        }) {}
        while !hold(&mut |views| {
            let (held, mut n) = (Instant::now(), 0);
            self.free(views, || {
                n += 1;
                n % LOOK == 0 && held.elapsed() >= HOLD
            })
        }) {}
    }

    /// Marks the entries `named` (records found in view heaps) name at their generation.
    fn mark(&mut self, views: &mut Locked, named: &[(u32, u32)]) {
        for &(i, g) in named {
            if views.generation(i) == Some(g) {
                set(&mut self.marked, i as usize);
                if self.measure && views.would_stay(i) {
                    self.late += 1;
                }
            }
        }
    }

    /// Over the bits, a word at a time, from where the last hold stopped until `stop` (asked
    /// before each word); whether all were looked at. The memory and constant views neither
    /// marked, nor made since the sweep began, nor already counted (measuring) are unnamed. Those
    /// the last sweep found unnamed too go; the others are the next sweep's.
    fn decide(&mut self, views: &mut Locked, mut stop: impl FnMut() -> bool) -> bool {
        let previous: &[u64] = self.previous.get_or_insert_with(|| {
            let r = &mut views.w.reclaim;
            self.next = vec![0; r.kind.len()];
            // At most these go: the list is made once, not grown (and copied) within a hold.
            let most = r.candidates.iter().zip(&r.kind).map(|(p, k)| (p & k).count_ones() as usize).sum();
            self.freeing.reserve_exact(most);
            std::mem::take(&mut r.candidates)
        });
        let word = |bits: &[u64], w: usize| bits.get(w).copied().unwrap_or(0);
        while let Some(next) = self.next.get_mut(self.word) {
            if stop() {
                return false;
            }
            let w = self.word;
            self.word += 1;
            let mut unnamed = views.w.reclaim.kind[w] & !word(&self.marked, w);
            let mut look = unnamed;
            while look != 0 {
                let bit = look & look.wrapping_neg();
                look ^= bit;
                if !views.idle((w * 64) as u32 + bit.trailing_zeros()) {
                    unnamed ^= bit;
                }
            }
            *next = unnamed & !word(previous, w);
            let mut go = unnamed & word(previous, w);
            while go != 0 {
                self.freeing.push((w * 64) as u32 + go.trailing_zeros());
                go &= go - 1;
            }
        }
        views.w.reclaim.candidates = std::mem::take(&mut self.next);
        true
    }

    /// Frees (measuring, counts) the entries [`Self::decide`] chose, from where the last hold
    /// stopped, until `stop` (asked before each); whether all were looked at. One made since the
    /// sweep began stays.
    fn free(&mut self, views: &mut Locked, mut stop: impl FnMut() -> bool) -> bool {
        while let Some(&i) = self.freeing.get(self.at) {
            if stop() {
                views.settle();
                return false;
            }
            self.at += 1;
            if get(&views.w.reclaim.kind, i as usize) {
                self.freed += u64::from(if self.measure { views.would_go(i) } else { views.sweep_out(i) });
            }
        }
        views.settle();
        true
    }
}

fn set(bits: &mut Vec<u64>, i: usize) {
    if bits.len() <= i / 64 {
        bits.resize(i / 64 + 1, 0);
    }
    bits[i / 64] |= 1 << (i % 64);
}

fn get(bits: &[u64], i: usize) -> bool {
    bits.get(i / 64).is_some_and(|w| (w & (1 << (i % 64))) != 0)
}

fn clear(bits: &mut [u64], i: usize) {
    if let Some(w) = bits.get_mut(i / 64) {
        *w &= !(1 << (i % 64));
    }
}

/// The view table's entries, the free ones of them, and about how many bytes it takes.
#[cfg(target_vendor = "apple")]
pub(crate) fn table() -> (usize, usize, u64) {
    let views = super::VIEWS.lock();
    (super::VIEWS.len(), views.unused(), views.bytes() as u64)
}

#[cfg(target_vendor = "apple")]
pub(crate) fn stats() -> (Mode, [u64; 13]) {
    (mode(), STATS.each_ref().map(|s| s.load(Relaxed)))
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::table::{Table, hash};
    use super::*;

    fn table(views: &[View]) -> Table {
        let t = Table::new();
        for v in views {
            t.lock().make(hash(v), v, false);
            if reclaimable(v) {
                let i = t.lock().find(v).unwrap();
                t.lock().w.reclaim.live(i);
            }
        }
        t
    }

    /// One whole sweep of `table` in its holds, with the records `named` found in view heaps; how
    /// many entries it freed.
    pub(in super::super) fn sweep_named(table: &Table, named: &[(u32, u32)]) -> u64 {
        let mut sweep = Sweep::begin(&mut table.lock(), false);
        sweep.steps(named, |step| {
            let done = step(&mut table.lock());
            std::thread::yield_now();
            done
        });
        sweep.freed
    }

    fn placed(address: u32) -> View {
        let mut d = [0u32; 16];
        d[10] = address;
        View::Placed(false, [2; 14], d)
    }

    #[test]
    fn an_entry_is_freed_only_after_two_sweeps_find_it_unnamed() {
        let table = table(&[placed(1), placed(2), View::Constant(0x1000, 256)]);
        let mut t = table.lock();
        assert_eq!(
            sweep_table(&mut t, &[(0, 1)]),
            0,
            "the first sweep only marks candidates"
        );
        assert_eq!(sweep_table(&mut t, &[(0, 1)]), 2);
        assert_eq!(t.w.free, vec![1, 2]);
        assert_eq!(t.generation(1), Some(2), "a freed entry takes a new generation");
        assert_eq!(t.find(&placed(2)), None);
        assert_eq!(t.find(&placed(1)), Some(0));
        assert_eq!(t.generation(0), Some(1));
    }

    #[test]
    fn the_switch_reads_off_measure_or_free() {
        assert_eq!(mode_of(None), Mode::Off);
        assert_eq!(mode_of(Some("0")), Mode::Off);
        assert_eq!(mode_of(Some("measure")), Mode::Measure);
        assert_eq!(mode_of(Some(" Measure ")), Mode::Measure);
        assert_eq!(mode_of(Some("1")), Mode::Free, "set and not 0, as before");
        assert_eq!(mode_of(Some("")), Mode::Free, "set and not 0, as before");
    }

    /// Measuring, a sweep counts what it would free and changes nothing in the table; an entry it
    /// would have freed counts once, not again at each later sweep.
    #[test]
    fn measuring_frees_nothing_and_counts_each_entry_once() {
        let table = table(&[placed(1), placed(2), View::Constant(0x1000, 256)]);
        let mut t = table.lock();
        assert_eq!(sweep_with(&mut t, &[(0, 1)], true), (0, 0), "the first sweep only marks candidates");
        assert_eq!(sweep_with(&mut t, &[(0, 1)], true), (2, 0), "would free entries 1 and 2");
        assert!(t.w.free.is_empty(), "nothing freed");
        assert_eq!([0, 1, 2].map(|i| t.generation(i)), [Some(1); 3], "no new generations");
        assert_eq!(t.w.live, 3, "every view still found");
        assert_eq!(sweep_with(&mut t, &[(0, 1)], true), (0, 0), "counted once");
        assert_eq!(sweep_with(&mut t, &[(0, 1)], true), (0, 0));
    }

    /// Measuring, an entry a sweep would have freed that a later sweep finds named in a view heap
    /// counts as late: freed, that record would have read as the null view. One made again in
    /// between does not: freed, it would have been a new entry, which later records name.
    #[test]
    fn measuring_counts_records_that_would_have_named_a_freed_entry() {
        let table = table(&[placed(1), placed(2)]);
        let mut t = table.lock();
        sweep_with(&mut t, &[], true);
        assert_eq!(sweep_with(&mut t, &[], true), (2, 0));
        t.make(hash(&placed(2)), &placed(2), true);
        assert_eq!(sweep_with(&mut t, &[(0, 1), (1, 1)], true), (0, 1), "entry 0 named late; entry 1 was made again");
        assert_eq!(sweep_with(&mut t, &[(0, 1), (1, 1)], true), (0, 0), "late once");
        // Unnamed for two sweeps again: would be freed again, and named late again.
        sweep_with(&mut t, &[], true);
        assert_eq!(sweep_with(&mut t, &[], true), (2, 0));
        assert_eq!(sweep_with(&mut t, &[(0, 1)], true), (0, 1));
    }

    /// Freeing, nothing is counted as late (no entry is kept as one a sweep would have freed).
    #[test]
    fn freeing_counts_no_late_records() {
        let table = table(&[placed(1)]);
        let mut t = table.lock();
        sweep_with(&mut t, &[], false);
        assert_eq!(sweep_with(&mut t, &[], false), (1, 0));
        assert_eq!(sweep_with(&mut t, &[(0, 1)], false), (0, 0), "a stale record: nothing named");
    }

    /// Measuring, each decode of a record of an entry a sweep would have freed counts, until the
    /// entry is made again; a stale record counts as stale.
    #[test]
    fn measuring_counts_decodes_of_entries_a_sweep_would_have_freed() {
        let table = table(&[placed(1), placed(2)]);
        let mut t = table.lock();
        sweep_with(&mut t, &[], true);
        assert_eq!(sweep_with(&mut t, &[], true), (2, 0));
        let (view, would, stale) = (placed(1), STATS[8].load(Relaxed), STATS[9].load(Relaxed));
        decoded(0, Some((&view, t.would(0))));
        decoded(0, Some((&view, t.would(0))));
        assert_eq!(STATS[8].load(Relaxed), would + 2, "each decode");
        t.make(hash(&view), &view, true);
        decoded(0, Some((&view, t.would(0))));
        assert_eq!(STATS[8].load(Relaxed), would + 2, "made again: records name the new entry");
        decoded(1, None);
        assert_eq!(STATS[9].load(Relaxed), stale + 1);
    }

    /// Decodes through the view table reach the counts: a record of an entry a sweep would have
    /// freed still names its view, and one of another generation is stale.
    #[test]
    fn decodes_through_the_view_table_are_counted() {
        let mut slots = [0u64; 3 * 4];
        let base = slots.as_mut_ptr() as u64;
        let at = |n: u64| base + 32 * n;
        super::super::create_cbv(std::ptr::null(), &[0x5eed_0000, 0x77, 256, 0], at(0));
        super::super::create_cbv(std::ptr::null(), &[0x5eed_0100, 0x77, 256, 0], at(1));
        // SAFETY: the slots are in `slots`, 32 bytes each.
        let entry = |n: u64| unsafe { (at(n) as *const [u32; 3]).read_unaligned() }[1];
        let (would, stale) = (STATS[8].load(Relaxed), STATS[9].load(Relaxed));
        // Not made in the last two periods, as far as the table knows.
        super::super::VIEWS.lock().next_period();
        super::super::VIEWS.lock().next_period();
        assert!(super::super::VIEWS.lock().would_go(entry(0)));
        assert_eq!(super::super::view(at(0)), Some(View::Constant(0x77_5eed_0000, 256)));
        assert!(super::super::view(at(1)).is_some());
        assert!(super::super::VIEWS.lock().would_stay(entry(0)));
        assert_eq!(STATS[8].load(Relaxed), would + 1, "only the entry a sweep would have freed");
        // SAFETY: as above.
        unsafe { (at(2) as *mut [u32; 3]).write_unaligned([VIEW_TAG, entry(1), 0xdead]) };
        assert_eq!(super::super::view(at(2)), None);
        assert_eq!(STATS[9].load(Relaxed), stale + 1);
    }

    #[test]
    fn a_record_with_an_old_generation_does_not_keep_an_entry() {
        let table = table(&[placed(1)]);
        let mut t = table.lock();
        for _ in 0..4 {
            assert!(t.release(0));
            t.settle();
            assert_eq!(t.make(hash(&placed(1)), &placed(1), false).0, 0);
            t.w.reclaim.live(0);
        }
        assert_eq!(t.generation(0), Some(5));
        sweep_table(&mut t, &[(0, 4)]);
        assert_eq!(
            sweep_table(&mut t, &[(0, 4), (7, 1)]),
            1,
            "stale and out-of-range records name nothing"
        );
    }

    #[test]
    fn an_entry_named_or_written_between_sweeps_is_kept() {
        let table = table(&[placed(1), placed(2)]);
        let mut t = table.lock();
        sweep_table(&mut t, &[]);
        t.make(hash(&placed(2)), &placed(2), true);
        assert_eq!(sweep_table(&mut t, &[(0, 1)]), 0);
        assert!(t.w.free.is_empty());
        assert_eq!(sweep_table(&mut t, &[]), 0);
        assert_eq!(sweep_table(&mut t, &[]), 2);
    }

    #[test]
    fn views_of_resources_samplers_and_free_entries_are_left_alone() {
        let table = table(&[View::Shader(0x10, None), View::Sampler([0; 13]), placed(3)]);
        let mut t = table.lock();
        t.release(2);
        t.settle();
        sweep_table(&mut t, &[]);
        assert_eq!(sweep_table(&mut t, &[]), 0);
        assert_eq!(t.w.free, vec![2]);
        assert_eq!(t.generation(0), Some(1));
        assert_eq!(t.generation(1), Some(1));
    }

    #[test]
    fn records_are_read_at_each_view_descriptor() {
        let mut slots = vec![0u8; STEP * 3];
        for (slot, (i, g)) in [(0usize, (4u32, 9u32)), (2, (5, 1))] {
            let at = &mut slots[slot * STEP..];
            at[..4].copy_from_slice(&VIEW_TAG.to_le_bytes());
            at[4..8].copy_from_slice(&i.to_le_bytes());
            at[8..12].copy_from_slice(&g.to_le_bytes());
        }
        slots[STEP + 16..STEP + 20].copy_from_slice(&VIEW_TAG.to_le_bytes());
        let mut out = Vec::new();
        records_in(&slots, &mut out);
        assert_eq!(out, vec![(4, 9), (5, 1)]);
    }

    #[test]
    fn partial_placed_chunk_reads_readable_spans_and_zeroes_holes() {
        let mut backing = [0u8; STEP * 4];
        for (slot, (i, g)) in [(0usize, (1u32, 2u32)), (3, (7, 8))] {
            let at = &mut backing[slot * STEP..];
            at[..4].copy_from_slice(&VIEW_TAG.to_le_bytes());
            at[4..8].copy_from_slice(&i.to_le_bytes());
            at[8..12].copy_from_slice(&g.to_le_bytes());
        }
        let base = 0x10000usize;
        let regions = [
            (base, STEP, true),
            (base + STEP, STEP, false),
            (base + STEP * 3, STEP, true),
        ];
        let mut buf = vec![0xFFu8; STEP * 4];
        let ok = read_partial(
            base,
            &mut buf,
            |addr, out| {
                let off = addr as usize - base;
                out.copy_from_slice(&backing[off..off + out.len()]);
                true
            },
            |cur| regions.iter().copied().find(|&(b, l, _)| b + l > cur),
        );
        assert!(ok);
        let mut out = Vec::new();
        records_in(&buf, &mut out);
        assert_eq!(out, vec![(1, 2), (7, 8)]);
        assert!(buf[STEP..STEP * 3].iter().all(|&b| b == 0));

        let mut empty = vec![0xAAu8; STEP * 2];
        assert!(read_partial(base, &mut empty, |_, _| false, |_| None));
        assert!(empty.iter().all(|&b| b == 0));

        let mut fail = vec![0u8; STEP * 2];
        assert!(!read_partial(
            base,
            &mut fail,
            |_, _| false,
            |_| Some((base, STEP, true)),
        ));
    }

    #[test]
    fn remove_heap_matches_start_and_size() {
        let mut list = vec![(0x1000, 64, true), (0x1000, 128, true)];
        remove_heap(&mut list, 0x1000, 128);
        assert_eq!(list, vec![(0x1000, 64, true)]);
        remove_heap(&mut list, 0x1000, 128);
        assert_eq!(list.len(), 1);
    }

    /// The table as it was before it could be read without its lock: a list and a sorted map, with
    /// the sweeps' marks (made since the last sweep, candidates, would have been freed) as bits. What
    /// the table is held to.
    #[derive(Clone, Default)]
    pub(super) struct Old {
        list: Vec<(View, u32)>,
        index: std::collections::BTreeMap<View, u32>,
        by_resource: std::collections::BTreeMap<usize, Vec<u32>>,
        free: Vec<u32>,
        made: Vec<u64>,
        candidates: Vec<u64>,
        would: Vec<u64>,
    }

    impl Old {
        /// A sweep as one pass over the entries under one hold.
        fn sweep(&mut self, named: &[(u32, u32)], measure: bool) -> (u64, u64) {
            let mut marked = std::mem::take(&mut self.made);
            let mut late = 0;
            for &(i, g) in named {
                if self.list.get(i as usize).is_some_and(|x| x.1 == g) {
                    set(&mut marked, i as usize);
                    if get(&self.would, i as usize) {
                        clear(&mut self.would, i as usize);
                        late += 1;
                    }
                }
            }
            let mut free = Vec::new();
            self.free.iter().for_each(|&i| set(&mut free, i as usize));
            let previous = std::mem::take(&mut self.candidates);
            let (mut next, mut freed) = (Vec::new(), 0);
            for i in 0..self.list.len() {
                if get(&marked, i) || get(&free, i) || get(&self.would, i) || !reclaimable(&self.list[i].0) {
                    continue;
                }
                if !get(&previous, i) {
                    set(&mut next, i);
                    continue;
                }
                let (view, generation) = self.list[i].clone();
                if self.index.get(&view) != Some(&(i as u32)) {
                    continue;
                }
                freed += 1;
                if measure {
                    set(&mut self.would, i);
                    continue;
                }
                self.index.remove(&view);
                self.list[i].1 = generation.wrapping_add(1).max(1);
                self.free.push(i as u32);
            }
            self.candidates = next;
            (freed, late)
        }

        /// What `record_with_guest` did to the table for `view`: its entry and generation.
        fn make(&mut self, view: View) -> (u32, u32) {
            let i = match self.index.get(&view) {
                Some(&i) => i,
                None => {
                    let i = match self.free.pop() {
                        Some(i) => {
                            self.list[i as usize].0 = view.clone();
                            i
                        }
                        None => {
                            self.list.push((view.clone(), 1));
                            self.list.len() as u32 - 1
                        }
                    };
                    for r in view.resources().into_iter().filter(|&r| r != 0) {
                        self.by_resource.entry(r).or_default().push(i);
                    }
                    self.index.insert(view.clone(), i);
                    i
                }
            };
            if reclaimable(&view) {
                set(&mut self.made, i as usize);
                clear(&mut self.would, i as usize);
            }
            (i, self.list[i as usize].1)
        }

        /// What `forget` did to the table.
        fn forget(&mut self, resource: usize) {
            for i in self.by_resource.remove(&resource).unwrap_or_default() {
                let (view, generation) = self.list[i as usize].clone();
                if self.index.get(&view) == Some(&i) && view.resources().contains(&resource) {
                    self.index.remove(&view);
                    self.list[i as usize].1 = generation.wrapping_add(1).max(1);
                    self.free.push(i);
                }
            }
        }
    }

    /// The table holds what the reference does, entry for entry.
    #[track_caller]
    fn same(old: &Old, new: &Locked, at: &str) {
        assert_eq!(old.list.len(), new.table.len(), "{at}: entries");
        for (i, (view, generation)) in old.list.iter().enumerate() {
            let used = old.index.get(view) == Some(&(i as u32));
            assert_eq!((view, Some(*generation)), (new.view(i as u32), new.generation(i as u32)), "{at}: entry {i}");
            assert_eq!(used.then_some(i as u32), new.find(view).filter(|&j| j == i as u32), "{at}: entry {i} found");
            assert_eq!(get(&old.would, i), new.would(i as u32), "{at}: entry {i} would have gone");
        }
        assert_eq!(old.free, new.w.free, "{at}: free entries");
        assert_eq!(old.index.len(), new.w.live, "{at}: views");
        assert_eq!(old.by_resource, new.w.by_resource, "{at}: by resource");
        let n = old.list.len();
        assert_eq!(bits(&old.candidates, n), bits(&new.w.reclaim.candidates, n), "{at}: the next sweep's candidates");
    }

    /// xorshift: tests that repeat.
    struct Rng(u64);
    impl Rng {
        fn below(&mut self, n: u64) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x % n
        }
    }

    /// What `record_with_guest` does to the table for `view`.
    fn make(t: &mut Locked, view: &View) -> (u32, u32) {
        let (i, generation, _) = t.make(hash(view), view, reclaimable(view));
        (i, generation)
    }

    /// What `forget` does to the table.
    fn forget_in(t: &mut Locked, resource: usize) {
        for i in t.w.by_resource.remove(&resource).unwrap_or_default() {
            if t.view(i).resources().contains(&resource) {
                t.release(i);
            }
        }
        t.settle();
    }

    /// Memory and constant views at a few addresses (so that some are made again), and views of
    /// a few resources.
    fn some_view(rng: &mut Rng) -> View {
        match rng.below(6) {
            0 => View::Shader(0x100 + rng.below(4) as usize, None),
            5 => View::Unordered(0x100 + rng.below(4) as usize, 0x100 + rng.below(4) as usize, None),
            1 | 2 => View::Constant(0x1000 + rng.below(64) * 256, 256),
            _ => placed(rng.below(64) as u32),
        }
    }

    /// Records in view heaps: some entries at their generation, some stale, one out of range.
    fn records_of(t: &Old, rng: &mut Rng) -> Vec<(u32, u32)> {
        let mut named: Vec<(u32, u32)> = (0..t.list.len() as u32)
            .filter_map(|i| match rng.below(6) {
                0 | 1 => Some((i, t.list[i as usize].1)),
                2 => Some((i, t.list[i as usize].1.wrapping_sub(1))),
                _ => None,
            })
            .collect();
        named.push((t.list.len() as u32 + 3, 1));
        named
    }

    fn bits(b: &[u64], n: usize) -> Vec<bool> {
        (0..n).map(|i| get(b, i)).collect()
    }

    /// The table does what the one before it did, entry for entry (numbers, generations, the order
    /// of reuse, what each sweep frees and counts), freeing and measuring, over rounds of views made,
    /// resources released and sweeps.
    #[test]
    fn the_table_does_what_the_one_under_a_lock_did() {
        for measure in [false, true] {
            let mut counted = (0, 0);
            for seed in 1..=24u64 {
                let (mut a, b) = (Old::default(), table(&[]));
                let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
                for round in 0..16 {
                    let at = format!("seed {seed} round {round} measure {measure}");
                    for _ in 0..rng.below(80) {
                        let view = some_view(&mut rng);
                        assert_eq!(a.make(view.clone()), make(&mut b.lock(), &view), "{at}");
                    }
                    if rng.below(3) == 0 {
                        let resource = 0x100 + rng.below(4) as usize;
                        a.forget(resource);
                        forget_in(&mut b.lock(), resource);
                    }
                    let named = records_of(&a, &mut rng);
                    let (freed, late) = sweep_with(&mut b.lock(), &named, measure);
                    assert_eq!(a.sweep(&named, measure), (freed, late), "{at}");
                    counted = (counted.0 + freed, counted.1 + late);
                    same(&a, &b.lock(), &at);
                }
            }
            assert!(counted.0 > 500 && (!measure || counted.1 > 50), "the rounds free and count: {counted:?}");
        }
    }

    /// Views made (or made again) between the holds of a sweep stay: the sweep frees only what the
    /// one pass would have freed at its start, less those.
    #[test]
    fn an_entry_made_while_a_sweep_runs_stays() {
        for seed in 1..=24u64 {
            let mut rng = Rng(seed.wrapping_mul(0x2545_f491_4f6c_dd1d));
            let (mut reference, table) = (Old::default(), table(&[]));
            let mut t = table.lock();
            for _ in 0..400 {
                let view = some_view(&mut rng);
                assert_eq!(reference.make(view.clone()), make(&mut t, &view));
            }
            // The first sweep takes the marks of the views made, the second finds all unnamed.
            for _ in 0..2 {
                reference.sweep(&[], false);
                sweep_with(&mut t, &[], false);
            }
            same(&reference, &t, "before");
            let named = records_of(&reference, &mut rng);
            let before = reference.list.clone();
            reference.sweep(&named, false);
            let mut sweep = Sweep::begin(&mut t, false);
            let mut made = Vec::new();
            let mut meanwhile = |t: &mut Locked, rng: &mut Rng| {
                for _ in 0..rng.below(20) {
                    let view = if rng.below(2) == 0 { some_view(rng) } else { t.view(rng.below(t.table.len() as u64) as u32).clone() };
                    let (i, generation) = make(t, &view);
                    made.push((i, view, generation));
                }
            };
            let (first, second) = named.split_at(named.len() / 2);
            sweep.mark(&mut t, first);
            meanwhile(&mut t, &mut rng);
            sweep.mark(&mut t, second);
            meanwhile(&mut t, &mut rng);
            let mut n = 0;
            while !sweep.decide(&mut t, || {
                n += 1;
                n % 2 == 0
            }) {
                meanwhile(&mut t, &mut rng);
            }
            meanwhile(&mut t, &mut rng);
            while !sweep.free(&mut t, || {
                n += 1;
                n % 7 == 0
            }) {
                meanwhile(&mut t, &mut rng);
            }
            assert!(sweep.freed > 20, "seed {seed}: the sweep frees ({})", sweep.freed);
            for (i, view, generation) in made {
                if reclaimable(&view) {
                    assert_eq!(t.generation(i), Some(generation), "seed {seed}: entry {i} made during the sweep keeps its generation");
                    assert_eq!(t.find(&view), Some(i), "seed {seed}: and its view");
                }
            }
            for (i, old) in before.iter().enumerate() {
                if t.generation(i as u32) != Some(old.1) && reclaimable(&old.0) {
                    assert_ne!(reference.list[i].1, old.1, "seed {seed}: entry {i} freed, which the one pass kept");
                }
            }
        }
    }

    /// The view heaps are read while the title writes them, so a record can be read torn: words of
    /// the record before and of the one after, or garbage. Read as a record, a torn one names an
    /// entry or nothing: it can only keep an entry, never make one go. (A record being written
    /// that the read misses is one being made, whose entry was made again and is checked before
    /// it is freed, or a copy of one the read finds where it was copied from; one that moves
    /// between heaps during both reads of two sweeps 2 s apart is the guess #53 measures.)
    #[test]
    fn a_torn_record_can_only_keep_an_entry() {
        for measure in [false, true] {
            for seed in 1..=24u64 {
                let mut rng = Rng(seed.wrapping_mul(0xd1b5_4a32_d192_ed03));
                let (mut old, whole, torn) = (Old::default(), table(&[]), table(&[]));
                for _ in 0..300 {
                    let view = some_view(&mut rng);
                    old.make(view.clone());
                    make(&mut whole.lock(), &view);
                    make(&mut torn.lock(), &view);
                }
                let freed = |t: &Table, named: &[(u32, u32)]| {
                    let mut t = t.lock();
                    for _ in 0..3 {
                        sweep_with(&mut t, named, measure);
                    }
                    let went = |i: &usize| t.generation(*i as u32) != Some(old.list[*i].1) || t.would(*i as u32);
                    (0..old.list.len()).filter(went).collect::<Vec<_>>()
                };
                let named = records_of(&old, &mut rng);
                let mut mixed = named.clone();
                for _ in 0..40 {
                    let (a, b) = (rng.below(named.len() as u64) as usize, rng.below(named.len() as u64) as usize);
                    mixed.push((named[a].0, named[b].1));
                    mixed.push((rng.below(1 << 12) as u32, rng.below(4) as u32));
                }
                let (kept, with_torn) = (freed(&whole, &named), freed(&torn, &mixed));
                assert!(!kept.is_empty(), "seed {seed}: the sweeps free");
                assert!(with_torn.iter().all(|i| kept.contains(i)), "seed {seed}: torn records made {with_torn:?} go, whole ones {kept:?}");
            }
        }
    }

    /// A sweep stopped between holds goes on where it stopped and ends as one that ran through.
    #[test]
    fn freeing_in_holds_ends_as_freeing_at_once() {
        let views: Vec<View> = (0..3000).map(|n| View::Constant(0x1_0000 + n * 256, 256)).collect();
        let (a, b) = (table(&views), table(&views));
        let (mut a, mut b) = (a.lock(), b.lock());
        let named: Vec<(u32, u32)> = (0..3000).step_by(3).map(|i| (i, 1)).collect();
        for t in [&mut a, &mut b] {
            sweep_with(t, &named, false);
        }
        assert_eq!(sweep_with(&mut a, &named, false), (2000, 0));
        let mut sweep = Sweep::begin(&mut b, false);
        sweep.mark(&mut b, &named);
        assert!(sweep.decide(&mut b, || false));
        let (mut holds, mut n) = (1, 0);
        while !sweep.free(&mut b, || {
            n += 1;
            n % 100 == 0
        }) {
            holds += 1;
        }
        assert_eq!((sweep.freed, holds), (2000, 21));
        for i in 0..3000 {
            assert_eq!(a.generation(i), b.generation(i));
        }
        assert_eq!(a.w.free, b.w.free);
    }

    /// Timing only, in release: a sweep in holds over tables the phone reaches, against the one
    /// pass over the table before. `cargo test --release -p baremetal-gpu --lib reclaim::tests::time -- --ignored --nocapture`
    #[test]
    #[ignore = "timing on tables of millions of entries, run by hand"]
    fn time_a_sweep_in_holds_on_large_tables() {
        let env = |k: &str, d: usize| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
        let live = env("RECLAIM_LIVE", 300_000);
        for n in [2_000_000usize, 4_000_000] {
            let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
            let named: Vec<(u32, u32)> = (0..live).map(|_| (rng.below(n as u64) as u32, 1)).collect();
            let (mut old, new) = (Old::default(), table(&[]));
            for i in 0..n {
                let view = placed(0x4000_0000 + (i as u32) * 64);
                old.make(view.clone());
                make(&mut new.lock(), &view);
            }
            let mut timed = |what: &str| {
                let started = Instant::now();
                let freed = old.sweep(&named, false).0;
                eprintln!("{n} entries, {what}, one pass: {:.1} ms, {freed} freed", started.elapsed().as_secs_f64() * 1e3);
                let started = Instant::now();
                let (mut holds, mut longest) = (0, Duration::ZERO);
                let mut sweep = Sweep::begin(&mut new.lock(), false);
                sweep.steps(&named, |step| {
                    let mut t = new.lock();
                    let held = Instant::now();
                    let done = step(&mut t);
                    longest = longest.max(held.elapsed());
                    holds += 1;
                    done
                });
                let (ms, hold) = (started.elapsed().as_secs_f64() * 1e3, longest.as_secs_f64() * 1e3);
                eprintln!("{n} entries, {what}, in holds: {ms:.1} ms, {} freed, {holds} holds, longest {hold:.2} ms", sweep.freed);
            };
            for what in ["sweep 1 (takes the marks of the views made)", "sweep 2 (marks)", "sweep 3 (frees all but the live)"] {
                timed(what);
            }
        }
    }
}
