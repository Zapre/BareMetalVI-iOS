//! `BAREMETAL_GPU_WRITE_CHECK=1` (off by default; it only logs): a writable table entry bound while
//! the title's pages under it are no longer the ones its view was made over.
//!
//! The host follows the title's pages under heap buffer views at the start of every submission
//! (`NativeHost::follow_title_pages`): a view whose title range was mapped otherwise since is
//! mirrored again before any work names it. Between that look and the encoding, the title's other
//! threads go on mapping and unmapping; a view over a range they changed meanwhile is bound as it
//! was, and the work's stores through it land in the pool pages it was made over, which the title
//! may by then have given to something else (a store over reused title memory: the world's first
//! frames of builds 202612160043 to 202612162022 ended in title faults on objects holding such
//! data). Only when the pool table changed since that look are the bound entries compared: the
//! mapping signature each view was made with (`title_views`) against the one its range has now
//! (`stale_views::check_writes`). The decisions are here, plain, for a test on any host.

/// What a writable view's title pages are now, against when the host made it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pages {
    Same,
    /// Mapped over other pool pages.
    Moved,
    /// No longer mapped (or not all of it).
    Unmapped,
}

/// `was`: the mapping signature the view was made with; `now`: its range's now.
pub(crate) fn compare(was: u64, now: Option<u64>) -> Pages {
    match now {
        Some(now) if now == was => Pages::Same,
        Some(_) => Pages::Moved,
        None => Pages::Unmapped,
    }
}

/// Whether a write target lies in title memory the title made for the CPU only
/// (`baremetal_core::title_memory`: `gpu` of its protection): a store there lands in CPU data.
pub(crate) fn cpu_only(gpu: Option<bool>) -> bool {
    gpu == Some(false)
}

/// Whether a target last checked at title-memory generation `checked` is checked again at `now`: the
/// title made or freed memory since.
pub(crate) fn recheck(checked: Option<u64>, now: u64) -> bool {
    checked != Some(now)
}

/// Whether a finding is said: once per entry and title address, the first 64 and then at powers
/// of two of all findings.
pub(crate) fn say(first: bool, count: u64) -> bool {
    first && (count <= 64 || count.is_power_of_two())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_view_is_stale_when_its_pages_moved_or_went() {
        assert_eq!(compare(7, Some(7)), Pages::Same);
        assert_eq!(compare(7, Some(8)), Pages::Moved);
        assert_eq!(compare(7, None), Pages::Unmapped);
    }

    #[test]
    fn a_target_is_bad_only_where_the_title_made_its_memory_for_the_cpu_alone() {
        assert!(cpu_only(Some(false)));
        assert!(!cpu_only(Some(true)) && !cpu_only(None), "made for the GPU, or nothing said");
        assert!(recheck(None, 3) && recheck(Some(2), 3) && !recheck(Some(3), 3));
    }

    #[test]
    fn findings_are_said_once_each_and_then_sparsely() {
        assert!(say(true, 1) && say(true, 64));
        assert!(!say(true, 65) && say(true, 128));
        assert!(!say(false, 1), "said already");
    }
}
