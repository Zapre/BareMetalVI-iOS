//! `BAREMETAL_POOL_RELEASE_GONE_RUNS`, with views over runs of pages (`POOL_PAIRS=pages`).
//! A run that goes ([`NativeHost::follow_runs`]) leaves the host's map of buffers, but the heap
//! entries the host mirrored over it (raw buffer views, and typed views over them) still name its
//! buffer, and so keep it alive and resident until the title writes their records again: on the
//! phone such buffers piled up to about 0.5 GB of Metal's working set. With the switch the host
//! keeps a handle on each gone run's buffer and lets it go in three steps, each at the start of a
//! submission, when nothing is being prepared (a work mark taken then comes after the work of
//! every entry written so far):
//!
//! 1. The entries that name it lose their stamps, and what could hand it out again (mirror
//!    snapshots, kept resolutions of buffer views) forgets it: a draw or dispatch whose table
//!    holds such an entry mirrors it again, over the runs there are now, before it is encoded.
//! 2. It waits as the view pair of a gone run waits ([`Idle`]: some frames, then the work
//!    submitted until then). The entries that still name it were not mirrored since step 1, so no
//!    work since read them through a table: each is mirrored again now, over the runs there are
//!    now (a run is made for its view where none holds it), never given the null view
//!    (`release_views`). An entry stamped again meanwhile (a path that wrote the buffer into it
//!    again) loses its stamp. A buffer an entry still names after that (its mirror failed, or such
//!    a path) waits anew; the others go on to step 3.
//! 3. Once the work submitted before step 2 has finished, the handle goes, and the buffer with
//!    the last reference Metal keeps (a heap holds a removed allocation until the work before its
//!    removal is done). Until then a buffer in the queue's residency set also stays there.
//!
//! The buffers of a pool the title releases meanwhile go with the pool's (`forget_released`).
//! Step 2 once gave such entries the null view, and a shader that takes an entry from the heap at
//! an index it computes, which no table names, read zeros there until something mirrored the entry
//! again: that kept the switch off on the phone. Mirrored again instead, the entry keeps showing the
//! title's buffer over a run of its own, which costs that run's pages (counted, `Tally`).
use super::super::live::Idle;
use super::*;

/// A gone run's buffer, and its pool.
pub(super) struct Held<Buf> {
    pub pool: usize,
    pub buf: Rc<Buf>,
}

/// Buffers whose entries were nulled in frame `frame`, before work mark `mark` (step 3 waits).
struct Nulled<Buf> {
    frame: u64,
    mark: Option<u64>,
    held: Vec<Held<Buf>>,
}

/// The gone runs' buffers the host still holds, by step.
pub(super) struct GoneRuns<Buf> {
    on: bool,
    /// Gone; their entries still have their stamps (step 1 is next).
    gone: Vec<Held<Buf>>,
    /// Unstamped, each with an id of its own for [`Idle`], waiting for step 2.
    waiting: Vec<(u64, Held<Buf>)>,
    next: u64,
    idle: Idle<u64>,
    /// Nulled, oldest first, waiting for step 3.
    nulled: std::collections::VecDeque<Nulled<Buf>>,
    /// What step 2 let go of and what the entries it mirrored again keep.
    pub tally: crate::native::release_views::Tally,
    /// The frame gone runs' view pairs were last looked at from a submission.
    pairs_at: u64,
}

impl<Buf> GoneRuns<Buf> {
    /// `on`: the switch. Off, nothing is held and the steps never run.
    pub fn new(on: bool) -> Self {
        GoneRuns {
            on,
            gone: Vec::new(),
            waiting: Vec::new(),
            next: 0,
            idle: Idle::default(),
            nulled: Default::default(),
            tally: Default::default(),
            pairs_at: u64::MAX,
        }
    }

    /// A run of pool `pool` went, and with it the host's handle `buf` on its buffer: held for
    /// the steps. With the switch off it goes at once, as before.
    pub fn hold(&mut self, pool: usize, buf: Rc<Buf>) {
        if self.on {
            self.gone.push(Held { pool, buf });
        }
    }

    pub fn is_empty(&self) -> bool {
        self.gone.is_empty() && self.waiting.is_empty() && self.nulled.is_empty()
    }

    /// Whether gone runs' view pairs are to be looked at in frame `frame` (once a frame).
    pub fn pairs_due(&mut self, frame: u64) -> bool {
        std::mem::replace(&mut self.pairs_at, frame) != frame
    }

