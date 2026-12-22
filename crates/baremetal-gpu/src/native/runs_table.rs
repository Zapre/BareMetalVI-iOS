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
//! **Unchanged inputs: no build** (`runs`). A table's words are a function of what it is built from:
//! - the mappings the GPU is shown (`PageView::for_gpu`);
//! - the runs (their generation);
//! - the pairs (their epoch and how many there are);
//! - the heap's size;
//! - whether a lookup into a page no run holds marks it (`BAREMETAL_POOL_RUNS_IDLE`).
//!
//! When all of these are what built the heap's current table, it stays: only its stamp moves, with no walk ([`TableInputs`]).
//! The stamp's other parts reach the words only through these:
//! - the pager views through the view, made again when they change;
//! - the texture-page count through the runs: it leaves pages out of new runs only.
//!
//! So they are not inputs: a count that moves with no runs changed builds no new words.
//!
//! **Only mappings for the CPU changed: no follow either** (`runs`, [`NativeHost::cpu_only_changes_keep`]). In
//! 1797666442 (build 1735) the skip above held for 99.6% of the storms' tables, yet each still cost about 6 ms:
//! - mapping, unmapping or remapping moves the pool table's generation;
//! - each move made the whole mapping list again, the view (every page of every pool through `regions::reachable`),
//!   the follow and the idle pairs' look before the skip could be decided.
//!
//! A phone's trace (1797666484) has thousands of mappings for the CPU only made and taken away every 64 frames.
//! When the change log since the table was last right holds only changes wholly inside ranges the title made for
//! the CPU only (`cpu_kind`), none over a mapping the table's view shows the GPU, and the stamp's other parts (the
//! runs, what is live, the pairs) are as they were, the view would show the GPU the same mappings: the table stays,
//! at the cost of the changes since the last look. Pages are hidden from the GPU this way only while
//! `BAREMETAL_POOL_PAGES_HIDE` hides those for the CPU (its default).
//!
//! The follow such a change skips runs at the next table or the next frame (`run_for`): runs are made for what
//! commands name as they name it, so a run that a mapping for the CPU only would have ended only goes a frame
//! later. `runs-verify` makes the table anyway and counts those whose words then differ.
//!
//! **Within one submission: only the pool table's generation moved** (`runs-submission`, besides all of `runs`). In
//! 1797688272 (build 2329) the early look above refused nearly every storm table, and frames of 22-26 s spent
//! 14-19 s in 2,000-2,700 tables, all inside the timer pump's prep. The title maps and unmaps physical pages on its
//! own threads all the while (`XMemMapPhysicalPages`).
//! - Memory a submitted command uses was mapped before the title submitted it. What the title maps while we prepare
//!   the submission is for later work.
//! - So a table made, kept or found right earlier in the same submission stays while only the pool table's
//!   generation moved: the runs (which the submission's own commands make as they name memory), what is live, the
//!   pairs and `keep_blocks` must be as they were.
//! - Such a table is not proven right at the new generation. Its stamp doesn't move, so every later look comes back
//!   here, and the next submission proves it in full or builds it.
//! - This bounds the storm to a table a submission while mapping history is complete.
//!
//! The 10 s line also says why the early look refused: stamp parts, the change log, a mapping the GPU was shown no
//! longer as it was, or a new mapping the GPU would be shown.
//!
//! **What the GPU is shown, compared** (since 0147's bursts). The early look compares, over each logged change, the
//! mappings the table's view showed the GPU there with those it would show now (`PoolTable::gpu_changes_since`, those
//! the CPU only has left out by the same rule as `page_view`). The same lets a range the title unmapped and mapped
//! again as it was keep the table, besides changes the CPU only has.
//! - In 1797661288's page-table storms, 15 frames of 7.6-24 s held 68% of gameplay. Each frame built 1,000-3,300
//!   tables at about 7 ms, and 99% of the builds were kept as the same words (gpu-gal, 2026-12-19). The stamp moves
//!   for mapping changes the GPU can't see (the title mapping and unmapping CPU-only ranges, or the same pages again).
//! - `runs-verify` builds anyway, and counts the builds whose inputs were unchanged and whose words still differed:
//!   any such build is a bug in this list.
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
        // A `-patch` or `-patch-verify` part is `table_patch`'s; the rest reads as before.
        match crate::native::table_patch::Mode::base(value) {
            "runs" | "runs-submission" => Runs::On,
            "runs-verify" => Runs::Verify,
            _ => Runs::Off,
        }
    }

    fn now() -> Runs {
        static MODE: std::sync::OnceLock<Runs> = std::sync::OnceLock::new();
        *MODE.get_or_init(|| Runs::of(&baremetal_core::switches::MEMORY_TABLE_FAST.value()))
    }

    /// `runs-submission`: tables also stay within a submission (module docs).
    fn by_submission_of(value: &str) -> bool {
        crate::native::table_patch::Mode::base(value) == "runs-submission"
    }

    fn by_submission() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| Runs::by_submission_of(&baremetal_core::switches::MEMORY_TABLE_FAST.value()))
    }
}

/// Why the early look refused, counted for the 10 s line: the stamp's parts, the change log, a mapping the GPU was
/// shown no longer as it was, a new mapping the GPU would be shown.
static REFUSED: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// A replaced table: the submission it was replaced in, the work mark of its readers once known, the table.
pub(super) type Retired<B> = (u64, Option<u64>, Rc<Pages<B>>, Option<crate::native::table_patch::Token>);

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
    /// Not built: the inputs were what built the heap's table (under `runs-verify`, built and checked).
    Unchanged,
    /// Not followed or built: only mappings for the CPU changed (under `runs-verify`, built and checked).
    Early,
    /// Not followed or built: within the submission, only the pool table's generation moved (`runs-submission`).
    Submission,
}

/// A heap's page table over runs, what it was built from, and when it was last known right.
pub(super) struct Built<B: DescriptorBackend> {
    inputs: TableInputs,
    table: std::rc::Weak<Pages<B>>,
    /// The pool table's generation the table's view of the mappings is right at.
    checked: u64,
    /// The stamp's other parts then ([`NativeHost::stamp_parts`]).
    parts: (u64, u64),
    /// `runs-verify`: [`NativeHost::cpu_only_changes_keep`] would have kept the table.
    early: bool,
    /// The submission the table was last made, kept or found right in.
    submission: u64,
}

/// What a heap's page table over runs is built from (module docs): equal inputs build equal words.
pub(super) struct TableInputs {
    view: Rc<PageView>,
    runs: u64,
    /// The pairs' epoch and how many there are: a build makes pairs for new runs without a new epoch.
    pairs: (u64, usize),
    first: usize,
    keep_blocks: bool,
    published: Option<crate::native::table_patch::Token>,
}

impl TableInputs {
    /// The same inputs. The mappings are compared themselves, not a hash of them: a view made again for a new
    /// generation usually holds the same ones.
    fn same(&self, other: &TableInputs) -> bool {
        let mappings = |a: &[Mapping], b: &[Mapping]| {
            a.len() == b.len()
                && a.iter().zip(b).all(|(a, b)| (a.at, a.len, a.pool, a.base, a.pool_len, a.offset) == (b.at, b.len, b.pool, b.base, b.pool_len, b.offset))
        };
        (self.runs, self.pairs, self.first, self.keep_blocks) == (other.runs, other.pairs, other.first, other.keep_blocks)
            && (Rc::ptr_eq(&self.view, &other.view) || mappings(&self.view.for_gpu, &other.view.for_gpu))
    }
}

impl<B: DescriptorBackend> NativeHost<B> {
    /// What `heap`'s page table over `view` would be built from now.
    pub(super) fn table_inputs(&self, heap: &NativeHeap<B>, view: &Rc<PageView>, keep_blocks: bool) -> TableInputs {
        let pairs = &self.contract.borrow().pairs;
        TableInputs {
            view: view.clone(),
            runs: self.regions.as_ref().map_or(0, |r| r.borrow().generation()),
            pairs: (pairs.epoch, pairs.keys.len()),
            first: heap.count,
            keep_blocks,
            published: None,
        }
    }

    /// Whether `inputs` are what built `heap`'s current table.
    fn built_from(&self, heap: &NativeHeap<B>, inputs: &TableInputs) -> bool {
        let current = heap.table.borrow();
        let Some((_, table)) = current.as_ref() else { return false };
        self.memory_table_inputs
            .borrow()
            .get(&heap.start)
            .is_some_and(|b| std::ptr::eq(b.table.as_ptr(), Rc::as_ptr(table)) && b.inputs.same(inputs))
    }

    /// The parts of a table's stamp besides the pool table's generation: the runs' ([`Self::runs_stamp`]) and
    /// what is live.
    fn stamp_parts(&self) -> (u64, u64) {
        (self.runs_stamp(), self.live.as_ref().map_or(0, |l| l.generation()))
    }

    /// The pool table's generation `view` was made for; 0 if it isn't the host's view now.
    fn view_generation(&self, view: &Rc<PageView>) -> u64 {
        self.page_view.borrow().as_ref().filter(|(_, v)| Rc::ptr_eq(v, view)).map_or(0, |((generation, _), _)| *generation)
    }

    /// `heap`'s table, neither followed nor built (module docs), when since it was last right only mappings for the
    /// CPU changed (by [`Runs`] from the switch).
    pub(super) fn cpu_only_changes_keep(&self, heap: &NativeHeap<B>) -> Option<Rc<Pages<B>>> {
        self.cpu_only_changes_keep_as(Runs::now(), Runs::by_submission(), heap, &crate::native::cpu_kind::cpu_only_through)
    }

