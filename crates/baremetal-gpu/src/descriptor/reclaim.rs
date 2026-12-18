//! `BAREMETAL_VIEWS_RECLAIM` (#53): frees unnamed memory/constant views after two sweeps in a row.
//! Details: `docs/switches/BAREMETAL_VIEWS_RECLAIM.md`.

use super::{VIEW_TAG, View, Views};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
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

/// Touched entries since the last sweep, candidates from the last sweep, when measuring the
/// entries a sweep would have freed that nothing made again since, and the entries that hold a
/// memory or constant view (set as one is made, cleared as a sweep frees it), so that a sweep
/// reads these bits and not the entries.
#[derive(Clone)]
pub(super) struct Marks(Vec<u64>, Vec<u64>, Vec<u64>, Vec<u64>);

impl Marks {
    pub(super) const fn new() -> Self {
        Self(Vec::new(), Vec::new(), Vec::new(), Vec::new())
    }
    /// Entry `i`, of a memory or constant view, was made or made again: freed, it would have been
    /// a new entry, which the records written from now on name.
    pub(super) fn touch(&mut self, i: u32) {
        set(&mut self.0, i as usize);
        clear(&mut self.2, i as usize);
        set(&mut self.3, i as usize);
    }
}

/// Live view heaps `(start, bytes, placed)` and change counter.
type HeapEntry = (u64, u64, bool);
type HeapList = (Vec<HeapEntry>, u64);
static HEAPS: Mutex<HeapList> = Mutex::new((Vec::new(), 0));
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

/// A record of entry `i` was decoded: `view` is what it names, `None` if stale (freed by a sweep
/// or with its resource). Measuring, a record of an entry a sweep would have freed counts, as it
/// would have read as the null view; the first few are logged. Exact, where the sweeps' late count
/// only sees records still in a view heap at the next sweep.
pub(super) fn decoded(marks: &Marks, i: u32, view: Option<&View>) {
    let Some(view) = view else {
        STATS[9].fetch_add(1, Relaxed);
        return;
    };
    if get(&marks.2, i as usize) && STATS[8].fetch_add(1, Relaxed) < 4 {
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
    }
}

