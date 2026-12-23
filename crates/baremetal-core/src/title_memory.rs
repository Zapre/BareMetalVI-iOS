//! What the title said of each range of its memory when it made it, and when that last changed, for the GPU
//! side's checks of views and host writes over memory the title has since given another use (#22, #23).
//!
//! The system layer writes it: [`made`] when `XMemVirtualAlloc`, `VirtualAlloc` or `XMemAlloc`'s graphics
//! allocator hands out a range (with the protection or memory type the title gave), [`gone`] when the title
//! releases or decommits one. The title imports no `VirtualProtect`, so a range's protection changes only when
//! its addresses are given back and made again. Physical pages mapped into a reservation
//! (`XMemMapPhysicalPages`) take no protection of their own: they keep the reservation's.
//!
//! Any thread may read it: [`title_protection`] takes a read lock over an ordered map; [`generation`] is one
//! atomic load, so a caller with nothing new to check skips the lock.

use std::collections::BTreeMap;
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// What the title said when it made a range.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Said {
    /// `XMemVirtualAlloc`'s or `VirtualAlloc`'s whole protection: the host's `PAGE_*` bits, write-combining
    /// 0x400, uncached 0x200 and the console's `PAGE_GRAPHICS_*` bits.
    Protect(u32),
    /// The memory type of `XMemAlloc`'s attributes (bits 29-32), for its graphics allocator.
    MemType(u8),
}

/// The bits of a protection that give the console's GPU access to the pages: read-only 0x1000, read-write
/// 0x2000 and the three execute forms up to 0x10000 (`PAGE_GRAPHICS_*` as the Windows SDK's `winnt.h` has them).
/// The same rule as `baremetal_gpu::native::cpu_kind`; a guess there too (nothing was checked on the console).
const GPU_ACCESS: u32 = 0x1_f000;
/// The host's `PAGE_NOACCESS`.
const NO_ACCESS: u32 = 0x01;

impl Said {
    /// Whether the title made the range for the console's GPU: `Some(false)` for the CPU only, `None` where it
    /// said nothing of that (a reservation with no access at all: what it maps there later is what is used).
    pub fn gpu(self) -> Option<bool> {
        match self {
            Said::Protect(p) if p & GPU_ACCESS != 0 => Some(true),
            Said::Protect(p) if p & 0xff == NO_ACCESS => None,
            Said::Protect(_) => Some(false),
            Said::MemType(_) => Some(true),
        }
    }

    /// Whether the CPU's mapping is write-combined (`PAGE_WRITECOMBINE`, or memory types 1, 2, 5, 8 and 12).
    pub fn write_combined(self) -> bool {
        match self {
            Said::Protect(p) => p & 0x400 != 0,
            Said::MemType(t) => matches!(t, 1 | 2 | 5 | 8 | 12),
        }
    }
}

impl std::fmt::Display for Said {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Said::Protect(p) => write!(f, "protect={p:#x}"),
            Said::MemType(t) => write!(f, "memtype={t}"),
        }
    }
}

/// What [`title_protection`] says of a range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Protection {
    /// What the title said of the range's first part (in address order) that lies in a range it made.
    pub said: Said,
    /// `Some(true)` if every part lies in a range made for the GPU; `Some(false)` if any part lies in one made
    /// for the CPU only; otherwise `None` (a part in no range, or in one that says nothing of the GPU).
    pub gpu: Option<bool>,
    /// Whether any part is write-combined for the CPU.
    pub write_combined: bool,
    /// Whether every byte lies in a range the title made.
    pub whole: bool,
    /// The newest [`generation`] at which a part was made (compare with the generation a view was made at).
    pub changed: u64,
}

/// `start -> (end, said, the generation it was made at)`; ranges do not overlap.
static RANGES: RwLock<BTreeMap<u64, (u64, Said, u64)>> = RwLock::new(BTreeMap::new());
/// Moves on every [`made`] and [`gone`].
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// The count of changes so far: unchanged means [`title_protection`] says what it said before.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

/// Cuts `[at, end)` out of the map, keeping the parts of ranges outside it.
fn carve(map: &mut BTreeMap<u64, (u64, Said, u64)>, at: u64, end: u64) {
    let hit: Vec<u64> = map
        .range(..end)
        .rev()
        .take_while(|(_, (e, _, _))| *e > at)
        .map(|(s, _)| *s)
        .collect();
    for start in hit {
        let (e, said, made_at) = map.remove(&start).expect("found above");
        if start < at {
            map.insert(start, (at, said, made_at));
        }
        if e > end {
            map.insert(end, (e, said, made_at));
        }
    }
}

/// The title made `[at, at + len)` with `said` (an allocation, a commit, a reservation).
pub fn made(at: u64, len: u64, said: Said) {
    if len == 0 {
        return;
    }
    let end = at.saturating_add(len);
    let mut map = RANGES.write().unwrap_or_else(|e| e.into_inner());
    let now = GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
    carve(&mut map, at, end);
    map.insert(at, (end, said, now));
}

/// The title gave `[at, at + len)` back (released or decommitted).
pub fn gone(at: u64, len: u64) {
    if len == 0 {
        return;
    }
    let mut map = RANGES.write().unwrap_or_else(|e| e.into_inner());
    GENERATION.fetch_add(1, Ordering::AcqRel);
    carve(&mut map, at, at.saturating_add(len));
}

/// What the title said of `[at, at + len)` (`len` 0 reads as 1), or `None` if no part of it lies in a range the
/// title made.
pub fn title_protection(at: u64, len: u64) -> Option<Protection> {
    protection_in(&RANGES.read().unwrap_or_else(|e| e.into_inner()), at, len)
}

