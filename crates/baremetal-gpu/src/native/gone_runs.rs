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

/// Only the opt-in paced policy uses these limits. Pressure may shorten the
/// interval between productive batches, never the wait for completed GPU work.
const REWRITE_FLOOR: u64 = 64 << 20;
const REWRITE_URGENT: u64 = 256 << 20;
const REWRITE_GAP: std::time::Duration = std::time::Duration::from_millis(500);

#[derive(Default)]
struct Pace {
    last: Option<(std::time::Instant, bool)>,
    after: Option<(usize, usize)>,
}

impl Pace {
    fn due(&self, bytes: u64, now: std::time::Instant) -> bool {
        bytes > REWRITE_FLOOR && self.last.is_none_or(|(at, progress)| {
            (bytes >= REWRITE_URGENT && progress) || now.saturating_duration_since(at) >= REWRITE_GAP
        })
    }

    /// A batch that released nothing must back off even under pressure.
    fn finished(&mut self, now: std::time::Instant, attempts: usize, failed: usize, freed: usize) {
        self.last = Some((now, attempts > failed && freed != 0));
    }

    /// Candidates arrive in (heap ordinal, entry) order. Continue after the
    /// last attempted entry even on failure, then wrap once. Bound both
    /// temporary lists even if a heap has hundreds of thousands of entries.
    fn batch(&mut self, entries: impl Iterator<Item = (usize, usize)>, most: usize) -> Vec<(usize, usize)> {
        if most == 0 { return Vec::new(); }
        let (mut tail, mut head) = (Vec::new(), Vec::new());
        for key in entries {
            if Some(key) > self.after {
                tail.push(key);
                if tail.len() == most {
                    break;
                }
            } else if head.len() < most {
                head.push(key);
            }
        }
        let left = most - tail.len();
        tail.extend(head.into_iter().take(left));
        if let Some(&last) = tail.last() {
            self.after = Some(last);
        }
        // Visit each heap once for the writes and flushes.
        tail.sort_unstable();
        tail
    }
}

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
    /// The last field distinguishes a requeued named buffer from a new
    /// buffer whose entries have not been checked yet.
    waiting: Vec<(u64, Held<Buf>, bool)>,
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
    pace: Option<Pace>,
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
            pace: None,
            rewrite_since: None,
        }
    }

    pub(super) fn configured(self, raw: Option<&std::ffi::OsStr>) -> Self {
        use baremetal_core::switch::{parse, Switch};
        if raw.and_then(|v| v.to_str()).is_some_and(|v| v.trim() == "paced") {
            let mut runs = self.rewriting(true);
            runs.pace = runs.on.then(Pace::default);
            return runs;
        }
        match parse(raw) {
            Switch::On => self.rewriting(true),
            Switch::Off => self.rewriting(false),
            Switch::Unknown => {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| tracing::warn!("BAREMETAL_POOL_RELEASE_REWRITE expects 0, 1 or paced; off"));
                self.rewriting(false)
            }
        }
    }

    /// With `rewrite` (`BAREMETAL_POOL_RELEASE_REWRITE`), and the switch itself on.
    pub fn rewriting(mut self, rewrite: bool) -> Self {
        self.rewrite = rewrite && self.on;
        self.pace = None;
        self
    }

    /// Count the current cohort once, plus previously named buffers waiting
    /// for another work mark. They count for pressure only: only the ready
    /// cohort may be rewritten, after checking its actual heap entries.
    fn retained(&self, named: &[Held<Buf>], bytes: impl Fn(&Buf) -> u64) -> u64 {
        let held = named.iter().map(|h| bytes(&h.buf)).sum::<u64>();
        if self.pace.is_none() {
            return held;
        }
        self.waiting.iter().filter(|w| w.2).fold(held, |n, w| n.saturating_add(bytes(&w.1.buf)))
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
            if self.pace.as_ref().is_some_and(|pace| !pace.due(held, now)) {
                return Rewrite::Later;
            }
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

    /// Whether gone runs' buffers are held for the steps at all.
    pub fn on(&self) -> bool {
        self.on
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
        self.enqueue(gone, false);
        bufs
    }

    /// `held`, whose entries were just unstamped (again), wait for step 2 from the start.
    pub fn wait(&mut self, held: Vec<Held<Buf>>) {
        self.enqueue(held, true);
    }

    fn enqueue(&mut self, held: Vec<Held<Buf>>, named: bool) {
        for h in held {
            self.waiting.push((self.next, h, named));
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
        let free: baremetal_core::fast_hash::FxHashSet<u64> = self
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
        ready.into_iter().map(|(_, h, _)| h).collect()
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
        let idle = self.backend.work_mark().is_some_and(|m| self.backend.work_done(m));
        let rewrite = if wait.is_empty() {
            crate::native::release_views::Rewrite::Later
        } else {
            let held = self.gone_runs.borrow().retained(&wait, |b| self.backend.buffer_len(b));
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
                let mut gone = self.gone_runs.borrow_mut();
                gone.tally.rewrote(mirrored, free.len());
                if let Some(pace) = &mut gone.pace {
                    pace.finished(std::time::Instant::now(), mirrored, wrote_none, free.len());
                }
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
        let heaps = self.gone_heaps();
        let paced = self.gone_runs.borrow().pace.is_some();
        let candidates = |heap: &NativeHeap<B>| {
            let count = heap.count;
            self.backend.entries_naming(&heap.heap, bufs).into_iter().filter(move |&i| i < count)
        };
        let selected = if paced {
            // Only the ordinal is carried across rounds as a scheduling hint.
            // Select against this round's actual entries, even if heaps changed.
            let all = heaps.iter().enumerate().flat_map(|(n, h)| candidates(h).map(move |i| (n, i)));
            self.gone_runs.borrow_mut().pace.as_mut().map(|p| p.batch(all, most))
        } else {
            None
        };
        for (n, heap) in heaps.into_iter().enumerate() {
            let left = most - mirrored;
            if left == 0 {
                break;
            }
            let found: Vec<usize> = match &selected {
                Some(batch) => {
                    let from = batch.partition_point(|&(heap, _)| heap < n);
                    batch[from..].iter().take_while(|&&(heap, _)| heap == n).map(|&(_, i)| i).collect()
                }
                None => candidates(&heap).take(left).collect(),
            };
            let prior = failed;
            for &index in &found {
                self.unstamp(&heap, index);
                // The title's record as it is now; a failure leaves the entry naming the buffer.
                failed += usize::from(!matches!(self.mirror_bound_index(&heap, index), Ok(true)));
            }
            // No new view: keep any unrelated pending changes for the normal
            // bind, rather than forcing an eager heap commit on every retry.
            if paced {
                if failed - prior < found.len() {
                    self.backend.flush_gone_heap(&heap.heap);
                }
            } else if !found.is_empty() {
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
    use super::{GoneRuns, Held, Idle, Pace, REWRITE_BATCH};
    use crate::native::release_views::Rewrite;
    use std::ffi::OsStr;
    use std::time::{Duration, Instant};
    use std::rc::Rc;

    const FRAMES: u64 = Idle::<u64>::FRAMES;
    const GRACE: u64 = Idle::<u64>::GRACE;

    fn paced() -> GoneRuns<u64> {
        GoneRuns::new(true).configured(Some(OsStr::new("paced")))
    }

    #[test]
    fn pacing_is_explicit_and_legacy_modes_keep_their_decisions() {
        let now = Instant::now();
        for (raw, expected) in [
            (None, Rewrite::Later),
            (Some(""), Rewrite::Later),
            (Some("0"), Rewrite::Later),
            (Some(" -00 "), Rewrite::Later),
            (Some("true"), Rewrite::Later),
            (Some("1"), Rewrite::Now),
            (Some(" +02 "), Rewrite::Now),
            (Some("-1"), Rewrite::Now),
        ] {
            let mut runs = GoneRuns::<u64>::new(true).configured(raw.map(OsStr::new));
            assert!(runs.pace.is_none(), "{raw:?}");
            assert_eq!(runs.rewrite(true, 1, now), expected, "{raw:?}");
            assert_eq!(runs.rewrite(false, u64::MAX, now), Rewrite::Later);
        }
        let mut off = GoneRuns::<u64>::new(false).configured(Some(OsStr::new("paced")));
        assert!(off.pace.is_none());
        assert_eq!(off.rewrite(true, u64::MAX, now), Rewrite::Later);
    }

    #[test]
    fn paced_rewrite_uses_strict_floor_and_idle_even_under_pressure() {
        let mut runs = paced();
        let now = Instant::now();
        assert_eq!(runs.rewrite(true, 64 << 20, now), Rewrite::Later);
        assert_eq!(runs.rewrite(true, (64 << 20) + 1, now), Rewrite::Now);
        assert_eq!(runs.rewrite(false, u64::MAX, now), Rewrite::Later);
        assert_eq!(runs.rewrite(false, u64::MAX, now + Duration::from_secs(5)), Rewrite::WaitFirst);
        assert_eq!(runs.rewrite(true, u64::MAX, now + Duration::from_secs(5)), Rewrite::Now);
    }

    #[test]
    fn only_a_productive_batch_can_shorten_the_interval_at_256_mib() {
        let now = Instant::now();
        let early = now + Duration::from_millis(499);
        let next = now + Duration::from_millis(500);
        for (attempts, failed, freed, urgent) in [
            (0, 0, 0, Rewrite::Later),
            (2, 2, 0, Rewrite::Later),
            (2, 0, 0, Rewrite::Later),
            (2, 1, 1, Rewrite::Now),
        ] {
            let mut runs = paced();
            runs.pace.as_mut().unwrap().finished(now, attempts, failed, freed);
            assert_eq!(runs.rewrite(true, (256 << 20) - 1, early), Rewrite::Later);
            assert_eq!(runs.rewrite(true, 256 << 20, early), urgent);
            assert_eq!(runs.rewrite(false, 256 << 20, next), Rewrite::Later);
            assert_eq!(runs.rewrite(true, 65 << 20, next), Rewrite::Now);
        }
    }

    #[test]
    fn split_cohorts_count_once_without_advancing_marks_or_counting_unchecked_runs() {
        let mut runs = paced();
        let at = Instant::now();
        let named = |pool| Held { pool, buf: Rc::new(60 << 20) };
        runs.wait(vec![named(1)]);
        assert!(runs.ready(0, || Some(1), |_| true).is_empty());
        runs.wait(vec![named(2)]);
        runs.hold(3, Rc::new(300 << 20));
        drop(runs.unstamp());
        assert!(runs.ready(1, || Some(1), |_| true).is_empty());
        assert!(runs.ready(FRAMES, || Some(1), |_| false).is_empty());
        let ready = runs.ready(FRAMES, || Some(1), |_| true);
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].pool, 1);
        let held = runs.retained(&ready, |n| *n);
        assert_eq!(held, 120 << 20);
        assert_eq!(runs.rewrite(true, held, at), Rewrite::Now);
        runs.wait(ready);
        assert_eq!(runs.retained(&[], |n| *n), 120 << 20);
        drop(runs.take_pool(1));
        let held = runs.retained(&[], |n| *n);
        assert_eq!(held, 60 << 20);
        assert_eq!(runs.rewrite(true, held, at), Rewrite::Later);
        drop(runs.take_pool(2));
        assert_eq!(runs.retained(&[], |n| *n), 0);
        assert_eq!(runs.take_pool(3).len(), 1);
    }

    #[test]
    fn a_failing_prefix_cannot_starve_later_entries_and_wrap_never_repeats() {
        let mut p = Pace::default();
        let prefix = || (0..REWRITE_BATCH).map(|i| (0, i));
        let tail = || (0..70).map(|i| (1, i));
        assert_eq!(p.batch(prefix().chain(tail()), REWRITE_BATCH), prefix().collect::<Vec<_>>());
        assert!(p.batch(std::iter::empty(), REWRITE_BATCH).is_empty());
        let batch = p.batch(prefix().chain(tail()), REWRITE_BATCH);
        assert_eq!(batch.len(), REWRITE_BATCH);
        assert!(batch.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(&batch[REWRITE_BATCH - 70..], &tail().collect::<Vec<_>>());
        assert_eq!(p.batch(prefix(), 1), [(0, REWRITE_BATCH - 70)]);
        assert_eq!(p.batch(tail(), REWRITE_BATCH), tail().collect::<Vec<_>>());
        assert!(p.batch(prefix(), 0).is_empty());
    }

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
