//! What the GPU side and the system layer tell each other about the pages of a pool that the
//! system layer gives back to the system (`BAREMETAL_STREAM_GIVE_BACK`, a hole in the pool's
//! file under pages the title's pager has let go).
//!
//! A GPU keeps every buffer a command buffer names in memory while the command buffer is in
//! flight, whichever of its bytes are read. So a buffer over a page the pager has let go
//! brings the page back as soon as it is named, and a hole made under a buffer that is in
//! flight is made under pages the GPU holds: a phone's run with both stopped for good, the GPU
//! never reporting on its command buffers again and the title waiting on it (which of the two
//! waited on the other the log does not say). Two rules keep them apart:
//!
//! * No buffer over a free page. The system layer says which view of the pool is the pager's
//!   own ([`pager_view`]): the title names it only as the source of page mappings, so a page
//!   that only it shows is free. The host gives such a page no view and no page-table page
//!   (`BAREMETAL_POOL_PAIRS=pages`, [`super::regions`]).
//! * No hole under a buffer. The host says of every buffer it wraps over a pool's pages where
//!   it lies ([`watch`]), and the backend says when the buffer is gone for good, the work in
//!   flight that named it included. The system layer asks before each hole
//!   ([`in_use_by_gpu`]) and leaves a page alone while the answer is yes.
//!
//! A hole is made without the title's page table locked, so a page under it can be given an
//! owner while it is made, and the host can hear of the mapping and wrap a buffer over the
//! page before the hole is done. [`start_hole`] and [`hole_done`] close that: the system layer
//! says which pages a hole is being made under, a buffer over them waits for it ([`watch`]),
//! and a hole is not started under a buffer that is there already. Each side says what it is
//! about to do before it looks at what the other has said, so one of the two always sees the
//! other.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// The ranges of title addresses that are a pager's own view of its pool.
static VIEWS: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());
static VIEWS_CHANGED: AtomicU64 = AtomicU64::new(0);

/// `[at, at + len)` of title addresses is the view a pager of the title mapped all of its
/// pool's pages in: the title names it only as the source of page mappings, and nothing reads
/// a page through it, on the CPU or the GPU.
pub fn pager_view(at: u64, len: u64) {
    let mut views = VIEWS.lock().unwrap_or_else(|e| e.into_inner());
    if len != 0 && !views.contains(&(at, len)) {
        views.push((at, len));
        VIEWS_CHANGED.fetch_add(1, Ordering::Relaxed);
    }
}

/// The pagers' views ([`pager_view`]), and a number that changes when one is added.
pub fn pager_views() -> (u64, Vec<(u64, u64)>) {
    let views = VIEWS.lock().unwrap_or_else(|e| e.into_inner());
    (VIEWS_CHANGED.load(Ordering::Relaxed), views.clone())
}

/// Whether the mapping at title address `at` is part of one of `views`.
pub fn in_a_view(views: &[(u64, u64)], at: u64) -> bool {
    views.iter().any(|&(from, len)| at >= from && at - from < len)
}

/// What a page count is kept for: a kernel page of a phone, which every pool, run and hole is
/// made of whole ones of.
const UNIT: usize = 1 << 14;
/// Calls of [`Watched::in_use`] between two looks for buffers that are gone: the system layer
/// asks page by page, with the title's page table locked, and a look reads every buffer's flag.
const SWEEP_EVERY: u32 = 32;

/// The buffers over pool pages that the GPU may still keep in memory.
#[derive(Default)]
pub struct Watched {
    /// The ranges of pool memory a buffer lies over (address, bytes), and whether the buffer
    /// is gone for good.
    buffers: Vec<(Vec<(usize, usize)>, Arc<AtomicBool>)>,
    /// How many of `buffers` lie over each unit of memory (address / [`UNIT`]); none: no entry.
    over: std::collections::HashMap<usize, u32>,
    /// How many there were when those that are gone were last dropped from the list.
    swept_at: usize,
    /// Calls of [`Self::in_use`] since.
    asked: u32,
}

fn units(ranges: &[(usize, usize)]) -> impl Iterator<Item = usize> + '_ {
    ranges.iter().filter(|r| r.1 != 0).flat_map(|&(at, n)| at / UNIT..=(at.saturating_add(n) - 1) / UNIT)
}

impl Watched {
    /// A buffer is being made over `ranges` of pool memory (address, bytes). The flag it
    /// returns is to be set when nothing uses the buffer's memory any more, the GPU's work in
    /// flight included; until then [`Self::in_use`] says yes for every byte of the ranges.
    pub fn watch(&mut self, ranges: Vec<(usize, usize)>) -> Arc<AtomicBool> {
        // Nobody may be asking (no pages are given back): the list must not grow for ever.
        if self.buffers.len() >= 2 * self.swept_at.max(512) {
            self.sweep();
        }
        for unit in units(&ranges) {
            *self.over.entry(unit).or_insert(0) += 1;
        }
        let gone = Arc::new(AtomicBool::new(false));
        self.buffers.push((ranges, gone.clone()));
        gone
    }

