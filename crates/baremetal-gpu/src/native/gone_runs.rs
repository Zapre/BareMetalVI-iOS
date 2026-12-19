//! `BAREMETAL_POOL_RELEASE_GONE_RUNS`, with views over runs of pages (`POOL_PAIRS=pages`).
//! A run that goes ([`NativeHost::follow_runs`]) leaves the host's map of buffers, but the heap
//! entries the host mirrored over it (raw buffer views, and typed views over them) still name its
//! buffer, and so keep it alive and resident until the title writes their records again: on the
//! phone such buffers piled up to about 0.5 GB of Metal's working set. With the switch the host
//! keeps a handle on each gone run's buffer and lets it go in steps, each at the start of a
//! submission, when nothing is being prepared (a work mark taken then comes after the work of every
//! entry written so far):
//!
//! 1. It waits as the view pair of a gone run waits ([`Idle`]: some frames, then the work submitted
//!    until then).
//! 2. A buffer an entry of the title's still names waits on, round after round, until the title
//!    writes that entry's record again (its mirror then names a run there is now). One no entry
//!    names goes on: what could hand it out again (mirror snapshots, kept resolutions of buffer
//!    views, the args memo) forgets it, and a work mark is taken.
//! 3. Once the work submitted before that mark has finished, and still no entry names it, the handle
//!    goes, and the buffer with the last reference Metal keeps; one an entry came to name meanwhile
//!    waits again.
//!
//! The host writes no entry under work in flight. It gave such entries the null view (a shader that
//! takes an entry at a heap index it computes read zeros), then (e71659d1) mirrored them again over
//! the runs there were: on the phone a pass names the allocations it may reach as it is encoded, and
//! work committed before that rewrite which read the entry then followed a buffer it had not named
//! (a GPU address fault, build 202612162237, right after a round that wrote 1,566 entries). What the
//! title's own entries keep alive stays (`release_views`), unless `BAREMETAL_POOL_RELEASE_REWRITE`
//! is on: then, in a round of step 2 that finds every command buffer made so far finished, the
//! entries that name waiting buffers are mirrored again over the runs there are now, a bounded
//! number a round ([`NativeHost::mirror_named_again`]). A round runs at the start of a submission,
//! on the thread that makes and commits every command buffer, so with all of them finished nothing
//! encoded can read the old entry, and the passes encoded from here on name the new runs.
use super::super::live::Idle;
use super::*;

/// Most entries one round of step 2 mirrors again: the round runs at the start of a submission.
const REWRITE_BATCH: usize = 2048;

/// From this many bytes held for this long with work in flight at every look, a round would wait
/// for the GPU first (`release_views::Rewrite::WaitFirst`; counted, not done yet).
const REWRITE_WAIT: (u64, std::time::Duration) = (512 << 20, std::time::Duration::from_secs(5));