    /// [`Self::cpu_only_changes_keep`] in `mode`, with `by_submission` (`runs-submission`, module docs) and with
    /// `cpu_only` saying whether a title range `[at, end]` is the CPU's only: only `runs` keeps the table;
    /// `runs-verify` notes that it would have, and [`Self::place_runs_table_as`] checks the words.
    pub(super) fn cpu_only_changes_keep_as(
        &self,
        mode: Runs,
        by_submission: bool,
        heap: &NativeHeap<B>,
        cpu_only: &dyn Fn(u64, u64) -> bool,
    ) -> Option<Rc<Pages<B>>> {
        use std::sync::atomic::Ordering::Relaxed;
        if mode == Runs::Off || self.regions.is_none() || !pages_hidden().0 {
            return None;
        }
        let mut known = self.memory_table_inputs.borrow_mut();
        let built = known.get_mut(&heap.start)?;
        let same_parts = {
            let current = heap.table.borrow();
            let pairs = &self.contract.borrow().pairs;
            current.as_ref().is_some_and(|&(stamp, ref table)| {
                // note_inputs and unchanged_runs_table_as sample parts *after* the
                // follow. If the scanner or pager advanced in between, checking
                // mapping edits alone cannot certify the published table.
                std::ptr::eq(built.table.as_ptr(), Rc::as_ptr(table))
                    && stamp == Self::table_stamp_with(built.checked, built.parts.0, built.parts.1)
            }) && built.parts == self.stamp_parts()
                && built.inputs.pairs == (pairs.epoch, pairs.keys.len())
                && built.inputs.keep_blocks == self.runs_idle.borrow().on()
        };
        // Why not, as the first part that refused: the stamp's parts, the log, a mapping the GPU was shown that is no
        // longer as it was, a mapping the GPU would be shown that the view didn't have.
        let previous = heap.table_visibility.get();
        let mut visibility = previous;
        let changes = if same_parts && built.checked != 0 {
            crate::native::cpu_kind::changes_since(previous).and_then(|(current, ranges)| {
                visibility = current;
                self.memory.gpu_changes_since(built.checked, ranges)
            })
        } else {
            None
        };
        let refused = if !same_parts {
            Some(0)
        } else {
            match &changes {
                None => Some(1),
                Some(snapshot) => {
                    let shown = &built.inputs.view.for_gpu;
                    snapshot.ranges.iter().find_map(|&(at, end)| {
                        // Compare whole mappings, including the backing pool's base and length.
                        // The visibility lookup can take another lock. The snapshot holds none.
                        let first = shown.partition_point(|m| m.at + m.len <= at as u64);
                        let was = shown[first..].iter().take_while(|m| m.at <= end as u64);
                        let now = snapshot.over(at as u64, end as u64).filter(|m| !cpu_only(m.at, m.at));
                        if was.eq(now) {
                            None
                        } else if shown.get(first).is_some_and(|m| m.at <= end as u64) {
                            Some(2)
                        } else {
                            Some(3)
                        }
                    })
                }
            }
        };
        if let Some(why) = refused {
            REFUSED[why].fetch_add(1, Relaxed);
        }
        // A missing history can mean the backing pool was replaced without
        // a mapping edit. Even an in-submission table must be rechecked then.
        // A visibility change between two mapping checks can make a mixed
        // snapshot look valid. Never certify it, even for runs-submission.
        // Publish only a stamp taken before the final check. Logging after it
        // can let other threads advance the pager or the live generation.
        let stamp = changes.as_ref().map(|s| self.table_stamp(s.generation));
        let stable = visibility == crate::native::cpu_kind::revision() && built.parts == self.stamp_parts();
        let in_submission = by_submission && stable && previous == visibility
            && same_parts && changes.is_some() && built.submission == self.submissions.get();
        if mode == Runs::Verify {
            built.early = stable && (refused.is_none() || in_submission);
            return None;
        }
        if !stable || refused.is_some() {
            if !in_submission {
                return None;
            }
            // Not proven right at the new generation: its stamp stays, and each look comes back here.
            drop(known);
            say(mode, Placed::Submission, false);
            return heap.table.borrow().as_ref().map(|(_, table)| table.clone());
        }
        let generation = changes?.generation;
        // Table reuse advances built.checked but skips follow_runs. Keep
        // the idle observer's separate history while it is still available.
        self.runs_idle.borrow_mut().checkpoint(generation, |a, b| self.memory.idle_edits(a, b));
        (built.checked, built.submission) = (generation, self.submissions.get());
        drop(known);
        say(mode, Placed::Early, false);
        let mut current = heap.table.borrow_mut();
        let (at, table) = current.as_mut()?;
        *at = stamp?;
        heap.table_visibility.set(visibility);
        Some(table.clone())
    }

    /// `heap`'s table at `stamp`, unbuilt, when `inputs` are what built it (by [`Runs`] from the switch).
    pub(super) fn unchanged_runs_table(&self, heap: &NativeHeap<B>, inputs: &TableInputs, stamp: u64) -> Option<Rc<Pages<B>>> {
        self.unchanged_runs_table_as(Runs::now(), heap, inputs, stamp)
    }

    /// [`Self::unchanged_runs_table`] in `mode`: only `runs` keeps a table unbuilt; `runs-verify` builds it and
    /// checks the words ([`Self::place_runs_table_as`]).
    pub(super) fn unchanged_runs_table_as(&self, mode: Runs, heap: &NativeHeap<B>, inputs: &TableInputs, stamp: u64) -> Option<Rc<Pages<B>>> {
        if mode != Runs::On || !self.built_from(heap, inputs) {
            return None;
        }
        say(mode, Placed::Unchanged, false);
        // Right at this view's mappings, with the stamp's parts as they are now.
        let checked = self.view_generation(&inputs.view);
        if let Some(b) = self.memory_table_inputs.borrow_mut().get_mut(&heap.start) {
            (b.checked, b.parts, b.submission) = (checked, self.stamp_parts(), self.submissions.get());
        }
        let mut current = heap.table.borrow_mut();
        let (at, table) = current.as_mut()?;
        *at = stamp;
        heap.table_visibility.set(inputs.view.visibility);
        Some(table.clone())
    }

    /// The page table for `words`, built at `stamp` from `inputs`, for `heap` (by [`Runs`] from the switch).
    pub(super) fn place_runs_table(
        &self, heap: &NativeHeap<B>, words: &[u32], stamp: u64,
        inputs: Option<TableInputs>, history: Option<&crate::native::table_patch::History>,
    ) -> Result<Rc<Pages<B>>, String> {
        self.publish_runs_table(Runs::now(), heap, words, stamp, inputs, history).map(|(table, _)| table)
    }

    /// [`Self::place_runs_table`] in `mode`: the table now the heap's, and what `runs` did or would have done.
    pub(super) fn place_runs_table_as(
        &self,
        mode: Runs,
        heap: &NativeHeap<B>,
        words: &[u32],
        stamp: u64,
        inputs: Option<TableInputs>,
    ) -> Result<(Rc<Pages<B>>, Placed), String> {
        self.publish_runs_table(mode, heap, words, stamp, inputs, None)
    }