    /// Step 1: the buffers whose entries lose their stamps now. From here they wait for step 2.
    pub fn unstamp(&mut self) -> Vec<Rc<Buf>> {
        let gone = std::mem::take(&mut self.gone);
        let bufs = gone.iter().map(|h| h.buf.clone()).collect();
        self.wait(gone);
        bufs
    }

    /// `held`, whose entries were just unstamped (again), wait for step 2 from the start.
    pub fn wait(&mut self, held: Vec<Held<Buf>>) {
        for h in held {
            self.waiting.push((self.next, h));
            self.next += 1;
        }
    }

    /// Step 2: the buffers whose entries may be nulled now, taken out: they waited in frame
    /// `frame` as a gone run's view pair waits (`mark` and `done` as for [`Idle::step`]).
    pub fn ready(
        &mut self,
        frame: u64,
        mark: impl Fn() -> Option<u64>,
        done: impl Fn(u64) -> bool,
    ) -> Vec<Held<Buf>> {
        if self.waiting.is_empty() {
            return Vec::new();
        }
        let ids: Vec<u64> = self.waiting.iter().map(|w| w.0).collect();
        let free: std::collections::HashSet<u64> = self
            .idle
            .step(&ids, frame, mark, done)
            .into_iter()
            .collect();
        if free.is_empty() {
            return Vec::new();
        }
        let (ready, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.waiting)
            .into_iter()
            .partition(|w| free.contains(&w.0));
        self.waiting = waiting;
        ready.into_iter().map(|(_, h)| h).collect()
    }

    /// Step 2 is done for `held` in frame `frame`: their entries were nulled before work mark
    /// `mark`.
    pub fn nulled(&mut self, held: Vec<Held<Buf>>, frame: u64, mark: Option<u64>) {
        if !held.is_empty() {
            self.nulled.push_back(Nulled { frame, mark, held });
        }
    }

    /// Step 3: the buffers that may go now, taken out: the work before their mark has finished
    /// (`done`), or with no mark [`Idle::GRACE`] frames passed since step 2.
    pub fn finished(&mut self, frame: u64, done: impl Fn(u64) -> bool) -> Vec<Held<Buf>> {
        let mut out = Vec::new();
        // Marks only grow: the oldest goes first.
        while let Some(front) = self.nulled.front() {
            let may = match front.mark {
                Some(mark) => done(mark),
                None => frame >= front.frame + Idle::<u64>::GRACE,
            };
            if !may {
                break;
            }
            out.extend(self.nulled.pop_front().into_iter().flat_map(|n| n.held));
        }
        out
    }

    /// The buffers of pool `pool`, which the title released, at whatever step: they go with the
    /// pool's own, held until the work that may read them has finished.
    pub fn take_pool(&mut self, pool: usize) -> Vec<Rc<Buf>> {
        let of = move |h: &mut Held<Buf>| h.pool == pool;
        let mut out: Vec<Rc<Buf>> = self.gone.extract_if(.., of).map(|h| h.buf).collect();
        out.extend(
            self.waiting
                .extract_if(.., |w| w.1.pool == pool)
                .map(|w| w.1.buf),
        );
        for batch in &mut self.nulled {
            out.extend(batch.held.extract_if(.., of).map(|h| h.buf));
        }
        self.nulled.retain(|n| !n.held.is_empty());
        out
    }
}

/// Of the entries `found` that name buffers step 2 lets go, the title's own (below `count`: the
/// view pairs after them are `free_idle_pairs`'), as those to null (no stamp: not mirrored since
/// step 1) and those stamped again since.
pub(super) fn split_entries(
    found: Vec<usize>,
    count: usize,
    stamped: impl Fn(usize) -> bool,
) -> (Vec<usize>, Vec<usize>) {
    found
        .into_iter()
        .filter(|&i| i < count)
        .partition(|&i| !stamped(i))
}

