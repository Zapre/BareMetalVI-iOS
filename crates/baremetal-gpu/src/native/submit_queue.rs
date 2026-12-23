//! The queue in front of the submit thread (`BAREMETAL_SUBMIT_THREAD`), the recordings that thread
//! keeps, and which of them are over.
//!
//! D3D12 lets a closed list be executed again without `Reset`, so the submit thread keeps every
//! recording it ran ([`Kept`]) until its list is reset, released, or recorded and submitted anew.
//! A reset used to queue a job of its own to say so: 500 to 880 wake-ups of the submit thread a
//! second on the phone, each to take one entry out of a map. A reset now only notes which
//! recording is over ([`Forgotten`]), and the job the title queues next, whatever it is, takes the
//! notes along ([`Queued`]).
//!
//! **Order.** Every recording handed to the thread has a stamp of its own ([`Stamp`]). A note names
//! the list and the stamp, and removes the recording only while it is the one kept. So it does not
//! matter which job carries a note, or how late: once the list (or another list made at the same
//! address) was submitted anew, a note about the recording before takes nothing away. It cannot
//! come too early either: the title resets a list after it executed it, so the job with the
//! recording was queued before the note was made, and the job that carries the note after it. A
//! signal that goes with the submission before it (`BAREMETAL_SUBMIT_THREAD=fold`) carries notes made
//! after that submission: they are for after it ([`run_with`]).
//!
//! **What waits.** A list is noted once per submission, and every submission takes the notes
//! along, so there are at most as many notes as lists reset since the last job. A title that
//! resets many lists and then queues nothing would keep what they name (textures, heaps) in
//! memory: past [`WAITING`] notes a job of their own takes them.

use baremetal_core::autorelease::drained;
use baremetal_core::fast_hash::HashMap;
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};

/// One recording handed to the submit thread; no two have the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Stamp(NonZeroU64);

impl Stamp {
    pub(super) fn next() -> Stamp {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        // 64 bits do not come around.
        Stamp(NonZeroU64::new(NEXT.fetch_add(1, Ordering::Relaxed)).unwrap_or(NonZeroU64::MAX))
    }
}

/// A list of a submission: its key, the stamp of its recording, and the recording itself, or none
/// for a list executed again, whose recording the thread kept.
pub(super) type Handed<T> = (usize, Stamp, Option<T>);

/// The recordings the submit thread has run, by list.
pub(super) struct Kept<T>(HashMap<usize, (Stamp, T)>);

impl<T> Default for Kept<T> {
    fn default() -> Self {
        Kept(HashMap::default())
    }
}

impl<T> Kept<T> {
    /// Keeps the fresh recordings; gives back the keys in order and the recordings they replaced.
    pub(super) fn store(&mut self, lists: Vec<Handed<T>>) -> (Vec<usize>, Vec<T>) {
        let mut replaced = Vec::new();
        let keys = lists
            .into_iter()
            .map(|(key, stamp, recording)| {
                replaced.extend(
                    recording
                        .and_then(|r| self.0.insert(key, (stamp, r)))
                        .map(|(_, old)| old),
                );
                key
            })
            .collect();
        (keys, replaced)
    }

    pub(super) fn get(&self, key: usize) -> Option<&T> {
        self.0.get(&key).map(|(_, r)| r)
    }

    /// Takes out the recordings `over` names that are still the ones kept.
    pub(super) fn forget(&mut self, over: Vec<(usize, Stamp)>) -> Vec<T> {
        over.into_iter()
            .filter_map(|(key, stamp)| {
                let same = self.0.get(&key).is_some_and(|(kept, _)| *kept == stamp);
                same.then(|| self.0.remove(&key)).flatten().map(|(_, r)| r)
            })
            .collect()
    }
}

/// Notes that wait for the next job before they get one of their own.
pub(super) const WAITING: usize = 64;