    fn publish_runs_table(
        &self,
        mode: Runs,
        heap: &NativeHeap<B>,
        words: &[u32],
        stamp: u64,
        mut inputs: Option<TableInputs>,
        history: Option<&crate::native::table_patch::History>,
    ) -> Result<(Rc<Pages<B>>, Placed), String> {
        // Only `runs-verify` builds a table whose inputs are unchanged, or after only mappings for the CPU changed.
        let unchanged = mode == Runs::Verify && inputs.as_ref().is_some_and(|i| self.built_from(heap, i));
        let early = mode == Runs::Verify && self.memory_table_inputs.borrow().get(&heap.start).is_some_and(|b| b.early);
        let need = words.len() * 4;
        let now = self.submissions.get();
        let same_len = self.memory_table_words_len.borrow().get(&heap.start) == Some(&words.len());
        // The token must describe this exact allocation, not a prior heap at
        // the same start or another table with the same capacity.
        let history = history.filter(|_| mode == Runs::On);
        let previous = heap.table.borrow().as_ref().and_then(|(_, t)| {
            self.memory_table_inputs.borrow().get(&heap.start)
                .filter(|b| std::ptr::eq(b.table.as_ptr(), Rc::as_ptr(t)))
                .and_then(|b| b.inputs.published.clone())
        });
        let kept = same_len && heap.table.borrow().as_ref().is_some_and(|(_, t)| {
            let Some(log) = history else { return t.words_equal(words) };
            let mut equal = true;
            log.ranges(previous.as_ref(), words.len(), |r| {
                equal = equal && t.table_range_equal(r.start, &words[r]);
            });
            equal
        });
        if let Some(inputs) = &mut inputs {
            inputs.published = history.map(|h| h.token());
        }
        // A table retired in an earlier submission gets its mark now: every command buffer of the submission that
        // last bound it has been made by the time a later one begins.
        for (at, mark, _, _) in self.retired_tables.borrow_mut().iter_mut() {
            if *at < now && mark.is_none() {
                *mark = self.backend.work_mark();
            }
        }
        let reusable = |retired: &[Retired<B>]| {
            retired.iter().position(|(at, mark, t, _)| {
                *at < now
                    && Rc::strong_count(t) == 1
                    && Rc::strong_count(&t.buf) == 1
                    && (need..=need.max(65536).saturating_mul(2)).contains(&t.byte_len())
                    && mark.is_some_and(|m| self.backend.work_done(m))
            })
        };
        let would = if early {
            Placed::Early
        } else if unchanged {
            Placed::Unchanged
        } else if kept {
            Placed::Kept
        } else if reusable(&self.retired_tables.borrow()).is_some() {
            Placed::Reused
        } else {
            Placed::Made
        };
        // A table the early look would have kept counts as differing only through `unchanged`: the follow it would
        // have skipped may change the runs, and then other words are expected.
        say(mode, would, unchanged && !kept);
        let table = match (mode, would) {
            (Runs::On, Placed::Kept) => {
                let mut current = heap.table.borrow_mut();
                let (at, table) = current.as_mut().expect("a kept table is the heap's");
                *at = stamp;
                let table = table.clone();
                drop(current);
                self.note_inputs(mode, heap, inputs, &table);
                return Ok((table, Placed::Kept));
            }
            (Runs::On, Placed::Reused) => {
                let mut retired = self.retired_tables.borrow_mut();
                let i = reusable(&retired).expect("found above");
                let (_, _, table, published) = retired.swap_remove(i);
                drop(retired);
                if let Some(log) = history {
                    log.ranges(published.as_ref(), words.len(), |r| {
                        table.write_retired_range(r.start, &words[r]);
                    });
                } else {
                    table.write(words);
                }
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
        self.note_inputs(mode, heap, inputs, &table);
        // As before (off): the replaced table goes with the last submission that holds it.
        if mode != Runs::Off
            && let Some((_, old)) = replaced
        {
            let mut retired = self.retired_tables.borrow_mut();
            // No mark yet: the work that reads it is only all known in a later submission (above).
            retired.push((now, None, old, previous));
            if retired.len() > RETIRED_KEPT {
                retired.remove(0);
            }
        }
        let placed = if mode == Runs::On { would } else { Placed::Made };
        Ok((table, placed))
    }

    /// `table` is `heap`'s, built from `inputs`; none known (or `off`, which has no use for them): none kept.
    fn note_inputs(&self, mode: Runs, heap: &NativeHeap<B>, inputs: Option<TableInputs>, table: &Rc<Pages<B>>) {
        if let Some(inputs) = &inputs {
            heap.table_visibility.set(inputs.view.visibility);
        }
        let Some(inputs) = inputs.filter(|_| mode != Runs::Off) else {
            self.memory_table_inputs.borrow_mut().remove(&heap.start);
            return;
        };
        let (checked, parts) = (self.view_generation(&inputs.view), self.stamp_parts());
        let built = Built { inputs, table: Rc::downgrade(table), checked, parts, early: false, submission: self.submissions.get() };
        self.memory_table_inputs.borrow_mut().insert(heap.start, built);
    }
}

/// Builds from unchanged inputs whose words differed, under `runs-verify`, since the process started.
static DIFFERED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Counts what became of builds (or would have) and says it once every [`SAY_EVERY_S`] seconds; `off` says nothing.
/// `differs`: under `runs-verify`, a build from unchanged inputs gave other words than the table has.
fn say(mode: Runs, would: Placed, differs: bool) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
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
    if differs {
        COUNTS[6].fetch_add(1, Relaxed);
        DIFFERED.fetch_add(1, Relaxed);
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!("BAREMETAL_MEMORY_TABLE_FAST=runs-verify: a page table built from unchanged inputs differs from the heap's (first time)"));
    }
    let secs = START.get_or_init(std::time::Instant::now).elapsed().as_secs();
    let last = LAST.load(Relaxed);
    if secs >= last + SAY_EVERY_S && LAST.compare_exchange(last, secs, Relaxed, Relaxed).is_ok() {
        let [kept, reused, made, unchanged, early, submission, differed] = COUNTS.each_ref().map(|c| c.swap(0, Relaxed));
        let [parts, log, gpu, not_cpu] = REFUSED.each_ref().map(|c| c.swap(0, Relaxed));
        tracing::info!(
            kept,
            reused,
            made,
            unchanged,
            early,
            submission,
            differed,
            refused_parts = parts,
            refused_log = log,
            refused_gpu = gpu,
            refused_not_cpu = not_cpu,
            "memory tables over runs ({}): {} since the last line: within the submission {submission} (only the pool table's generation moved), what the GPU is shown as it was {early} (no follow, no build), inputs unchanged {unchanged} (no build; of these, words differed {differed}), kept {kept} (same words), into a retired buffer {reused}, new buffers {made}; the early look refused for stamp parts {parts}, the change log {log}, a mapping the GPU was shown not as it was {gpu}, a new mapping the GPU would be shown {not_cpu}",
            if mode == Runs::On { "BAREMETAL_MEMORY_TABLE_FAST=runs or runs-submission" } else { "runs-verify: what runs would have done; all were built, into new buffers" },
            kept + reused + made + unchanged + early + submission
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


    #[test]
    fn retired_tables_accumulate_edits_from_their_own_publication() {
        use crate::native::{regions::ByPage, table_patch::Patcher};
        let (h, heap) = host();
        let mut patcher = Patcher::default();
        let mut pairs = Pairs::chunked(64 << 20);
        let runs = [(0, 64 << 20)];
        let by = ByPage::new(std::iter::once((1, 64 << 20, &runs[..])));
        let mut maps: Vec<_> = (0..8u64).map(|i| Mapping {
            at: GPU_AT + (i << 28), len: 1 << 16, pool: 1,
            base: 0x3000_0000, pool_len: 64 << 20, offset: i << 16,
        }).collect();
        let mut seen = [0usize; 3];
        let mut held = std::collections::VecDeque::new();
        for n in 0..100u64 {
            next_submission(&h);
            if n == 36 { patcher = Patcher::default(); }
            if n % 7 != 1 {
                maps[(n % 8) as usize].offset = ((n * 31 + 100) % 800) << 16;
            }
            let mut m = maps.clone();
            if (55..65).contains(&n) { m.pop(); }
            let m = Rc::new(m);
            let (words, log) = patcher.build_tracked(&m, &by, &mut pairs, 64, true, false);
            let expected = addr::build_regions_skipping(&m, &mut pairs, 64, true,
                &|p, a| by.find(p, a), &|p, a| by.next_start(p, a));
            assert_eq!(words, expected);
            let v = Rc::new(PageView { visibility: 0, reach: Default::default(), for_gpu: m, paged: Default::default() });
            let (table, placed) = h.publish_runs_table(Runs::On, &heap, words, n,
                Some(h.table_inputs(&heap, &v, true)), (n % 19 != 11).then_some(log)).unwrap();
            assert!(table.words_equal(&expected), "incorrect publication {n}");
            seen[placed as usize] += 1;
            held.push_back((table, expected));
            if held.len() > 4 { held.pop_front(); }
            for (t, bytes) in &held {
                assert!(t.words_equal(bytes), "overwrote held table {n}");
            }
        }
        assert!(seen.into_iter().all(|n| n > 0), "{seen:?}");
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
        let (a, placed) = h.place_runs_table_as(Runs::On, &heap, &words(1), 1, None).unwrap();
        assert_eq!(placed, Placed::Made);
        let (kept, placed) = h.place_runs_table_as(Runs::On, &heap, &words(1), 2, None).unwrap();
        assert_eq!(placed, Placed::Kept);
        assert!(Rc::ptr_eq(&a, &kept), "the same table");
        assert_eq!(heap.table.borrow().as_ref().map(|(s, _)| *s), Some(2), "its stamp moved");
        let a_buf = Rc::as_ptr(&a.buf);
        drop((a, kept));
        // new words: a's table is retired in this submission; a new buffer
        let (b, placed) = h.place_runs_table_as(Runs::On, &heap, &words(2), 3, None).unwrap();
        assert_eq!(placed, Placed::Made);
        assert!(b.words_equal(&words(2)));
        // in the next submission, with the work done, a's buffer takes the next words
        next_submission(&h);
        let (c, placed) = h.place_runs_table_as(Runs::On, &heap, &words(3), 4, None).unwrap();
        assert_eq!(placed, Placed::Reused);
        assert_eq!(Rc::as_ptr(&c.buf), a_buf, "a's buffer again");
        assert!(c.words_equal(&words(3)));
        // b is retired and still held (as a submission would hold it): not taken
        next_submission(&h);
        let (d, placed) = h.place_runs_table_as(Runs::On, &heap, &words(4), 5, None).unwrap();
        assert_eq!(placed, Placed::Made, "b is held");
        assert!(!Rc::ptr_eq(&d.buf, &b.buf));
        drop((b, c, d));
        for k in 0..20 {
            next_submission(&h);
            let _ = h.place_runs_table_as(Runs::On, &heap, &words(10 + k), 10 + u64::from(k), None).unwrap();
        }
        assert!(h.retired_tables.borrow().len() <= RETIRED_KEPT, "the retired list stays short");
    }

    /// gpu-gal's case (review of 0a0e948b): a table retired during a submission's prep is still read by that
    /// submission's command buffers, which are made after it, at submit. It's not reused in its own submission. In
    /// the next one it waits for the work that submission committed, not for the work done when it was retired.
    #[test]
    fn a_retired_buffer_waits_for_its_submissions_command_buffers() {
        let (h, heap) = host();
        let (a, _) = h.place_runs_table_as(Runs::On, &heap, &words(1), 1, None).unwrap();
        let a_buf = Rc::as_ptr(&a.buf);
        drop(a);
        // submission N: a is retired while all work so far (to 5) is done
        let (b, _) = h.place_runs_table_as(Runs::On, &heap, &words(2), 2, None).unwrap();
        drop(b);
        let (c, placed) = h.place_runs_table_as(Runs::On, &heap, &words(3), 3, None).unwrap();
        assert_eq!(placed, Placed::Made, "never in the submission that retired it");
        drop(c);
        // N commits: its command buffers take the work mark to 9, not done yet
        h.backend.work.set(Some((9, 5)));
        next_submission(&h);
        let (d, placed) = h.place_runs_table_as(Runs::On, &heap, &words(4), 4, None).unwrap();
        assert_eq!(placed, Placed::Made, "N's command buffers still read it");
        assert_ne!(Rc::as_ptr(&d.buf), a_buf);
        drop(d);
        h.backend.work.set(Some((9, 9)));
        next_submission(&h);
        let (e, placed) = h.place_runs_table_as(Runs::On, &heap, &words(5), 5, None).unwrap();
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
            let (t, placed) = h.place_runs_table_as(Runs::On, &heap, &words(k), u64::from(k), None).unwrap();
            assert_eq!(placed, Placed::Made, "{k}");
            drop(t);
        }
    }

    /// A table retired with a mark in this very submission (as the off-runs fast path retires them) is not reused
    /// in it: that submission's command buffers are made after the mark.
    #[test]
    fn a_table_marked_in_this_submission_waits_for_the_next() {
        let (h, heap) = host();
        let (a, _) = h.place_runs_table_as(Runs::On, &heap, &words(1), 1, None).unwrap();
        drop(a);
        let spare = Rc::new(Pages::new(&h.backend, words(1).len() * 4).unwrap());
        h.retired_tables.borrow_mut().push((h.submissions.get(), Some(5), spare, None));
        let (b, placed) = h.place_runs_table_as(Runs::On, &heap, &words(2), 2, None).unwrap();
        assert_eq!(placed, Placed::Made, "not in the submission that marked it");
        drop(b);
        next_submission(&h);
        let (_, placed) = h.place_runs_table_as(Runs::On, &heap, &words(3), 3, None).unwrap();
        assert_eq!(placed, Placed::Reused, "in the next one, its work done");
    }

    /// Off and verify make a new buffer every time, as before; verify keeps the retired list so its count of what
    /// runs would do is right, and off keeps none.
    #[test]
    fn off_and_verify_make_a_new_buffer_each_time() {
        for mode in [Runs::Off, Runs::Verify] {
            let (h, heap) = host();
            let (a, _) = h.place_runs_table_as(mode, &heap, &words(1), 1, None).unwrap();
            let (b, placed) = h.place_runs_table_as(mode, &heap, &words(1), 2, None).unwrap();
            assert_eq!(placed, Placed::Made, "{mode:?}");
            assert!(!Rc::ptr_eq(&a.buf, &b.buf), "{mode:?}: a new buffer");
            assert!(b.words_equal(&words(1)));
            assert_eq!(h.retired_tables.borrow().len(), usize::from(mode == Runs::Verify), "{mode:?}");
        }
    }

    fn mapping(offset: u64) -> Mapping {
        Mapping { at: 0x10_0000_0000, len: 1 << 20, pool: 3, base: 0x3000_0000, pool_len: 1 << 24, offset }
    }

    fn view(offset: u64) -> Rc<PageView> {
        Rc::new(PageView { visibility: crate::native::cpu_kind::revision(), reach: Default::default(), for_gpu: Rc::new(vec![mapping(0), mapping(offset)]), paged: Default::default() })
    }

    /// Under `runs`, inputs that built the heap's table give it back unbuilt at the new stamp, also from a view made
    /// again with the same mappings. A changed mapping, more pairs, a pair slot reused or the other `keep_blocks` build
    /// again, as does a heap whose table another path replaced. `off` and `runs-verify` never skip.
    #[test]
    fn unchanged_inputs_keep_the_table_unbuilt() {
        let (h, heap) = host();
        let v = view(1 << 20);
        let built = h.table_inputs(&heap, &v, false);
        let (a, _) = h.place_runs_table_as(Runs::On, &heap, &words(1), 1, Some(built)).unwrap();
        let now = |view: &Rc<PageView>, keep_blocks: bool| h.table_inputs(&heap, view, keep_blocks);
        let kept = h.unchanged_runs_table_as(Runs::On, &heap, &now(&v, false), 2).expect("unchanged");
        assert!(Rc::ptr_eq(&a, &kept));
        assert_eq!(heap.table.borrow().as_ref().map(|(s, _)| *s), Some(2), "its stamp moved");
        assert!(h.unchanged_runs_table_as(Runs::On, &heap, &now(&view(1 << 20), false), 3).is_some(), "the same mappings in a new view");
        for mode in [Runs::Off, Runs::Verify] {
            assert!(h.unchanged_runs_table_as(mode, &heap, &now(&v, false), 4).is_none(), "{mode:?} builds");
        }
        assert!(h.unchanged_runs_table_as(Runs::On, &heap, &now(&view(2 << 20), false), 5).is_none(), "a mapping moved");
        assert!(h.unchanged_runs_table_as(Runs::On, &heap, &now(&v, true), 6).is_none(), "keep_blocks");
        let key = |chunk| addr::PairKey { pool: 9, base: 0, len: 1 << 30, chunk };
        h.contract.borrow_mut().pairs.pair(key(1)).unwrap();
        assert!(h.unchanged_runs_table_as(Runs::On, &heap, &now(&v, false), 7).is_none(), "a pair more");
        // the build at these inputs takes the table again (same words), and the next look finds it unchanged
        let (_, placed) = h.place_runs_table_as(Runs::On, &heap, &words(1), 8, Some(now(&v, false))).unwrap();
        assert_eq!(placed, Placed::Kept);
        assert!(h.unchanged_runs_table_as(Runs::On, &heap, &now(&v, false), 9).is_some());
        let mut runs = h.table_inputs(&heap, &v, false);
        runs.runs += 1;
        assert!(!runs.same(&now(&v, false)), "the runs changed");
        // another path's table
        let other = Rc::new(Pages::new(&h.backend, 64).unwrap());
        heap.table.borrow_mut().replace((10, other));
        assert!(h.unchanged_runs_table_as(Runs::On, &heap, &now(&v, false), 11).is_none(), "not the table they built");
    }

    /// `runs-verify` builds a table whose inputs are unchanged and counts it when the words differ (a bug in the
    /// inputs' list); the same words count nothing.
    #[test]
    fn verify_counts_unchanged_inputs_that_build_other_words() {
        use std::sync::atomic::Ordering::Relaxed;
        let (h, heap) = host();
        let v = view(1 << 20);
        let inputs = || Some(h.table_inputs(&heap, &v, false));
        h.place_runs_table_as(Runs::Verify, &heap, &words(1), 1, inputs()).unwrap();
        let before = DIFFERED.load(Relaxed);
        let (_, placed) = h.place_runs_table_as(Runs::Verify, &heap, &words(1), 2, inputs()).unwrap();
        assert_eq!((placed, DIFFERED.load(Relaxed)), (Placed::Made, before), "built, the same words");
        let (t, _) = h.place_runs_table_as(Runs::Verify, &heap, &words(2), 3, inputs()).unwrap();
        assert_eq!(DIFFERED.load(Relaxed), before + 1, "other words from unchanged inputs");
        assert!(t.words_equal(&words(2)), "the heap gets what was built");
    }

    use crate::native::memory::{PoolInfo, PoolObserver};

    /// A host whose page tables are over runs, as a phone's (`BAREMETAL_POOL_PAIRS=pages`), made without the switches
    /// (which would reserve pairs for every heap the other tests make).
    fn by_page_host() -> (NativeHost<Recording>, Rc<NativeHeap<Recording>>) {
        let mut h = NativeHost::new(Recording::default());
        h.regions = Some(RefCell::new(crate::native::regions::Regions::new(0, 600)));
        let heap = h.heap(HeapKind::Resource, 0x7000_0000, 64).unwrap();
        h.backend.work.set(Some((5, 5)));
        (h, heap)
    }

    const GPU_AT: u64 = 0x10_0000_0000;
    const CPU_AT: u64 = 0x20_0000_0000;

    fn pool(id: usize) -> PoolInfo {
        PoolInfo { id, base: 0x3000_0000 * id, len: 1 << 26, memory_entry: None }
    }

    /// `h`'s view now, as `page_view` makes it for the pool table's generation: the mappings the GPU is shown are
    /// those not in [`CPU_AT`]'s range.
    fn view_now(h: &NativeHost<Recording>) -> Rc<PageView> {
        let (generation, maps) = h.mapping_list();
        let for_gpu = maps.iter().copied().filter(|m| m.at < CPU_AT).collect();
        let view = Rc::new(PageView { visibility: crate::native::cpu_kind::revision(), reach: Default::default(), for_gpu: Rc::new(for_gpu), paged: Default::default() });
        *h.page_view.borrow_mut() = Some(((generation, 0), view.clone()));
        view
    }

    /// The table built at the view now, as `memory_table_by_page` places it.
    fn build(h: &NativeHost<Recording>, heap: &NativeHeap<Recording>, mode: Runs, words: &[u32]) -> Rc<Pages<Recording>> {
        let view = view_now(h);
        let stamp = h.table_stamp(h.memory.generation());
        h.place_runs_table_as(mode, heap, words, stamp, Some(h.table_inputs(heap, &view, false))).unwrap().0
    }

    /// The title's ranges for the CPU only, in these tests: from [`CPU_AT`] on, 1 GiB.
    fn cpu_only(at: u64, end: u64) -> bool {
        at >= CPU_AT && end < CPU_AT + (1 << 30)
    }

    /// Under `runs`, after mappings only for the CPU changed (made, taken away, made over), the table stays at the
    /// pool table's new generation with no follow or build, and the next look starts from there. A change over a
    /// mapping the GPU is shown, one the CPU-only ranges don't hold through its end, a change of the runs, or a
    /// table another path made follow and build again; `off` and `runs-verify` never keep it.
    #[test]
    fn only_cpu_mapping_changes_keep_the_table_without_a_follow() {
        let (h, heap) = by_page_host();
        let (gpu, cpu) = (pool(1), pool(2));
        h.memory.mapped(GPU_AT as usize, 1 << 20, &gpu, 0);
        let a = build(&h, &heap, Runs::On, &words(1));
        let keep = |mode| h.cpu_only_changes_keep_as(mode, false, &heap, &cpu_only);
        assert!(keep(Runs::On).is_some_and(|t| Rc::ptr_eq(&a, &t)), "nothing changed (the stamp holds first)");
        h.memory.mapped(CPU_AT as usize, 1 << 16, &cpu, 0);
        let kept = keep(Runs::On).expect("a mapping for the CPU only");
        assert!(Rc::ptr_eq(&a, &kept));
        assert_eq!(heap.table.borrow().as_ref().map(|(s, _)| *s), Some(h.table_stamp(h.memory.generation())), "at the new stamp");
        h.memory.unmapped(CPU_AT as usize, 1 << 16);
        h.memory.mapped(CPU_AT as usize + (1 << 20), 1 << 18, &cpu, 1 << 16);
        assert!(keep(Runs::On).is_some(), "more of them, since the last look");
        assert_eq!(h.memory_table_inputs.borrow()[&heap.start].checked, h.memory.generation(), "the next look starts here");
        for mode in [Runs::Off, Runs::Verify] {
            h.memory.mapped(CPU_AT as usize, 1 << 16, &cpu, 0);
            assert!(keep(mode).is_none(), "{mode:?}");
            let _ = build(&h, &heap, Runs::On, &words(1));
        }
        // over a mapping the GPU is shown, even in a range said to be the CPU's only
        h.memory.mapped(GPU_AT as usize + (1 << 19), 1 << 16, &cpu, 0);
        assert!(h.cpu_only_changes_keep_as(Runs::On, false, &heap, &|_, _| true).is_none(), "over a mapping the GPU is shown");
        assert!(keep(Runs::On).is_none(), "over the GPU's");
        let _ = build(&h, &heap, Runs::On, &words(2));
        // right beside the mappings shown (the GPU's over [GPU_AT, + 1 MiB), the CPU's around it), before and after
        // them: not over them; one byte into them: over them
        let around = |at: u64, _: u64| !(GPU_AT..GPU_AT + (1 << 20)).contains(&at);
        h.memory.mapped(GPU_AT as usize - (1 << 16), 1 << 16, &cpu, 0);
        h.memory.mapped(GPU_AT as usize + (1 << 20), 1 << 16, &cpu, 0);
        assert!(h.cpu_only_changes_keep_as(Runs::On, false, &heap, &around).is_some(), "beside the mappings shown");
        h.memory.mapped(GPU_AT as usize - (1 << 16), (1 << 16) + 1, &cpu, 0);
        assert!(h.cpu_only_changes_keep_as(Runs::On, false, &heap, &around).is_none(), "one byte over them");
        let _ = build(&h, &heap, Runs::On, &words(2));
        // a mapping the CPU only has, cut by a change: what goes on past the change starts at its end, where the GPU
        // is shown what lies (past the CPU's ranges)
        h.memory.mapped(CPU_AT as usize + (1 << 30) - (2 << 16), 3 << 16, &cpu, 0);
        let _ = build(&h, &heap, Runs::On, &words(2));
        h.memory.mapped(CPU_AT as usize + (1 << 30) - (1 << 16), 1 << 16, &cpu, 1 << 20);
        assert!(keep(Runs::On).is_none(), "the cut mapping goes on where the GPU is shown");
        let _ = build(&h, &heap, Runs::On, &words(2));
        // the runs changed meanwhile
        h.memory.mapped(CPU_AT as usize, 1 << 16, &cpu, 0);
        h.regions.as_ref().unwrap().borrow_mut().hold(1, 1 << 26, 0, 1 << 16, 0);
        assert!(keep(Runs::On).is_none(), "the runs changed");
        let _ = build(&h, &heap, Runs::On, &words(2));
        // another path's table
        h.memory.mapped(CPU_AT as usize, 1 << 16, &cpu, 0);
        heap.table.borrow_mut().replace((0, Rc::new(Pages::new(&h.backend, 64).unwrap())));
        assert!(keep(Runs::On).is_none(), "not the table it was right for");
    }

    /// A mapping the GPU is shown, unmapped and mapped again as it was, keeps the table with no follow, as a mapping
    /// the CPU only has does. Mapped again elsewhere in its pool, or a new mapping the GPU would be shown, builds.
    #[test]
    fn a_mapping_unmapped_and_mapped_again_as_it_was_keeps_the_table() {
        let (h, heap) = by_page_host();
        let (gpu, cpu) = (pool(1), pool(2));
        h.memory.mapped(GPU_AT as usize, 1 << 20, &gpu, 0);
        let a = build(&h, &heap, Runs::On, &words(1));
        let keep = || h.cpu_only_changes_keep_as(Runs::On, false, &heap, &cpu_only);
        h.memory.unmapped(GPU_AT as usize, 1 << 20);
        h.memory.mapped(GPU_AT as usize, 1 << 20, &gpu, 0);
        assert!(keep().is_some_and(|t| Rc::ptr_eq(&t, &a)), "mapped again as it was");
        h.memory.mapped(CPU_AT as usize, 1 << 16, &cpu, 0);
        assert!(keep().is_some(), "a mapping the CPU only has");
        h.memory.unmapped(GPU_AT as usize, 1 << 20);
        h.memory.mapped(GPU_AT as usize, 1 << 20, &gpu, 1 << 16);
        assert!(keep().is_none(), "mapped again elsewhere in its pool");
        let _ = build(&h, &heap, Runs::On, &words(2));
        h.memory.mapped(GPU_AT as usize + (2 << 20), 1 << 16, &gpu, 0);
        assert!(keep().is_none(), "a new mapping the GPU would be shown");
        let _ = build(&h, &heap, Runs::On, &words(3));
        h.memory.unmapped(GPU_AT as usize + (2 << 20), 1 << 16);
        assert!(keep().is_none(), "a mapping the GPU was shown, taken away");
    }

    #[test]
    fn repeated_remaps_keep_whole_lists_and_refuse_a_different_tail() {
        const PAGE: usize = 1 << 16;
        let (h, heap) = by_page_host();
        let (gpu, cpu) = (pool(1), pool(2));
        let at = GPU_AT as usize;
        for i in 0..4 {
            h.memory.mapped(at + i * PAGE, PAGE, &gpu, i * PAGE);
        }
        let table = build(&h, &heap, Runs::On, &words(1));
        let keep = || h.cpu_only_changes_keep_as(Runs::On, false, &heap, &|a, b| {
            assert!(h.memory.try_resolve(a).is_some(), "pool lock held during CPU range lookup");
            cpu_only(a, b)
        });
        for round in 0..32 {
            // The last GPU mapping starts exactly at the end of the merged change.
            for i in [2, 0, 1, 1] {
                h.memory.unmapped(at + i * PAGE, PAGE);
                h.memory.mapped(at + i * PAGE, PAGE, &gpu, i * PAGE);
            }
            h.memory.mapped(CPU_AT as usize, PAGE, &cpu, round * PAGE);
            assert!(keep().is_some_and(|t| Rc::ptr_eq(&t, &table)));
            assert_eq!(h.memory_table_inputs.borrow()[&heap.start].checked, h.memory.generation());
        }
        let checked = h.memory.generation();
        h.memory.mapped(at, PAGE, &gpu, 0);
        h.memory.mapped(at + PAGE, PAGE, &gpu, 2 * PAGE);
        assert!(keep().is_none(), "only the first mapping still matches");
        assert_eq!(h.memory_table_inputs.borrow()[&heap.start].checked, checked);
        h.memory.mapped(at + PAGE, PAGE, &gpu, PAGE);
        assert!(keep().is_some());
        h.memory.unmapped(at, 3 * PAGE);
        h.memory.mapped(at, PAGE, &gpu, 0);
        assert!(keep().is_none(), "a matching prefix with missing mappings");
    }

    #[test]
    fn a_remap_between_range_checks_cannot_mix_pool_generations() {
        const PAGE: usize = 1 << 16;
        let (h, heap) = by_page_host();
        let gpu = pool(1);
        let a = GPU_AT as usize;
        let b = a + 3 * PAGE;
        h.memory.mapped(a, PAGE, &gpu, 0);
        h.memory.mapped(b, PAGE, &gpu, PAGE);
        let _ = build(&h, &heap, Runs::On, &words(1));
        let checked = h.memory.generation();
        h.memory.mapped(a, PAGE, &gpu, 0);
        h.memory.mapped(b, PAGE, &gpu, 2 * PAGE);
        let raced = std::cell::Cell::new(false);
        let keep = h.cpu_only_changes_keep_as(Runs::On, false, &heap, &|at, _| {
            // Change A first, then restore B. No snapshot since the check began
            // has both old offsets. The callback must run outside the pool lock.
            if at == a as u64 && !raced.replace(true) {
                assert!(h.memory.try_resolve(at).is_some());
                h.memory.mapped(a, PAGE, &gpu, 3 * PAGE);
                h.memory.mapped(b, PAGE, &gpu, PAGE);
            }
            false
        });
        assert!(raced.get());
        assert!(keep.is_none(), "the two ranges never matched in the same generation");
        assert_eq!(h.memory_table_inputs.borrow()[&heap.start].checked, checked);
        h.memory.mapped(a, PAGE, &gpu, 0);
        assert!(h.cpu_only_changes_keep_as(Runs::On, false, &heap, &cpu_only).is_some());
    }

    #[test]
    fn a_reused_pool_number_must_still_match_the_backing_mapping() {
        let (h, heap) = by_page_host();
        let gpu = pool(1);
        let at = GPU_AT as usize;
        h.memory.mapped(at, 1 << 16, &gpu, 0);
        let _ = build(&h, &heap, Runs::On, &words(1));
        h.memory.pool_released(&gpu);
        let replacement = PoolInfo { base: gpu.base + (1 << 25), ..gpu };
        h.memory.mapped(at, 1 << 16, &replacement, 0);
        assert!(h.cpu_only_changes_keep_as(Runs::On, false, &heap, &cpu_only).is_none());
    }

    #[test]
    fn a_replaced_backing_without_a_map_event_invalidates_the_early_check() {
        let (h, heap) = by_page_host();
        let gpu = pool(1);
        h.memory.mapped(GPU_AT as usize, 1 << 16, &gpu, 0);
        let _ = build(&h, &heap, Runs::On, &words(1));
        let checked = h.memory.generation();
        let old = h.memory.gpu_mappings().1;

        // pool_created can replace metadata without a map/unmap event.
        let replacement = PoolInfo { base: gpu.base + (1 << 25), ..gpu.clone() };
        h.memory.pool_created(&replacement);
        assert_ne!(old, h.memory.gpu_mappings().1);
        for by_submission in [false, true] {
            assert!(h.cpu_only_changes_keep_as(Runs::On, by_submission, &heap, &cpu_only).is_none());
            assert_eq!(h.memory_table_inputs.borrow()[&heap.start].checked, checked);
        }
        // A fresh full build re-establishes the proof on this backing.
        let fresh = build(&h, &heap, Runs::On, &words(2));
        h.memory.pool_created(&replacement);
        let kept = h.cpu_only_changes_keep_as(Runs::On, false, &heap, &cpu_only).unwrap();
        assert!(Rc::ptr_eq(&kept, &fresh));
        h.memory.pool_created(&PoolInfo { len: replacement.len * 2, ..replacement });
        assert!(h.cpu_only_changes_keep_as(Runs::On, false, &heap, &cpu_only).is_none());
    }


    // No page of this synthetic pool is named in the replay. If a long
    // sequence of early keeps ages out the idle tracker's change log, its
    // fallback touches *every* page, including this cold 3 GiB.
    fn cold_pool(h: &NativeHost<Recording>, frame: u64) -> u64 {
        cold_observer(h, frame, true)
    }

    fn cold_observer(h: &NativeHost<Recording>, frame: u64, recover: bool) -> u64 {
        if frame == 0 && recover { h.memory.track_idle_edits(); }
        use crate::native::addr::PAGE;
        let pool = (usize::MAX, 0, 3 << 30);
        let pages = pool.2 / PAGE;
        let reach = vec![u64::MAX; (pages / 64) as usize];
        let mut idle = h.runs_idle.borrow_mut();
        if frame == 0 {
            *idle = crate::native::runs_idle::RunsIdle::new(Some(32)).remaps_keep_age(true);
        }
        idle.begin(frame, 0, PAGE, &[pool]);
        idle.mapped_since(
            h.memory.generation(), frame,
            &|since| if recover {
                h.memory.idle_changes(since, h.memory.generation())
            } else {
                h.memory.changed_since(since)
            },
            &|at, len| h.memory.pool_ranges(at, len),
            &|a, b| h.memory.mappings_over(a as usize, b as usize),
        );
        let keeper = idle.pool(pool, &reach, None, &|_| true, frame);
        (0..pages).filter(|&page| keeper.keeps(page)).count() as u64 * PAGE
    }

    #[test]
    fn a_burst_without_a_single_table_check_does_not_wake_the_cold_pool() {
        for recover in [false, true] {
            let (h, _) = by_page_host();
            assert_eq!(cold_observer(&h, 0, recover), 3 << 30);
            for n in 0..459_100 {
                h.memory.unmapped(GPU_AT as usize + (n % 79) * 65536, 65536);
            }
            let cold = cold_observer(&h, 128, recover);
            assert_eq!(cold, if recover { 0 } else { 3 << 30 });
        }
    }

    #[test]
    fn a_fragmented_burst_too_large_for_checkpoints_keeps_unrelated_pages_idle() {
        for recover in [false, true] {
            let (h, _) = by_page_host();
            assert_eq!(cold_observer(&h, 0, recover), 3 << 30);
            for _ in 0..6 {
                for n in 0..4096 {
                    h.memory.unmapped(GPU_AT as usize + n * 131072, 65536);
                }
                h.runs_idle.borrow_mut().checkpoint(h.memory.generation(), |a, b| h.memory.idle_edits(a, b));
            }
            let cold = cold_observer(&h, 128, recover);
            assert_eq!(cold, if recover { 0 } else { 3 << 30 });
        }
    }

    #[test]
    fn repeated_keeps_do_not_wake_an_unrelated_cold_pool() {
        let (h, heap) = by_page_host();
        let gpu = pool(1);
        let remap = || h.memory.mapped(GPU_AT as usize, 1 << 16, &gpu, 0);
        remap();
        assert_eq!(cold_pool(&h, 0), 3 << 30);
        let view = view_now(&h);
        let stamp = h.table_stamp(h.memory.generation());
        let inputs = h.table_inputs(&heap, &view, true);
        h.place_runs_table_as(Runs::On, &heap, &words(1), stamp, Some(inputs)).unwrap();
        let before = h.memory.generation();
        for _ in 0..48 {
            for _ in 0..512 {
                h.memory.unmapped(GPU_AT as usize, 1 << 16);
                remap();
            }
            assert!(h.cpu_only_changes_keep_as(Runs::On, false, &heap, &cpu_only).is_some());
        }
        assert!(h.memory.changed_since(before).is_none(), "oldest edits expired");
        assert_eq!(cold_pool(&h, 128), 0, "one busy page reset unrelated pages");
    }

    /// Replay the busiest full-follow frame in recorder order. Compare the
    /// incremental decision with *all* visible mappings on every follow, leaving
    /// the other inputs fixed. A follow is logged after its pool snapshot, so
    /// this exercises real mapping churn, not the phone's precise interleaving.
    #[test]
    #[ignore]
    fn mapping_proof_of_a_trace() {
        use crate::native::pool_trace::{self, Record};
        use std::collections::BTreeMap;
        let Ok(path) = std::env::var("BAREMETAL_POOL_REPLAY") else {
            eprintln!("BAREMETAL_POOL_REPLAY is not set");
            return;
        };
        let file = std::io::BufReader::new(std::fs::File::open(path).expect("open the trace"));
        let (_, records, cut) = pool_trace::read_cut(file, true).expect("read the trace");
        let mut counts = BTreeMap::<u64, usize>::new();
        for record in &records {
            if let Record::Follow { frame, .. } = record {
                *counts.entry(*frame).or_default() += 1;
            }
        }
        let (&target, &total) = counts.iter().max_by_key(|(_, n)| **n).expect("need full follows");
        let (h, heap) = by_page_host();
        let mut previous = None;
        let mut cold_peak = 0;
        let (mut seen, mut changes, mut kept, mut fallback, mut different) = (0, 0, 0, 0, 0);
        let mut elapsed = std::time::Duration::ZERO;
        for event in &records {
            match *event {
                Record::Map { frame, title_at, len, pool, offset, gpu } => {
                    // Project visible mappings when recorded. A hidden mapping
                    // removes any previously visible part of the same range.
                    changes += usize::from(frame == target);
                    if let (true, Some(id)) = (gpu, pool) {
                        let p = PoolInfo { id: id as usize, base: 0, len: 1 << 40, memory_entry: None };
                        h.memory.mapped(title_at as usize, len as usize, &p, offset as usize);
                    } else {
                        h.memory.unmapped(title_at as usize, len as usize);
                    }
                }
                Record::Unmap { frame, title_at, len } => {
                    changes += usize::from(frame == target);
                    h.memory.unmapped(title_at as usize, len as usize);
                }
                Record::Follow { frame, .. } if frame == target => {
                    let t = std::time::Instant::now();
                    let reused = h.cpu_only_changes_keep_as(Runs::On, false, &heap, &|_, _| false).is_some();
                    elapsed += t.elapsed();
                    let (generation, full) = h.memory.gpu_mappings();
                    let same = previous.as_ref() == Some(&full);
                    assert!(!reused || same, "stale table at follow {seen}");
                    if seen > 0 {
                        if reused { kept += 1; } else if same { fallback += 1; } else { different += 1; }
                    }
                    if !reused {
                        if seen == 0 {
                            cold_pool(&h, 0);
                        } else {
                            cold_peak = cold_peak.max(cold_pool(&h, 128));
                        }
                        let view = Rc::new(PageView { visibility: crate::native::cpu_kind::revision(), reach: Default::default(), for_gpu: Rc::new(full.clone()), paged: Default::default() });
                        *h.page_view.borrow_mut() = Some(((generation, 0), view.clone()));
                        let inputs = h.table_inputs(&heap, &view, true);
                        h.place_runs_table_as(Runs::On, &heap, &words(1), h.table_stamp(generation), Some(inputs)).unwrap();
                    }
                    assert_eq!(h.memory_table_inputs.borrow()[&heap.start].checked, generation);
                    previous = Some(full);
                    seen += 1;
                    if seen == total { break; }
                }
                _ => {}
            }
        }
        assert_eq!(seen, total);
        cold_peak = cold_peak.max(cold_pool(&h, 128));
        let cold_mib = cold_peak >> 20;
        eprintln!("synthetic_cold_mib={cold_mib} frame={target} cut={cut} changes_through_last_follow={changes} follows={total} kept={kept} same_but_fallback={fallback} different={different} check_us={}", elapsed.as_micros());
    }

    #[test]
    fn a_change_ending_at_the_address_limit_requires_a_full_check() {
        let (h, heap) = by_page_host();
        h.memory.mapped(GPU_AT as usize, 1 << 16, &pool(1), 0);
        let _ = build(&h, &heap, Runs::On, &words(1));
        let checked = h.memory.generation();
        h.memory.unmapped(usize::MAX - 1, 1);
        assert!(h.cpu_only_changes_keep_as(Runs::On, false, &heap, &cpu_only).is_none());
        assert_eq!(h.memory_table_inputs.borrow()[&heap.start].checked, checked);
    }

    /// Time just the early comparison. Verify leaves the checked generation in place, so each
    /// timed call sees the same log and same pool without counting the cost of changing them.
    #[test]
    #[ignore]
    fn repeated_remaps_early_look_benchmark() {
        const PAGE: usize = 1 << 16;
        for (ranges, adjacent, iterations) in [(1, 1, 50_000), (32, 1, 2_000), (1, 128, 1_000)] {
            let (h, heap) = by_page_host();
            let gpu = pool(1);
            let remap = || {
                for i in 0..ranges {
                    for j in 0..adjacent {
                        let offset = (i * (adjacent + 1) + j) * PAGE;
                        h.memory.mapped(GPU_AT as usize + offset, PAGE, &gpu, offset);
                    }
                }
            };
            remap();
            let _ = build(&h, &heap, Runs::On, &words(1));
            remap();
            let check = || {
                assert!(h.cpu_only_changes_keep_as(Runs::Verify, false, &heap, &cpu_only).is_none());
            };
            check();
            assert!(h.memory_table_inputs.borrow()[&heap.start].early);
            let mut samples = [0u128; 11];
            for elapsed in &mut samples {
                let start = std::time::Instant::now();
                for _ in 0..iterations { check(); }
                *elapsed = start.elapsed().as_nanos() / iterations;
            }
            samples.sort_unstable();
            assert!(h.memory_table_inputs.borrow()[&heap.start].early);
            println!("{ranges} ranges of {adjacent} mappings, median {} ns/comparison", samples[5]);
        }
    }

    /// `runs-submission`: within the submission, a table made, kept or found right in it stays while only the pool
    /// table's generation moved, even after a map over a mapping the GPU is shown. Its stamp and the generation it was
    /// proven at stay as they were. The runs changing, or the next submission, ends that, and plain `runs` never
    /// does it.
    #[test]
    fn within_a_submission_only_the_generation_moving_keeps_the_table() {
        let (h, heap) = by_page_host();
        // a submission past the host's first, so a table's submission is its own
        next_submission(&h);
        let (gpu, cpu) = (pool(1), pool(2));
        h.memory.mapped(GPU_AT as usize, 1 << 20, &gpu, 0);
        let a = build(&h, &heap, Runs::On, &words(1));
        let (stamp, checked) = (heap.table.borrow().as_ref().unwrap().0, h.memory_table_inputs.borrow()[&heap.start].checked);
        let keep = |mode, by_submission| h.cpu_only_changes_keep_as(mode, by_submission, &heap, &cpu_only);
        // the title maps over a mapping the GPU is shown while the submission is prepared
        h.memory.mapped(GPU_AT as usize + (1 << 19), 1 << 16, &cpu, 0);
        assert!(keep(Runs::On, false).is_none(), "runs alone");
        let kept = keep(Runs::On, true).expect("within the submission");
        assert!(Rc::ptr_eq(&a, &kept));
        assert_eq!(heap.table.borrow().as_ref().unwrap().0, stamp, "its stamp stays");
        assert_eq!(h.memory_table_inputs.borrow()[&heap.start].checked, checked, "not proven at the new generation");
        assert!(keep(Runs::Verify, true).is_none(), "verify builds");
        // the submission's own commands make a run
        h.regions.as_ref().unwrap().borrow_mut().hold(1, 1 << 26, 0, 1 << 16, 0);
        assert!(keep(Runs::On, true).is_none(), "the runs changed");
        let b = build(&h, &heap, Runs::On, &words(2));
        h.memory.mapped(GPU_AT as usize + (1 << 18), 1 << 16, &cpu, 0);
        assert!(keep(Runs::On, true).is_some_and(|t| Rc::ptr_eq(&t, &b)), "made in this submission: again");
        next_submission(&h);
        assert!(keep(Runs::On, true).is_none(), "the next submission proves it or builds");
    }

    /// `runs-verify` builds after only mappings for the CPU changed, and counts it when the words then differ with the
    /// inputs unchanged.
    #[test]
    fn verify_counts_cpu_only_changes_that_build_other_words() {
        use std::sync::atomic::Ordering::Relaxed;
        let (h, heap) = by_page_host();
        let (gpu, cpu) = (pool(1), pool(2));
        h.memory.mapped(GPU_AT as usize, 1 << 20, &gpu, 0);
        let _ = build(&h, &heap, Runs::Verify, &words(1));
        let before = DIFFERED.load(Relaxed);
        h.memory.mapped(CPU_AT as usize, 1 << 16, &cpu, 0);
        assert!(h.cpu_only_changes_keep_as(Runs::Verify, false, &heap, &cpu_only).is_none(), "verify builds");
        let _ = build(&h, &heap, Runs::Verify, &words(1));
        assert_eq!(DIFFERED.load(Relaxed), before, "the same words");
        h.memory.mapped(CPU_AT as usize + (1 << 20), 1 << 16, &cpu, 0);
        assert!(h.cpu_only_changes_keep_as(Runs::Verify, false, &heap, &cpu_only).is_none());
        let _ = build(&h, &heap, Runs::Verify, &words(3));
        assert_eq!(DIFFERED.load(Relaxed), before + 1, "other words after a change only for the CPU");
    }

    /// Runs that follow the mappings alone (`BAREMETAL_POOL_PAGES_SHOW=mapped`): a host whose scan finds data in
    /// every chunk after each change, and one that never scans, build the same words and have the same runs from the
    /// same mapping changes, so the phone's settings start no scan (`live::scan_shows_pages`). The same two hosts
    /// with runs that wait for data differ.
    #[test]
    fn a_scan_changes_no_table_whose_runs_follow_the_mappings() {
        const PAGE: usize = 1 << 16;
        let tables = |by_mapping: bool, scanned: bool| {
            let (mut h, heap) = by_page_host();
            let live = std::sync::Arc::new(crate::native::live::Live::new(1 << 26, false));
            h.live = Some(live.clone());
            h.runs_by_mapping = by_mapping;
            let pools = [pool(1), pool(2)];
            let mut seed = 0x9E37_79B9u32;
            let mut next = |n: usize| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as usize % n
            };
            let mut seen = Vec::new();
            for _ in 0..120 {
                let (at, pages) = (GPU_AT as usize + next(900) * PAGE, 1 + next(24));
                if next(4) == 0 {
                    h.memory.unmapped(at, pages * PAGE);
                } else {
                    let p = &pools[next(2)];
                    h.memory.mapped(at, pages * PAGE, p, next((p.len / PAGE) - pages) * PAGE);
                }
                let (view, _) = h.follow_runs().expect("views by page");
                if scanned {
                    live.scan(&|_, _| Some(true));
                }
                let (view, before) = if scanned { h.follow_runs().expect("views by page") } else { (view, h.follow_runs().unwrap().1) };
                h.memory_table_by_page(&heap, &view, before).unwrap();
                let runs = h.regions.as_ref().unwrap().borrow();
                let by_page = runs.by_page();
                let words = addr::build_regions_skipping(
                    &view.for_gpu, &mut h.contract.borrow_mut().pairs, heap.count as u32, false,
                    &|p, at| by_page.find(p, at), &|p, at| by_page.next_start(p, at),
                );
                let census = runs.census();
                seen.push((words, census.runs, census.bytes));
            }
            assert_eq!(live.census().by_scan != 0, scanned);
            seen
        };
        let (scanned, not) = (tables(true, true), tables(true, false));
        assert!(scanned.iter().any(|(words, runs, _)| words.iter().any(|&w| w != 0) && *runs > 1), "tables that show something");
        assert!(scanned == not, "the scan changed a table");
        assert!(tables(false, true) != tables(false, false), "runs that wait for data follow the scan");
    }

