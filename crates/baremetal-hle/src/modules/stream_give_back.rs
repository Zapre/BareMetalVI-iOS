//! Pages of the title's pool of streamed memory that its pager has let go, given back to the system
//! (`BAREMETAL_STREAM_GIVE_BACK`).
//!
//! What the title does (its executable, version 1.0.2.1, image offsets). Its pager's init (+0x1e6c110)
//! allocates the pool's 64 KiB physical pages at once and maps them all in one view (+0x71bfaa8 holds the
//! view's address, +0x71bfac8 the pool's size); the title names that view only as the source of page
//! mappings. A resource's pages are mapped under two windows of address space when the pager's mapping
//! commands are flushed (+0xf2c470): window A with `XMemMapPhysicalPagesScatter`, window B with the copy
//! queue's `CopyPageMappingsBatchX`. The flush takes the page for each mapping from the head of a queue of
//! free pages and puts each page an unmapping frees at its tail. Free pages are so handed out in turn, and
//! every page of the pool is written sooner or later however little of it is in use: with a budget of
//! 2,048 MiB (`BAREMETAL_STREAM_BUDGET_MIB`) in the pool of 3,977 MiB a phone held 3,500 MiB of it in
//! memory. On the console that costs nothing: the pages are the title's whether written or not.
//!
//! Here a page of that pool which no address outside the pool's own view shows any more is free in the
//! title's books, and nothing reads what it holds: its next mapping is a new owner's, which fills it. Such
//! a page is given back to the system (`PagePool::give_back`, a hole in the pool's file) once it has been
//! let go for a few seconds, unless it was mapped again or a storage read was pointed at it meanwhile. The
//! wait is for work of ours that may still read a page the title has given up (a draw recorded before the
//! unmap, run after it).
//!
//! The GPU side has two parts in this (`baremetal_gpu::native::give_back`). It is told which view is the
//! pager's own (`Observer::pager_view`), so that it makes no buffer over a page only that view shows: a
//! GPU keeps every buffer a command buffer names in memory, and a buffer over a free page brought the
//! page back as zeros on a phone. And it is asked before each hole (`xmem_physical::set_give_back_veto`)
//! whether a buffer of its own still covers the pages: those wait and are asked about again.
//!
//! That nothing needs a released page's bytes is what Larp shows on a PC: its allocator in place of the
//! title's pager decommits a block's pages when the title releases it, and the title plays for hours.
//! That the system drops the pages of a hole is tried on the spot (`mem::give_back_works`); where it does
//! not, nothing is given back.
// The reading of the title's pager follows larpcity/larp (crates/larp-gpu/src/pager.rs), GPL-3.0-or-later.

use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// A physical page.
const PAGE: usize = 64 << 10;
/// Seconds a page stays as it is after the pager let it go, unless the switch says otherwise.
const GRACE_S: u64 = 2;
const GRACE_MOST_S: u64 = 600;

/// What the switch asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Asked {
    /// How long a page is left alone after the pager let it go.
    pub grace_ms: u64,
    /// Give pages back even if the trial on this system did not show them leaving memory.
    pub forced: bool,
}

/// The switch's value: unset is on (after [`GRACE_S`] seconds) on iOS and off elsewhere; `0` or `off`
/// is off; `on` or a number of seconds (1 to 600) is on; `force` or `force:<seconds>` is on whatever
/// the trial says.
pub fn parse(raw: Option<&str>, ios: bool) -> Result<Option<Asked>, String> {
    let on = |seconds: u64, forced: bool| Some(Asked { grace_ms: seconds * 1000, forced });
    let seconds = |v: &str| match v.parse::<u64>() {
        Ok(s) if (1..=GRACE_MOST_S).contains(&s) => Ok(s),
        _ => Err(format!(
            "BAREMETAL_STREAM_GIVE_BACK={v}: 0 or off, on, seconds from 1 to {GRACE_MOST_S}, force or force:<seconds>"
        )),
    };
    match raw.map(str::trim) {
        None | Some("") => Ok(if ios { on(GRACE_S, false) } else { None }),
        Some("0" | "off") => Ok(None),
        Some("on") => Ok(on(GRACE_S, false)),
        Some("force") => Ok(on(GRACE_S, true)),
        Some(v) => match v.strip_prefix("force:") {
            Some(s) => Ok(on(seconds(s.trim())?, true)),
            None => Ok(on(seconds(v)?, false)),
        },
    }
}

/// [`parse`] of the switch, once; a value that is not understood is said and means off.
pub(crate) fn asked() -> Option<Asked> {
    static ASKED: OnceLock<Option<Asked>> = OnceLock::new();
    *ASKED.get_or_init(|| {
        let raw = baremetal_core::switches::STREAM_GIVE_BACK.var().ok();
        parse(raw.as_deref(), cfg!(target_os = "ios")).unwrap_or_else(|why| {
            tracing::warn!("streamed memory: {why}; pages the title's pager lets go stay in memory");
            None
        })
    })
}

