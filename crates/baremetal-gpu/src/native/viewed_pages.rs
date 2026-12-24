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

/// The phone's wired memory past which views keep no pages, which then go as any other: 260 MiB
/// under the 6,900 at which our test runs are stopped. It is all of the phone's, so it bounds these
/// pages, the covered textures held (`BAREMETAL_COVERED_HOLD_MIB`) and those that wait beside the ones
/// shown (`textures/swap.rs`) together. The most the phone had before any was 6,292; in two phone
/// traces the pages views keep are 130 to 180 MiB of wired memory (380 at the most), the textures held
/// 128 and 160 in a burst, those that wait 32: 6,630 at that peak, so that the pages are not let go for
/// the textures' sake, and 6,865 with every worst case at once.
const WIRED_MOST: u64 = 6_640 << 20;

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
    /// The marks buffers given to it: one, or another where the table grew meanwhile.
    marks: RefCell<Vec<Rc<Pages<B>>>>,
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
            marks: RefCell::default(),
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

/// A title address of byte `at` of pool `pool`, from the mapping list: the first `marked` says a
/// sweep found marked, else the lowest; `None`: nothing maps it.
fn address_of(maps: &[Mapping], pool: usize, at: u64, marked: &dyn Fn(u64) -> bool) -> Option<u64> {
    let mut all = maps.iter().filter(|m| m.pool == pool && m.offset <= at && at - m.offset < m.len).map(|m| m.at + (at - m.offset));
    let lowest = all.next()?;
    Some(if marked(lowest) { lowest } else { all.find(|&a| marked(a)).unwrap_or(lowest) })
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

    /// Marks buffer `marks` goes to a command of the submission under preparation.
    pub(super) fn marks_given(&self, marks: &Rc<Pages<B>>) {
        if let Some(v) = &self.viewed {
            let mut given = v.marks.borrow_mut();
            if !given.iter().rev().any(|m| Rc::ptr_eq(m, marks)) {
                given.push(marks.clone());
            }
        }
    }

    /// All commands of a submission are prepared (`preps`, the heap entries they reach in `ranges`)
    /// and none is encoded: see the module.
    pub(super) fn settle_viewed_pages(&self, preps: &mut [Prep<B>], ranges: &mut [HeapRange]) {
        let Some(v) = &self.viewed else { return };
        let given = std::mem::take(&mut *v.given.borrow_mut());
        let marks = std::mem::take(&mut *v.marks.borrow_mut());
        let Some(only) = v.only().filter(|_| self.runs_idle.borrow().on()) else { return v.fresh.borrow_mut().clear() };
        let mut pages = v.pages.borrow_mut();
        for (at, len) in v.fresh.borrow_mut().drain(..) {
            pages.add(at, len, true);
        }
        // After them: a view it met first would be one the heaps held before.
        self.walk_views(v, &mut pages);
        if !pages.has_fresh() {
            return;
        }
        let (_, maps) = self.mapping_list();
        let back = pages.take_fresh(&mut self.runs_idle.borrow_mut(), crate::frame::current(), only, &|at, len| under(&maps, at, len));
        drop((pages, maps));
        if back != 0 {
            self.give_tables_again(given, &marks, preps, ranges);
        }
    }

    /// The commands `preps` take the page tables of now in place of those they were `given`. With
    /// them come the heap entries that show the tables' new runs, which the passes must name, and a
    /// marks buffer (they were given `marks`) with room for what the title mapped since: a shader
    /// stores its mark unchecked, at the table's block.
    fn give_tables_again(&self, given: Vec<(Rc<NativeHeap<B>>, Rc<Pages<B>>)>, marks: &[Rc<Pages<B>>], preps: &mut [Prep<B>], ranges: &mut [HeapRange]) {
        for (heap, old) in given {
            let new = self.memory_table(&heap).and_then(|table| {
                self.write_pairs(&heap)?;
                let blocks = crate::native::use_marks::blocks_in(table.byte_len());
                let short = |m: &Rc<Pages<B>>| m.byte_len() < crate::native::use_marks::buffer_bytes(blocks);
                let marks = marks.iter().any(short).then(|| self.marks_for(blocks)).transpose()?;
                Ok((table, marks))
            });
            let (new, room) = match new {
                Ok(new) => new,
                Err(e) => {
                    tracing::debug!(error = %e, "the submission keeps the page table it was prepared with");
                    continue;
                }
            };
            if Rc::ptr_eq(&old, &new) {
                continue;
            }
            let pairs = heap.count + 2 * heap.pairs.get().1;
            for p in preps.iter_mut().filter(|p| p.bufs.iter().any(|b| Rc::ptr_eq(b, &old.buf))) {
                self.take_instead(p, &old, &new);
                for old in marks.iter().filter(|m| room.as_ref().is_some_and(|r| m.byte_len() < r.byte_len())) {
                    self.take_instead(p, old, room.as_ref().expect("checked"));
                }
                for r in ranges[p.heap_ranges.0..p.heap_ranges.1].iter_mut().filter(|r| r.pool_pairs) {
                    r.end = r.end.max(pairs);
                }
            }
        }
    }

    /// Command `p` takes `new` wherever it holds `old`.
    fn take_instead(&self, p: &mut Prep<B>, old: &Pages<B>, new: &Pages<B>) {
        let mut bound = false;
        for b in p.bufs.iter_mut().filter(|b| Rc::ptr_eq(b, &old.buf)) {
            *b = new.buf.clone();
            bound = true;
        }
        if bound {
            let [was, now] = [old, new].map(|t| self.backend.gpu_address(&t.buf, t.ptr()).to_le_bytes());
            for root in std::iter::once(&mut p.root).chain(&mut p.ps_root) {
                root.0.as_chunks_mut::<8>().0.iter_mut().filter(|a| **a == was).for_each(|a| *a = now);
            }
        }
    }

    /// Before the runs are followed over `maps`: the pages under views count as used, where that
    /// is due.
    pub(super) fn refresh_viewed_pages(&self, maps: &[Mapping], frame: u64) {
        self.name_pages_without_runs(maps);
        let Some(v) = &self.viewed else { return };
        let mut idle = self.runs_idle.borrow_mut();
        let mut pages = v.pages.borrow_mut();
        if let Some(only) = v.only()
            && pages.due(&idle, frame)
        {
            if room_for_views(baremetal_metal::wired_room::read().map(|r| r.wired)) {
                pages.refresh(&mut idle, frame, only, &|at, len| under(maps, at, len));
            } else {
                // For the policy's line: the pages under views go as any other now.
                idle.views_had_no_room();
            }
        }
    }

    /// For the idle policy's line (`runs_idle::Holes`): the title address at which a lookup
    /// reached each of the first pages a sweep found marked while idle with no run, and whether a
    /// buffer view the heaps hold lay over it. A pool page may be mapped at several addresses: the
    /// one a sweep found marked in that frame or since (it may have read zeros again) is taken, else the lowest.
    fn name_pages_without_runs(&self, maps: &[Mapping]) {
        let mut idle = self.runs_idle.borrow_mut();
        if !idle.unnamed() {
            return;
        }
        let marks = self.use_marks.try_borrow().ok();
        let views = self.viewed.as_ref().and_then(|v| v.pages.try_borrow().ok());
        idle.name(&|pool, at, frame| {
            let marked = |address: u64| marks.as_ref().is_some_and(|m| m.seen.marked_in(address).is_some_and(|last| last >= frame));
            let address = address_of(maps, pool, at, &marked)?;
            Some((address, views.as_ref().map(|v| v.has(address))))
        });
    }

    /// Once a frame, the next share of the views the heaps hold.
    fn walk_views(&self, v: &Viewed<B>, pages: &mut ViewPages) {
        let (step, last) = v.step.get();
        let frame = crate::frame::current();
        if frame == last {
            return;
        }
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
        h.settle_viewed_pages(&mut preps, &mut []);
        preps
    }

    /// The share of the heap a frame goes through may hold the view the submission brings: it is a
    /// new one all the same. One view in [`PASS`] had its page missing before, for some pictures.
    #[test]
    fn a_view_in_the_share_of_its_frame_is_new_too() {
        for past in 0..PASS as u64 {
            let (h, heap) = host(RunsViewed::All);
            for _ in 0..past {
                submit(&h, &heap, None);
                frames_pass(&h, 1);
            }
            submit(&h, &heap, None);
            frames_pass(&h, 40);
            let share = heap.count * h.viewed.as_ref().unwrap().step.get().0 / PASS;
            for p in &submit(&h, &heap, Some((share, 5))) {
                assert!(shows(&h, &heap, p, 5), "a view at entry {share}, {past} frames on");
            }
        }
    }

    /// While a submission is prepared another thread of the title maps memory in more regions than
    /// the page table had. The table the commands take instead has a block for each; a lookup in the
    /// last of them stored its mark past the marks buffer the commands had, into other memory.
    #[test]
    fn a_table_made_again_comes_with_marks_for_all_its_blocks() {
        let (h, heap) = host(RunsViewed::All);
        submit(&h, &heap, None);
        frames_pass(&h, 40);
        let mut preps = [prep(), prep()];
        for p in &mut preps {
            h.memory_args(Some(&heap), p).unwrap();
            h.use_mark_args(p).unwrap();
        }
        let pool = PoolInfo { id: 2, base: 0x5000_0000, len: 1 << 26, memory_entry: None };
        for region in 1..=80u64 {
            h.memory.mapped((AT + (region << 28)) as usize, PAGE as usize, &pool, (region * PAGE) as usize);
        }
        heap.title_views.borrow_mut().insert(7, (AT + 5 * PAGE + 16, 256, Some(1)));
        h.settle_viewed_pages(&mut preps, &mut []);
        let current = heap.table.borrow();
        let table = &current.as_ref().unwrap().1;
        // SAFETY: the table's own words, which nothing writes now.
        let words = unsafe { std::slice::from_raw_parts(table.ptr().cast::<u32>(), table.byte_len() / 4) };
        let blocks = crate::native::use_marks::regions_of_blocks(words).len();
        assert!(blocks > 80, "the table has the new regions: {blocks}");
        let marks = h.use_marks.borrow().buf.clone().unwrap();
        assert!(marks.byte_len() >= crate::native::use_marks::buffer_bytes(blocks), "a mark for every entry");
        let at = |p: &Pages<Recording>| h.backend.gpu_address(&p.buf, p.ptr()).to_le_bytes();
        for p in &preps {
            assert_eq!(p.root.0.as_chunks::<8>().0, [at(table), at(&marks)], "both by their addresses");
            assert!([&table.buf, &marks.buf].iter().all(|b| p.bufs.iter().any(|a| Rc::ptr_eq(a, b))), "and kept");
        }
    }

    /// A page that comes back while a submission is prepared may take a heap entry past those its
    /// commands had: a pass names the entries its commands say they reach, and work that reads a
    /// buffer no pass named reads nothing until the heap's set is committed next.
    #[test]
    fn the_entries_of_pages_that_come_back_are_named_by_the_commands() {
        let (h, heap) = host(RunsViewed::All);
        submit(&h, &heap, None);
        frames_pass(&h, 40);
        let mut preps = [prep(), prep()];
        let mut ranges = Vec::new();
        for (i, p) in preps.iter_mut().enumerate() {
            h.memory_args(Some(&heap), p).unwrap();
            let end = heap.count + 2 * heap.pairs.get().1;
            ranges.push(HeapRange { start: 3, end: 4, writes: false, fragment: false, pool_pairs: false });
            ranges.push(HeapRange { start: heap.count, end, writes: false, fragment: false, pool_pairs: true });
            p.heap_ranges = (2 * i, 2 * i + 2);
        }
        let before = heap.pairs.get().1;
        for page in [5, 9, 13] {
            heap.title_views.borrow_mut().insert(page as usize, (AT + page * PAGE + 16, 256, Some(1)));
        }
        h.settle_viewed_pages(&mut preps, &mut ranges);
        let now = heap.pairs.get().1;
        assert!(now > before, "the pages took entries of their own: {before} {now}");
        for r in ranges.chunks(2) {
            assert_eq!((r[0].start, r[0].end), (3, 4));
            assert_eq!((r[1].start, r[1].end), (heap.count, heap.count + 2 * now), "every one of them is named");
        }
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

    /// A pool page mapped at several title addresses is named by the one a sweep found marked,
    /// else by the lowest; a page nothing maps has no address.
    #[test]
    fn a_pool_page_is_named_by_the_address_the_lookup_came_at() {
        let map = |at: u64, len: u64, pool: usize, offset: u64| Mapping { at, len, pool, base: 0x3000_0000, pool_len: 1 << 26, offset };
        let maps = [map(0x8_0000_0000, 2 * PAGE, 1, 4 * PAGE), map(AT, 64 * PAGE, 1, 0), map(AT + (1 << 28), PAGE, 2, 5 * PAGE)];
        let none = |_: u64| false;
        assert_eq!(address_of(&maps, 1, 5 * PAGE + 9, &none), Some(0x8_0001_0009), "the lowest");
        assert_eq!(address_of(&maps, 1, 5 * PAGE + 9, &|a| a == AT + 5 * PAGE + 9), Some(AT + 5 * PAGE + 9));
        assert_eq!(address_of(&maps, 1, 5 * PAGE, &|_| true), Some(0x8_0001_0000));
        assert_eq!(address_of(&maps, 1, 6 * PAGE, &none), Some(AT + 6 * PAGE), "past the lower mapping's end");
        assert_eq!(address_of(&maps, 2, 5 * PAGE, &none), Some(AT + (1 << 28)));
        assert_eq!(address_of(&maps, 2, 6 * PAGE, &none), None);
        assert_eq!(address_of(&maps, 3, 0, &none), None);
    }

    /// For the policy's line: pages a sweep finds marked while idle with no run are named at the
    /// next follow, each with the address the lookup came at and whether a view the heaps hold lay
    /// over it.
    #[test]
    fn pages_marked_with_no_run_are_named_at_the_next_follow() {
        let (h, heap) = host(RunsViewed::All);
        // Pool page 5 is mapped a second time, lower.
        const LOW: u64 = 0x8_0000_0000;
        let pool = PoolInfo { id: 1, base: 0x3000_0000, len: 1 << 26, memory_entry: None };
        h.memory.mapped(LOW as usize, PAGE as usize, &pool, 5 * PAGE as usize);
        submit(&h, &heap, Some((7, 25)));
        frames_pass(&h, 40);
        let frame = crate::frame::current();
        {
            let mut idle = h.runs_idle.borrow_mut();
            for page in [5, 25, 40] {
                assert!(idle.marked(1, page * PAGE, false, frame), "page {page}: idle, no run");
            }
            idle.swept(frame);
            assert!(idle.unnamed());
            assert_eq!(idle.named(), [(1, 5, None), (1, 25, None), (1, 40, None)]);
        }
        // The sweep saw the lookup of page 5 at the higher address, and so did the next one, before the follow.
        h.use_marks.borrow_mut().seen.note(AT + 5 * PAGE + 8, None, false, frame);
        h.use_marks.borrow_mut().seen.note(AT + 5 * PAGE + 8, None, false, frame + 1);
        submit(&h, &heap, None);
        let idle = h.runs_idle.borrow();
        assert!(!idle.unnamed());
        assert_eq!(
            idle.named(),
            [(1, 5, Some((AT + 5 * PAGE, Some(false)))), (1, 25, Some((AT + 25 * PAGE, Some(true)))), (1, 40, Some((AT + 40 * PAGE, Some(false))))]
        );
    }

    /// With the views not followed (`off`) the pages are named all the same, and the line says so.
    #[test]
    fn pages_are_named_without_views_too() {
        let (h, heap) = host(RunsViewed::Off);
        submit(&h, &heap, None);
        frames_pass(&h, 40);
        let frame = crate::frame::current();
        assert!(h.runs_idle.borrow_mut().marked(1, 5 * PAGE, false, frame));
        h.runs_idle.borrow_mut().swept(frame);
        submit(&h, &heap, None);
        assert_eq!(h.runs_idle.borrow().named(), [(1, 5, Some((AT + 5 * PAGE, None)))]);
    }

    #[test]
    fn views_keep_no_pages_where_the_phone_is_short_of_memory() {
        // The most seen before, with the pages at their median and 128 MiB of covered textures.
        assert!(room_for_views(None) && room_for_views(Some((6_292 + 177 + 128 + 32) << 20)));
        assert!(!room_for_views(Some(6_641 << 20)));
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