    // Exercise the two sides of the handoff separately so the change lands
    // after the snapshot without relying on thread timing.
    fn scan_during_publication(reuse: bool) {
        const AT: u64 = GPU_AT + (1 << 30);
        let (mut h, heap) = by_page_host();
        let live = std::sync::Arc::new(crate::native::live::Live::new(1 << 26, false));
        h.live = Some(live.clone());
        h.runs_by_mapping = false;
        h.memory.mapped(AT as usize, 1 << 16, &pool(1), 0);
        assert!(pages_hidden().0 && Runs::now() == Runs::On);
        let prior = reuse.then(|| h.memory_table(&heap).unwrap());
        let (view, before) = h.follow_runs().unwrap();
        assert!(h.regions.as_ref().unwrap().borrow().held(1, 0, 1).is_none());
        assert_eq!(live.scan(&|_, _| Some(true)).len(), 1);
        let first = h.memory_table_by_page(&heap, &view, before).unwrap();
        if let Some(prior) = prior {
            assert!(Rc::ptr_eq(&prior, &first));
        }
        let _ = h.memory_table(&heap).unwrap();
        assert!(h.regions.as_ref().unwrap().borrow().held(1, 0, 1).is_some(),
            "the next lookup must follow the page made live during publication");
    }

    #[test]
    #[ignore = "isolated process, POOL_PAIRS=pages and MEMORY_TABLE_FAST=runs-patch"]
    fn table_publication_scan_during_first_build() {
        scan_during_publication(false);
    }

