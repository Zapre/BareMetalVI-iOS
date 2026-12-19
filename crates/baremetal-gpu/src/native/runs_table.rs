//! Page tables over runs made again without a new Metal buffer each time
//! (`BAREMETAL_MEMORY_TABLE_FAST=runs`, `runs-verify`; as before otherwise).
//!
//! **Why.** With views by page (the phone's `BAREMETAL_POOL_PAIRS=pages`), `memory_table_by_page` builds a heap's
//! page table whenever its stamp moves: a mapping changed, or a run was made. Every build went into a fresh shared
//! Metal buffer of about 2 MiB. Ordinary world frames build 2-6 (11-107 ms). The hang runs' frames built about
//! 1,000 each:
//! - 1797645070: `memory_tables=1048`, 8.1 s;
//! - 1797639100: 970, 8.3 s;
//!
//! about 2 GB of new buffers in the frames the system was warning about memory. The fast path off the runs path
//! (`BAREMETAL_MEMORY_TABLE_FAST=1`) already avoided that; the runs path never had it.
//!
//! **What `runs` does with a newly built table's words:**
//! 1. **Kept:** the same length and the same words as the heap's current table. It stays, only its stamp moves,
//!    and no buffer is written. Its readers see what they saw.
//! 2. **Reused:** a retired table buffer takes them, written in place. Only one that:
//!    - no submission holds any more (its last `Rc` is the retired list's);
//!    - was retired in an earlier submission than this one;
//!    - is past the work its last submission committed, which is known only once a later submission has begun:
//!      the commands prepared before the rebuild bound it, but their command buffers are made at submit. So it
//!      gets its work mark at the first look from a later submission, and is reused once that work is done
//!      (gpu-gal's review of 0a0e948b);
//!    - is between the words' size and twice it.
//! 3. **Made:** a new buffer, as before.
//!
//! The table it replaces is retired for reuse: at most [`RETIRED_KEPT`], oldest out.
//!
//! **`runs-verify`** builds a new buffer every time, as before. It retires replaced tables and decides each build as
//! `runs` would, and the line says how often each would have happened. The words a table holds are the same either
//! way, by construction, so the check is that the phone runs as before while the counts say what `runs` saves. It
//! holds up to [`RETIRED_KEPT`] replaced tables longer than before (about 12 MiB).
//!
//! A line every [`SAY_EVERY_S`] seconds while tables are built says what was done or would have been.

use super::*;

/// `BAREMETAL_MEMORY_TABLE_FAST` for page tables over runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Runs {
    /// As before: a new buffer each build.
    Off,
    /// `runs`.
    On,
    /// `runs-verify`.
    Verify,
}

impl Runs {
    /// The switch's value: `runs` or `runs-verify`; any other value (the off-runs path's `1` and `verify` too)
    /// leaves tables over runs as before.
    pub(super) fn of(value: &str) -> Runs {
        match value.trim() {
            "runs" => Runs::On,
            "runs-verify" => Runs::Verify,
            _ => Runs::Off,
        }
    }

    fn now() -> Runs {
        static MODE: std::sync::OnceLock<Runs> = std::sync::OnceLock::new();
        *MODE.get_or_init(|| Runs::of(&baremetal_core::switches::MEMORY_TABLE_FAST.value()))
    }
}

/// A replaced table: the submission it was replaced in, the work mark of its readers once known, the table.
type Retired<B> = (u64, Option<u64>, Rc<Pages<B>>);

/// Replaced tables kept for reuse, at most.
pub(super) const RETIRED_KEPT: usize = 6;
/// Seconds between the lines.
const SAY_EVERY_S: u64 = 10;

/// What became of a build's words (or would have, under `runs-verify`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Placed {
    Kept,
    Reused,
    Made,
}

