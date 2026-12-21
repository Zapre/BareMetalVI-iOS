//! How the title asked the CPU to map each range of its graphics memory, kept while
//! `BAREMETAL_TEXTURE_BACK` is on (`1`, `water` or `all`; #22). The console gives the CPU cached memory where a title
//! means to read what the GPU writes, and write-combined memory (uncached, slow to read) for the
//! GPU's own data (the GDK reference, features/graphics/graphics-memory-overview.md). So a
//! GPU-written texture in cached memory looked like one the title may read on the CPU. The copy-back
//! names the kind of each texture it copies; it does not tell them apart: the ocean's displacement
//! maps the title reads (#83) are write-combined, as were all 302 an interior run copied.
//!
//! Ranges come from `XMemVirtualAlloc` (its protection: `PAGE_NOCACHE` 0x200, `PAGE_WRITECOMBINE`
//! 0x400, as in the Windows SDK) and from `XMemAlloc`'s graphics allocator (the attributes' memory
//! type, bits 29-32). Physical pages take the kind of the reservation they are mapped into.
//! shortcut: ranges are never forgotten, only replaced by a later one at the same start; a range
//! freed and reused by a later, smaller one can name an old kind. Fine for a diagnostic.
//!
//! `BAREMETAL_TRACE_XMEM_PROTECT=1` keeps them too, with the whole protection the title gave (#23):
//! besides the host's `PAGE_*` bits (0x1ff), write-combining and uncached, it holds the console's
//! `PAGE_GRAPHICS_*` bits, the GPU's access (no access, read-only, read-write, execute, coherent,
//! no-cache; the GDK reference). The host drops them: our GPU side reads through the CPU. The trace
//! logs each `XMemVirtualAlloc` and how much of what the texture scanner watches lies in each
//! protection, to see what knowing them could save: memory the CPU may not write needs no scan or
//! probe, memory the GPU may only read no copy-back. Values are printed raw; which bit is which
//! GPU access is not assumed here.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// The CPU's mapping of a range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Cached,
    WriteCombined,
    Uncached,
}

impl Kind {
    /// From the protection `XMemVirtualAlloc` was given.
    pub fn from_protect(protect: u32) -> Kind {
        if protect & 0x400 != 0 {
            Kind::WriteCombined
        } else if protect & 0x200 != 0 {
            Kind::Uncached
        } else {
            Kind::Cached
        }
    }

    /// From the memory type in `XMemAlloc`'s attributes (bits 29-32): the write-combined types
    /// are 1, 2, 5, 8 and 12, the uncached one 9 (the GDK reference's `XALLOC_MEMTYPE_*`).
    pub fn from_attributes(attributes: u64) -> Kind {
        match attributes >> 29 & 0xf {
            1 | 2 | 5 | 8 | 12 => Kind::WriteCombined,
            9 => Kind::Uncached,
            _ => Kind::Cached,
        }
    }
}

/// What the title said when it made a range: `XMemVirtualAlloc`'s whole protection, or the memory
/// type of `XMemAlloc`'s attributes (bits 29-32).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Said {
    Protect(u32),
    MemType(u8),
}

impl std::fmt::Display for Said {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Said::Protect(p) => write!(f, "protect={p:#x}"),
            Said::MemType(t) => write!(f, "memtype={t}"),
        }
    }
}

/// `start -> (length, kind, what the title said)`.
type Ranges = BTreeMap<u64, (u64, Kind, Said)>;
/// Ordered disjoint pieces. Each start names the exclusive end, kind and original flags.
type Pieces = Vec<(u64, (u64, Kind, Said))>;

struct Kept {
    ranges: Ranges,
    pieces: Pieces,
    dirty: bool,
    revision: u64,
    recent: VecDeque<(u64, u64)>,
}

impl Kept {
    const fn new() -> Self {
        Self { ranges: Ranges::new(), pieces: Vec::new(), dirty: false, revision: 0, recent: VecDeque::new() }
    }