    #[test]
    #[ignore = "isolated process, POOL_PAIRS=pages and MEMORY_TABLE_FAST=runs-patch"]
    fn table_publication_scan_during_reuse() {
        scan_during_publication(true);
    }

    #[test]
    #[ignore = "isolated process, real pager registry, POOL_PAIRS=pages and MEMORY_TABLE_FAST=runs-patch"]
    fn table_publication_pager_after_page_view() {
        const AT: u64 = GPU_AT + (2 << 30);
        let (mut h, heap) = by_page_host();
        h.live = Some(std::sync::Arc::new(crate::native::live::Live::new(1 << 26, true)));
        h.runs_by_mapping = true;
        h.memory.mapped(AT as usize, 1 << 16, &pool(1), 0);
        assert!(pages_hidden().1 && Runs::now() == Runs::On);
        let (view, before) = h.follow_runs().unwrap();
        assert_eq!(view.for_gpu.len(), 1);
        crate::native::give_back::pager_view(AT, 1 << 16);
        h.memory_table_by_page(&heap, &view, before).unwrap();
        h.memory_table(&heap).unwrap();
        assert!(h.memory_table_inputs.borrow()[&heap.start].inputs.view.for_gpu.is_empty(),
            "the next lookup must hide the pager's own mapping");
    }

