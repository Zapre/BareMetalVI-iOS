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

use std::collections::BTreeMap;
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
static RANGES: Mutex<BTreeMap<u64, (u64, Kind, Said)>> = Mutex::new(BTreeMap::new());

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
    lookup(&RANGES.lock().unwrap_or_else(|e| e.into_inner()), addr).and_then(|(_, s)| reaches_gpu(s))
}

/// Whether every address of `[at, end]` is in a range the title made for the CPU only, as
/// [`cpu_only`] decides it for a mapping starting there (the nearest range that holds it):
/// across ranges side by side and ranges inside others. `end` too: a mapping the title cut at
/// `end` goes on from there.
pub fn cpu_only_through(at: u64, end: u64) -> bool {
    through(&RANGES.lock().unwrap_or_else(|e| e.into_inner()), at, end)
}

fn through(ranges: &BTreeMap<u64, (u64, Kind, Said)>, at: u64, end: u64) -> bool {
    // From piece to piece: what holds `x` decides up to its end or the next range's start.
    let mut x = at;
    loop {
        let Some((&start, &(len, _, said))) = ranges.range(..=x).rev().find(|(start, (len, _, _))| x - **start < *len) else {
            return false;
        };
        if reaches_gpu(said) != Some(false) {
            return false;
        }
        let next = ranges.range(x + 1..).next().map_or(start + len, |(&s, _)| s.min(start + len));
        if next > end {
            return true;
        }
        x = next;
    }
}

/// For each address of `addrs`, whether the title mapped the range that holds it for the CPU
/// only ([`gpu_access`] says `Some(false)`): one look at the ranges for a whole mapping list.
pub fn cpu_only(addrs: impl IntoIterator<Item = u64>) -> Vec<bool> {
    let ranges = RANGES.lock().unwrap_or_else(|e| e.into_inner());
    addrs.into_iter().map(|addr| lookup(&ranges, addr).and_then(|(_, s)| reaches_gpu(s)) == Some(false)).collect()
}

/// For the memory trace: of `items` (address, bytes), the bytes the title mapped for the GPU,
/// those it mapped for the CPU only, and those it said nothing of (in no range it made, or in
/// one it made with no access at all).
pub fn gpu_split(items: impl IntoIterator<Item = (u64, u64)>) -> [u64; 3] {
    let ranges = RANGES.lock().unwrap_or_else(|e| e.into_inner());
    let mut out = [0u64; 3];
    for (addr, bytes) in items {
        out[match lookup(&ranges, addr).and_then(|(_, s)| reaches_gpu(s)) {
            Some(true) => 0,
            Some(false) => 1,
            None => 2,
        }] += bytes;
    }
    out
}

/// `BAREMETAL_TRACE_XMEM_PROTECT=1` (an empty value or `0` leaves it off).
pub fn trace_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("BAREMETAL_TRACE_XMEM_PROTECT").is_some_and(|v| !v.is_empty() && v != "0"))
}

/// The title mapped `[addr, addr + len)` for the CPU as `kind`, saying `said`.
pub fn record(addr: u64, len: u64, kind: Kind, said: Said) {
    if len != 0 && on() {
        RANGES.lock().unwrap_or_else(|e| e.into_inner()).insert(addr, (len, kind, said));
    }
}

/// The kind of the nearest range that holds `addr`, if one does.
pub fn of(addr: u64) -> Option<Kind> {
    lookup(&RANGES.lock().unwrap_or_else(|e| e.into_inner()), addr).map(|(k, _)| k)
}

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
    split_in(&RANGES.lock().unwrap_or_else(|e| e.into_inner()), items)
}

fn split_in(ranges: &BTreeMap<u64, (u64, Kind, Said)>, items: impl IntoIterator<Item = (u64, u64)>) -> Vec<(Option<Said>, usize, u64)> {
    let mut by: BTreeMap<Option<Said>, (usize, u64)> = BTreeMap::new();
    for (addr, bytes) in items {
        let e = by.entry(lookup(ranges, addr).map(|(_, s)| s)).or_default();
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
    for (len, _, said) in RANGES.lock().unwrap_or_else(|e| e.into_inner()).values() {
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
        assert!(through(&ranges, 0x1000, 0x1fff) && through(&ranges, 0x1400, 0x1800));
        assert!(!through(&ranges, 0x1800, 0x2000), "its end is past the range");
        assert!(!through(&ranges, 0x4000, 0x4800), "the GPU's");
        assert!(!through(&ranges, 0x3000, 0x3800), "in no range");
        assert!(through(&ranges, 0x8000, 0x8fff));
        assert!(!through(&ranges, 0x8000, 0x9000), "a range for the GPU starts inside");
        assert!(through(&ranges, 0xa000, 0xbfff), "past the inner one");
        // side by side, and one for the CPU inside another
        ranges.insert(0x10000, (0x1000, Kind::Cached, Said::Protect(0x04)));
        ranges.insert(0x11000, (0x1000, Kind::Cached, Said::Protect(0x04)));
        ranges.insert(0x11400, (0x100, Kind::Cached, Said::Protect(0x02)));
        assert!(through(&ranges, 0x10800, 0x11800), "across ranges side by side and one inside");
        assert!(!through(&ranges, 0x10800, 0x12000), "past the last");
        ranges.insert(0x12000, (0x1000, Kind::Cached, Said::Protect(0x04 | 0x1000)));
        assert!(!through(&ranges, 0x11800, 0x12800), "into one for the GPU");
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
        let rows = split_in(&r, [(0x1000_0000, 0x40_0000), (0x1040_0000, 0x8_0000), (0x1048_0000, 0x1000), (0x3000_0000, 0x100), (0x9000_0000, 0x10)]);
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