    fn record(&mut self, addr: u64, len: u64, kind: Kind, said: Said) {
        let item = (len, kind, said);
        let old = self.ranges.insert(addr, item);
        if old == Some(item) {
            return;
        }
        self.dirty = true;
        self.revision = self.revision.wrapping_add(1);
        // Shortening a reservation can expose an older, enclosing range.
        // Include the old tail even when the new access flags are identical.
        let span = old.map_or(len, |(prior, ..)| prior.max(len));
        if self.recent.len() == HISTORY {
            self.recent.pop_front();
        }
        self.recent.push_back((addr, addr.saturating_add(span)));
    }

    fn changes(&self, since: u64) -> Option<Vec<(usize, usize)>> {
        let n = usize::try_from(self.revision.checked_sub(since)?).ok()?;
        let first = self.recent.len().checked_sub(n)?;
        self.recent.range(first..).map(|&(a, b)| {
            Some((usize::try_from(a).ok()?, usize::try_from(b).ok()?))
        }).collect()
    }

    fn pieces(&mut self) -> &Pieces {
        if self.dirty {
            rebuild(&self.ranges, &mut self.pieces);
            self.dirty = false;
        }
        &self.pieces
    }
}

// Recording a virtual allocation can follow the physical mapping notification
// or change protection without a new mapping. Keep these histories separate.
const HISTORY: usize = 1024;
static RANGES: Mutex<Kept> = Mutex::new(Kept::new());
static REVISION: AtomicU64 = AtomicU64::new(0);

pub(super) fn revision() -> u64 {
    REVISION.load(Ordering::Acquire)
}

/// No work for an unchanged revision. Missing history requires a full page view.
pub(super) fn changes_since(since: u64) -> Option<(u64, Vec<(usize, usize)>)> {
    if revision() == since {
        return Some((since, Vec::new()));
    }
    let kept = RANGES.lock().unwrap_or_else(|e| e.into_inner());
    Some((kept.revision, kept.changes(since)?))
}

/// The ranges are never forgotten. Walking back over expired allocations once
/// cost 15.1 s inside a single page_view call. Keep the lookup index flat and
/// reuse its allocation while holding the same lock as the original records.
fn with_pieces<R>(f: impl FnOnce(&Pieces) -> R) -> R {
    let mut kept = RANGES.lock().unwrap_or_else(|e| e.into_inner());
    f(kept.pieces())
}

/// Greatest containing start wins. A later range hides its predecessors until
/// it ends. Only predecessors extending beyond that end can ever reappear.
/// Each range goes onto the stack once and comes off at most once.
fn rebuild(ranges: &Ranges, out: &mut Pieces) {
    out.clear();
    out.reserve(ranges.len());
    let mut stack: Vec<(u64, Kind, Said)> = Vec::new();
    let mut cursor = 0;
    for (&start, &(len, kind, said)) in ranges {
        let end = start.saturating_add(len);
        if start == end {
            continue;
        }
        while let Some(&(until, k, s)) = stack.last() {
            let stop = start.min(until);
            if cursor < stop {
                out.push((cursor, (stop, k, s)));
                cursor = stop;
            }
            if until > start {
                break;
            }
            stack.pop();
        }
        while stack.last().is_some_and(|&(until, ..)| until <= end) {
            stack.pop();
        }
        stack.push((end, kind, said));
        cursor = start;
    }
    while let Some(piece) = stack.pop() {
        out.push((cursor, piece));
        cursor = piece.0;
    }
}

#[cfg(test)]
fn pieces_of(ranges: &Ranges) -> Pieces {
    let mut pieces = Pieces::new();
    rebuild(ranges, &mut pieces);
    pieces
}

fn held(pieces: &Pieces, addr: u64) -> Option<(Kind, Said)> {
    let i = pieces.partition_point(|&(start, _)| start <= addr);
    let (_, (end, kind, said)) = pieces[i.checked_sub(1)?];
    (addr < end).then_some((kind, said))
}

fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // The copy-back's modes (`textures::BackMode`), the protection trace, or a phone, where the
    // views of title memory can follow the GPU's access ([`gpu_access`]) and the memory trace
    // says how much of the pools has it.
    *ON.get_or_init(|| {
        matches!(baremetal_core::switches::TEXTURE_BACK.value().as_str(), "1" | "water" | "all")
            || trace_on()
            || cfg!(target_os = "ios")
            || baremetal_core::switches::POOL_PAIRS.var().is_ok_and(|v| v.split(',').any(|w| matches!(w.trim(), "graphics" | "pages")))
    })
}

/// The bits of a protection that give the console's GPU access to the pages: read-only 0x1000,
/// read-write 0x2000 and the three execute forms up to 0x10000 (`PAGE_GRAPHICS_*` as the
/// Windows SDK's `winnt.h` has them; 0x800 is no access, 0x20000 and 0x40000 say how, not
/// whether). A guess: nothing here was checked against the console.
const GPU_ACCESS: u32 = 0x1_f000;
/// The host's `PAGE_NOACCESS`.
const NO_ACCESS: u32 = 0x01;

/// Whether what the title said of a range lets the console's GPU reach it; `None` where it
/// says nothing of that. Memory from `XMemAlloc`'s graphics allocator does. A range the title
/// made with no access for the CPU either says nothing: it is an address space the title
/// reserved, and what it maps into it later is in use. A phone's run showed that: the title
/// reserved 16 GiB as 0x801 (no access, the GPU none either) and its buffer views lie there,
/// as its descriptor heap and constant buffers lie in a range it made as 0x1.
fn reaches_gpu(said: Said) -> Option<bool> {
    match said {
        Said::Protect(p) if p & GPU_ACCESS != 0 => Some(true),
        Said::Protect(p) if p & 0xff == NO_ACCESS => None,
        Said::Protect(_) => Some(false),
        Said::MemType(_) => Some(true),
    }
}

/// Whether the title mapped the range that holds `addr` for the GPU; `None` where no range the
/// title made holds it (nothing is known: a caller keeps showing such memory).
pub fn gpu_access(addr: u64) -> Option<bool> {
    with_pieces(|pieces| held(pieces, addr).and_then(|(_, s)| reaches_gpu(s)))
}

/// Whether every address of `[at, end]` is in a range the title made for the CPU only, as
/// [`cpu_only`] decides it for a mapping starting there (the nearest range that holds it):
/// across ranges side by side and ranges inside others. `end` too: a mapping the title cut at
/// `end` goes on from there.
pub fn cpu_only_through(at: u64, end: u64) -> bool {
    with_pieces(|pieces| through(pieces, at, end))
}

fn through(pieces: &Pieces, at: u64, end: u64) -> bool {
    let first = pieces.partition_point(|&(_, (until, ..))| until <= at);
    let mut x = at;
    for &(start, (until, _, said)) in &pieces[first..] {
        if start > x || reaches_gpu(said) != Some(false) {
            return false;
        }
        if until > end {
            return true;
        }
        x = until;
    }
    false
}

/// For each address of `addrs`, whether the title mapped the range that holds it for the CPU
/// only ([`gpu_access`] says `Some(false)`): one look at the ranges for a whole mapping list.
pub fn cpu_only(addrs: impl IntoIterator<Item = u64>) -> Vec<bool> {
    cpu_only_snapshot(addrs).1
}

/// The version belongs to the exact classification under the same lock.
pub(super) fn cpu_only_snapshot(addrs: impl IntoIterator<Item = u64>) -> (u64, Vec<bool>) {
    let mut kept = RANGES.lock().unwrap_or_else(|e| e.into_inner());
    (kept.revision, cpu_only_in(kept.pieces(), addrs))
}

