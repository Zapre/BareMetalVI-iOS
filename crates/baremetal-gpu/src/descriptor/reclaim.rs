//! `BAREMETAL_VIEWS_RECLAIM` (#53): frees unnamed memory/constant views after two sweeps in a row.
//! Details: `docs/switches/BAREMETAL_VIEWS_RECLAIM.md`.

use super::{VIEW_TAG, View, Views};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const SWEEP_EVERY: u64 = 1 << 16;
const MIN_GAP: Duration = Duration::from_secs(2);
const CHUNK: usize = 1 << 20;
const STEP: usize = 32;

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

/// Touched entries since the last sweep, candidates from the last sweep, and, when measuring, the
/// entries a sweep would have freed that nothing made again since.
pub(super) struct Marks(Vec<u64>, Vec<u64>, Vec<u64>);

impl Marks {
    pub(super) const fn new() -> Self {
        Self(Vec::new(), Vec::new(), Vec::new())
    }
    /// Entry `i` was made or made again: freed, it would have been a new entry, which the records
    /// written from now on name.
    pub(super) fn touch(&mut self, i: u32) {
        set(&mut self.0, i as usize);
        clear(&mut self.2, i as usize);
    }
}

/// Live view heaps `(start, bytes, placed)` and change counter.
type HeapEntry = (u64, u64, bool);
type HeapList = (Vec<HeapEntry>, u64);
static HEAPS: Mutex<HeapList> = Mutex::new((Vec::new(), 0));
static LAST: Mutex<Option<Instant>> = Mutex::new(None);
static MADE: AtomicU64 = AtomicU64::new(0);
/// Trace stats: 0 sweeps, 1 freed, 2 given up, 3 last us, 4 longest us, 5 written outside view
/// heaps; measuring, 6 entries sweeps would have freed, 7 of those a later sweep found named in a
/// view heap (freed, their records there would have read as the null view), 8 records decoded for
/// the host of entries a sweep would have freed; 9 stale records decoded (any mode).
static STATS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];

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

pub(super) fn sweep() {
    let Ok(mut last) = LAST.try_lock() else {
        return;
    };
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
    let mut views = super::VIEWS.lock().unwrap_or_else(|e| e.into_inner());
    if heaps().1 != changes {
        STATS[2].fetch_add(1, Relaxed);
        return;
    }
    let measure = mode() == Mode::Measure;
    let (freed, late) = sweep_with(&mut views, &named, measure);
    drop(views);
    let us = started.elapsed().as_micros() as u64;
    STATS[0].fetch_add(1, Relaxed);
    STATS[if measure { 6 } else { 1 }].fetch_add(freed, Relaxed);
    STATS[7].fetch_add(late, Relaxed);
    STATS[3].store(us, Relaxed);
    STATS[4].fetch_max(us, Relaxed);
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

/// One sweep over the table with the records `named` found in view heaps: frees the entries two
/// sweeps in a row found unnamed and nothing made between them, or, `measure`, frees nothing and
/// keeps them as entries it would have freed. The entries freed or that would have been, and,
/// measuring, how many entries a sweep would have freed are named in a view heap now: freed,
/// those records would have read as the null view.
fn sweep_with(views: &mut Views, named: &[(u32, u32)], measure: bool) -> (u64, u64) {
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
pub(crate) fn stats() -> (Mode, [u64; 10]) {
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
}