impl<B: DescriptorBackend> NativeHost<B> {
    /// The page table for `words`, built at `stamp`, for `heap` (by [`Runs`] from the switch).
    pub(super) fn place_runs_table(&self, heap: &NativeHeap<B>, words: &[u32], stamp: u64) -> Result<Rc<Pages<B>>, String> {
        self.place_runs_table_as(Runs::now(), heap, words, stamp).map(|(table, _)| table)
    }

    /// [`Self::place_runs_table`] in `mode`: the table now the heap's, and what `runs` did or would have done.
    pub(super) fn place_runs_table_as(
        &self,
        mode: Runs,
        heap: &NativeHeap<B>,
        words: &[u32],
        stamp: u64,
    ) -> Result<(Rc<Pages<B>>, Placed), String> {
        let need = words.len() * 4;
        let now = self.submissions.get();
        let same_len = self.memory_table_words_len.borrow().get(&heap.start) == Some(&words.len());
        let kept = same_len && heap.table.borrow().as_ref().is_some_and(|(_, t)| t.words_equal(words));
        // A table retired in an earlier submission gets its mark now: every command buffer of the submission that
        // last bound it has been made by the time a later one begins.
        for (at, mark, _) in self.retired_tables.borrow_mut().iter_mut() {
            if *at < now && mark.is_none() {
                *mark = self.backend.work_mark();
            }
        }
        let reusable = |retired: &[Retired<B>]| {
            retired.iter().position(|(at, mark, t)| {
                *at < now
                    && Rc::strong_count(t) == 1
                    && Rc::strong_count(&t.buf) == 1
                    && (need..=need.max(65536).saturating_mul(2)).contains(&t.byte_len())
                    && mark.is_some_and(|m| self.backend.work_done(m))
            })
        };
        let would = if kept {
            Placed::Kept
        } else if reusable(&self.retired_tables.borrow()).is_some() {
            Placed::Reused
        } else {
            Placed::Made
        };
        say(mode, would);
        let table = match (mode, would) {
            (Runs::On, Placed::Kept) => {
                let mut current = heap.table.borrow_mut();
                let (at, table) = current.as_mut().expect("a kept table is the heap's");
                *at = stamp;
                return Ok((table.clone(), Placed::Kept));
            }
            (Runs::On, Placed::Reused) => {
                let mut retired = self.retired_tables.borrow_mut();
                let i = reusable(&retired).expect("found above");
                let table = retired.swap_remove(i).2;
                drop(retired);
                table.write(words);
                table
            }
            _ => {
                let table = Rc::new(Pages::new(&self.backend, need)?);
                table.write(words);
                table
            }
        };
        let replaced = heap.table.borrow_mut().replace((stamp, table.clone()));
        self.memory_table_words_len.borrow_mut().insert(heap.start, words.len());
        // As before (off): the replaced table goes with the last submission that holds it.
        if mode != Runs::Off
            && let Some((_, old)) = replaced
        {
            let mut retired = self.retired_tables.borrow_mut();
            // No mark yet: the work that reads it is only all known in a later submission (above).
            retired.push((now, None, old));
            if retired.len() > RETIRED_KEPT {
                retired.remove(0);
            }
        }
        let placed = if mode == Runs::On { would } else { Placed::Made };
        Ok((table, placed))
    }
}