    /// Drops the buffers that are gone for good from the list.
    pub fn sweep(&mut self) {
        let over = &mut self.over;
        self.buffers.retain(|(ranges, gone)| {
            let stays = !gone.load(Ordering::Acquire);
            if !stays {
                for unit in units(ranges) {
                    if let std::collections::hash_map::Entry::Occupied(mut e) = over.entry(unit) {
                        *e.get_mut() -= 1;
                        if *e.get() == 0 {
                            e.remove();
                        }
                    }
                }
            }
            stays
        });
        self.swept_at = self.buffers.len();
        self.asked = 0;
    }

    fn covered(&self, address: usize, len: usize) -> bool {
        if len == 0 {
            return false;
        }
        let units = address / UNIT..=(address.saturating_add(len) - 1) / UNIT;
        // By whichever is fewer: the units asked about, or those a buffer lies over.
        if units.end() - units.start() < self.over.len() {
            units.into_iter().any(|unit| self.over.contains_key(&unit))
        } else {
            self.over.keys().any(|unit| units.contains(unit))
        }
    }

    /// Whether a buffer lies over a byte of `[address, address + len)` (to the kernel page).
    /// A buffer that has just gone may still count for a few calls ([`SWEEP_EVERY`]): a yes
    /// too many leaves a page for the next time it is asked about, a no too many never happens.
    pub fn in_use(&mut self, address: usize, len: usize) -> bool {
        self.asked += 1;
        if !self.covered(address, len) {
            return false;
        }
        if self.asked < SWEEP_EVERY {
            return true;
        }
        self.sweep();
        self.covered(address, len)
    }

    /// The buffers that are not gone, and the bytes of their ranges (a page under two buffers
    /// counts twice).
    pub fn census(&mut self) -> (usize, u64) {
        self.sweep();
        (self.buffers.len(), self.buffers.iter().flat_map(|(ranges, _)| ranges.iter().map(|r| r.1 as u64)).sum())
    }
}

static WATCHED: std::sync::LazyLock<Mutex<Watched>> = std::sync::LazyLock::new(Mutex::default);

/// The pool memory a hole is being made under now (address, bytes), and its end's signal.
static HOLE: Mutex<Option<(usize, usize)>> = Mutex::new(None);
static HOLE_DONE: std::sync::Condvar = std::sync::Condvar::new();
/// How long a buffer waits for a hole under its pages: as long as the system layer lets a
/// mapping wait for one.
const HOLE_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

fn overlaps(hole: Option<(usize, usize)>, ranges: &[(usize, usize)]) -> bool {
    hole.is_some_and(|(at, len)| ranges.iter().any(|&(from, n)| from < at.saturating_add(len) && at < from.saturating_add(n)))
}

/// [`Watched::watch`] for the buffers of this process: to be called before the buffer is
/// made. Where a hole is being made under one of the ranges ([`start_hole`]) it returns when
/// the hole is done, or after two seconds.
pub fn watch(ranges: Vec<(usize, usize)>) -> Arc<AtomicBool> {
    // Watched first, then the look for a hole: `start_hole` does the two the other way round.
    let gone = WATCHED.lock().unwrap_or_else(|e| e.into_inner()).watch(ranges.clone());
    let hole = HOLE.lock().unwrap_or_else(|e| e.into_inner());
    if overlaps(*hole, &ranges) {
        let (_hole, waited) = HOLE_DONE
            .wait_timeout_while(hole, HOLE_WAIT, |hole| overlaps(*hole, &ranges))
            .unwrap_or_else(|e| e.into_inner());
        if waited.timed_out() {
            tracing::warn!("a buffer over pool pages waited two seconds for a hole being made under them and goes on");
        }
    }
    gone
}

/// The system layer is about to make a hole under `[address, address + len)` of a pool's own
/// mapping. `false`: a buffer the GPU may still hold lies over it, and the hole is not to be
/// made. `true`: no buffer does, and one made from now on waits until [`hole_done`], which
/// the caller owes after the hole, made or failed. One hole at a time.
pub fn start_hole(address: usize, len: usize) -> bool {
    // Said first, then the look for buffers: `watch` does the two the other way round.
    *HOLE.lock().unwrap_or_else(|e| e.into_inner()) = Some((address, len));
    let in_use = WATCHED.lock().unwrap_or_else(|e| e.into_inner()).in_use(address, len);
    if in_use {
        hole_done();
    }
    !in_use
}

/// The hole [`start_hole`] allowed is made (or was given up): buffers over its pages go on.
pub fn hole_done() {
    *HOLE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    HOLE_DONE.notify_all();
}

/// Whether a buffer the GPU may still keep in memory lies over a byte of
/// `[address, address + len)` of a pool's own mapping. For the system layer, before it gives
/// those pages back: while this says yes they are to stay as they are. It takes one short
/// lock and calls nothing of the caller's.
pub fn in_use_by_gpu(address: usize, len: usize) -> bool {
    WATCHED.lock().unwrap_or_else(|e| e.into_inner()).in_use(address, len)
}