#[cfg(test)]
thread_local! {
    /// What each round of step 2 that had buffers decided: whether no work was in flight, and so.
    pub(super) static REWRITE_LOOKS: RefCell<Vec<(bool, crate::native::release_views::Rewrite)>> = const { RefCell::new(Vec::new()) };
}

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
    /// `BAREMETAL_POOL_RELEASE_REWRITE`: step 2 mirrors again the entries that name waiting
    /// buffers, where no work is in flight.
    rewrite: bool,
    /// Since when a rewrite has found work in flight at every look.
    rewrite_since: Option<std::time::Instant>,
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
            rewrite: false,
            rewrite_since: None,
        }
    }

    /// With `rewrite` (`BAREMETAL_POOL_RELEASE_REWRITE`), and the switch itself on.
    pub fn rewriting(mut self, rewrite: bool) -> Self {
        self.rewrite = rewrite && self.on;
        self
    }

    /// What a round of step 2 with `held` bytes of buffers entries name does about those entries
    /// at `now` (`release_views::rewrite_when`); `idle`: all work made so far finished.
    pub fn rewrite(&mut self, idle: bool, held: u64, now: std::time::Instant) -> crate::native::release_views::Rewrite {
        use crate::native::release_views::{rewrite_when, Rewrite};
        if !self.rewrite {
            return Rewrite::Later;
        }
        let since = *self.rewrite_since.get_or_insert(now);
        let what = rewrite_when(idle, held, now.saturating_duration_since(since), REWRITE_WAIT);
        if what == Rewrite::Now {
            self.rewrite_since = None;
        }
        what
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

impl<B: DescriptorBackend> NativeHost<B> {
    /// The steps of [`GoneRuns`], at the start of a submission (`execute`): nothing to do, and
    /// one look, with the switch off.
    pub(super) fn release_gone_runs(&self) {
        self.release_gone_runs_at(crate::frame::current());
    }

    /// [`Self::release_gone_runs`] in frame `frame`.
    pub(super) fn release_gone_runs_at(&self, frame: u64) {
        #[cfg(target_vendor = "apple")]
        let _timed = baremetal_metal::frame_time::Timer::new(baremetal_metal::frame_time::Metric::GoneRuns);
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
        // Step 3, once more only for a buffer no entry names now: one an entry came to name since
        // step 2 (a path that wrote it there) waits again rather than go under it.
        let done = self
            .gone_runs
            .borrow_mut()
            .finished(frame, |m| self.backend.work_done(m));
        if !done.is_empty() {
            let named = self.named_now(done.iter().map(|h| h.buf.clone()).collect());
            let (go, back) = crate::native::release_views::split_named(done, &named);
            if !back.is_empty() {
                self.gone_runs.borrow_mut().wait(back);
            }
            if !go.is_empty() {
                drop(go);
                self.backend.reclaim_completed();
            }
        }
        // Step 1: to waiting; no entry is touched.
        drop(self.gone_runs.borrow_mut().unstamp());
        // Step 2.
        let ready = self.gone_runs.borrow_mut().ready(
            frame,
            || self.backend.work_mark(),
            |m| self.backend.work_done(m),
        );
        if ready.is_empty() {
            return;
        }
        // Step 2: only a buffer no entry of the title's names goes (`release_views`).
        let named = self.named_now(ready.iter().map(|h| h.buf.clone()).collect());
        let (mut go, mut wait) = crate::native::release_views::split_named(ready, &named);
        // `BAREMETAL_POOL_RELEASE_REWRITE`: with nothing in flight, the entries that name the
        // waiting buffers are mirrored again, and the buffers no entry names after that go on.
        let (mut kept, mut failed) = (0, 0);
        let held: u64 = wait.iter().map(|h| self.backend.buffer_len(&h.buf)).sum();
        let idle = self.backend.work_mark().is_some_and(|m| self.backend.work_done(m));
        let rewrite = if wait.is_empty() {
            crate::native::release_views::Rewrite::Later
        } else {
            self.gone_runs.borrow_mut().rewrite(idle, held, std::time::Instant::now())
        };
        #[cfg(test)]
        REWRITE_LOOKS.with(|l| l.borrow_mut().push((idle, rewrite)));
        match rewrite {
            crate::native::release_views::Rewrite::Now => {
                let named: Vec<Rc<B::Buffer>> = wait.iter().map(|h| h.buf.clone()).collect();
                let (mirrored, wrote_none, runs) = self.mirror_named_again(&named, REWRITE_BATCH);
                (kept, failed) = (runs, wrote_none);
                let named = self.named_now(wait.iter().map(|h| h.buf.clone()).collect());
                let (free, still) = crate::native::release_views::split_named(wait, &named);
                self.gone_runs.borrow_mut().tally.rewrote(mirrored, free.len());
                go.extend(free);
                wait = still;
            }
            crate::native::release_views::Rewrite::WaitFirst => self.gone_runs.borrow_mut().tally.would_wait(),
            crate::native::release_views::Rewrite::Later => {}
        }
        let freed: u64 = go.iter().map(|h| self.backend.buffer_len(&h.buf)).sum();
        let stuck: u64 = wait.iter().map(|h| self.backend.buffer_len(&h.buf)).sum();
        let (buffers, waiting) = (go.len(), wait.len());
        if !wait.is_empty() {
            self.gone_runs.borrow_mut().wait(wait);
        }
        if !go.is_empty() {
            // Nothing hands these out again from here, so no work submitted after the mark names them.
            let gone: Vec<Rc<B::Buffer>> = go.iter().map(|h| h.buf.clone()).collect();
            self.forget_gone(&gone);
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
            tracing::info!(buffers, waiting, "{line} (BAREMETAL_POOL_RELEASE_GONE_RUNS)");
        }
        if let Some(warning) = warning {
            tracing::warn!("{warning} (BAREMETAL_POOL_RELEASE_GONE_RUNS)");
        }
    }

    /// For each of `bufs`, whether an entry of the title's names it now, in any heap that may: one
    /// look at each heap for all of them (`buffers_named_below`). Asked buffer by buffer, a round
    /// looked at every entry once per buffer: on the phone 600 to 1,000 buffers over 824,000
    /// entries, about one round a second; on a PC 800 such looks take 840 ms, one look 0.7 ms
    /// (`dense::tests::named_below_timing`).
    fn named_now(&self, bufs: Vec<Rc<B::Buffer>>) -> Vec<bool> {
        let mut named = vec![false; bufs.len()];
        for heap in self.gone_heaps() {
            let found = self.backend.buffers_named_below(&heap.heap, &bufs, heap.count);
            named.iter_mut().zip(found).for_each(|(n, f)| *n |= f);
        }
        named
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

    /// Mirrors again, over the runs there are now, up to `most` of the title's entries that name
    /// `bufs` (gone runs' buffers): the caller found no work in flight. What could hand the
    /// buffers out again forgets them first, so each view is resolved anew (a run is made for it
    /// where none holds it). Returns the entries mirrored, those whose mirror wrote no view (they
    /// still name the buffer, which then waits on), and the bytes of runs made for them.
    fn mirror_named_again(&self, bufs: &[Rc<B::Buffer>], most: usize) -> (usize, usize, u64) {
        self.forget_gone(bufs);
        let runs_bytes = || self.regions.as_ref().map_or(0, |r| r.borrow().census().bytes);
        let before = runs_bytes();
        let (mut mirrored, mut failed) = (0, 0);
        for heap in self.gone_heaps() {
            let left = most - mirrored;
            if left == 0 {
                break;
            }
            let found: Vec<usize> =
                self.backend.entries_naming(&heap.heap, bufs).into_iter().filter(|&i| i < heap.count).take(left).collect();
            let step = Self::step(heap.kind);
            for &index in &found {
                self.unstamp(&heap, index);
                // The title's record as it is now; a failure leaves the entry naming the buffer.
                failed += usize::from(!matches!(self.mirror(heap.start + index as u64 * step), Ok(true)));
            }
            if !found.is_empty() {
                self.backend.flush_heap(&heap.heap);
            }
            mirrored += found.len();
        }
        (mirrored, failed, runs_bytes().saturating_sub(before))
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
    use super::{GoneRuns, Idle};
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
}