    /// This uses the process-global xmem registry. Set POOL_PAIRS=pages
    /// and MEMORY_TABLE_FAST=runs-patch and run only these tests.
    #[test]
    #[ignore = "isolated process, real CPU protection records"]
    fn protection_only_update_rechecks_the_cached_view_and_table() {
        use crate::native::cpu_kind::{self, Kind, Said};
        const SIZE: usize = 1 << 16;
        let (mut h, heap) = by_page_host();
        h.live = Some(std::sync::Arc::new(crate::native::live::Live::new(1 << 26, true)));
        let record = |at, n, flags| cpu_kind::record(at, n, Kind::Cached, Said::Protect(flags));
        record(CPU_AT, 2 * SIZE as u64, 4);
        assert!(pages_hidden().0 && Runs::now() == Runs::On);
        assert!(cpu_kind::cpu_only_through(CPU_AT, CPU_AT));
        for i in 0..2 {
            h.memory.mapped(CPU_AT as usize + i * SIZE, SIZE, &pool(1), i * SIZE);
        }
        let (generation, maps) = h.mapping_list();
        let shown = || h.page_view(generation, &maps).for_gpu.len();
        let table_mappings = || h.memory_table_inputs.borrow()[&heap.start].inputs.view.for_gpu.len();
        h.memory_table(&heap).unwrap();
        assert_eq!((shown(), table_mappings()), (0, 0));
        assert_eq!(h.page_view(generation, &maps).for_gpu.capacity(), 0, "all mappings hidden");
        // Change a reservation without moving either physical page.
        record(CPU_AT, 2 * SIZE as u64, 0x2004);
        assert_eq!(h.memory.generation(), generation);
        h.memory_table(&heap).unwrap();
        assert_eq!((shown(), table_mappings()), (2, 2), "CPU to GPU");
        record(CPU_AT + SIZE as u64, SIZE as u64, 4);
        h.memory_table(&heap).unwrap();
        assert_eq!((shown(), table_mappings()), (1, 1), "a nested CPU-only range");
        record(CPU_AT, SIZE as u64, 4);
        h.memory_table(&heap).unwrap();
        assert_eq!((shown(), table_mappings()), (0, 0), "GPU to CPU");
        record(CPU_AT + SIZE as u64, SIZE as u64, 0x2004);
        h.memory_table(&heap).unwrap();
        assert_eq!((shown(), table_mappings()), (1, 1), "GPU access restored");
        // Identical records must leave the current view usable.
        let prior = h.page_view(generation, &maps);
        record(CPU_AT + SIZE as u64, SIZE as u64, 0x2004);
        h.memory_table(&heap).unwrap();
        assert!(Rc::ptr_eq(&prior, &h.page_view(generation, &maps)));
    }