/// Milliseconds since the first call.
pub(crate) fn now_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// The pool's pages the pager has let go and nobody has taken since, by page index: when each was let go.
#[derive(Default)]
pub(crate) struct LetGo {
    pages: BTreeMap<usize, u64>,
}

impl LetGo {
    /// No address outside the pool's own view shows page `index` any more.
    pub(crate) fn let_go(&mut self, index: usize, now_ms: u64) {
        self.pages.insert(index, now_ms);
    }

    /// Page `index` has an owner again: mapped under a window, or a storage read writes it.
    pub(crate) fn taken(&mut self, index: usize) {
        if !self.pages.is_empty() {
            self.pages.remove(&index);
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.pages.len()
    }

    /// Runs of consecutive pages (first index, pages) let go at or before `until_ms`, lowest first: at
    /// most `most` runs of at most `longest` pages each.
    pub(crate) fn due(&self, until_ms: u64, most: usize, longest: usize) -> Vec<(usize, usize)> {
        let mut runs: Vec<(usize, usize)> = Vec::new();
        for (&index, &when) in &self.pages {
            if when > until_ms {
                continue;
            }
            let full = runs.len() == most;
            match runs.last_mut() {
                Some((first, n)) if *first + *n == index && *n < longest => *n += 1,
                _ if full => break,
                _ => runs.push((index, 1)),
            }
        }
        runs
    }

    /// Pages `[first, first + n)` were given back, or are not to be.
    pub(crate) fn done(&mut self, first: usize, n: usize) {
        for index in first..first + n {
            self.pages.remove(&index);
        }
    }
}

/// Pages asked about at once where part of a run is covered ([`around`]): 1 MiB, the longest run the GPU
/// side makes in a pager's pool, so that one answer is one of its buffers'.
pub(crate) const PIECE: usize = (1 << 20) / PAGE;

/// Of the pages `[first, first + n)`, the runs that `held` does not cover and the pages it does. `held`
/// (first page, pages) says whether something covers any of those pages; it is asked for whole pieces of
/// [`PIECE`] pages, as they lie in the pool, and page by page inside a piece that is covered.
pub(crate) fn around(first: usize, n: usize, held: &dyn Fn(usize, usize) -> bool) -> (Vec<(usize, usize)>, Vec<usize>) {
    let (mut clear, mut covered): (Vec<(usize, usize)>, Vec<usize>) = (Vec::new(), Vec::new());
    let mut free = |from: usize, pages: usize| match clear.last_mut() {
        Some((start, len)) if *start + *len == from => *len += pages,
        _ => clear.push((from, pages)),
    };
    let (mut at, end) = (first, first + n);
    while at < end {
        let piece = ((at / PIECE + 1) * PIECE).min(end) - at;
        if !held(at, piece) {
            free(at, piece);
        } else {
            for index in at..at + piece {
                if held(index, 1) {
                    covered.push(index);
                } else {
                    free(index, 1);
                }
            }
        }
        at += piece;
    }
    (clear, covered)
}

/// Bytes given back so far, the calls that took, their microseconds, the calls that failed; pages waiting
/// now; of the first calls' bytes, those still in memory right after.
static GIVEN: AtomicU64 = AtomicU64::new(0);
static CALLS: AtomicU64 = AtomicU64::new(0);
static MICROS: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static WAITING: AtomicU64 = AtomicU64::new(0);
static KEPT: AtomicU64 = AtomicU64::new(0);
/// Pages left alone because something still kept them in memory, counted each time they were asked about.
static HELD: AtomicU64 = AtomicU64::new(0);
/// Whether pages are being given back in this run (the footprint line's fields are -1 until then).
static ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// How many calls are looked at afterwards for pages still in memory ([`Figures::kept`]).
pub(crate) const SAMPLED: u64 = 64;

pub(crate) fn started() {
    ON.store(true, Ordering::Relaxed);
}

/// `pages` were due and stay as they are: a GPU buffer still covers them (`set_give_back_veto`).
pub(crate) fn held(pages: usize) {
    HELD.fetch_add(pages as u64, Ordering::Relaxed);
}

pub(crate) fn waiting(pages: usize) {
    WAITING.store(pages as u64, Ordering::Relaxed);
}

/// A call gave `pages` back (or failed to) in `micros`; `kept` bytes of them were seen in memory right
/// after (asked of the first [`SAMPLED`] calls only). Returns the calls so far.
pub(crate) fn gave(pages: usize, micros: u64, ok: bool, kept: Option<usize>) -> u64 {
    if ok {
        GIVEN.fetch_add((pages * PAGE) as u64, Ordering::Relaxed);
    } else {
        FAILED.fetch_add(1, Ordering::Relaxed);
    }
    MICROS.fetch_add(micros, Ordering::Relaxed);
    KEPT.fetch_add(kept.unwrap_or(0) as u64, Ordering::Relaxed);
    CALLS.fetch_add(1, Ordering::Relaxed) + 1
}

/// What the footprint line says of the pages given back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Figures {
    /// MiB given back since the start, and MiB let go that wait for their turn.
    pub given_mib: u64,
    pub waiting_mib: u64,
    pub calls: u64,
    pub failed: u64,
    /// Milliseconds spent in the calls.
    pub ms: u64,
    /// MiB of the first [`SAMPLED`] calls' pages that were still in memory right after the call.
    pub kept_mib: u64,
    /// MiB left alone because a GPU buffer still covered them, counted each time they came due.
    pub held_mib: u64,
}