pub(super) fn note_handle(handle: u64) {
    let h = heaps();
    if !h.0.iter().any(|&(s, b, _)| handle.wrapping_sub(s) < b) {
        STATS[5].fetch_add(1, Relaxed);
    }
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
    let (list, changes) = {
        let h = heaps();
        (h.0.clone(), h.1)
    };
    let Some(named) = read_records(&list) else {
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
fn hold<R>(holds: &mut u64, f: impl FnOnce(&mut Views) -> R) -> R {
    let mut views = super::VIEWS.lock().unwrap_or_else(|e| e.into_inner());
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
fn sweep_table(views: &mut Views, named: &[(u32, u32)]) -> u64 {
    sweep_with(views, named, false).0
}

/// One sweep in one hold, with the records `named` found in view heaps: the entries freed or
/// that would have been, and, measuring, the entries a sweep would have freed that are named in a
/// view heap now ([`Sweep`]).
#[cfg(test)]
fn sweep_with(views: &mut Views, named: &[(u32, u32)], measure: bool) -> (u64, u64) {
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
    /// The entries made since the last sweep (taken as this one began), and those records name.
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
    fn begin(views: &mut Views, measure: bool) -> Self {
        let marked = std::mem::take(&mut views.reclaim.0);
        Sweep { measure, marked, previous: None, next: Vec::new(), word: 0, freeing: Vec::new(), at: 0, freed: 0, late: 0 }
    }

    /// The steps after [`Self::begin`], each run by `hold` with the table held until it says it is
    /// done, for about [`HOLD`] at a time: mark what `named` names, decide, free.
    fn steps(&mut self, named: &[(u32, u32)], mut hold: impl FnMut(&mut dyn FnMut(&mut Views) -> bool) -> bool) {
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
    fn mark(&mut self, views: &mut Views, named: &[(u32, u32)]) {
        for &(i, g) in named {
            if views.list.get(i as usize).is_some_and(|x| x.1 == g) {
                set(&mut self.marked, i as usize);
                if get(&views.reclaim.2, i as usize) {
                    clear(&mut views.reclaim.2, i as usize);
                    self.late += 1;
                }
            }
        }
    }

    /// Over the bits, a word at a time, from where the last hold stopped until `stop` (asked
    /// before each word); whether all were looked at. The memory and constant views neither
    /// marked, nor made since the sweep began, nor already counted (measuring) are unnamed. Those
    /// the last sweep found unnamed too go; the others are the next sweep's.
    fn decide(&mut self, views: &mut Views, mut stop: impl FnMut() -> bool) -> bool {
        let r = &mut views.reclaim;
        let previous: &[u64] = self.previous.get_or_insert_with(|| {
            self.next = vec![0; r.3.len()];
            // At most these go: the list is made once, not grown (and copied) within a hold.
            let most = r.1.iter().zip(&r.3).map(|(p, k)| (p & k).count_ones() as usize).sum();
            self.freeing.reserve_exact(most);
            std::mem::take(&mut r.1)
        });
        let word = |bits: &[u64], w: usize| bits.get(w).copied().unwrap_or(0);
        while let Some(next) = self.next.get_mut(self.word) {
            if stop() {
                return false;
            }
            let w = self.word;
            self.word += 1;
            let unnamed = r.3[w] & !word(&self.marked, w) & !word(&r.0, w) & !word(&r.2, w);
            *next = unnamed & !word(previous, w);
            let mut go = unnamed & word(previous, w);
            while go != 0 {
                self.freeing.push((w * 64) as u32 + go.trailing_zeros());
                go &= go - 1;
            }
        }
        r.1 = std::mem::take(&mut self.next);
        if !self.measure {
            views.free.reserve(self.freeing.len());
        }
        true
    }

    /// Frees (measuring, counts) the entries [`Self::decide`] chose, from where the last hold
    /// stopped, until `stop` (asked before each); whether all were looked at. One made since the
    /// sweep began stays.
    fn free(&mut self, views: &mut Views, mut stop: impl FnMut() -> bool) -> bool {
        let Views { list, index, free, reclaim, .. } = views;
        while let Some(&i) = self.freeing.get(self.at) {
            if stop() {
                return false;
            }
            self.at += 1;
            let i = i as usize;
            if get(&reclaim.0, i) || !get(&reclaim.3, i) || !reclaimable(&list[i].0) {
                continue;
            }
            let (view, generation) = &mut list[i];
            let view = &*view;
            if self.measure {
                if index.get(view) == Some(&(i as u32)) {
                    set(&mut reclaim.2, i);
                    self.freed += 1;
                }
                continue;
            }
            match index.remove(view) {
                Some(j) if j == i as u32 => {}
                Some(j) => {
                    index.insert(view.clone(), j);
                    continue;
                }
                None => continue,
            }
            *generation = generation.wrapping_add(1).max(1);
            free.push(i as u32);
            clear(&mut reclaim.3, i);
            self.freed += 1;
        }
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

#[cfg(target_vendor = "apple")]
pub(crate) fn table() -> (usize, usize, u64) {
    let views = super::VIEWS.lock().unwrap_or_else(|e| e.into_inner());
    let entry = size_of::<(View, u32)>();
    let bytes = views.list.capacity() * entry + views.index.len() * entry * 3 / 2;
    (views.list.len(), views.free.len(), bytes as u64)
}

#[cfg(target_vendor = "apple")]
pub(crate) fn stats() -> (Mode, [u64; 13]) {
    (mode(), STATS.each_ref().map(|s| s.load(Relaxed)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(views: &[View]) -> Views {
        let mut t = Views {
            list: Vec::new(),
            index: Default::default(),
            by_resource: Default::default(),
            free: Vec::new(),
            reclaim: Marks::new(),
        };
        for (i, v) in views.iter().enumerate() {
            t.list.push((v.clone(), 1));
            t.index.insert(v.clone(), i as u32);
            if reclaimable(v) {
                set(&mut t.reclaim.3, i);
            }
        }
        t
    }

    fn placed(address: u32) -> View {
        let mut d = [0u32; 16];
        d[10] = address;
        View::Placed(false, [2; 14], d)
    }

    #[test]
    fn an_entry_is_freed_only_after_two_sweeps_find_it_unnamed() {
        let mut t = table(&[placed(1), placed(2), View::Constant(0x1000, 256)]);
        assert_eq!(
            sweep_table(&mut t, &[(0, 1)]),
            0,
            "the first sweep only marks candidates"
        );
        assert_eq!(sweep_table(&mut t, &[(0, 1)]), 2);
        assert_eq!(t.free, vec![1, 2]);
        assert_eq!(t.list[1].1, 2, "a freed entry takes a new generation");
        assert!(!t.index.contains_key(&placed(2)));
        assert_eq!(t.index.get(&placed(1)), Some(&0));
        assert_eq!(t.list[0].1, 1);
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
        let mut t = table(&[placed(1), placed(2), View::Constant(0x1000, 256)]);
        assert_eq!(sweep_with(&mut t, &[(0, 1)], true), (0, 0), "the first sweep only marks candidates");
        assert_eq!(sweep_with(&mut t, &[(0, 1)], true), (2, 0), "would free entries 1 and 2");
        assert!(t.free.is_empty(), "nothing freed");
        assert_eq!([t.list[0].1, t.list[1].1, t.list[2].1], [1, 1, 1], "no new generations");
        assert_eq!(t.index.len(), 3, "every view still found");
        assert_eq!(sweep_with(&mut t, &[(0, 1)], true), (0, 0), "counted once");
        assert_eq!(sweep_with(&mut t, &[(0, 1)], true), (0, 0));
    }

    /// Measuring, an entry a sweep would have freed that a later sweep finds named in a view heap
    /// counts as late: freed, that record would have read as the null view. One made again in
    /// between does not: freed, it would have been a new entry, which later records name.
    #[test]
    fn measuring_counts_records_that_would_have_named_a_freed_entry() {
        let mut t = table(&[placed(1), placed(2)]);
        sweep_with(&mut t, &[], true);
        assert_eq!(sweep_with(&mut t, &[], true), (2, 0));
        t.reclaim.touch(1);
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
        let mut t = table(&[placed(1)]);
        sweep_with(&mut t, &[], false);
        assert_eq!(sweep_with(&mut t, &[], false), (1, 0));
        assert_eq!(sweep_with(&mut t, &[(0, 1)], false), (0, 0), "a stale record: nothing named");
    }

    /// Measuring, each decode of a record of an entry a sweep would have freed counts, until the
    /// entry is made again; a stale record counts as stale.
    #[test]
    fn measuring_counts_decodes_of_entries_a_sweep_would_have_freed() {
        let mut t = table(&[placed(1), placed(2)]);
        sweep_with(&mut t, &[], true);
        assert_eq!(sweep_with(&mut t, &[], true), (2, 0));
        let (view, would, stale) = (t.list[0].0.clone(), STATS[8].load(Relaxed), STATS[9].load(Relaxed));
        decoded(&t.reclaim, 0, Some(&view));
        decoded(&t.reclaim, 0, Some(&view));
        assert_eq!(STATS[8].load(Relaxed), would + 2, "each decode");
        t.reclaim.touch(0);
        decoded(&t.reclaim, 0, Some(&view));
        assert_eq!(STATS[8].load(Relaxed), would + 2, "made again: records name the new entry");
        decoded(&t.reclaim, 1, None);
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
        let views = || super::super::VIEWS.lock().unwrap_or_else(|e| e.into_inner());
        let (would, stale) = (STATS[8].load(Relaxed), STATS[9].load(Relaxed));
        set(&mut views().reclaim.2, entry(0) as usize);
        assert_eq!(super::super::view(at(0)), Some(View::Constant(0x77_5eed_0000, 256)));
        assert!(super::super::view(at(1)).is_some());
        clear(&mut views().reclaim.2, entry(0) as usize);
        assert_eq!(STATS[8].load(Relaxed), would + 1, "only the entry a sweep would have freed");
        // SAFETY: as above.
        unsafe { (at(2) as *mut [u32; 3]).write_unaligned([VIEW_TAG, entry(1), 0xdead]) };
        assert_eq!(super::super::view(at(2)), None);
        assert_eq!(STATS[9].load(Relaxed), stale + 1);
    }

    #[test]
    fn a_record_with_an_old_generation_does_not_keep_an_entry() {
        let mut t = table(&[placed(1)]);
        t.list[0].1 = 5;
        sweep_table(&mut t, &[(0, 4)]);
        assert_eq!(
            sweep_table(&mut t, &[(0, 4), (7, 1)]),
            1,
            "stale and out-of-range records name nothing"
        );
    }

    #[test]
    fn an_entry_named_or_written_between_sweeps_is_kept() {
        let mut t = table(&[placed(1), placed(2)]);
        sweep_table(&mut t, &[]);
        t.reclaim.touch(1);
        assert_eq!(sweep_table(&mut t, &[(0, 1)]), 0);
        assert!(t.free.is_empty());
        assert_eq!(sweep_table(&mut t, &[]), 0);
        assert_eq!(sweep_table(&mut t, &[]), 2);
    }

    #[test]
    fn views_of_resources_samplers_and_free_entries_are_left_alone() {
        let mut t = table(&[View::Shader(0x10, None), View::Sampler([0; 13]), placed(3)]);
        t.free.push(2);
        t.index.remove(&placed(3));
        sweep_table(&mut t, &[]);
        assert_eq!(sweep_table(&mut t, &[]), 0);
        assert_eq!(t.free, vec![2]);
        assert_eq!(t.list[0].1, 1);
        assert_eq!(t.list[1].1, 1);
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

    /// The sweep as one pass over the entries under one hold (before it ran in steps): the
    /// reference the steps are held to.
    fn sweep_reference(views: &mut Views, named: &[(u32, u32)], measure: bool) -> (u64, u64) {
        let mut marked = std::mem::take(&mut views.reclaim.0);
        let mut late = 0;
        for &(i, g) in named {
            if views.list.get(i as usize).is_some_and(|x| x.1 == g) {
                set(&mut marked, i as usize);
                if get(&views.reclaim.2, i as usize) {
                    clear(&mut views.reclaim.2, i as usize);
                    late += 1;
                }
            }
        }
        let mut free = Vec::new();
        views.free.iter().for_each(|&i| set(&mut free, i as usize));
        let previous = std::mem::take(&mut views.reclaim.1);
        let (mut next, mut freed) = (Vec::new(), 0);
        for i in 0..views.list.len() {
            if get(&marked, i) || get(&free, i) || get(&views.reclaim.2, i) || !reclaimable(&views.list[i].0) {
                continue;
            }
            if !get(&previous, i) {
                set(&mut next, i);
                continue;
            }
            let (view, generation) = views.list[i].clone();
            if views.index.get(&view) != Some(&(i as u32)) {
                continue;
            }
            freed += 1;
            if measure {
                set(&mut views.reclaim.2, i);
                continue;
            }
            views.index.remove(&view);
            views.list[i].1 = generation.wrapping_add(1).max(1);
            views.free.push(i as u32);
        }
        views.reclaim.1 = next;
        (freed, late)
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
    fn make(t: &mut Views, view: View) -> u32 {
        let i = match t.index.get(&view) {
            Some(&i) => i,
            None => {
                let i = match t.free.pop() {
                    Some(i) => {
                        t.list[i as usize].0 = view.clone();
                        i
                    }
                    None => {
                        t.list.push((view.clone(), 1));
                        t.list.len() as u32 - 1
                    }
                };
                for r in view.resources().into_iter().filter(|&r| r != 0) {
                    t.by_resource.entry(r).or_default().push(i);
                }
                t.index.insert(view.clone(), i);
                i
            }
        };
        if reclaimable(&view) {
            t.reclaim.touch(i);
        }
        i
    }

    /// What `forget` does to the table.
    fn forget_in(t: &mut Views, resource: usize) {
        for i in t.by_resource.remove(&resource).unwrap_or_default() {
            let (view, generation) = t.list[i as usize].clone();
            if t.index.get(&view) == Some(&i) && view.resources().contains(&resource) {
                t.index.remove(&view);
                t.list[i as usize].1 = generation.wrapping_add(1).max(1);
                t.free.push(i);
            }
        }
    }

    /// Memory and constant views at a few addresses (so that some are made again), and views of
    /// a few resources.
    fn some_view(rng: &mut Rng) -> View {
        match rng.below(5) {
            0 => View::Shader(0x100 + rng.below(4) as usize, None),
            1 | 2 => View::Constant(0x1000 + rng.below(64) * 256, 256),
            _ => placed(rng.below(64) as u32),
        }
    }

    /// Records in view heaps: some entries at their generation, some stale, one out of range.
    fn records_of(t: &Views, rng: &mut Rng) -> Vec<(u32, u32)> {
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

    fn copy(t: &Views) -> Views {
        Views {
            list: t.list.clone(),
            index: t.index.clone(),
            by_resource: t.by_resource.clone(),
            free: t.free.clone(),
            reclaim: t.reclaim.clone(),
        }
    }

    fn bits(b: &[u64], n: usize) -> Vec<bool> {
        (0..n).map(|i| get(b, i)).collect()
    }

    /// The sweep in steps frees and counts what the one pass did, entry for entry, freeing and
    /// measuring, over rounds of views made, resources released and sweeps.
    #[test]
    fn the_sweep_in_steps_does_what_the_one_pass_did() {
        for measure in [false, true] {
            let mut counted = (0, 0);
            for seed in 1..=24u64 {
                let (mut a, mut b) = (table(&[]), table(&[]));
                let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
                for round in 0..16 {
                    for _ in 0..rng.below(80) {
                        let view = some_view(&mut rng);
                        assert_eq!(make(&mut a, view.clone()), make(&mut b, view));
                    }
                    if rng.below(3) == 0 {
                        let resource = 0x100 + rng.below(4) as usize;
                        forget_in(&mut a, resource);
                        forget_in(&mut b, resource);
                    }
                    let named = records_of(&a, &mut rng);
                    let at = format!("seed {seed} round {round} measure {measure}");
                    let (freed, late) = sweep_with(&mut b, &named, measure);
                    assert_eq!(sweep_reference(&mut a, &named, measure), (freed, late), "{at}");
                    counted = (counted.0 + freed, counted.1 + late);
                    assert_eq!(a.list, b.list, "{at}");
                    assert_eq!(a.free, b.free, "{at}");
                    assert!(a.index.iter().eq(b.index.iter()), "{at}");
                    let n = a.list.len();
                    assert_eq!(bits(&a.reclaim.1, n), bits(&b.reclaim.1, n), "{at}: the next sweep's candidates");
                    assert_eq!(bits(&a.reclaim.2, n), bits(&b.reclaim.2, n), "{at}: would have freed");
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
            let mut t = table(&[]);
            for _ in 0..400 {
                make(&mut t, some_view(&mut rng));
            }
            // The first sweep takes the marks of the views made, the second finds all unnamed.
            sweep_with(&mut t, &[], false);
            sweep_with(&mut t, &[], false);
            let named = records_of(&t, &mut rng);
            let mut reference = copy(&t);
            sweep_reference(&mut reference, &named, false);
            let before = t.list.clone();
            let mut sweep = Sweep::begin(&mut t, false);
            let mut made = Vec::new();
            let mut meanwhile = |t: &mut Views, rng: &mut Rng| {
                for _ in 0..rng.below(20) {
                    let i = if rng.below(2) == 0 {
                        make(t, some_view(rng))
                    } else {
                        let i = rng.below(t.list.len() as u64) as u32;
                        let view = t.list[i as usize].0.clone();
                        make(t, view)
                    };
                    made.push((i, t.list[i as usize].clone()));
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
            for (i, entry) in made {
                if reclaimable(&entry.0) {
                    assert_eq!(t.list[i as usize].1, entry.1, "seed {seed}: entry {i} made during the sweep keeps its generation");
                    assert_eq!(t.index.get(&entry.0), Some(&i), "seed {seed}: and its view");
                }
            }
            for (i, (old, new)) in before.iter().zip(&t.list).enumerate() {
                if old.1 != new.1 && reclaimable(&old.0) {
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
                let mut whole = table(&[]);
                for _ in 0..300 {
                    make(&mut whole, some_view(&mut rng));
                }
                let mut torn = copy(&whole);
                let freed = |t: &mut Views, named: &[(u32, u32)]| {
                    let before: Vec<u32> = t.list.iter().map(|e| e.1).collect();
                    for _ in 0..3 {
                        sweep_with(t, named, measure);
                    }
                    let would = |i: usize| get(&t.reclaim.2, i);
                    (0..before.len()).filter(|&i| t.list[i].1 != before[i] || would(i)).collect::<Vec<_>>()
                };
                let named = records_of(&whole, &mut rng);
                let mut mixed = named.clone();
                for _ in 0..40 {
                    let (a, b) = (rng.below(named.len() as u64) as usize, rng.below(named.len() as u64) as usize);
                    mixed.push((named[a].0, named[b].1));
                    mixed.push((rng.below(1 << 12) as u32, rng.below(4) as u32));
                }
                let (kept, with_torn) = (freed(&mut whole, &named), freed(&mut torn, &mixed));
                assert!(!kept.is_empty(), "seed {seed}: the sweeps free");
                assert!(with_torn.iter().all(|i| kept.contains(i)), "seed {seed}: torn records made {with_torn:?} go, whole ones {kept:?}");
            }
        }
    }

    /// A sweep stopped between holds goes on where it stopped and ends as one that ran through.
    #[test]
    fn freeing_in_holds_ends_as_freeing_at_once() {
        let views: Vec<View> = (0..3000).map(|n| View::Constant(0x1_0000 + n * 256, 256)).collect();
        let (mut a, mut b) = (table(&views), table(&views));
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
        assert_eq!(a.list, b.list);
        assert_eq!(a.free, b.free);
    }

    /// Timing only, in release: a sweep in holds over tables the phone reaches, against the one
    /// pass. `cargo test --release -p baremetal-gpu --lib reclaim::tests::time -- --ignored --nocapture`
    #[test]
    #[ignore = "timing on tables of millions of entries, run by hand"]
    fn time_a_sweep_in_holds_on_large_tables() {
        let env = |k: &str, d: usize| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
        let live = env("RECLAIM_LIVE", 300_000);
        for n in [2_000_000usize, 4_000_000] {
            let build = || {
                let mut t = table(&[]);
                t.list.reserve(n);
                for i in 0..n {
                    let view = placed(0x4000_0000 + (i as u32) * 64);
                    t.list.push((view.clone(), 1));
                    t.index.insert(view, i as u32);
                    set(&mut t.reclaim.3, i);
                }
                t
            };
            let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
            let named: Vec<(u32, u32)> = (0..live).map(|_| (rng.below(n as u64) as u32, 1)).collect();
            let fresh = |t: &mut Views, from: usize| {
                for k in 0..65_536 {
                    make(t, placed(0x1000 + ((from + k) as u32) * 64));
                }
            };
            for (label, reference) in [("one pass", true), ("in holds", false)] {
                let mut t = build();
                let timed = |t: &mut Views, what: &str| {
                    let started = Instant::now();
                    let (mut holds, mut longest) = (0, Duration::ZERO);
                    let freed = if reference {
                        sweep_reference(t, &named, false).0
                    } else {
                        let mut sweep = Sweep::begin(t, false);
                        sweep.steps(&named, |step| {
                            let held = Instant::now();
                            let done = step(t);
                            longest = longest.max(held.elapsed());
                            holds += 1;
                            done
                        });
                        sweep.freed
                    };
                    let ms = started.elapsed().as_secs_f64() * 1e3;
                    let per = ms * 1e3 / freed.max(1) as f64;
                    let hold = longest.as_secs_f64() * 1e3;
                    eprintln!("{n} entries, {label}, {what}: {ms:.1} ms, {freed} freed ({per:.2} us each), {holds} holds, longest {hold:.2} ms");
                };
                timed(&mut t, "sweep 1 (marks)");
                timed(&mut t, "sweep 2 (frees all but the live)");
                fresh(&mut t, 0);
                timed(&mut t, "sweep 3 (65,536 made)");
                timed(&mut t, "sweep 4 (marks them)");
                timed(&mut t, "sweep 5 (frees them)");
            }
        }
    }
}