    #[test]
    #[ignore = "isolated process, real CPU protection records"]
    fn protection_only_update_racing_a_recheck_cannot_certify_the_table() {
        use crate::native::cpu_kind::{self, Kind, Said};
        let (h, heap) = by_page_host();
        let page = 1 << 16;
        let at = GPU_AT + (1 << 26);
        let record = |a, flags| cpu_kind::record(a, page, Kind::Cached, Said::Protect(flags));
        record(at, 0x2004);
        h.memory.mapped(at as usize, page as usize, &pool(1), 0);
        let original = build(&h, &heap, Runs::On, &words(1));
        // An unrelated allocation does not invalidate the same words.
        record(at + page * 10, 4);
        let kept = h.cpu_only_changes_keep_as(Runs::On, false, &heap, &cpu_kind::cpu_only_through).unwrap();
        assert!(Rc::ptr_eq(&kept, &original));
        let checked = heap.table_visibility.get();
        // Force a recheck covering this page and change its access mid-comparison.
        record(at, 0x4004);
        let raced = std::cell::Cell::new(false);
        let result = h.cpu_only_changes_keep_as(Runs::On, true, &heap, &|a, b| {
            let hidden = cpu_kind::cpu_only_through(a, b);
            assert!(!hidden);
            record(at, 4);
            raced.set(true);
            hidden
        });
        assert!(raced.get() && result.is_none());
        assert_eq!(heap.table_visibility.get(), checked);
        assert!(h.cpu_only_changes_keep_as(Runs::On, true, &heap, &cpu_kind::cpu_only_through).is_none());
    }

    #[test]
    #[ignore = "isolated process, real CPU protection records"]
    fn protection_only_update_matches_full_rebuild_after_overlaps_and_history_loss() {
        use crate::native::cpu_kind::{self, Kind, Said};
        const SIZE: u64 = 1 << 16;
        const AT: u64 = GPU_AT + (1 << 29);
        let (mut h, heap) = by_page_host();
        h.live = Some(std::sync::Arc::new(crate::native::live::Live::new(1 << 26, true)));
        h.runs_by_mapping = true;
        let record = |i: u64, n, flags| cpu_kind::record(AT + i * SIZE, n * SIZE, Kind::Cached, Said::Protect(flags));
        record(0, 32, 0x2004);
        let mut expected = [true; 32];
        let mut ranges = std::collections::BTreeMap::from([(0u64, (32u64, true))]);
        for i in 0..32 {
            h.memory.mapped((AT + i * SIZE) as usize, SIZE as usize, &pool(1), (i * SIZE) as usize);
        }
        let check = |expected: &[bool]| {
            let got = h.memory_table(&heap).unwrap();
            // Rebuild from the physical list and an independent protection oracle.
            let full: Vec<_> = h.memory.gpu_mappings().1.into_iter()
                .filter(|m| expected[((m.at - AT) / SIZE) as usize]).collect();
            assert_eq!(h.memory_table_inputs.borrow()[&heap.start].inputs.view.for_gpu.as_slice(), full);
            let mut c = h.contract.borrow_mut();
            let runs = h.regions.as_ref().unwrap().borrow();
            let by_page = runs.by_page();
            let rebuilt = addr::build_regions_skipping(&full, &mut c.pairs, heap.count as u32,
                h.runs_idle.borrow().on(), &|p, a| by_page.find(p, a), &|p, a| by_page.next_start(p, a));
            assert!(got.words_equal(&rebuilt));
            for (i, &gpu) in expected.iter().enumerate() {
                assert_eq!(addr::lookup(&rebuilt, AT + i as u64 * SIZE).is_some(), gpu, "page {i}");
            }
        };
        check(&expected);
        let mut rng = 314159u64;
        for step in 0..128 {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
            let start = 1 + (rng >> 32) % 31;
            let n = 1 + (rng >> 24) % 12;
            let gpu = rng >> 63 != 0;
            ranges.insert(start, (n, gpu));
            record(start, n, if gpu { 0x2004 } else { 4 });
            if step % 5 == 0 {
                let i = (rng >> 19) % 32;
                h.memory.mapped((AT + i * SIZE) as usize, SIZE as usize, &pool(1), (step * SIZE) as usize);
            }
            for (i, item) in expected.iter_mut().enumerate() {
                let page = i as u64;
                *item = ranges.range(..=page).rev().find(|(a, (n, _))| **a + *n > page).unwrap().1.1;
            }
            check(&expected);
        }
        record(0, 1, 4);
        expected[0] = false;
        for i in 100..1200 {
            record(i, 1, 4);
        }
        assert!(h.cpu_only_changes_keep_as(Runs::On, true, &heap, &cpu_kind::cpu_only_through).is_none());
        check(&expected);
    }