/// Counts what became of builds (or would have) and says it once every [`SAY_EVERY_S`] seconds; `off` says nothing.
fn say(mode: Runs, would: Placed) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
    static LAST: AtomicU64 = AtomicU64::new(0);
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    if mode == Runs::Off {
        return;
    }
    #[cfg(target_vendor = "apple")]
    if mode == Runs::On {
        crate::native::fast_trace::memory_table_built(would != Placed::Made);
    }
    COUNTS[would as usize].fetch_add(1, Relaxed);
    let secs = START.get_or_init(std::time::Instant::now).elapsed().as_secs();
    let last = LAST.load(Relaxed);
    if secs >= last + SAY_EVERY_S && LAST.compare_exchange(last, secs, Relaxed, Relaxed).is_ok() {
        let [kept, reused, made] = COUNTS.each_ref().map(|c| c.swap(0, Relaxed));
        tracing::info!(
            kept,
            reused,
            made,
            "memory tables over runs ({}): {} builds since the last line: kept {kept} (same words), into a retired buffer {reused}, new buffers {made}",
            if mode == Runs::On { "BAREMETAL_MEMORY_TABLE_FAST=runs" } else { "runs-verify: what runs would have done; all were new buffers" },
            kept + reused + made
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::host::mirror_tests::Recording;
    use baremetal_backend::resources::HeapKind;

    fn host() -> (NativeHost<Recording>, Rc<NativeHeap<Recording>>) {
        let h = NativeHost::new(Recording::default());
        let heap = h.heap(HeapKind::Resource, 0x7000_0000, 64).unwrap();
        // the work submitted so far is all done
        h.backend.work.set(Some((5, 5)));
        (h, heap)
    }

    fn words(seed: u32) -> Vec<u32> {
        (0..4096u32).map(|i| i.wrapping_mul(2_654_435_761) ^ seed).collect()
    }

    /// The next submission begins: what the host's execute does first.
    fn next_submission(h: &NativeHost<Recording>) {
        h.submissions.set(h.submissions.get() + 1);
    }

    /// The same words at a new stamp keep the table. New words go into a retired buffer once a later submission has
    /// begun, no one holds it and the work its submission committed is done. A held one is not taken.
    #[test]
    fn runs_keeps_same_words_and_reuses_a_finished_retired_buffer() {
        let (h, heap) = host();
        let (a, placed) = h.place_runs_table_as(Runs::On, &heap, &words(1), 1).unwrap();
        assert_eq!(placed, Placed::Made);
        let (kept, placed) = h.place_runs_table_as(Runs::On, &heap, &words(1), 2).unwrap();
        assert_eq!(placed, Placed::Kept);
        assert!(Rc::ptr_eq(&a, &kept), "the same table");
        assert_eq!(heap.table.borrow().as_ref().map(|(s, _)| *s), Some(2), "its stamp moved");
        let a_buf = Rc::as_ptr(&a.buf);
        drop((a, kept));
        // new words: a's table is retired in this submission; a new buffer
        let (b, placed) = h.place_runs_table_as(Runs::On, &heap, &words(2), 3).unwrap();
        assert_eq!(placed, Placed::Made);
        assert!(b.words_equal(&words(2)));
        // in the next submission, with the work done, a's buffer takes the next words
        next_submission(&h);
        let (c, placed) = h.place_runs_table_as(Runs::On, &heap, &words(3), 4).unwrap();
        assert_eq!(placed, Placed::Reused);
        assert_eq!(Rc::as_ptr(&c.buf), a_buf, "a's buffer again");
        assert!(c.words_equal(&words(3)));
        // b is retired and still held (as a submission would hold it): not taken
        next_submission(&h);
        let (d, placed) = h.place_runs_table_as(Runs::On, &heap, &words(4), 5).unwrap();
        assert_eq!(placed, Placed::Made, "b is held");
        assert!(!Rc::ptr_eq(&d.buf, &b.buf));
        drop((b, c, d));
        for k in 0..20 {
            next_submission(&h);
            let _ = h.place_runs_table_as(Runs::On, &heap, &words(10 + k), 10 + u64::from(k)).unwrap();
        }
        assert!(h.retired_tables.borrow().len() <= RETIRED_KEPT, "the retired list stays short");
    }

    /// gpu-gal's case (review of 0a0e948b): a table retired during a submission's prep is still read by that
    /// submission's command buffers, which are made after it, at submit. It's not reused in its own submission. In
    /// the next one it waits for the work that submission committed, not for the work done when it was retired.
    #[test]
    fn a_retired_buffer_waits_for_its_submissions_command_buffers() {
        let (h, heap) = host();
        let (a, _) = h.place_runs_table_as(Runs::On, &heap, &words(1), 1).unwrap();
        let a_buf = Rc::as_ptr(&a.buf);
        drop(a);
        // submission N: a is retired while all work so far (to 5) is done
        let (b, _) = h.place_runs_table_as(Runs::On, &heap, &words(2), 2).unwrap();
        drop(b);
        let (c, placed) = h.place_runs_table_as(Runs::On, &heap, &words(3), 3).unwrap();
        assert_eq!(placed, Placed::Made, "never in the submission that retired it");
        drop(c);
        // N commits: its command buffers take the work mark to 9, not done yet
        h.backend.work.set(Some((9, 5)));
        next_submission(&h);
        let (d, placed) = h.place_runs_table_as(Runs::On, &heap, &words(4), 4).unwrap();
        assert_eq!(placed, Placed::Made, "N's command buffers still read it");
        assert_ne!(Rc::as_ptr(&d.buf), a_buf);
        drop(d);
        h.backend.work.set(Some((9, 9)));
        next_submission(&h);
        let (e, placed) = h.place_runs_table_as(Runs::On, &heap, &words(5), 5).unwrap();
        assert_eq!(placed, Placed::Reused, "once N's work is done");
        assert!(e.words_equal(&words(5)));
    }

    /// A backend that gives no work marks never has a retired buffer reused: nothing says its readers are done.
    #[test]
    fn without_work_marks_nothing_is_reused() {
        let (h, heap) = host();
        h.backend.work.set(None);
        for k in 0..4u32 {
            next_submission(&h);
            let (t, placed) = h.place_runs_table_as(Runs::On, &heap, &words(k), u64::from(k)).unwrap();
            assert_eq!(placed, Placed::Made, "{k}");
            drop(t);
        }
    }

    /// A table retired with a mark in this very submission (as the off-runs fast path retires them) is not reused
    /// in it: that submission's command buffers are made after the mark.
    #[test]
    fn a_table_marked_in_this_submission_waits_for_the_next() {
        let (h, heap) = host();
        let (a, _) = h.place_runs_table_as(Runs::On, &heap, &words(1), 1).unwrap();
        drop(a);
        let spare = Rc::new(Pages::new(&h.backend, words(1).len() * 4).unwrap());
        h.retired_tables.borrow_mut().push((h.submissions.get(), Some(5), spare));
        let (b, placed) = h.place_runs_table_as(Runs::On, &heap, &words(2), 2).unwrap();
        assert_eq!(placed, Placed::Made, "not in the submission that marked it");
        drop(b);
        next_submission(&h);
        let (_, placed) = h.place_runs_table_as(Runs::On, &heap, &words(3), 3).unwrap();
        assert_eq!(placed, Placed::Reused, "in the next one, its work done");
    }

    /// Off and verify make a new buffer every time, as before; verify keeps the retired list so its count of what
    /// runs would do is right, and off keeps none.
    #[test]
    fn off_and_verify_make_a_new_buffer_each_time() {
        for mode in [Runs::Off, Runs::Verify] {
            let (h, heap) = host();
            let (a, _) = h.place_runs_table_as(mode, &heap, &words(1), 1).unwrap();
            let (b, placed) = h.place_runs_table_as(mode, &heap, &words(1), 2).unwrap();
            assert_eq!(placed, Placed::Made, "{mode:?}");
            assert!(!Rc::ptr_eq(&a.buf, &b.buf), "{mode:?}: a new buffer");
            assert!(b.words_equal(&words(1)));
            assert_eq!(h.retired_tables.borrow().len(), usize::from(mode == Runs::Verify), "{mode:?}");
        }
    }

    #[test]
    fn the_switch_names_runs_and_runs_verify_only() {
        assert_eq!(Runs::of("runs"), Runs::On);
        assert_eq!(Runs::of(" runs-verify "), Runs::Verify);
        for other in ["", "1", "verify", "off", "run"] {
            assert_eq!(Runs::of(other), Runs::Off, "{other:?}");
        }
    }
}
