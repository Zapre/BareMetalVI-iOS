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

/// The buffers over pool pages that the GPU may still keep in memory.
#[derive(Default)]
pub struct Watched {
    /// The ranges of pool memory a buffer lies over (address, bytes), and whether the buffer
    /// is gone for good.
    buffers: Vec<(Vec<(usize, usize)>, Arc<AtomicBool>)>,
    /// How many there were when those that are gone were last dropped from the list.
    swept_at: usize,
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
        let gone = Arc::new(AtomicBool::new(false));
        self.buffers.push((ranges, gone.clone()));
        gone
    }

    fn sweep(&mut self) {
        self.buffers.retain(|(_, gone)| !gone.load(Ordering::Acquire));
        self.swept_at = self.buffers.len();
    }

    /// Whether a buffer that is not gone lies over a byte of `[address, address + len)`.
    pub fn in_use(&mut self, address: usize, len: usize) -> bool {
        self.sweep();
        let end = address.saturating_add(len);
        self.buffers.iter().any(|(ranges, _)| ranges.iter().any(|&(at, n)| at < end && address < at.saturating_add(n)))
    }

    /// The buffers that are not gone, and the bytes of their ranges (a page under two buffers
    /// counts twice).
    pub fn census(&mut self) -> (usize, u64) {
        self.sweep();
        (self.buffers.len(), self.buffers.iter().flat_map(|(ranges, _)| ranges.iter().map(|r| r.1 as u64)).sum())
    }
}

static WATCHED: Mutex<Watched> = Mutex::new(Watched { buffers: Vec::new(), swept_at: 0 });

/// [`Watched::watch`] for the buffers of this process.
pub fn watch(ranges: Vec<(usize, usize)>) -> Arc<AtomicBool> {
    WATCHED.lock().unwrap_or_else(|e| e.into_inner()).watch(ranges)
}

/// Whether a buffer the GPU may still keep in memory lies over a byte of
/// `[address, address + len)` of a pool's own mapping. For the system layer, before it gives
/// those pages back: while this says yes they are to stay as they are. It takes one short
/// lock and calls nothing of the caller's.
pub fn in_use_by_gpu(address: usize, len: usize) -> bool {
    WATCHED.lock().unwrap_or_else(|e| e.into_inner()).in_use(address, len)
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
        assert!(!w.in_use(0x10_0000, 0x3_0000));
        assert!(w.in_use(0x13_0000, 0x1_0000), "the second buffer's piece");
        b.store(true, Ordering::Release);
        assert!(!w.in_use(0, usize::MAX));
        assert_eq!(w.census(), (0, 0));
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

    #[test]
    fn a_mapping_in_a_pagers_view_is_known() {
        let views = [(0x7b_0000_0000u64, 0x1000_0000u64)];
        assert!(in_a_view(&views, 0x7b_0000_0000) && in_a_view(&views, 0x7b_0fff_ffff));
        assert!(!in_a_view(&views, 0x7b_1000_0000) && !in_a_view(&views, 0x7a_ffff_ffff));
        assert!(!in_a_view(&[], 0));
    }
}