    /// A phone's case on the PC: 20,000 mappings for the GPU and 20,000 for the CPU only, then 200 changes of a
    /// mapping for the CPU only. Each costs a whole follow, view and build through `memory_table`, or the early look
    /// alone (`runs`): the time of each, and the early look keeps the very words a full table makes after them. Run
    /// alone (`--ignored`): it turns `cpu_kind`'s ranges on for the process, as a phone has them.
    #[test]
    #[ignore]
    fn many_mappings_cpu_only_changes_cost_the_early_look_only() {
        use crate::native::cpu_kind::{self, Kind, Said};
        use std::time::Instant;
        // SAFETY: run alone, on one thread; `cpu_kind` reads it once.
        unsafe { std::env::set_var("BAREMETAL_POOL_PAIRS", "pages") };
        const N: usize = 20_000;
        const PAGE: usize = 1 << 16;
        cpu_kind::record(GPU_AT, (N * PAGE) as u64, Kind::Cached, Said::Protect(0x04 | 0x2000));
        cpu_kind::record(CPU_AT, 1 << 33, Kind::Cached, Said::Protect(0x04));
        assert!(cpu_kind::cpu_only_through(CPU_AT, CPU_AT + 0x1000), "cpu_kind's ranges are on");
        let (mut h, _) = by_page_host();
        h.live = Some(std::sync::Arc::new(crate::native::live::Live::new(1 << 26, false)));
        let heap = h.heap(HeapKind::Resource, 0x7100_0000, 64).unwrap();
        let (gpu, cpu) = (PoolInfo { len: N * PAGE, ..pool(1) }, PoolInfo { len: 2 * N * PAGE, ..pool(2) });
        for i in 0..N {
            h.memory.mapped(GPU_AT as usize + i * PAGE, PAGE, &gpu, i * PAGE);
            h.memory.mapped(CPU_AT as usize + 2 * i * PAGE, PAGE, &cpu, i * PAGE);
        }
        let churn = |k: usize| {
            let at = CPU_AT as usize + 2 * (k % N) * PAGE;
            h.memory.unmapped(at, PAGE);
            h.memory.mapped(at + PAGE, PAGE, &cpu, (k % N) * PAGE);
        };
        let median = |mut v: Vec<f64>| {
            v.sort_by(f64::total_cmp);
            v[v.len() / 2]
        };
        // the whole path (as `off`): follow, view, build
        let _ = h.memory_table(&heap).unwrap();
        let full: Vec<f64> = (0..200)
            .map(|k| {
                churn(k);
                let t = Instant::now();
                let _ = h.memory_table(&heap).unwrap();
                t.elapsed().as_secs_f64() * 1e3
            })
            .collect();
        // the table over runs, then the early look only
        let (view, _) = h.follow_runs().expect("views by page");
        let stamp = h.table_stamp(h.memory.generation());
        let words = {
            let mut c = h.contract.borrow_mut();
            let runs = h.regions.as_ref().unwrap().borrow();
            let by_page = runs.by_page();
            addr::build_regions_skipping(&view.for_gpu, &mut c.pairs, heap.count as u32, false, &|p, at| by_page.find(p, at), &|p, at| by_page.next_start(p, at))
        };
        let kept = h.place_runs_table_as(Runs::On, &heap, &words, stamp, Some(h.table_inputs(&heap, &view, false))).unwrap().0;
        let early: Vec<f64> = (200..400)
            .map(|k| {
                churn(k);
                let t = Instant::now();
                let got = h.cpu_only_changes_keep_as(Runs::On, false, &heap, &cpu_kind::cpu_only_through);
                let ms = t.elapsed().as_secs_f64() * 1e3;
                assert!(got.is_some_and(|t| Rc::ptr_eq(&t, &kept)), "change {k}: kept");
                ms
            })
            .collect();
        // a whole table now has the kept words
        let full_now = h.memory_table(&heap).unwrap();
        // SAFETY: both tables hold `words.len()` words or more (they're `words.len() * 4` bytes or more).
        let same = unsafe { std::slice::from_raw_parts(kept.ptr().cast::<u32>(), words.len()) };
        assert!(full_now.words_equal(same), "a whole table after 200 changes for the CPU only has the kept words");
        let (full, early) = (median(full), median(early));
        println!("{N} + {N} mappings, a change for the CPU only: the whole path {full:.3} ms, the early look {early:.4} ms (median of 200; {:.0}x)", full / early.max(1e-9));
        assert!(early * 20.0 < full, "the early look is a small part of the whole path");
        // a range recorded since the last look is seen at the next one
        cpu_kind::record(CPU_AT, 0x1000, Kind::Cached, Said::Protect(0x04 | 0x2000));
        assert!(!cpu_kind::cpu_only_through(CPU_AT, CPU_AT + 0x100), "a range for the GPU recorded since the last look");
    }

    /// `BAREMETAL_POOL_REPLAY=<trace>`: the title's mapping changes in a phone's trace, by kind, per 64 frames: what a
    /// page-table storm's churn is made of. A map is
    /// - **same**: the pool pages already at that address, for the same user;
    /// - **back**: what an unmap of this or the last frame took away, mapped again as it was;
    /// - **cpu**: for the CPU only;
    /// - **gpu**: one the GPU sees.
    ///
    /// An unmap took away what the GPU saw, or what only the CPU did.
    #[test]
    #[ignore]
    fn mapping_changes_of_a_trace() {
        use crate::native::pool_trace::{self, Record};
        use std::collections::{BTreeMap, HashMap};
        let Ok(path) = std::env::var("BAREMETAL_POOL_REPLAY") else {
            eprintln!("BAREMETAL_POOL_REPLAY is not set");
            return;
        };
        let (_, recs) = pool_trace::read(std::fs::File::open(&path).expect("open the trace")).expect("read the trace");
        type Map = (u64, Option<u64>, u64, bool);
        // title address: (end, pool, offset, for the GPU)
        let mut maps: BTreeMap<u64, Map> = BTreeMap::new();
        let mut gone: HashMap<u64, (Map, u64)> = HashMap::new();
        // per 64 frames: same, back, cpu, gpu maps; gpu, cpu unmaps
        let mut by: BTreeMap<u64, [u64; 6]> = BTreeMap::new();
        let cut = |maps: &mut BTreeMap<u64, Map>, at: u64, end: u64| {
            let over: Vec<u64> = maps.range(..end).filter(|(_, m)| m.0 > at).map(|(&s, _)| s).collect();
            let mut taken = Vec::new();
            for s in over {
                let m = maps.remove(&s).expect("listed");
                taken.push((s, m));
                if s < at {
                    maps.insert(s, (at, m.1, m.2, m.3));
                }
                if m.0 > end {
                    maps.insert(end, (m.0, m.1, m.2 + (end - s), m.3));
                }
            }
            taken
        };
        for rec in &recs {
            match *rec {
                Record::Map { frame, title_at, len, pool, offset, gpu } => {
                    let m = (title_at + len, pool, offset, gpu);
                    let kind = if maps.get(&title_at) == Some(&m) {
                        0
                    } else if gone.get(&title_at).is_some_and(|&(was, at)| was == m && at + 1 >= frame) {
                        1
                    } else if gpu {
                        3
                    } else {
                        2
                    };
                    by.entry(frame / 64).or_default()[kind] += 1;
                    if kind != 0 {
                        cut(&mut maps, title_at, title_at + len);
                        maps.insert(title_at, m);
                    }
                }
                Record::Unmap { frame, title_at, len } => {
                    for (s, m) in cut(&mut maps, title_at, title_at + len) {
                        by.entry(frame / 64).or_default()[if m.3 { 4 } else { 5 }] += 1;
                        gone.insert(s, (m, frame));
                    }
                }
                _ => {}
            }
        }
        for (w, c) in &by {
            println!("frames {:5}-{:5}: maps same {} back {} cpu {} gpu {}; unmaps gpu {} cpu {}", w * 64, w * 64 + 63, c[0], c[1], c[2], c[3], c[4], c[5]);
        }
    }

    /// `BAREMETAL_POOL_REPLAY=<trace>`: what `runs-submission` could show a command stale, bounded by frame (the trace
    /// marks frames, not submissions). A command's ask for a pool range counts when a map or unmap the GPU sees
    /// changed pages of that range earlier in the same frame, after the frame's first ask: a table kept from before
    /// that change could lack it. The submissions are finer than frames, so this counts at least what the rule could.
    #[test]
    #[ignore]
    fn asks_after_a_gpu_mapping_change_in_the_frame() {
        use crate::native::pool_trace::{self, Record};
        use std::collections::BTreeMap;
        let Ok(path) = std::env::var("BAREMETAL_POOL_REPLAY") else {
            eprintln!("BAREMETAL_POOL_REPLAY is not set");
            return;
        };
        let (_, recs) = pool_trace::read(std::fs::File::open(&path).expect("open the trace")).expect("read the trace");
        // title address: (end, pool, offset, for the GPU)
        type Map = (u64, Option<u64>, u64, bool);
        let mut maps: BTreeMap<u64, Map> = BTreeMap::new();
        // what was there over `[at, end)`, taken away
        let cut = |maps: &mut BTreeMap<u64, Map>, at: u64, end: u64| {
            let over: Vec<u64> = maps.range(..end).filter(|(_, m)| m.0 > at).map(|(&s, _)| s).collect();
            let mut taken = Vec::new();
            for s in over {
                let m = maps.remove(&s).expect("listed");
                let (from, to) = (s.max(at), m.0.min(end));
                taken.push((m.1, m.2 + (from - s), m.2 + (to - s), m.3));
                if s < at {
                    maps.insert(s, (at, m.1, m.2, m.3));
                }
                if m.0 > end {
                    maps.insert(end, (m.0, m.1, m.2 + (end - s), m.3));
                }
            }
            taken
        };
        // the pool ranges the GPU sees that changed in the frame since its first ask: (pool, from, to)
        let (mut frame, mut asked, mut changed) = (u64::MAX, false, Vec::<(u64, u64, u64)>::new());
        let (mut asks, mut stale, mut stale_frames, mut last_stale, mut changes) = (0u64, 0u64, 0u64, u64::MAX, 0u64);
        for rec in &recs {
            let f = match *rec {
                Record::Map { frame, .. } | Record::Unmap { frame, .. } | Record::Ask { frame, .. } => frame,
                _ => continue,
            };
            if f != frame {
                (frame, asked) = (f, false);
                changed.clear();
            }
            let mut note = |pool: Option<u64>, from: u64, to: u64, gpu: bool| {
                if let (true, true, Some(pool)) = (asked, gpu, pool) {
                    changed.push((pool, from, to));
                    changes += 1;
                }
            };
            match *rec {
                Record::Map { title_at, len, pool, offset, gpu, .. } => {
                    for (p, from, to, g) in cut(&mut maps, title_at, title_at + len) {
                        note(p, from, to, g);
                    }
                    note(pool, offset, offset + len, gpu);
                    maps.insert(title_at, (title_at + len, pool, offset, gpu));
                }
                Record::Unmap { title_at, len, .. } => {
                    for (p, from, to, g) in cut(&mut maps, title_at, title_at + len) {
                        note(p, from, to, g);
                    }
                }
                Record::Ask { pool, at, size, .. } => {
                    asked = true;
                    asks += 1;
                    if changed.iter().any(|&(p, a, b)| p == pool && a < at + size.max(1) && at < b) {
                        stale += 1;
                        if last_stale != f {
                            (stale_frames, last_stale) = (stale_frames + 1, f);
                        }
                    }
                }
                _ => {}
            }
        }
        println!("{asks} asks to frame {frame}; {changes} pool ranges the GPU sees changed after a frame's first ask; asks over such a change in the same frame: {stale} in {stale_frames} frames");
        assert!(asks > 0 && changes > 0, "the trace has asks and changes");
    }

    #[test]
    fn the_switch_names_runs_and_runs_verify_only() {
        assert_eq!(Runs::of("runs"), Runs::On);
        assert_eq!(Runs::of("runs-submission"), Runs::On);
        assert!(Runs::by_submission_of(" runs-submission") && !Runs::by_submission_of("runs") && !Runs::by_submission_of("runs-verify"));
        assert_eq!(Runs::of(" runs-verify "), Runs::Verify);
        // PR2's patch is a suffix (`table_patch`): the rest reads as before.
        assert_eq!(Runs::of("runs-submission-patch"), Runs::On);
        assert!(Runs::by_submission_of("runs-submission-patch") && Runs::by_submission_of("runs-submission-patch-verify"));
        assert_eq!(Runs::of("runs-patch-verify"), Runs::On);
        assert!(!Runs::by_submission_of("runs-patch"));
        for other in ["", "1", "verify", "off", "run"] {
            assert_eq!(Runs::of(other), Runs::Off, "{other:?}");
        }
    }
}
