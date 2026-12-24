//! The host's side of `BAREMETAL_POOL_RUNS_VIEWED` ([`crate::native::view_pages`]): what the title's
//! heaps say of the pages under their buffer views, and the page tables of a submission made right
//! before it is encoded.
//!
//! Every write of a followed view into a heap's mirror notes the view's range ([`Fresh`]). Once all
//! commands of a submission are prepared, so all tables they read are mirrored, the pages of the
//! ranges noted count as used; where the policy had let one go, the runs are followed once, the
//! page tables the submission was given are made again, and its commands take the new ones. So work
//! never reads zeros where a view it can take showed memory, and a submission makes at most one
//! page table more for it, whatever the number of views.

use super::*;
use crate::native::list::Fresh;
use crate::native::view_pages::ViewPages;
use baremetal_core::pool_runs::RunsViewed;

/// Frames over which the views the heaps hold are gone through once: a share of each heap a frame.
/// A page whose last view went counts for up to two passes more.
pub(super) const PASS: usize = 64;

/// The phone's wired memory past which views keep no pages, which then go as any other: 300 MiB
/// under the 6,900 at which our test runs are stopped. It is all of the phone's, so it bounds these
/// pages and the covered textures held (`BAREMETAL_COVERED_HOLD_MIB`) together. The most the phone
/// had before either was 6,143; in two phone traces the pages views keep are 130 to 180 MiB of
/// wired memory (380 at the most), the textures 128 and 160 in a burst: 6,450 or less at most times,
/// so that the pages are not let go for the textures' sake, and 6,690 with every worst case at once.
const WIRED_MOST: u64 = 6_600 << 20;

/// Whether views keep their pages at the phone's `wired` bytes (`None`: not known).
fn room_for_views(wired: Option<u64>) -> bool {
    wired.is_none_or(|wired| wired <= WIRED_MOST)
}

/// The host's state of it.
pub(super) struct Viewed<B: DescriptorBackend> {
    which: RunsViewed,
    pages: RefCell<ViewPages>,
    /// Ranges of views written since the last submission was prepared.
    pub(super) fresh: Fresh,
    /// The page tables given to the submission under preparation, with their heaps.
    given: RefCell<Vec<(Rc<NativeHeap<B>>, Rc<Pages<B>>)>>,
    /// The share of the pass to go through next, and the frame the last was gone through in.
    step: Cell<(usize, u64)>,
}

impl<B: DescriptorBackend> Viewed<B> {
    pub(super) fn new(which: RunsViewed) -> Option<Self> {
        (which != RunsViewed::Off).then(|| Viewed {
            which,
            pages: RefCell::default(),
            fresh: Fresh::default(),
            given: RefCell::default(),
            step: Cell::new((0, u64::MAX)),
        })
    }

    /// Whose pages count: `Some(None)` every pool's, `Some(Some(pool))` one's; `None`: the stream
    /// pool's, which the title has not made yet.
    fn only(&self) -> Option<Option<usize>> {
        match self.which {
            RunsViewed::All => Some(None),
            _ => baremetal_core::pool_runs::stream_pool().map(|s| Some(s.pool)),
        }
    }
}

/// The pool ranges under `[at, at + len)` of the title's addresses, from the mapping list.
fn under(maps: &[Mapping], at: u64, len: u64) -> Vec<(usize, u64, u64)> {
    let end = at.saturating_add(len);
    let first = maps.partition_point(|m| m.at + m.len <= at);
    maps[first..]
        .iter()
        .take_while(|m| m.at < end)
        .map(|m| {
            let (lo, hi) = (m.at.max(at), (m.at + m.len).min(end));
            (m.pool, m.offset + (lo - m.at), hi - lo)
        })
        .collect()
}

impl<B: DescriptorBackend> NativeHost<B> {
    /// A view over a span of the title's memory (`spanned`) was written.
    pub(super) fn span_view_written(&self, at: u64, len: u64) {
        if let Some(v) = &self.viewed {
            v.fresh.borrow_mut().push((at, len));
        }
    }

    /// `heap`'s page table `table` goes to a command of the submission under preparation.
    pub(super) fn table_given(&self, heap: &Rc<NativeHeap<B>>, table: &Rc<Pages<B>>) {
        if let Some(v) = &self.viewed {
            let mut given = v.given.borrow_mut();
            if !given.iter().rev().any(|(h, t)| Rc::ptr_eq(h, heap) && Rc::ptr_eq(t, table)) {
                given.push((heap.clone(), table.clone()));
            }
        }
    }