/// The recordings that are over since the last job was queued.
#[derive(Default)]
pub(super) struct Forgotten(Mutex<Vec<(usize, Stamp)>>);

impl Forgotten {
    pub(super) const fn new() -> Self {
        Forgotten(Mutex::new(Vec::new()))
    }

    /// The recording `stamp` of `list` is over. `true`: enough notes wait for a job of their own.
    #[must_use]
    pub(super) fn note(&self, list: usize, stamp: Stamp) -> bool {
        let mut over = self.0.lock().unwrap_or_else(|e| e.into_inner());
        over.push((list, stamp));
        over.len() >= WAITING
    }

    /// The notes for the job being queued.
    pub(super) fn take(&self) -> Vec<(usize, Stamp)> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

/// A job and the notes it takes along, which are for before it runs ([`run_with`]).
pub(super) struct Queued<J> {
    pub(super) over: Vec<(usize, Stamp)>,
    pub(super) job: J,
}

/// Runs `queued` and the job `then` it took along ([`Also`]), and gives `forget` the notes of both:
/// those of `queued` first, and those `then` brought once `queued` has run. What they are about was
/// reset after `queued` went into the queue, and may be what it submits.
pub(super) fn run_with<J>(
    queued: Queued<J>,
    then: Option<Queued<J>>,
    mut forget: impl FnMut(Vec<(usize, Stamp)>),
    run: impl FnOnce(J, Option<J>),
) {
    forget(queued.over);
    let (after, then) = then.map(|then| (then.over, then.job)).unzip();
    run(queued.job, then);
    after.into_iter().for_each(forget);
}

/// A bounded queue with one consumer thread, which runs the jobs in the order they were pushed,
/// each in an autorelease pool of its own.
pub(super) struct Fifo<J: Send + 'static> {
    tx: SyncSender<J>,
    /// Jobs pushed and not yet finished.
    depth: Arc<AtomicUsize>,
}

/// What a job may take along ([`Fifo::spawn`]): the job right behind it, if already queued and
/// `accept` takes it; else that job stays next.
pub(super) type Also<'a, J> = &'a mut dyn FnMut(&dyn Fn(&J) -> bool) -> Option<J>;

/// The next job, and whether the thread had to sleep for it (counted by the tests).
fn next_job<J>(rx: &Receiver<J>, slept: &mut dyn FnMut()) -> Option<J> {
    if let Ok(job) = rx.try_recv() {
        return Some(job);
    }
    slept();
    rx.recv().ok()
}