// Mapping starts normally arrive in order. Advance through adjacent pieces once. Seek again
// after a large gap or a reversal, bounding the work even for sparse or unordered queries.
fn cpu_only_in(pieces: &Pieces, addrs: impl IntoIterator<Item = u64>) -> Vec<bool> {
    let mut next = pieces.iter().peekable();
    let mut current = None;
    let mut previous = 0;
    addrs.into_iter().map(|addr| {
        if addr < previous || next.peek().is_some_and(|p| p.0 <= addr) {
            if addr >= previous {
                for _ in 0..5 {
                    if next.peek().is_none_or(|p| p.0 > addr) {
                        break;
                    }
                    current = next.next();
                }
            }
            if addr < previous || next.peek().is_some_and(|p| p.0 <= addr) {
                let i = pieces.partition_point(|p| p.0 <= addr);
                current = pieces[..i].last();
                next = pieces[i..].iter().peekable();
            }
        }
        previous = addr;
        current.is_some_and(|&(_, (end, _, said))| addr < end && reaches_gpu(said) == Some(false))
    }).collect()
}

/// For the memory trace: of `items` (address, bytes), the bytes the title mapped for the GPU,
/// those it mapped for the CPU only, and those it said nothing of (in no range it made, or in
/// one it made with no access at all).
pub fn gpu_split(items: impl IntoIterator<Item = (u64, u64)>) -> [u64; 3] {
    with_pieces(|pieces| {
        let mut out = [0u64; 3];
        for (addr, bytes) in items {
            out[match held(pieces, addr).and_then(|(_, s)| reaches_gpu(s)) {
                Some(true) => 0,
                Some(false) => 1,
                None => 2,
            }] += bytes;
        }
        out
    })
}

/// `BAREMETAL_TRACE_XMEM_PROTECT=1` (an empty value or `0` leaves it off).
pub fn trace_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("BAREMETAL_TRACE_XMEM_PROTECT").is_some_and(|v| !v.is_empty() && v != "0"))
}

/// The title mapped `[addr, addr + len)` for the CPU as `kind`, saying `said`.
pub fn record(addr: u64, len: u64, kind: Kind, said: Said) {
    if len != 0 && on() {
        let mut kept = RANGES.lock().unwrap_or_else(|e| e.into_inner());
        kept.record(addr, len, kind, said);
        REVISION.store(kept.revision, Ordering::Release);
    }
}

/// The kind of the nearest range that holds `addr`, if one does.
pub fn of(addr: u64) -> Option<Kind> {
    with_pieces(|pieces| held(pieces, addr).map(|(k, _)| k))
}

/// [`held`] as a look from the address back over the starts below it (the reference the pieces are made to).
#[cfg(test)]
fn lookup(ranges: &BTreeMap<u64, (u64, Kind, Said)>, addr: u64) -> Option<(Kind, Said)> {
    // A commit inside a reservation starts at or after it, so the nearest start that holds the
    // address is the most specific range.
    ranges
        .range(..=addr)
        .rev()
        .find(|(start, (len, _, _))| addr - **start < *len)
        .map(|(_, (_, k, s))| (*k, *s))
}

/// For the trace: how many of `items` (address, bytes) start in a range of each kind of `said`
/// (`None`: in no range), and their bytes, most bytes first.
pub fn split(items: impl IntoIterator<Item = (u64, u64)>) -> Vec<(Option<Said>, usize, u64)> {
    with_pieces(|pieces| split_in(pieces, items))
}

fn split_in(pieces: &Pieces, items: impl IntoIterator<Item = (u64, u64)>) -> Vec<(Option<Said>, usize, u64)> {
    let mut by: BTreeMap<Option<Said>, (usize, u64)> = BTreeMap::new();
    for (addr, bytes) in items {
        let e = by.entry(held(pieces, addr).map(|(_, s)| s)).or_default();
        e.0 += 1;
        e.1 += bytes;
    }
    let mut out: Vec<_> = by.into_iter().map(|(s, (n, b))| (s, n, b)).collect();
    out.sort_by(|a, b| b.2.cmp(&a.2).then(a.0.cmp(&b.0)));
    out
}