/// `None` while no page has been let go in this run (the switch is off, the pool is not a file, the
/// trial failed, or the title's pager is not up yet).
pub fn figures() -> Option<Figures> {
    let get = |a: &AtomicU64| a.load(Ordering::Relaxed);
    ON.load(Ordering::Relaxed).then(|| Figures {
        given_mib: get(&GIVEN) >> 20,
        waiting_mib: (get(&WAITING) * PAGE as u64) >> 20,
        calls: get(&CALLS),
        failed: get(&FAILED),
        ms: get(&MICROS) / 1000,
        kept_mib: get(&KEPT) >> 20,
        held_mib: (get(&HELD) * PAGE as u64) >> 20,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_is_on_for_a_phone_and_says_how_long_to_wait() {
        let on = |s, forced| Some(Asked { grace_ms: s * 1000, forced });
        assert_eq!(parse(None, true), Ok(on(GRACE_S, false)));
        assert_eq!(parse(None, false), Ok(None));
        assert_eq!(parse(Some(" "), false), Ok(None));
        assert_eq!(parse(Some("0"), true), Ok(None));
        assert_eq!(parse(Some("off"), true), Ok(None));
        assert_eq!(parse(Some("on"), false), Ok(on(GRACE_S, false)));
        assert_eq!(parse(Some(" 10 "), false), Ok(on(10, false)));
        assert_eq!(parse(Some("force"), false), Ok(on(GRACE_S, true)));
        assert_eq!(parse(Some("force: 5"), true), Ok(on(5, true)));
        for bad in ["-1", "601", "soon", "force:0", "1.5"] {
            assert!(parse(Some(bad), true).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_run_is_given_back_around_the_pages_something_covers() {
        // Covered: page 20, and pages 40 to 44.
        let held = |first: usize, n: usize| (first..first + n).any(|p| p == 20 || (40..45).contains(&p));
        let asked = std::cell::Cell::new(0);
        let counted = |first: usize, n: usize| {
            asked.set(asked.get() + 1);
            held(first, n)
        };
        // Nothing covered: one run, asked in pieces of 16 pages as they lie in the pool.
        assert_eq!(around(3, 10, &counted), (vec![(3, 10)], vec![]));
        assert_eq!(around(46, 40, &counted), (vec![(46, 40)], vec![]));
        // Pages 46 and 47 end a piece, then two whole pieces, then the first six pages of one.
        assert_eq!(asked.get(), 1 + 4);
        // The pages around a covered one go, in runs that join across pieces.
        assert_eq!(around(10, 40, &held), (vec![(10, 10), (21, 19), (45, 5)], vec![20, 40, 41, 42, 43, 44]));
        // A run that is covered whole, and one that ends in a covered page.
        assert_eq!(around(40, 5, &held), (vec![], vec![40, 41, 42, 43, 44]));
        assert_eq!(around(18, 3, &held), (vec![(18, 2)], vec![20]));
        assert_eq!(around(7, 0, &held), (vec![], vec![]));
    }

    #[test]
    fn pages_let_go_come_due_in_runs_once_they_have_waited() {
        let mut held = LetGo::default();
        for (index, when) in [(4, 100), (5, 100), (6, 900), (7, 100), (9, 100), (10, 100), (11, 100)] {
            held.let_go(index, when);
        }
        // Page 6 has not waited: it splits the run and stays.
        assert_eq!(held.due(500, 8, 64), [(4, 2), (7, 1), (9, 3)]);
        // No more runs than asked, no longer than asked.
        assert_eq!(held.due(500, 2, 64), [(4, 2), (7, 1)]);
        assert_eq!(held.due(500, 8, 2), [(4, 2), (7, 1), (9, 2), (11, 1)]);
        assert_eq!(held.due(99, 8, 64), []);
        // A page taken again is no longer due, and one given back is forgotten.
        held.taken(10);
        held.done(4, 2);
        assert_eq!(held.due(1000, 8, 64), [(6, 2), (9, 1), (11, 1)]);
        assert_eq!(held.len(), 4);
        // Let go again later: the newer time counts.
        held.let_go(9, 2000);
        assert_eq!(held.due(1000, 8, 64), [(6, 2), (11, 1)]);
        held.taken(3);
        assert_eq!(held.len(), 4);
    }
}
