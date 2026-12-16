//! What the GPU side knows of its writes into title memory, for the system layer's stripe watch
//! (`BAREMETAL_STRIPE_WATCH`).
//!
//! The title's memory is sometimes written over with `{x, 1, 1}` dispatch arguments where it holds
//! something else: a vtable, a job ring's sequence words, a command page's list of fence nodes. The
//! system layer finds such words and knows when the title took and gave back the memory; the GPU side
//! knows which of its writes covered the memory and when the work finished. This joins the two
//! without either crate depending on the other.

use std::sync::OnceLock;

/// What the GPU side says of `[pool_at, pool_at + len)` of a pool's own mapping (the addresses its
/// views are made of): its recent writes that covered the range, with when the work was submitted
/// and finished and the title address the view was made for. `None` when it has nothing to say.
pub type GpuHistory = fn(pool_at: usize, len: usize) -> Option<String>;

static GPU_HISTORY: OnceLock<GpuHistory> = OnceLock::new();

/// The GPU side says how to ask it (once; later calls do nothing).
pub fn set_gpu_history(history: GpuHistory) {
    let _ = GPU_HISTORY.set(history);
}

/// The GPU side's account of `[pool_at, pool_at + len)`, or why there is none.
pub fn gpu_history(pool_at: usize, len: usize) -> String {
    match GPU_HISTORY.get() {
        None => "GPU side: no history (it has not said how to ask)".to_string(),
        Some(history) => {
            history(pool_at, len).unwrap_or_else(|| "GPU side: no write of its covered this".to_string())
        }
    }
}

/// Ranges of pools' own mappings that only the title's CPU code writes, sorted and merged: its GPU command
/// pages and its job rings, which the host's GPU side never has a reason to write (it translates command lists
/// on the CPU). The system layer republishes them as they change; a GPU write guard asks before it lets a
/// view or a fill write over one.
static CPU_ONLY: std::sync::RwLock<Option<Ranges>> = std::sync::RwLock::new(None);

/// `(start, len)` ranges of pools' own mappings, shared with readers.
type Ranges = std::sync::Arc<[(usize, usize)]>;

/// `(start, len)` ranges sorted by start, adjacent and overlapping ones made one.
fn merged(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    ranges.retain(|&(_, len)| len != 0);
    ranges.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (start, len) in ranges {
        match out.last_mut() {
            Some((at, n)) if start <= *at + *n => *n = (*n).max(start + len - *at),
            _ => out.push((start, len)),
        }
    }
    out
}

/// The first of `ranges` (sorted, merged) that overlaps `[at, at + len)`.
fn overlap(ranges: &[(usize, usize)], at: usize, len: usize) -> Option<(usize, usize)> {
    if len == 0 {
        return None;
    }
    let i = ranges.partition_point(|&(start, n)| start + n <= at);
    ranges.get(i).copied().filter(|&(start, _)| start < at.saturating_add(len))
}

/// The system layer says which pool ranges only the title's CPU code writes now (all of them each time).
pub fn set_cpu_only(ranges: Vec<(usize, usize)>) {
    let ranges: Ranges = merged(ranges).into();
    *CPU_ONLY.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(ranges);
}

/// Whether `[pool_at, pool_at + len)` of a pool's own mapping overlaps memory only the title's CPU code
/// writes, and if so the first such range. A read lock and a binary search: cheap enough per write view per
/// dispatch. `None` also before the system layer has said anything.
pub fn cpu_only(pool_at: usize, len: usize) -> Option<(usize, usize)> {
    let ranges = CPU_ONLY.read().unwrap_or_else(std::sync::PoisonError::into_inner);
    overlap(ranges.as_deref()?, pool_at, len)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_only_ranges_are_merged_and_found_by_overlap() {
        let ranges = merged(vec![(0x3000, 0x1000), (0x1000, 0x1000), (0x2000, 0x1000), (0x1800, 0x100), (0x8000, 0), (0x5000, 0x100)]);
        // Adjacent ranges join, a range inside another goes, an empty one is dropped.
        assert_eq!(ranges, [(0x1000, 0x3000), (0x5000, 0x100)]);
        assert_eq!(overlap(&ranges, 0x0, 0x1000), None);
        assert_eq!(overlap(&ranges, 0x0, 0x1001), Some((0x1000, 0x3000)));
        assert_eq!(overlap(&ranges, 0x3fff, 1), Some((0x1000, 0x3000)));
        assert_eq!(overlap(&ranges, 0x4000, 0x1000), None);
        assert_eq!(overlap(&ranges, 0x4000, 0x1001), Some((0x5000, 0x100)));
        assert_eq!(overlap(&ranges, 0x5100, 0x10), None);
        assert_eq!(overlap(&ranges, 0x5050, 0), None);
    }

    #[test]
    fn cpu_only_says_nothing_until_told() {
        // The only test that touches the process-wide ranges.
        assert_eq!(cpu_only(0x1000, 8), None);
        set_cpu_only(vec![(0x1000, 0x100)]);
        assert_eq!(cpu_only(0x10f8, 0x10), Some((0x1000, 0x100)));
        assert_eq!(cpu_only(0x1100, 0x10), None);
    }

    #[test]
    fn the_gpu_side_is_asked_once_it_has_said_how() {
        // The only test that touches the process-wide hook.
        assert!(gpu_history(0x1000, 24).contains("not said how"));
        fn history(at: usize, len: usize) -> Option<String> {
            (at == 0x1000).then(|| format!("{len} bytes written by compute 0123"))
        }
        set_gpu_history(history);
        assert_eq!(gpu_history(0x1000, 24), "24 bytes written by compute 0123");
        assert!(gpu_history(0x2000, 24).contains("no write of its"));
    }
}