/// For the trace: the ranges kept, by what the title said: (said, ranges, bytes), most bytes first.
pub fn totals() -> Vec<(Said, usize, u64)> {
    let mut by: BTreeMap<Said, (usize, u64)> = BTreeMap::new();
    for (len, _, said) in RANGES.lock().unwrap_or_else(|e| e.into_inner()).ranges.values() {
        let e = by.entry(*said).or_default();
        e.0 += 1;
        e.1 += len;
    }
    let mut out: Vec<_> = by.into_iter().map(|(s, (n, b))| (s, n, b)).collect();
    out.sort_by(|a, b| b.2.cmp(&a.2).then(a.0.cmp(&b.0)));
    out
}

/// `(said, count, bytes)` rows as one log field: `protect=0x..:<n>x<MiB>MiB, ...`.
pub fn rows<S: std::fmt::Display>(rows: &[(S, usize, u64)]) -> String {
    rows.iter().map(|(s, n, b)| format!("{s}:{n}x{:.1}MiB", *b as f64 / (1 << 20) as f64)).collect::<Vec<_>>().join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacement_and_nested_tails_restore_the_right_visibility() {
        let mut kept = Kept::new();
        let (cpu, gpu, reserved) = (Said::Protect(4), Said::Protect(0x2004), Said::Protect(1));
        for (start, len, said) in [
            (0, 128, cpu), (4, 72, gpu), (9, 30, reserved), (24, 24, cpu),
            (36, 40, gpu), (39, 6, cpu), (40, 2, reserved), (4, 1, cpu),
            (9, 2, gpu), (48, 80, gpu), (0, 61, reserved), (128, 4, cpu),
        ] {
            kept.record(start, len, Kind::Cached, said);
            assert!(kept.dirty);
            kept.record(start, len, Kind::Cached, said);
            assert!(kept.dirty, "a duplicate must not cancel another pending update");
            let expected: Vec<_> = (0..144).map(|x| lookup(&kept.ranges, x)).collect();
            let pieces = kept.pieces();
            assert!(pieces.windows(2).all(|w| (w[0].1).0 <= w[1].0));
            for (a, &item) in expected.iter().enumerate() {
                assert_eq!(held(pieces, a as u64), item);
                let mut all_cpu = true;
                for (b, &v) in expected.iter().enumerate().skip(a) {
                    all_cpu &= v.is_some_and(|(_, s)| reaches_gpu(s) == Some(false));
                    assert_eq!(through(pieces, a as u64, b as u64), all_cpu);
                }
            }
            kept.record(start, len, Kind::Cached, said);
            assert!(!kept.dirty);
        }
    }

    #[test]
    fn protection_history_covers_replacements_and_refuses_missing_updates() {
        let mut kept = Kept::new();
        let cpu = Said::Protect(4);
        kept.record(10, 60, Kind::Cached, cpu);
        kept.record(10, 5, Kind::Cached, cpu);
        kept.record(10, 5, Kind::Cached, cpu);
        assert_eq!(kept.revision, 2);
        assert_eq!(kept.changes(1).unwrap(), [(10, 70)]);
        assert!(kept.changes(3).is_none());
        for n in 0..HISTORY {
            kept.record(100 + n as u64, 1, Kind::Cached, cpu);
        }
        assert_eq!(kept.changes(2).unwrap().len(), HISTORY);
        assert!(kept.changes(1).is_none());
        assert!(kept.changes(kept.revision).unwrap().is_empty());
    }

    #[test]
    fn saturated_end_excludes_the_last_address() {
        let mut kept = Kept::new();
        let item = (Kind::Cached, Said::MemType(3));
        kept.record(u64::MAX - 10, 30, item.0, item.1);
        kept.record(u64::MAX, 4, Kind::Uncached, Said::Protect(4));
        assert_eq!(held(kept.pieces(), u64::MAX - 1), Some(item));
        assert_eq!(held(kept.pieces(), u64::MAX), None);
    }

    #[test]
    fn bulk_access_matches_independent_lookups_across_gaps_and_reversals() {
        let old = |pieces: &Pieces, a| held(pieces, a).and_then(|(_, s)| reaches_gpu(s)) == Some(false);
        let mut ranges = Ranges::new();
        for i in 0..512u64 {
            let access = match i % 4 {
                0 => Said::Protect(4),
                1 => Said::Protect(0x2004),
                2 => Said::MemType(1),
                _ => Said::Protect(0x801),
            };
            ranges.insert(i * 16, (1 + (i * 37) % 49, Kind::Cached, access));
        }
        ranges.insert(u64::MAX - 7, (18, Kind::Cached, Said::Protect(4)));
        let pieces = pieces_of(&ranges);
        let queries: Vec<u64> = (0..8300).chain((0..8300).rev().step_by(9))
            .chain((0..1024).map(|n| n * 539 % 8257))
            .chain([0, 0, 512, u64::MAX - 1, u64::MAX, u64::MAX, 0]).collect();
        assert_eq!(cpu_only_in(&pieces, queries.iter().copied()), queries.iter().map(|&a| old(&pieces, a)).collect::<Vec<_>>());
        assert_eq!(cpu_only_in(&Pieces::new(), [3, 1, 0]), [false; 3]);
    }

    #[test]
    #[ignore = "release microbenchmark for classification of ordered mapping starts"]
    fn bulk_access_benchmark() {
        use std::{hint::black_box, time::Instant};
        for stride in [1, 256, 50_000] {
            let pieces: Pieces = (0..40_000u64).step_by(stride).map(|i|
                (i, (i + stride as u64, Kind::Cached, Said::Protect(if i % 3 == 0 {4} else {0x2004})))
            ).collect();
            let old = || (0..40_000).map(|a| held(&pieces, a).and_then(|(_, s)| reaches_gpu(s)) == Some(false)).collect::<Vec<_>>();
            let new = || cpu_only_in(&pieces, 0..40_000);
            assert_eq!(old(), new());
            let mut times = [vec![], vec![]];
            for n in 0..82 {
                let start = Instant::now();
                black_box(if n % 2 == 0 { old() } else { new() });
                times[n % 2].push(start.elapsed().as_nanos());
            }
            for t in &mut times { t.sort_unstable(); }
            println!("visibility 40000 starts, stride {stride}, ns old {} new {}", times[0][20], times[1][20]);
        }
    }

    fn through_ranges(ranges: &Ranges, at: u64, end: u64) -> bool {
        through(&pieces_of(ranges), at, end)
    }

    /// The pieces say for every address what the look back over the starts finds: over ranges side by side,
    /// overlapping, inside others, made again at a start, and the addresses around each start and end.
    #[test]
    fn the_pieces_hold_what_the_look_back_finds() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        for round in 0..200 {
            let mut ranges = Ranges::new();
            for _ in 0..1 + next(40) {
                let at = next(1 << 12) * 0x10;
                let long = next(4) == 0;
                let len = 0x10 * (1 + next(if long { 1 << 10 } else { 16 }));
                let said = if next(2) == 0 { Said::Protect(0x04) } else { Said::Protect(0x04 | 0x2000) };
                ranges.insert(at, (len, Kind::Cached, said));
            }
            let pieces = pieces_of(&ranges);
            let mut probes: Vec<u64> = ranges.iter().flat_map(|(&s, &(len, ..))| [s.saturating_sub(1), s, s + 1, s + len - 1, s + len, s + len + 1]).collect();
            probes.extend((0..64).map(|_| next(1 << 17)));
            for a in probes {
                assert_eq!(held(&pieces, a), lookup(&ranges, a), "round {round}, address {a:#x}");
            }
        }
    }

    /// With the ranges piled up as a long run leaves them (many that ended below an address, inside one large
    /// reservation), a look is a search in the pieces, not a walk back over them. Run alone (`--ignored`).
    #[test]
    #[ignore]
    fn many_ranges_cost_a_search_a_look() {
        const N: u64 = 50_000;
        let mut ranges = Ranges::new();
        ranges.insert(0, (N * 0x20 + 0x1000, Kind::Cached, Said::Protect(0x801)));
        for i in 0..N {
            ranges.insert(0x10 + i * 0x20, (0x10, Kind::Cached, Said::Protect(0x04)));
        }
        let probes: Vec<u64> = (0..N).map(|i| N * 0x20 + (i % 0x800)).collect();
        let t = std::time::Instant::now();
        let back: usize = probes.iter().filter(|&&a| lookup(&ranges, a).is_some()).count();
        let walked = t.elapsed();
        let t = std::time::Instant::now();
        let pieces = pieces_of(&ranges);
        let made = t.elapsed();
        let t = std::time::Instant::now();
        let looked: usize = probes.iter().filter(|&&a| held(&pieces, a).is_some()).count();
        let searched = t.elapsed();
        assert_eq!(back, looked);
        println!("{N} ranges, {N} looks: back over the starts {walked:?}; the pieces made in {made:?}, looks in them {searched:?}");
        assert!(searched * 100 < walked, "a search a look");
    }

    #[test]
    fn kinds_from_the_titles_flags() {
        assert_eq!(Kind::from_protect(0x04), Kind::Cached);
        assert_eq!(Kind::from_protect(0x04 | 0x400 | 0x2000), Kind::WriteCombined);
        assert_eq!(Kind::from_protect(0x04 | 0x20000 | 0x2000), Kind::Cached);
        assert_eq!(Kind::from_protect(0x04 | 0x200), Kind::Uncached);
        assert_eq!(Kind::from_attributes(1 << 29 | 128 << 16), Kind::WriteCombined);
        assert_eq!(Kind::from_attributes(3 << 29 | 128 << 16), Kind::Cached);
        assert_eq!(Kind::from_attributes(9 << 29), Kind::Uncached);
    }

    /// A title range is the CPU's only through `end` when every address of it, `end` included, is in a range for the
    /// CPU only as the nearest range that holds it: across ranges side by side, and around ranges inside others.
    #[test]
    fn a_range_is_the_cpus_only_through_its_end() {
        let mut ranges = BTreeMap::new();
        ranges.insert(0x1000, (0x1000, Kind::Cached, Said::Protect(0x04)));
        ranges.insert(0x4000, (0x2000, Kind::Cached, Said::Protect(0x04 | 0x2000)));
        ranges.insert(0x8000, (0x4000, Kind::Cached, Said::Protect(0x04)));
        ranges.insert(0x9000, (0x1000, Kind::Cached, Said::Protect(0x04 | 0x2000)));
        assert!(through_ranges(&ranges, 0x1000, 0x1fff) && through_ranges(&ranges, 0x1400, 0x1800));
        assert!(!through_ranges(&ranges, 0x1800, 0x2000), "its end is past the range");
        assert!(!through_ranges(&ranges, 0x4000, 0x4800), "the GPU's");
        assert!(!through_ranges(&ranges, 0x3000, 0x3800), "in no range");
        assert!(through_ranges(&ranges, 0x8000, 0x8fff));
        assert!(!through_ranges(&ranges, 0x8000, 0x9000), "a range for the GPU starts inside");
        assert!(through_ranges(&ranges, 0xa000, 0xbfff), "past the inner one");
        // side by side, and one for the CPU inside another
        ranges.insert(0x10000, (0x1000, Kind::Cached, Said::Protect(0x04)));
        ranges.insert(0x11000, (0x1000, Kind::Cached, Said::Protect(0x04)));
        ranges.insert(0x11400, (0x100, Kind::Cached, Said::Protect(0x02)));
        assert!(through_ranges(&ranges, 0x10800, 0x11800), "across ranges side by side and one inside");
        assert!(!through_ranges(&ranges, 0x10800, 0x12000), "past the last");
        ranges.insert(0x12000, (0x1000, Kind::Cached, Said::Protect(0x04 | 0x1000)));
        assert!(!through_ranges(&ranges, 0x11800, 0x12800), "into one for the GPU");
    }

    #[test]
    fn the_gpu_reaches_what_the_title_mapped_for_it() {
        let reaches = |p| reaches_gpu(Said::Protect(p));
        assert!(reaches(0x04 | 0x2000) == Some(true) && reaches(0x02 | 0x1000 | 0x20000) == Some(true));
        assert_eq!(reaches_gpu(Said::MemType(1)), Some(true));
        // Plain memory, memory the GPU is refused, and a modifier with no access beside it.
        assert!(reaches(0x04) == Some(false) && reaches(0x04 | 0x800) == Some(false));
        assert!(reaches(0x404) == Some(false) && reaches(0x04 | 0x20000) == Some(false));
        // No access for the CPU either: an address space the title reserved, which says nothing
        // of the pages it maps there later (the title's 0x801 and 0x1).
        assert!(reaches(0x801).is_none() && reaches(0x01).is_none());
    }

    #[test]
    fn the_nearest_range_that_holds_an_address_names_it() {
        let mut r = BTreeMap::new();
        let (wc, c) = (Said::Protect(0x404), Said::Protect(0x4));
        r.insert(0x1000_0000, (0x100_0000, Kind::WriteCombined, wc));
        r.insert(0x1040_0000, (0x1_0000, Kind::Cached, c));
        r.insert(0x2000_0000, (0x1000, Kind::Cached, c));
        let kind = |a| lookup(&r, a).map(|(k, _)| k);
        assert_eq!(kind(0x1000_0000), Some(Kind::WriteCombined));
        assert_eq!(kind(0x1040_8000), Some(Kind::Cached));
        assert_eq!(kind(0x1041_0000), Some(Kind::WriteCombined));
        assert_eq!(kind(0x10ff_ffff), Some(Kind::WriteCombined));
        assert_eq!(kind(0x1100_0000), None);
        assert_eq!(kind(0xfff), None);
    }

    #[test]
    fn the_trace_splits_watched_memory_by_what_the_title_said() {
        let mut r = BTreeMap::new();
        let (gpu_ro, rw) = (Said::Protect(0x4 | 0x400 | 0x2000), Said::Protect(0x4 | 0x400 | 0x20000));
        r.insert(0x1000_0000, (0x100_0000, Kind::WriteCombined, rw));
        r.insert(0x1040_0000, (0x10_0000, Kind::WriteCombined, gpu_ro));
        r.insert(0x3000_0000, (0x1000, Kind::Cached, Said::MemType(3)));
        let rows = split_in(&pieces_of(&r), [(0x1000_0000, 0x40_0000), (0x1040_0000, 0x8_0000), (0x1048_0000, 0x1000), (0x3000_0000, 0x100), (0x9000_0000, 0x10)]);
        assert_eq!(
            rows,
            vec![
                (Some(rw), 1, 0x40_0000),
                (Some(gpu_ro), 2, 0x8_1000),
                (Some(Said::MemType(3)), 1, 0x100),
                (None, 1, 0x10),
            ]
        );
        assert_eq!(rows_text(&rows), "protect=0x20404:1x4.0MiB, protect=0x2404:2x0.5MiB, memtype=3:1x0.0MiB, none:1x0.0MiB");
    }

    fn rows_text(split: &[(Option<Said>, usize, u64)]) -> String {
        rows(&split.iter().map(|(s, n, b)| (s.map_or("none".to_string(), |s| s.to_string()), *n, *b)).collect::<Vec<_>>())
    }
}