impl<B: DescriptorBackend> NativeHost<B> {
    /// The steps of [`GoneRuns`], at the start of a submission (`execute`): nothing to do, and
    /// one look, with the switch off.
    pub(super) fn release_gone_runs(&self) {
        let frame = crate::frame::current();
        // Gone runs' view pairs go here too, once a frame, and not only when a page table is made
        // (`free_idle_pairs`): while the title loads no shader looks pages up, no table is made,
        // and the pairs held their runs' buffers through the whole climb, with this switch or
        // without. Nothing is being prepared at the start of a submission, so the mark of the work
        // submitted that a pair waits for covers all work that may name it.
        if self.regions.is_some() && self.gone_runs.borrow_mut().pairs_due(frame) {
            self.free_idle_pairs();
        }
        if self.gone_runs.borrow().is_empty() {
            return;
        }
        // Step 3.
        let done = self
            .gone_runs
            .borrow_mut()
            .finished(frame, |m| self.backend.work_done(m));
        if !done.is_empty() {
            drop(done);
            self.backend.reclaim_completed();
        }
        // Step 1.
        let fresh = self.gone_runs.borrow_mut().unstamp();
        if !fresh.is_empty() {
            self.forget_gone(&fresh);
            for heap in self.gone_heaps() {
                for index in self
                    .backend
                    .entries_naming(&heap.heap, &fresh)
                    .into_iter()
                    .filter(|&i| i < heap.count)
                {
                    self.unstamp(&heap, index);
                }
            }
        }
        // Step 2.
        let ready = self.gone_runs.borrow_mut().ready(
            frame,
            || self.backend.work_mark(),
            |m| self.backend.work_done(m),
        );
        if ready.is_empty() {
            return;
        }
        let bufs: Vec<Rc<B::Buffer>> = ready.iter().map(|h| h.buf.clone()).collect();
        let runs_bytes = || self.regions.as_ref().map_or(0, |r| r.borrow().census().bytes);
        let before = runs_bytes();
        let (mut mirrored, mut again, mut failed) = (0usize, 0usize, 0usize);
        for heap in self.gone_heaps() {
            let found = self.backend.entries_naming(&heap.heap, &bufs);
            let (quiet, stamped) = split_entries(found, heap.count, |i| {
                heap.mirrored.borrow().contains_key(&i)
            });
            let step = Self::step(heap.kind);
            for &index in &quiet {
                self.unstamp(&heap, index);
                // The title's record as it is now, over the runs there are now; a failure leaves
                // the entry naming the buffer, which then waits anew below.
                failed += usize::from(!matches!(self.mirror(heap.start + index as u64 * step), Ok(true)));
            }
            for &index in &stamped {
                self.unstamp(&heap, index);
            }
            if !quiet.is_empty() {
                self.backend.flush_heap(&heap.heap);
            }
            (mirrored, again) = (mirrored + quiet.len(), again + stamped.len());
        }
        let kept = runs_bytes().saturating_sub(before);
        // Only a buffer no entry of the title's names any more goes (`release_views`).
        let heaps = self.gone_heaps();
        let names = |bufs: &[Rc<B::Buffer>]| {
            heaps.iter().any(|heap| self.backend.entries_naming(&heap.heap, bufs).into_iter().any(|i| i < heap.count))
        };
        let (go, wait) = if names(&bufs) {
            crate::native::release_views::split_named(ready, |h| names(std::slice::from_ref(&h.buf)))
        } else {
            (ready, Vec::new())
        };
        let freed: u64 = go.iter().map(|h| self.backend.buffer_len(&h.buf)).sum();
        let stuck: u64 = wait.iter().map(|h| self.backend.buffer_len(&h.buf)).sum();
        let (buffers, waiting) = (go.len(), wait.len());
        if !wait.is_empty() {
            let bufs: Vec<Rc<B::Buffer>> = wait.iter().map(|h| h.buf.clone()).collect();
            self.forget_gone(&bufs);
            self.gone_runs.borrow_mut().wait(wait);
        }
        if !go.is_empty() {
            self.gone_runs.borrow_mut().nulled(go, frame, self.backend.work_mark());
        }
        let (line, warning) = {
            let mut g = self.gone_runs.borrow_mut();
            let now = std::time::Instant::now();
            g.tally.note(freed, kept);
            g.tally.stuck(waiting, stuck, failed);
            super::super::pool_trace_sink::release(g.tally.freed, g.tally.kept);
            #[cfg(target_vendor = "apple")]
            let metal = baremetal_metal::metal::POOL_BUFFERS_FREED.load(std::sync::atomic::Ordering::Relaxed);
            #[cfg(not(target_vendor = "apple"))]
            let metal = 0;
            (g.tally.line(now, metal), g.tally.warning(now))
        };
        if let Some(line) = line {
            tracing::info!(buffers, waiting, mirrored, again, "{line} (BAREMETAL_POOL_RELEASE_GONE_RUNS)");
        }
        if let Some(warning) = warning {
            tracing::warn!("{warning} (BAREMETAL_POOL_RELEASE_GONE_RUNS)");
        }
    }

