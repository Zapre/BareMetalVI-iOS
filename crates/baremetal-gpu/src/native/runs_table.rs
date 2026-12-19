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
//! 2. **Reused:** a retired table buffer takes them, written in place. Only one no submission holds any more
//!    (its last `Rc` is the retired list's), whose work has finished (`span_may_go`), and of a size between the
//!    words and twice them.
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
        let reusable = |retired: &[(u64, Option<u64>, Rc<Pages<B>>)]| {
            retired.iter().position(|(at, mark, t)| {
                Rc::strong_count(t) == 1
                    && Rc::strong_count(&t.buf) == 1
                    && (need..=need.max(65536).saturating_mul(2)).contains(&t.byte_len())
                    && span_may_go(*at, *mark, now, |m| self.backend.work_done(m))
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
            retired.push((now, self.backend.work_mark(), old));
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

    /// The same words at a new stamp keep the table; new words go into a retired buffer once no one holds it and its
    /// work is done; a held or unfinished one is not taken.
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
        // new words: a's table is current, so nothing is retired yet: a new buffer; a's goes to the retired list
        let (b, placed) = h.place_runs_table_as(Runs::On, &heap, &words(2), 3).unwrap();
        assert_eq!(placed, Placed::Made);
        assert!(b.words_equal(&words(2)));
        // a's buffer is free and its work done: the next words go into it
        let (c, placed) = h.place_runs_table_as(Runs::On, &heap, &words(3), 4).unwrap();
        assert_eq!(placed, Placed::Reused);
        assert_eq!(Rc::as_ptr(&c.buf), a_buf, "a's buffer again");
        assert!(c.words_equal(&words(3)));
        // b is retired now but still held (as a submission would hold it): not taken
        let (d, placed) = h.place_runs_table_as(Runs::On, &heap, &words(4), 5).unwrap();
        assert_eq!(placed, Placed::Made, "b is held");
        assert!(!Rc::ptr_eq(&d.buf, &b.buf));
        drop((b, c, d));
        for k in 0..20 {
            let _ = h.place_runs_table_as(Runs::On, &heap, &words(10 + k), 10 + u64::from(k)).unwrap();
        }
        assert!(h.retired_tables.borrow().len() <= RETIRED_KEPT, "the retired list stays short");
    }

    /// A table retired while work was in flight is not written until that work is done.
    #[test]
    fn a_retired_buffer_waits_for_the_work_in_flight_when_it_was_retired() {
        let (h, heap) = host();
        h.backend.work.set(Some((9, 5)));
        let (a, _) = h.place_runs_table_as(Runs::On, &heap, &words(1), 1).unwrap();
        let a_buf = Rc::as_ptr(&a.buf);
        drop(a);
        let (b, placed) = h.place_runs_table_as(Runs::On, &heap, &words(2), 2).unwrap();
        assert_eq!(placed, Placed::Made);
        drop(b);
        // a is retired with mark 9; work is done to 5 only
        let (c, placed) = h.place_runs_table_as(Runs::On, &heap, &words(3), 3).unwrap();
        assert_eq!(placed, Placed::Made, "a's work is in flight");
        assert_ne!(Rc::as_ptr(&c.buf), a_buf);
        drop(c);
        h.backend.work.set(Some((9, 9)));
        let (d, placed) = h.place_runs_table_as(Runs::On, &heap, &words(4), 4).unwrap();
        assert_eq!(placed, Placed::Reused, "once that work is done");
        assert!(d.words_equal(&words(4)));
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