/// [`in_use_by_gpu`] without waiting for its lock (`None`: held), for a stall report's fault line,
/// which must not wait on a thread the kernel holds.
pub fn try_in_use_by_gpu(address: usize, len: usize) -> Option<bool> {
    match WATCHED.try_lock() {
        Ok(mut w) => Some(w.in_use(address, len)),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner().in_use(address, len)),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

/// For the memory trace: the buffers over pool pages that are not gone, and their bytes.
pub fn census() -> (usize, u64) {
    WATCHED.lock().unwrap_or_else(|e| e.into_inner()).census()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page is in use while a buffer over it is not gone for good, and not after.
    #[test]
    fn a_page_is_in_use_until_its_last_buffer_is_gone() {
        let mut w = Watched::default();
        assert!(!w.in_use(0x10_0000, 0x1_0000));
        let a = w.watch(vec![(0x10_0000, 0x4_0000)]);
        // A buffer of several pieces (a span), one of them over the first's last page.
        let b = w.watch(vec![(0x90_0000, 0x1_0000), (0x13_0000, 0x2_0000)]);
        assert!(w.in_use(0x10_0000, 0x1_0000));
        assert!(w.in_use(0x0f_0000, 0x1_0001), "one byte of it");
        assert!(!w.in_use(0x0f_0000, 0x1_0000) && !w.in_use(0x15_0000, 0x1_0000));
        assert!(w.in_use(0x14_0000, 0x1_0000) && w.in_use(0x90_8000, 1));
        assert_eq!(w.census(), (2, 0x7_0000));
        a.store(true, Ordering::Release);
        w.sweep();
        assert!(!w.in_use(0x10_0000, 0x3_0000));
        assert!(w.in_use(0x13_0000, 0x1_0000), "the second buffer's piece");
        b.store(true, Ordering::Release);
        w.sweep();
        assert!(!w.in_use(0, 1 << 40));
        assert_eq!(w.census(), (0, 0));
    }

    /// Asked page by page, as the system layer asks: a buffer that has gone is noticed within
    /// a few calls, without a look at every buffer for each.
    #[test]
    fn a_buffer_that_has_gone_is_noticed_after_a_few_calls() {
        let mut w = Watched::default();
        let gone = w.watch(vec![(0x40_0000, 0x40_0000)]);
        w.sweep();
        gone.store(true, Ordering::Release);
        let yes = (0..64usize).take_while(|&page| w.in_use(0x40_0000 + (page << 16), 1 << 16)).count();
        assert!(yes < SWEEP_EVERY as usize, "{yes}");
        assert!(!w.in_use(0x40_0000, 0x40_0000));
    }

    /// The list does not grow for ever when nobody asks.
    #[test]
    fn buffers_that_are_gone_leave_the_list_without_being_asked_about() {
        let mut w = Watched::default();
        for i in 0..5000usize {
            w.watch(vec![(i << 16, 1 << 16)]).store(true, Ordering::Release);
        }
        assert!(w.buffers.len() <= 1024, "{}", w.buffers.len());
    }

    /// A hole and a buffer over the same pages never both go ahead unseen: a hole is refused
    /// under a buffer, and a buffer waits for a hole that was started first. (The process's
    /// own lists: pages no other test names.)
    #[test]
    fn a_hole_and_a_buffer_over_the_same_pages_wait_for_each_other() {
        let at = 0x7f00_0000_0000usize;
        let buffer = watch(vec![(at, 0x4_0000)]);
        assert!(!start_hole(at + 0x1_0000, 0x1_0000), "under a buffer");
        assert!(start_hole(at + 0x4_0000, 0x1_0000), "beside it");
        // A buffer over the hole's pages waits until the hole is done.
        let began = std::time::Instant::now();
        let waiter = std::thread::spawn(move || {
            let gone = watch(vec![(at + 0x4_0000, 0x4000)]);
            gone.store(true, Ordering::Release);
            began.elapsed()
        });
        // One beside it does not wait.
        watch(vec![(at + 0x8_0000, 0x4000)]).store(true, Ordering::Release);
        std::thread::sleep(std::time::Duration::from_millis(60));
        hole_done();
        let waited = waiter.join().unwrap();
        assert!(waited >= std::time::Duration::from_millis(50) && waited < HOLE_WAIT, "{waited:?}");
        buffer.store(true, Ordering::Release);
    }

    #[test]
    fn a_mapping_in_a_pagers_view_is_known() {
        let views = [(0x7b_0000_0000u64, 0x1000_0000u64)];
        assert!(in_a_view(&views, 0x7b_0000_0000) && in_a_view(&views, 0x7b_0fff_ffff));
        assert!(!in_a_view(&views, 0x7b_1000_0000) && !in_a_view(&views, 0x7a_ffff_ffff));
        assert!(!in_a_view(&[], 0));
    }
}