/// One line for a fault report on `at` (the faulting address, or a register's value), named `name`, if it lies in
/// a range the title made: whether the title made that range for the GPU, how the CPU maps it, what the title said
/// and at which generation, and the generation now. `None` also when the map is being changed at this instant (a
/// fault report does not wait for a lock).
pub fn describe(name: &str, at: u64) -> Option<String> {
    let map = RANGES.try_read().ok()?;
    let p = protection_in(&map, at, 1)?;
    drop(map);
    let gpu = match p.gpu {
        Some(true) => "made for the GPU",
        Some(false) => "made for the CPU only",
        None => "made with nothing said of the GPU",
    };
    let cpu = if p.write_combined { "write-combined" } else { "cached" };
    Some(format!("{name}={at:#x}: {gpu}, {cpu}, {}, made at generation {} (now {})", p.said, p.changed, generation()))
}

fn protection_in(map: &BTreeMap<u64, (u64, Said, u64)>, at: u64, len: u64) -> Option<Protection> {
    let end = at.saturating_add(len.max(1));
    let mut parts: Vec<(u64, u64, Said, u64)> = map
        .range(..end)
        .rev()
        .take_while(|(_, (e, _, _))| *e > at)
        .map(|(s, (e, said, made_at))| (*s, *e, *said, *made_at))
        .collect();
    parts.reverse();
    let first = parts.first()?;
    let mut covered = at;
    let mut whole = true;
    let mut gpu = Some(true);
    for &(s, e, said, _) in &parts {
        if s > covered {
            whole = false;
        }
        covered = covered.max(e);
        gpu = match (gpu, said.gpu()) {
            (Some(false), _) | (_, Some(false)) => Some(false),
            (Some(true), Some(true)) => Some(true),
            _ => None,
        };
    }
    if covered < end {
        whole = false;
    }
    if !whole && gpu == Some(true) {
        gpu = None;
    }
    Some(Protection {
        said: first.2,
        gpu,
        write_combined: parts.iter().any(|p| p.2.write_combined()),
        whole,
        changed: parts.iter().map(|p| p.3).max().unwrap_or(0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // One test touches the process-wide map, over addresses no other test uses.
    #[test]
    fn ranges_are_made_split_and_given_back() {
        const B: u64 = 0x7700_0000_0000;
        let gpu = Said::Protect(0x04 | 0x400 | 0x2000);
        let cpu = Said::Protect(0x04);
        assert_eq!(title_protection(B, 0x1000), None);

        let g0 = generation();
        made(B, 0x10000, gpu);
        let p = title_protection(B + 0x1000, 0x2000).unwrap();
        assert_eq!((p.said, p.gpu, p.write_combined, p.whole), (gpu, Some(true), true, true));
        assert!(p.changed > g0 && generation() >= p.changed);

        // A part given back and made again for the CPU only: the range over it says CPU only and changed later.
        let before = p.changed;
        gone(B + 0x4000, 0x4000);
        assert_eq!(title_protection(B + 0x4000, 0x4000), None);
        let p = title_protection(B, 0x10000).unwrap();
        assert_eq!((p.gpu, p.whole), (None, false));
        made(B + 0x4000, 0x4000, cpu);
        let p = title_protection(B, 0x10000).unwrap();
        assert_eq!((p.said, p.gpu, p.whole), (gpu, Some(false), true));
        assert!(p.changed > before);
        // The parts left of the first range keep its generation.
        assert_eq!(title_protection(B, 0x1000).unwrap().changed, before);
        assert_eq!(title_protection(B + 0x8000, 0x8000).unwrap().changed, before);

        // A range straddling the end is not whole; a reservation with no access says nothing of the GPU.
        made(B + 0x20000, 0x1000, Said::Protect(0x801));
        let p = title_protection(B + 0x20000, 0x2000).unwrap();
        assert_eq!((p.gpu, p.whole), (None, false));
        assert_eq!(title_protection(B + 0x20000, 0).unwrap().whole, true);

        gone(B, 0x30000);
        assert_eq!(title_protection(B, 0x30000), None);
    }

    /// The line of [`describe`], asked again while another test changes the map: it says nothing at such an instant.
    fn described(name: &str, at: u64) -> String {
        let ask = |_| describe(name, at).or_else(|| (std::thread::yield_now(), None).1);
        (0..1_000_000).find_map(ask).expect("no line")
    }

    #[test]
    fn a_fault_report_line_names_what_the_title_made_the_memory_for() {
        const B: u64 = 0x7710_0000_0000;
        made(B, 0x10000, Said::Protect(0x04 | 0x400 | 0x2000));
        made(B + 0x10000, 0x10000, Said::Protect(0x04));
        made(B + 0x20000, 0x10000, Said::MemType(9));
        let line = described("rcx", B + 0x10);
        assert!(line.starts_with("rcx=0x771000000010: made for the GPU, write-combined, protect=0x2404, made at generation "), "{line}");
        assert!(described("address", B + 0x10008).contains(": made for the CPU only, cached, protect=0x4,"));
        assert!(described("r8", B + 0x2fff8).contains(": made for the GPU, cached, memtype=9,"));
        assert_eq!(describe("rax", B + 0x30000), None);
        gone(B, 0x30000);
    }

    #[test]
    fn what_the_title_said_reads_as_the_gpu_side_reads_it() {
        assert_eq!(Said::Protect(0x04 | 0x2000).gpu(), Some(true));
        assert_eq!(Said::Protect(0x02 | 0x1000 | 0x20000).gpu(), Some(true));
        assert_eq!(Said::Protect(0x404).gpu(), Some(false));
        assert_eq!(Said::Protect(0x801).gpu(), None);
        assert_eq!(Said::MemType(3).gpu(), Some(true));
        assert!(Said::MemType(5).write_combined() && !Said::MemType(9).write_combined());
    }
}