    /// The resource heaps whose entries may name a run's buffer: the title's, and the host's own
    /// (which has no entries of the title's, only view pairs: nothing to look at there).
    fn gone_heaps(&self) -> Vec<Rc<NativeHeap<B>>> {
        let mut heaps: Vec<Rc<NativeHeap<B>>> = self
            .heaps
            .borrow()
            .iter()
            .filter(|h| h.kind == HeapKind::Resource)
            .cloned()
            .collect();
        heaps.extend(self.contract.borrow().heap.clone());
        heaps.retain(|h| h.count != 0);
        heaps
    }

    /// Entry `index` of `heap` is mirrored again at its next check: its stamp, a put-off attempt
    /// and its table's clean mark go.
    fn unstamp(&self, heap: &NativeHeap<B>, index: usize) {
        heap.mirrored.borrow_mut().remove(&index);
        heap.pending_mirror.borrow_mut().remove(&index);
        self.clean_tables.invalidate(heap.start, index, index + 1);
    }

    /// Nothing hands `bufs` out to an entry or a command again: the mirror snapshots, the kept
    /// resolutions of buffer views, the pools last looked up and the root views' buffers forget
    /// them (each is a cache, made again as it is used).
    fn forget_gone(&self, bufs: &[Rc<B::Buffer>]) {
        self.forget_cached_buffers(bufs);
        let mut gone: Vec<usize> = bufs.iter().map(|b| Rc::as_ptr(b) as usize).collect();
        gone.sort_unstable();
        self.entry_cache
            .borrow_mut()
            .map
            .retain(|_, h| gone.binary_search(&(h.buf.as_ptr() as usize)).is_err());
        *self.last_pool.borrow_mut() = Default::default();
        self.args_memo.borrow_mut().revalidate(u64::MAX, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::{GoneRuns, Idle, split_entries};
    use std::rc::Rc;

    const FRAMES: u64 = Idle::<u64>::FRAMES;
    const GRACE: u64 = Idle::<u64>::GRACE;

    /// Off, a gone run's buffer goes at once, as before the switch, and no step has work.
    #[test]
    fn with_the_switch_off_nothing_is_held() {
        let mut runs = GoneRuns::new(false);
        let buf = Rc::new(7u32);
        runs.hold(1, buf.clone());
        assert!(runs.is_empty());
        assert_eq!(Rc::strong_count(&buf), 1);
        assert!(runs.unstamp().is_empty());
    }

    /// A buffer is unstamped once, then nulled only after it waited its frames and the work
    /// submitted until then finished, then let go only once the work before the nulling did.
    #[test]
    fn a_buffer_goes_through_the_steps_only_as_the_work_before_each_finishes() {
        let finished = std::cell::Cell::new(0u64);
        let mut runs = GoneRuns::new(true);
        let buf = Rc::new(7u32);
        runs.hold(1, buf.clone());
        assert!(!runs.is_empty());
        // Step 1 hands it out once.
        let fresh = runs.unstamp();
        assert_eq!(fresh.len(), 1);
        assert!(Rc::ptr_eq(&fresh[0], &buf));
        assert!(runs.unstamp().is_empty());
        drop(fresh);
        // Step 2: frames first, then the mark (100, taken at frame 10 + FRAMES), then the work.
        let step2 = |runs: &mut GoneRuns<u32>, frame: u64| {
            runs.ready(frame, || Some(100), |m| finished.get() >= m)
        };
        assert!(step2(&mut runs, 10).is_empty());
        assert!(step2(&mut runs, 10 + FRAMES - 1).is_empty());
        assert!(
            step2(&mut runs, 10 + FRAMES).is_empty(),
            "the work before the mark has not finished"
        );
        finished.set(99);
        assert!(step2(&mut runs, 10 + FRAMES + 1).is_empty());
        finished.set(100);
        let ready = step2(&mut runs, 10 + FRAMES + 2);
        assert_eq!(ready.len(), 1);
        assert_eq!((ready[0].pool, Rc::ptr_eq(&ready[0].buf, &buf)), (1, true));
        assert!(step2(&mut runs, 10 + FRAMES + 3).is_empty(), "taken once");
        // Step 3: nulled before mark 200; held until the work before it has finished.
        runs.nulled(ready, 20, Some(200));
        assert!(runs.finished(21, |m| m <= 199).is_empty());
        assert_eq!(Rc::strong_count(&buf), 2);
        let done = runs.finished(22, |m| m <= 200);
        assert_eq!(done.len(), 1);
        drop(done);
        assert_eq!(Rc::strong_count(&buf), 1);
        assert!(runs.is_empty());
    }

    /// Buffers whose entries were stamped again wait anew from step 2's start; batches go in
    /// order; a backend without marks goes by frames.
    #[test]
    fn a_buffer_waiting_anew_restarts_and_without_marks_frames_decide() {
        let mut runs = GoneRuns::new(true);
        let (a, b) = (Rc::new(1u32), Rc::new(2u32));
        runs.hold(1, a.clone());
        runs.hold(2, b.clone());
        assert_eq!(runs.unstamp().len(), 2);
        let none = |runs: &mut GoneRuns<u32>, frame: u64| {
            runs.ready(frame, || None, |_| panic!("no mark to ask about"))
        };
        assert!(none(&mut runs, 0).is_empty());
        assert!(none(&mut runs, FRAMES + GRACE - 1).is_empty());
        let ready = none(&mut runs, FRAMES + GRACE);
        assert_eq!(ready.len(), 2);
        // Stamped again: they wait from the start.
        runs.wait(ready);
        assert!(none(&mut runs, FRAMES + GRACE).is_empty());
        assert!(none(&mut runs, 2 * (FRAMES + GRACE) - 1).is_empty());
        let ready = none(&mut runs, 2 * (FRAMES + GRACE));
        assert_eq!(ready.len(), 2);
        // Step 3 without marks: GRACE frames after the nulling.
        runs.nulled(ready, 50, None);
        assert!(runs.finished(50 + GRACE - 1, |_| unreachable!()).is_empty());
        assert_eq!(runs.finished(50 + GRACE, |_| unreachable!()).len(), 2);
        // With marks, a later batch waits for an earlier one.
        runs.nulled(
            vec![super::Held {
                pool: 1,
                buf: a.clone(),
            }],
            60,
            Some(10),
        );
        runs.nulled(
            vec![super::Held {
                pool: 2,
                buf: b.clone(),
            }],
            61,
            Some(5),
        );
        assert!(runs.finished(62, |m| m <= 5).is_empty());
        assert_eq!(runs.finished(62, |m| m <= 10).len(), 2);
    }

    /// A released pool takes its buffers back at every step; the others stay where they were.
    #[test]
    fn a_released_pool_takes_its_buffers_at_any_step() {
        let mut runs = GoneRuns::new(true);
        let bufs: Vec<Rc<u32>> = (0..6).map(Rc::new).collect();
        // Pool 1 at every step, pool 2 too.
        runs.hold(1, bufs[0].clone());
        runs.hold(2, bufs[1].clone());
        runs.unstamp();
        runs.hold(1, bufs[2].clone());
        runs.hold(2, bufs[3].clone());
        let ready = runs.ready(0, || None, |_| false);
        assert!(ready.is_empty());
        runs.nulled(
            vec![
                super::Held {
                    pool: 1,
                    buf: bufs[4].clone(),
                },
                super::Held {
                    pool: 2,
                    buf: bufs[5].clone(),
                },
            ],
            0,
            Some(1),
        );
        let taken = runs.take_pool(1);
        let mut values: Vec<u32> = taken.iter().map(|b| **b).collect();
        values.sort_unstable();
        assert_eq!(values, [0, 2, 4]);
        drop(taken);
        for i in [0, 2, 4] {
            assert_eq!(
                Rc::strong_count(&bufs[i]),
                1,
                "buffer {i} is the pool's to let go"
            );
        }
        for i in [1, 3, 5] {
            assert_eq!(Rc::strong_count(&bufs[i]), 2, "buffer {i} is still held");
        }
        assert!(runs.take_pool(1).is_empty());
        assert_eq!(
            runs.unstamp().len(),
            1,
            "pool 2's gone buffer is still at step 1"
        );
        assert_eq!(runs.take_pool(2).len(), 3);
        assert!(runs.is_empty());
    }

    /// Step 2 looks at the title's entries only (the view pairs after them are another's) and
    /// nulls only those not stamped again since step 1.
    #[test]
    fn step_two_nulls_the_title_entries_no_mirror_stamped_again() {
        let stamped = |i: usize| i == 7 || i == 40;
        let (quiet, again) = split_entries(vec![3, 7, 9, 31, 32, 40, 1000], 32, stamped);
        assert_eq!(quiet, [3, 9, 31]);
        assert_eq!(again, [7]);
        let (quiet, again) = split_entries(Vec::new(), 32, stamped);
        assert!(quiet.is_empty() && again.is_empty());
        let (quiet, again) = split_entries(vec![0, 1], 0, |_| false);
        assert!(quiet.is_empty() && again.is_empty());
    }
}