    /// All commands of a submission are prepared (`preps`) and none is encoded: see the module.
    pub(super) fn settle_viewed_pages(&self, preps: &mut [Prep<B>]) {
        let Some(v) = &self.viewed else { return };
        let given = std::mem::take(&mut *v.given.borrow_mut());
        let Some(only) = v.only().filter(|_| self.runs_idle.borrow().on()) else { return v.fresh.borrow_mut().clear() };
        self.walk_views(v);
        let mut pages = v.pages.borrow_mut();
        for (at, len) in v.fresh.borrow_mut().drain(..) {
            pages.add(at, len, true);
        }
        if !pages.has_fresh() {
            return;
        }
        let (_, maps) = self.mapping_list();
        let back = pages.take_fresh(&mut self.runs_idle.borrow_mut(), crate::frame::current(), only, &|at, len| under(&maps, at, len));
        drop((pages, maps));
        if back != 0 {
            self.give_tables_again(given, preps);
        }
    }

    /// The commands `preps` take the page tables of now in place of those they were `given`.
    fn give_tables_again(&self, given: Vec<(Rc<NativeHeap<B>>, Rc<Pages<B>>)>, preps: &mut [Prep<B>]) {
        for (heap, old) in given {
            let new = match self.memory_table(&heap).and_then(|t| self.write_pairs(&heap).map(|()| t)) {
                Ok(new) => new,
                Err(e) => {
                    tracing::debug!(error = %e, "the submission keeps the page table it was prepared with");
                    continue;
                }
            };
            if Rc::ptr_eq(&old, &new) {
                continue;
            }
            let [was, now] = [&old, &new].map(|t| self.backend.gpu_address(&t.buf, t.ptr()).to_le_bytes());
            for p in preps.iter_mut() {
                let mut bound = false;
                for b in p.bufs.iter_mut().filter(|b| Rc::ptr_eq(b, &old.buf)) {
                    *b = new.buf.clone();
                    bound = true;
                }
                if bound {
                    for root in std::iter::once(&mut p.root).chain(&mut p.ps_root) {
                        root.0.as_chunks_mut::<8>().0.iter_mut().filter(|a| **a == was).for_each(|a| *a = now);
                    }
                }
            }
        }
    }

    /// Before the runs are followed over `maps`: the pages under views count as used, where that
    /// is due.
    pub(super) fn refresh_viewed_pages(&self, maps: &[Mapping], frame: u64) {
        let Some(v) = &self.viewed else { return };
        let mut idle = self.runs_idle.borrow_mut();
        let mut pages = v.pages.borrow_mut();
        if let Some(only) = v.only()
            && pages.due(&idle, frame)
            && room_for_views(baremetal_metal::wired_room::read().map(|r| r.wired))
        {
            pages.refresh(&mut idle, frame, only, &|at, len| under(maps, at, len));
        }
    }