impl<J: Send + 'static> Fifo<J> {
    pub(super) fn spawn(
        name: &str,
        capacity: usize,
        run: impl FnMut(J, Also<'_, J>) + Send + 'static,
    ) -> Option<Self> {
        Self::spawn_counting(name, capacity, run, || {})
    }

    fn spawn_counting(
        name: &str,
        capacity: usize,
        mut run: impl FnMut(J, Also<'_, J>) + Send + 'static,
        mut slept: impl FnMut() + Send + 'static,
    ) -> Option<Self> {
        let (tx, rx) = sync_channel(capacity);
        let depth = Arc::new(AtomicUsize::new(0));
        let queued = depth.clone();
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let mut next = None;
                while let Some(job) = next.take().or_else(|| next_job(&rx, &mut slept)) {
                    let mut taken = 0;
                    drained(|| {
                        run(job, &mut |accept| {
                            next = next.take().or_else(|| rx.try_recv().ok());
                            let take = next.as_ref().is_some_and(accept);
                            taken += usize::from(take);
                            if take { next.take() } else { None }
                        })
                    });
                    queued.fetch_sub(1 + taken, Ordering::AcqRel);
                }
            })
            .ok()?;
        Some(Fifo { tx, depth })
    }

    /// Queues `job` behind the earlier ones, waiting while the queue is full, and says how many
    /// are queued with it; gives it back if the consumer is gone.
    pub(super) fn push(&self, job: J, queued: impl FnOnce(usize)) -> Result<(), J> {
        queued(self.depth.fetch_add(1, Ordering::AcqRel) + 1);
        self.tx.send(job).map_err(|e| {
            self.depth.fetch_sub(1, Ordering::AcqRel);
            e.0
        })
    }

    #[cfg(test)]
    fn depth(&self) -> usize {
        self.depth.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};

    fn settles<J: Send>(q: &Fifo<J>) {
        let started = Instant::now();
        while q.depth() != 0 {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "depth never returned to 0"
            );
            std::thread::yield_now();
        }
    }

    #[test]
    fn the_submit_queue_runs_jobs_in_order_and_counts_them() {
        let (done, finished) = std::sync::mpsc::channel();
        let mut ran = Vec::new();
        let q = Fifo::spawn("test submit", 2, move |n: u32, _| {
            std::thread::sleep(Duration::from_millis(1));
            ran.push(n);
            if n == 19 {
                done.send(std::mem::take(&mut ran)).unwrap();
            }
        })
        .expect("worker thread");
        // More jobs than the bound: pushes wait for room, and nothing is reordered or lost.
        for n in 0..20 {
            q.push(n, |_| ()).expect("consumer alive");
        }
        let ran = finished
            .recv_timeout(Duration::from_secs(10))
            .expect("all jobs ran");
        assert_eq!(ran, (0..20).collect::<Vec<_>>());
        settles(&q);
    }

    /// The thread has no autorelease pool but the one of each job.
    #[cfg(not(target_vendor = "apple"))]
    #[test]
    fn what_a_job_autoreleases_goes_with_it() {
        let object = Arc::new(());
        let theirs = object.clone();
        let (seen, counts) = std::sync::mpsc::channel();
        let q = Fifo::spawn("test submit", 4, move |_: u32, _| {
            seen.send(Arc::strong_count(&theirs)).unwrap();
            baremetal_core::autorelease::autorelease(theirs.clone());
        })
        .expect("worker thread");
        for n in 0..4 {
            q.push(n, |_| ()).expect("consumer alive");
        }
        let counts: Vec<usize> = (0..4).map(|_| counts.recv_timeout(Duration::from_secs(10)).expect("all jobs ran")).collect();
        assert_eq!(counts, [2; 4], "what the jobs before left is still there");
        settles(&q);
        assert_eq!(Arc::strong_count(&object), 2);
    }

    /// A job may take the next one along only if it is queued already and accepted; one it does not
    /// take runs next as usual. Nothing is reordered, run twice or lost, and the depth comes back to 0.
    #[test]
    fn a_job_takes_the_next_along_only_when_it_accepts_it() {
        let (gate, wait) = std::sync::mpsc::channel::<()>();
        let (done, finished) = std::sync::mpsc::channel();
        let mut ran = Vec::new();
        let q = Fifo::spawn("test submit", 4, move |n: u32, also: Also<'_, u32>| {
            if n == 0 {
                wait.recv().unwrap();
            }
            // Even jobs take an odd one right behind them; 3 is never taken.
            let with = if n.is_multiple_of(2) {
                also(&|&m| m == n + 1 && m != 3)
            } else {
                None
            };
            ran.push((n, with));
            if n == 5 || with == Some(5) {
                done.send(std::mem::take(&mut ran)).unwrap();
            }
        })
        .expect("worker thread");
        for n in 0..6 {
            q.push(n, |_| ()).expect("consumer alive");
            if n == 4 {
                gate.send(()).unwrap();
            }
        }
        let ran = finished
            .recv_timeout(Duration::from_secs(10))
            .expect("all jobs ran");
        let order: Vec<u32> = ran
            .iter()
            .flat_map(|&(n, with)| std::iter::once(n).chain(with))
            .collect();
        assert_eq!(order, (0..6).collect::<Vec<_>>(), "{ran:?}");
        assert_eq!(
            ran[..3],
            [(0, Some(1)), (2, None), (3, None)],
            "1 taken along; 3 refused and run next"
        );
        settles(&q);
    }

    #[test]
    fn a_list_executed_again_resubmits_its_kept_recording() {
        let mut kept = Kept::default();
        let (a, b, c) = (Stamp::next(), Stamp::next(), Stamp::next());
        let (keys, replaced) = kept.store(vec![(1, a, Some("draws")), (2, b, Some("more"))]);
        assert_eq!((keys, replaced), (vec![1, 2], vec![]));
        // Executed again: nothing new, the same recording is still there.
        let (keys, replaced) = kept.store(vec![(1, a, None)]);
        assert_eq!((keys, replaced), (vec![1], vec![]));
        assert_eq!(kept.get(1), Some(&"draws"));
        // Recorded anew after a reset: the old recording is given back to be retired.
        let (_, replaced) = kept.store(vec![(1, c, Some("again"))]);
        assert_eq!(replaced, vec!["draws"]);
    }

    /// A note takes away the recording it names and no other: not the list's next one, whether the
    /// note comes before or after it, nor that of another list made at the same address.
    #[test]
    fn a_note_takes_away_only_the_recording_it_names() {
        let mut kept = Kept::default();
        let (old, new) = (Stamp::next(), Stamp::next());
        let _ = kept.store(vec![(1, old, Some("old"))]);
        assert_eq!(
            kept.forget(vec![(1, old)]),
            ["old"],
            "the usual order: reset, then submitted anew"
        );
        assert!(kept.get(1).is_none());
        let _ = kept.store(vec![(1, old, Some("old"))]);
        assert_eq!(kept.store(vec![(1, new, Some("new"))]).1, ["old"]);
        assert!(
            kept.forget(vec![(1, old), (2, new)]).is_empty(),
            "the note came late, and one for no list"
        );
        assert_eq!(
            kept.get(1),
            Some(&"new"),
            "the list can still be executed again"
        );
        assert_eq!(
            kept.forget(vec![(1, new), (1, new)]),
            ["new"],
            "noted twice, taken once"
        );
    }

    #[test]
    fn many_notes_ask_for_a_job_of_their_own() {
        let notes = Forgotten::new();
        let asked: Vec<bool> = (0..WAITING + 2)
            .map(|n| notes.note(n, Stamp::next()))
            .collect();
        assert_eq!(asked.iter().position(|&a| a), Some(WAITING - 1));
        assert_eq!(notes.take().len(), WAITING + 2);
        assert!(notes.take().is_empty() && !notes.note(1, Stamp::next()));
    }

    /// What a title does, on several threads: a list's recording is made, submitted (by its own
    /// thread, or by a frame thread that gets it from several), executed again without a reset now
    /// and then, reset, and freed with another list made at its address. The consumer checks that
    /// each submission runs exactly the recording the title last made of the list, and at the end
    /// that every recording that is over is gone.
    #[test]
    fn many_threads_reset_and_submit_and_every_submission_runs_its_own_recording() {
        const THREADS: usize = 5;
        const LISTS: usize = 6;
        const ROUNDS: u64 = 4000;
        /// A recording that knows what it is and counts itself out.
        struct Recording(u64, Arc<AtomicUsize>);
        impl Drop for Recording {
            fn drop(&mut self) {
                self.1.fetch_sub(1, Ordering::Relaxed);
            }
        }
        /// A submission: the lists, and what the title last recorded into each.
        type Job = (Vec<Handed<Recording>>, Vec<u64>);
        let notes = Arc::new(Forgotten::new());
        let alive = Arc::new(AtomicUsize::new(0));
        let wrong = Arc::new(AtomicUsize::new(0));
        let (bad, ran) = (wrong.clone(), Arc::new(AtomicUsize::new(0)));
        let count = ran.clone();
        let (last, kept_at_end) = std::sync::mpsc::channel();
        let mut kept = Kept::default();
        let q = Fifo::spawn("test submit", 16, move |queued: Queued<Job>, _| {
            drop(kept.forget(queued.over));
            let (lists, want) = queued.job;
            if lists.is_empty() {
                last.send(kept.0.len()).unwrap();
                return;
            }
            let (keys, _replaced) = kept.store(lists);
            for (key, want) in keys.into_iter().zip(want) {
                count.fetch_add(1, Ordering::Relaxed);
                bad.fetch_add(
                    usize::from(kept.get(key).is_none_or(|r| r.0 != want)),
                    Ordering::Relaxed,
                );
            }
        })
        .expect("worker thread");
        std::thread::scope(|scope| {
            for t in 0..THREADS {
                let (q, notes, alive) = (&q, &notes, &alive);
                scope.spawn(move || {
                    let mut seed = 0x9E37_79B9u32.wrapping_mul(t as u32 + 1);
                    let mut next = move |n: u32| {
                        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        (seed >> 9) % n
                    };
                    // Each list: what it holds that was not handed over, and the recording that was.
                    let mut lists: Vec<(Option<Recording>, Option<Stamp>, u64)> =
                        (0..LISTS).map(|_| (None, None, 0)).collect();
                    let submit = |job: Job| {
                        assert!(
                            q.push(
                                Queued {
                                    over: notes.take(),
                                    job
                                },
                                |_| ()
                            )
                            .is_ok()
                        )
                    };
                    for round in 0..ROUNDS {
                        let l = next(LISTS as u32) as usize;
                        let key = t * LISTS + l;
                        // Reset (or released, and another list made at the address), then recorded.
                        if let Some(stamp) = lists[l].1.take()
                            && notes.note(key, stamp)
                        {
                            submit_notes(q, notes);
                        }
                        alive.fetch_add(1, Ordering::Relaxed);
                        let id = (t as u64) << 32 | round;
                        lists[l] = (Some(Recording(id, alive.clone())), None, id);
                        if next(3) == 0 {
                            continue; // reset again before it was ever submitted
                        }
                        let stamp = Stamp::next();
                        let recording = lists[l].0.take();
                        lists[l].1 = Some(stamp);
                        submit((vec![(key, stamp, recording)], vec![id]));
                        // Executed again without a reset, alone or with another list's.
                        if next(4) == 0 {
                            let again: Vec<usize> = (0..LISTS)
                                .filter(|&o| lists[o].1.is_some() && (o == l || next(2) == 0))
                                .collect();
                            submit((
                                again
                                    .iter()
                                    .map(|&o| (t * LISTS + o, lists[o].1.unwrap(), None))
                                    .collect(),
                                again.iter().map(|&o| lists[o].2).collect(),
                            ));
                        }
                    }
                    for (l, list) in lists.iter_mut().enumerate() {
                        if let Some(stamp) = list.1.take()
                            && notes.note(t * LISTS + l, stamp)
                        {
                            submit_notes(q, notes);
                        }
                    }
                });
            }
        });
        /// The notes in a job that does nothing else (no list: the consumer says how many it keeps).
        fn submit_notes(q: &Fifo<Queued<Job>>, notes: &Forgotten) {
            assert!(
                q.push(
                    Queued {
                        over: notes.take(),
                        job: (Vec::new(), Vec::new())
                    },
                    |_| ()
                )
                .is_ok()
            );
        }
        submit_notes(&q, &notes);
        settles(&q);
        assert_eq!(
            wrong.load(Ordering::Relaxed),
            0,
            "a submission ran another recording than its list's"
        );
        assert!(ran.load(Ordering::Relaxed) > THREADS * ROUNDS as usize / 2);
        assert_eq!(
            kept_at_end.try_iter().last(),
            Some(0),
            "recordings that are over are still kept"
        );
        assert_eq!(
            alive.load(Ordering::Relaxed),
            0,
            "every recording was dropped once"
        );
    }

    /// What the submit thread does with a job: `Some` a submission, `None` a signal.
    fn consume(
        kept: &mut Kept<u64>,
        queued: Queued<Option<Vec<Handed<u64>>>>,
        then: Option<Queued<Option<Vec<Handed<u64>>>>>,
    ) -> Vec<Option<u64>> {
        let kept = std::cell::RefCell::new(kept);
        let mut ran = Vec::new();
        run_with(
            queued,
            then,
            |over| drop(kept.borrow_mut().forget(over)),
            |job, then| {
                assert!(then.is_none_or(|signal| signal.is_none()));
                let mut kept = kept.borrow_mut();
                let (keys, _) = kept.store(job.unwrap_or_default());
                ran.extend(keys.into_iter().map(|key| kept.get(key).copied()));
            },
        );
        ran
    }

    /// A signal taken along with a submission (`BAREMETAL_SUBMIT_THREAD=fold`) was queued after it,
    /// and so were the resets it brings the notes of: the submission runs first.
    #[test]
    fn notes_a_job_taken_along_brings_are_for_after_the_submission() {
        let queued = |over: Vec<_>, job| Queued { over, job };
        let (mut kept, stamp) = (Kept::default(), Stamp::next());
        // Executed, reset, signalled: nothing is kept of a list that may never be used again.
        let first = queued(vec![], Some(vec![(1, stamp, Some(7))]));
        let signal = queued(vec![(1, stamp)], None);
        assert_eq!(consume(&mut kept, first, Some(signal)), [Some(7)]);
        assert!(
            kept.get(1).is_none(),
            "a recording that is over is kept for good"
        );
        // Executed, executed again, reset, signalled: the second time runs the recording too.
        let first = queued(vec![], Some(vec![(1, stamp, Some(8))]));
        assert_eq!(consume(&mut kept, first, None), [Some(8)]);
        let again = queued(vec![], Some(vec![(1, stamp, None)]));
        let signal = queued(vec![(1, stamp)], None);
        assert_eq!(
            consume(&mut kept, again, Some(signal)),
            [Some(8)],
            "the list's work is lost"
        );
        assert!(kept.get(1).is_none());
    }

    /// Random calls of a title on several lists, with signals that a submission right before them
    /// takes along or not: each submission runs what its lists last recorded, and nothing that is
    /// over is kept once a job came after.
    #[test]
    fn submissions_that_take_signals_along_run_what_the_title_recorded() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 20) as usize % n
        };
        let (mut folded, mut again) = (0, 0);
        for _ in 0..400 {
            let notes = Forgotten::new();
            let mut jobs = std::collections::VecDeque::new();
            // Of each list: the stamp of the recording handed over, and what it is.
            let mut lists: [(Option<Stamp>, u64); 5] = Default::default();
            for n in 1..120u64 {
                let l = next(lists.len());
                match next(5) {
                    0 | 1 => {
                        let some = Some(n).filter(|_| lists[l].0.is_none());
                        again += usize::from(some.is_none());
                        if some.is_some() {
                            lists[l] = (Some(Stamp::next()), n);
                        }
                        let (stamp, want) = (lists[l].0.unwrap(), lists[l].1);
                        let over = notes.take();
                        let job = Some(vec![(l, stamp, some)]);
                        jobs.push_back((Queued { over, job }, want));
                    }
                    2 => {
                        let over = notes.take();
                        jobs.push_back((Queued { over, job: None }, 0));
                    }
                    _ => {
                        if let Some(stamp) = lists[l].0.take() {
                            let _ = notes.note(l, stamp);
                        }
                    }
                }
            }
            let mut kept = Kept::default();
            while let Some((queued, want)) = jobs.pop_front() {
                let submission = queued.job.is_some();
                let take = submission && jobs.front().is_some_and(|j| j.0.job.is_none());
                // Sometimes the signal is queued too late to be taken along.
                let then = if take && next(4) != 0 {
                    jobs.pop_front()
                } else {
                    None
                };
                folded += usize::from(then.is_some());
                let ran = consume(&mut kept, queued, then.map(|t| t.0));
                assert_eq!(ran, if submission { vec![Some(want)] } else { vec![] });
            }
            assert!(
                consume(
                    &mut kept,
                    Queued {
                        over: notes.take(),
                        job: None
                    },
                    None
                )
                .is_empty()
            );
            let handed = lists.iter().filter(|l| l.0.is_some()).count();
            assert_eq!(
                kept.0.len(),
                handed,
                "recordings that are over are still kept"
            );
        }
        assert!(folded > 1000 && again > 1000, "{folded} {again}");
    }

    /// `--ignored --nocapture`: how often the consumer sleeps and is woken with a job per reset and
    /// with notes, for the title's frame: five recorders that reset, record and hand their lists to
    /// the frame thread, which submits them in turn, each with a queue signal. The submissions are
    /// short, so that the consumer is idle while most of the next frame is recorded.
    #[test]
    #[ignore = "a measurement"]
    fn wake_ups_with_a_job_per_reset_and_with_notes() {
        const FRAMES: usize = 120;
        const RECORDERS: usize = 5;
        const LISTS: usize = 7;
        let spin = |us: u64| {
            let t = Instant::now();
            while t.elapsed() < Duration::from_micros(us) {
                std::hint::spin_loop();
            }
        };
        let run = |notes_only: bool| {
            let slept = Arc::new(AtomicUsize::new(0));
            let (counted, jobs) = (slept.clone(), Arc::new(AtomicUsize::new(0)));
            let count = jobs.clone();
            let q = Fifo::spawn_counting(
                "test submit",
                96,
                move |queued: Queued<u64>, _| {
                    count.fetch_add(1, Ordering::Relaxed);
                    std::hint::black_box(&queued.over);
                    spin(queued.job);
                },
                move || {
                    counted.fetch_add(1, Ordering::Relaxed);
                },
            )
            .expect("worker thread");
            let notes = Forgotten::new();
            let stop = AtomicBool::new(false);
            let (start, end) = (
                std::sync::Barrier::new(RECORDERS + 1),
                std::sync::Barrier::new(RECORDERS + 1),
            );
            let started = Instant::now();
            std::thread::scope(|scope| {
                for _ in 0..RECORDERS {
                    scope.spawn(|| {
                        loop {
                            start.wait();
                            if stop.load(Ordering::Relaxed) {
                                return;
                            }
                            for l in 0..LISTS {
                                if notes_only {
                                    let _ = notes.note(l, Stamp::next());
                                } else {
                                    assert!(
                                        q.push(
                                            Queued {
                                                over: Vec::new(),
                                                job: 2
                                            },
                                            |_| ()
                                        )
                                        .is_ok()
                                    );
                                }
                                spin(700);
                            }
                            end.wait();
                        }
                    });
                }
                for _ in 0..FRAMES {
                    start.wait();
                    end.wait();
                    for _ in 0..17 {
                        for job in [100, 10] {
                            assert!(
                                q.push(
                                    Queued {
                                        over: notes.take(),
                                        job
                                    },
                                    |_| ()
                                )
                                .is_ok()
                            );
                        }
                    }
                }
                stop.store(true, Ordering::Relaxed);
                start.wait();
            });
            settles(&q);
            let per_frame = |n: usize| n as f64 / FRAMES as f64;
            println!(
                "{}: {:.1} jobs and {:.1} sleeps of the submit thread a frame, {:.2} ms a frame",
                if notes_only {
                    "notes taken along"
                } else {
                    "a job per reset "
                },
                per_frame(jobs.load(Ordering::Relaxed)),
                per_frame(slept.load(Ordering::Relaxed)),
                started.elapsed().as_secs_f64() * 1e3 / FRAMES as f64,
            );
        };
        for _ in 0..2 {
            run(false);
            run(true);
        }
    }
}