    /// Once a frame, the next share of the views the heaps hold.
    fn walk_views(&self, v: &Viewed<B>) {
        let (step, last) = v.step.get();
        let frame = crate::frame::current();
        if frame == last {
            return;
        }
        let mut pages = v.pages.borrow_mut();
        for heap in self.heaps.borrow().iter().filter(|h| h.kind == HeapKind::Resource) {
            let share = heap.count * step / PASS..heap.count * (step + 1) / PASS;
            heap.title_views.borrow().for_each_in(share.clone(), |_, &(at, len, _)| pages.add(at, len, false));
            heap.spanned.borrow().for_each_in(share, |_, span| pages.add(span.0.0 as u64, span.0.1 as u64, false));
        }
        if step + 1 == PASS {
            pages.passed();
        }
        v.step.set(((step + 1) % PASS, frame));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::host::mirror_tests::Recording;
    use crate::native::memory::{PoolInfo, PoolObserver};
    use baremetal_backend::backend::ComputeBackend;
    use crate::native::runs_idle::RunsIdle;

    const PAGE: u64 = 1 << 16;
    const AT: u64 = 0x10_0000_0000;

    /// A host whose page tables are over runs that go after 32 frames, as a phone's, with 64 pages
    /// of one pool at [`AT`], and a heap.
    fn host(which: RunsViewed) -> (NativeHost<Recording>, Rc<NativeHeap<Recording>>) {
        crate::frame::FOR_TEST.set(Some(1_000));
        let mut h = NativeHost::new(Recording::default());
        h.regions = Some(RefCell::new(crate::native::regions::Regions::new(0, 600)));
        h.live = Some(Arc::new(crate::native::live::Live::new(64 << 20, true)));
        h.runs_by_mapping = true;
        h.runs_idle = RefCell::new(RunsIdle::new(Some(32)));
        h.viewed = Viewed::new(which);
        h.memory.track_idle_edits();
        let heap = h.heap(HeapKind::Resource, 0x7000_0000, 256).unwrap();
        h.backend.work.set(Some((5, 5)));
        let pool = PoolInfo { id: 1, base: 0x3000_0000, len: 1 << 26, memory_entry: None };
        h.memory.mapped(AT as usize, 64 * PAGE as usize, &pool, 0);
        (h, heap)
    }

    fn prep() -> Prep<Recording> {
        Prep {
            root: RootArgs::default(), ps_root: None, bufs: vec![], vertex: vec![],
            index: None, blit: vec![], indirect: None, count: None, heap: None,
            heap_all_stages: 0, heap_all_writes: false, heap_ranges: (0, 0),
            heap_ranges_complete: true,
        }
    }

    /// Whether the page table a prepared command holds shows page `page` of [`AT`].
    fn shows(h: &NativeHost<Recording>, heap: &NativeHeap<Recording>, p: &Prep<Recording>, page: u64) -> bool {
        let gpu = u64::from_le_bytes(p.root.0[p.root.0.len() - 8..].try_into().unwrap());
        let current = heap.table.borrow();
        let (_, table) = current.as_ref().unwrap();
        assert_eq!(h.backend.gpu_address(&table.buf, table.ptr()), gpu, "the command holds the heap's table of now");
        assert!(p.bufs.iter().any(|b| Rc::ptr_eq(b, &table.buf)), "and keeps it");
        // SAFETY: the table's own words, which nothing writes now.
        let words = unsafe { std::slice::from_raw_parts(table.ptr().cast::<u32>(), table.byte_len() / 4) };
        let at = AT + page * PAGE;
        let block = words[(at >> 28) as usize] as usize;
        block != 0 && words[4096 + block * 8192 + 2 * ((at >> 16) as usize & 0xfff)] != addr::pair_index(heap.count as u32, 0)
    }

    /// One frame's submission of two commands: a view written before the second is prepared, as the
    /// mirror writes it.
    fn submit(h: &NativeHost<Recording>, heap: &Rc<NativeHeap<Recording>>, view: Option<(usize, u64)>) -> [Prep<Recording>; 2] {
        let mut preps = [prep(), prep()];
        h.memory_args(Some(heap), &mut preps[0]).unwrap();
        if let Some((index, page)) = view {
            heap.title_views.borrow_mut().insert(index, (AT + page * PAGE + 16, 256, Some(1)));
        }
        h.memory_args(Some(heap), &mut preps[1]).unwrap();
        h.settle_viewed_pages(&mut preps);
        preps
    }

    /// The runs of pages no lookup marked for more than 32 frames go at the first follow after.
    fn frames_pass(h: &NativeHost<Recording>, n: u64) {
        crate::frame::FOR_TEST.set(Some(crate::frame::current() + n));
        h.runs_idle.borrow_mut().swept(crate::frame::current());
    }

    /// The defect: a page let go for want of lookups, then a new view over it: the picture that
    /// takes the view read zeros. Its commands, also those prepared before the view was seen, are
    /// given a table that shows the page.
    #[test]
    fn a_submission_has_the_pages_of_views_it_brings() {
        let (h, heap) = host(RunsViewed::All);
        let [first, _] = submit(&h, &heap, None);
        assert!(shows(&h, &heap, &first, 5), "just mapped");
        frames_pass(&h, 40);
        let [first, second] = submit(&h, &heap, None);
        assert!(!shows(&h, &heap, &first, 5) && !shows(&h, &heap, &second, 5), "idle: let go");
        frames_pass(&h, 1);
        for p in &submit(&h, &heap, Some((7, 5))) {
            assert!(shows(&h, &heap, p, 5), "the view's page is there before the work is encoded");
            assert!(!shows(&h, &heap, p, 6), "and no other");
        }
        // A heap goes on holding the view: the page stays, unmarked, for as long.
        for _ in 0..20 {
            frames_pass(&h, 10);
            let [p, _] = submit(&h, &heap, None);
            assert!(shows(&h, &heap, &p, 5));
        }
        // The view is written over: the page goes, passes and idle frames later.
        heap.title_views.borrow_mut().remove(&7);
        for _ in 0..3 * PASS {
            frames_pass(&h, 1);
            submit(&h, &heap, None);
        }
        let [p, _] = submit(&h, &heap, None);
        assert!(!shows(&h, &heap, &p, 5));
    }

    #[test]
    fn views_keep_no_pages_where_the_phone_is_short_of_memory() {
        // The most seen before, with the pages at their median and 128 MiB of covered textures.
        assert!(room_for_views(None) && room_for_views(Some((6_143 + 177 + 128) << 20)));
        assert!(!room_for_views(Some(6_601 << 20)));
    }

    /// `off`: as before.
    #[test]
    fn off_leaves_the_page_for_the_marks_to_bring_back() {
        let (h, heap) = host(RunsViewed::Off);
        submit(&h, &heap, None);
        frames_pass(&h, 40);
        let [_, p] = submit(&h, &heap, Some((7, 5)));
        assert!(!shows(&h, &heap, &p, 5));
    }
}
