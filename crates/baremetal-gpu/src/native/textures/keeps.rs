//! Work whose result the title keeps (`BAREMETAL_KEPT_WORK`): one gate for all of it.
//!
//! Most work of a picture is done again in the next one, and a texture that is coarse, small or behind
//! its memory for a moment is a blurred thing for a moment. Some work is done once: a tile of the shore
//! is copied into a map, a page of the ground is painted into an atlas, a person's colour tables are
//! packed into a target. What such work read wrong stays in its result until the title comes round
//! again, which may be never: sea that is gone, ground that is black or another place's, a white shirt.
//!
//! Nothing in a command says that its result is kept (the painter of the ground's pages draws a whole
//! scratch target from its corner). What its pipeline did before does ([`Runs`]): work that is not done
//! in every picture is taken for such work, and so is all of a pipeline that is new. Draws with a depth
//! target are the picture itself and are left out.
//!
//! Before the sync of the submission it is in, every texture such work names (in its tables, and through
//! the indices the scan of `bake.rs` follows, the records of large tables with them) is made whole: there
//! and shown if it was emptied, with all the levels its pages hold, and read again from title memory if
//! that was written, whatever the scans, the budget and the turns of `swap.rs` would have it wait for.
//! One nobody heard a write of is compared with its memory: the title's own stores are heard by nobody.
//! Only one thing waits all the same: other levels of a picture that work in flight reads. They are in another host
//! texture, and that work would find nothing where the entry shows it already ([`Title::in_flight`]).
//! The order is that of the queue: what is read here is uploaded before the submission is committed, and
//! nothing waits for the GPU or for an event.
//!
//! A dispatch of that kind may also write a texture's bytes through a view of a buffer. Its ranges are heard
//! of like all other writes, once it has run.
//!
//! What stays open: work held for another queue is looked after with every submission until it runs, not
//! at the moment it is released (`kept_waiting`); bytes the GPU writes are not in title memory before it
//! has, so work that reads them in the same or the next submission still finds the last ones; and what a
//! dispatch of every picture writes, or one through a root address, is left to the scanner.

use super::super::host::DescriptorBackend;
use super::super::list::{Binding, Cmd, NativeHeap};
use super::bake::{HeapDrawScan, RootRef, is_scanned};
use super::{NativeList, Title, mapped_mip_drop, marks};
use crate::descriptor::{View, view_records};
use crate::native::content_hash::Hash;
use baremetal_backend::resources::{HeapKind, PresentBackend};
use baremetal_core::fast_hash::{HashMap as FastMap, HashSet as FastSet};
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Copies one sync compares with their memory, those not compared for the longest time first.
const LOOKS: usize = 128;
/// Title bytes one picture has made whole or read again out of turn (one texture at least): beyond it they
/// go their usual way. The layers of all pages in sight are 30 to 110 MiB.
const BYTES: usize = 128 << 20;
/// Of a longer range a dispatch may write it writes a part, as a rule: the textures there are compared.
const SURE: usize = 4 << 20;
/// Ranges waited for at a time.
const WRITES: usize = 4096;
/// Submissions whose work marks are known, many times what is in flight.
const MARKS: usize = 256;

/// Since the last line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Counts {
    /// Such draws and dispatches, and those of them in work that waits for another queue.
    pub(super) work: u64,
    pub(super) waiting: u64,
    /// Textures they named, once a submission each, and what these would have lacked: a texture at all,
    /// levels the budget took, levels whose pages are there by now, contents heard of, contents nobody
    /// heard of, a turn.
    pub(super) sources: u64,
    pub(super) empty: u64,
    pub(super) small: u64,
    pub(super) coarse: u64,
    pub(super) behind: u64,
    pub(super) silent: u64,
    pub(super) turn: u64,
    /// Those of them that only lacked levels, which wait for the work in flight that reads them.
    pub(super) flight: u64,
    /// Left to the usual way for want of [`BYTES`], and not compared for want of [`LOOKS`].
    pub(super) put_off: u64,
    pub(super) unseen: u64,
    pub(super) bytes: u64,
    /// Ranges with textures in them that such dispatches wrote, heard of after they had run.
    pub(super) written: u64,
    pub(super) submissions: u64,
    pub(super) time: Duration,
    pub(super) longest: Duration,
}

pub(in crate::native) struct Keeps<B: PresentBackend + DescriptorBackend> {
    pub(super) on: bool,
    /// The title's frame at the last submission, and how many different ones there were.
    frame: u64,
    picture: u64,
    scratch: Option<KeptWork<B>>,
    /// The sync a texture was last compared for, by its key.
    looked: FastMap<usize, u64>,
    /// What was read for those that wait for their turn: the copy they have is not known to hold it until then, and
    /// they are not to be read again, and wait anew, with every submission.
    asked: FastMap<usize, Hash>,
    /// What such dispatches write near a texture: until which work it is done, once that is with the
    /// queue, and the range.
    writes: Vec<(Option<u64>, usize, usize)>,
    /// The mark of the work that was with the queue before each of the last submissions, by the sync it had.
    marks: VecDeque<(u64, Option<u64>)>,
    /// For textures that lack levels or wait: the submission being made, and the last one before it that read
    /// them through the heap.
    before: FastMap<usize, (u64, u64)>,
    /// What is left of [`BYTES`] for this picture.
    pub(super) left: usize,
    pub(super) counts: Counts,
    said: Instant,
}

impl<B: PresentBackend + DescriptorBackend> Default for Keeps<B> {
    fn default() -> Self {
        Self {
            on: baremetal_core::switches::KEPT_WORK.on(),
            frame: 0,
            picture: 0,
            scratch: None,
            looked: FastMap::default(),
            asked: FastMap::default(),
            writes: Vec::new(),
            marks: VecDeque::new(),
            before: FastMap::default(),
            left: BYTES,
            counts: Counts::default(),
            said: Instant::now(),
        }
    }
}

/// The work of one submission whose result is kept, and what it names.
pub(in crate::native) struct KeptWork<B: PresentBackend + DescriptorBackend> {
    pub(in crate::native) picture: u64,
    scan: HeapDrawScan<B>,
    heaps: Vec<Rc<NativeHeap<B>>>,
    /// Entries of the tables: which of `heaps`, and the entry.
    entries: FastSet<(u32, u32)>,
    work: u64,
    waiting: u64,
    since: Instant,
}

impl<B: PresentBackend + DescriptorBackend> KeptWork<B> {
    fn heap(&mut self, heap: &Rc<NativeHeap<B>>) -> u32 {
        let at = self.heaps.iter().position(|h| Rc::ptr_eq(h, heap)).unwrap_or_else(|| {
            self.heaps.push(heap.clone());
            self.heaps.len() - 1
        });
        at as u32
    }

    /// A draw or dispatch (`dispatch`) of pipeline `b` whose result is kept.
    pub(in crate::native) fn visit<'a>(
        &mut self,
        title: &Title<B>,
        b: &Binding,
        heap: Option<&Rc<NativeHeap<B>>>,
        roots: impl Iterator<Item = (usize, RootRef<'a, B>)> + Clone,
        indirect: Option<u64>,
        dispatch: bool,
    ) where
        B: 'a,
    {
        self.work += 1;
        for (slot, root) in roots.clone() {
            let RootRef::Table(table, at) = root else { continue };
            if table.kind != HeapKind::Resource {
                continue;
            }
            let entries = entries_of(b, slot);
            let heap = self.heap(table);
            self.entries.extend((at..at.saturating_add(entries).min(table.count)).map(|i| (heap, i as u32)));
        }
        let Some(heap) = heap.filter(|_| is_scanned(b)) else { return };
        if dispatch {
            self.scan.visit_dispatch(title, b, heap, roots, indirect);
        } else {
            self.scan.visit_draw(title, b, heap, roots, indirect);
        }
    }

    /// The same for all such work in `list`.
    pub(in crate::native) fn visit_list(&mut self, title: &Title<B>, list: &NativeList<B>) {
        let picture = self.picture;
        self.visit_those(title, list, |b| keeps_result(b, picture));
    }

    fn visit_those(&mut self, title: &Title<B>, list: &NativeList<B>, kept: impl Fn(&Binding) -> bool) {
        for cmd in &list.cmds {
            let (b, root, heap, indirect, dispatch) = match cmd {
                Cmd::Dispatch { pso, root, heaps, indirect, .. } => {
                    let Some(b) = &pso.binding else { continue };
                    (b, root, &heaps.0, *indirect, true)
                }
                Cmd::Draw { binding: Some(b), root, heaps, targets, indirect, .. } if targets.depth.is_none() => (&**b, root, &heaps.0, *indirect, false),
                _ => continue,
            };
            if kept(b) {
                let roots = root.iter().enumerate().filter_map(|(i, r)| Some((i, RootRef::from_root(r.as_ref()?))));
                self.visit(title, b, heap.as_ref(), roots, indirect, dispatch);
            }
        }
    }
}

/// Whether the result of a draw or dispatch of pipeline `b` in picture `picture` is taken to be kept.
pub(in crate::native) fn keeps_result(b: &Binding, picture: u64) -> bool {
    b.runs.keeps(picture) || composes(b)
}

/// Whether `b` composes pictures of the textures of a table's records: at a few pictures a second there are pages
/// to paint in every one of them for as long as somebody drives, and each page is painted once all the same.
fn composes(b: &Binding) -> bool {
    b.texture_records.of_records() || b.ps.as_ref().is_some_and(|p| p.texture_records.of_records())
}

/// How many entries the shaders reach of the table at root `slot`.
fn entries_of(b: &Binding, slot: usize) -> usize {
    let of = |b: &Binding| b.table_entries.iter().filter(|e| usize::from(e.0) == slot).map(|e| e.1).max().unwrap_or(0);
    of(b).max(b.ps.as_ref().map_or(0, |p| of(p)))
}

/// What a source lacks.
#[derive(Clone, Copy, Default)]
struct Lack {
    empty: bool,
    small: bool,
    coarse: bool,
    behind: bool,
    turn: bool,
}

impl<B: PresentBackend + DescriptorBackend> Title<B> {
    /// A look at the submission being made for work whose result is kept; `None` when the gate is off.
    /// What waits for another queue is in it already.
    pub(in crate::native) fn kept_work(&mut self) -> Option<KeptWork<B>> {
        self.hear_kept_writes();
        let keeps = &mut self.once.keeps;
        if !keeps.on {
            return None;
        }
        let frame = crate::frame::current();
        if keeps.frame != frame || keeps.picture == 0 {
            (keeps.frame, keeps.picture, keeps.left) = (frame, keeps.picture + 1, BYTES);
        }
        keeps.marks.truncate(MARKS - 1);
        keeps.marks.push_front((self.sync_serial.saturating_add(1), self.host.backend.work_mark()));
        let (picture, scratch) = (keeps.picture, keeps.scratch.take());
        let (memory, maps) = (self.host.memory(), self.host.mapping_list().1);
        let mut work = match scratch {
            Some(mut w) => {
                w.scan.clear_reuse_with_maps(memory, true, maps);
                w
            }
            None => KeptWork {
                picture,
                scan: HeapDrawScan::new_fast_with_maps(memory, true, maps),
                heaps: Vec::new(),
                entries: FastSet::default(),
                work: 0,
                waiting: 0,
                since: Instant::now(),
            },
        };
        (work.picture, work.since) = (picture, Instant::now());
        work.scan.name_all_again();
        for list in self.held.segments() {
            work.visit_those(self, list, |b| b.runs.is_kept() || composes(b));
        }
        work.waiting = work.work;
        Some(work)
    }

    /// Makes what `work` names whole and up to date before its submission: called before the sync.
    pub(in crate::native) fn keep_work(&mut self, mut work: KeptWork<B>) {
        let mut counts = std::mem::take(&mut self.once.keeps.counts);
        counts.submissions += 1;
        counts.work += work.work;
        counts.waiting += work.waiting;
        let mut entries: Vec<(u32, u32)> = work.entries.drain().collect();
        for (heap, indices, ..) in work.scan.take_found() {
            let heap = work.heap(&heap);
            entries.extend(indices.into_iter().map(|i| (heap, i as u32)));
        }
        entries.sort_unstable();
        entries.dedup();
        if !entries.is_empty() {
            self.keep_entries(&work.heaps, &entries, &mut counts);
        }
        work.heaps.clear();
        (work.work, work.waiting) = (0, 0);
        let time = work.since.elapsed();
        counts.time += time;
        counts.longest = counts.longest.max(time);
        let keeps = &mut self.once.keeps;
        keeps.before.clear();
        keeps.scratch = Some(work);
        keeps.counts = counts;
        keeps.say();
    }

    /// The ranges written by work that has run by now are heard of.
    fn hear_kept_writes(&mut self) {
        if self.once.keeps.writes.is_empty() {
            return;
        }
        let mark = self.host.backend.work_mark();
        let mut ran = Vec::new();
        self.once.keeps.writes.retain_mut(|(until, lo, hi)| {
            *until = until.or(mark);
            let done = until.is_some_and(|m| self.host.backend.work_done(m));
            if done {
                ran.push((*lo, *hi));
            }
            !done
        });
        self.once.keeps.counts.written += ran.len() as u64;
        for (lo, hi) in ran {
            let why = if hi - lo <= SURE { marks::Suspect::Written } else { marks::Suspect::Mapped };
            self.touched(&[(lo, hi)], why);
        }
    }

    fn keep_entries(&mut self, heaps: &[Rc<NativeHeap<B>>], entries: &[(u32, u32)], counts: &mut Counts) {
        let records: Vec<[u8; 12]> = entries.iter().map(|&(h, i)| self.host.entry_record(&heaps[h as usize], i as usize)).collect();
        let mut writes = Vec::new();
        let shown: Vec<_> = {
            let views = view_records();
            let mut shown = |record: &[u8; 12]| match views.get(*record).ok()? {
                &View::Shader(resource, _) if resource != 0 => Some((resource, None)),
                View::Placed(false, res, d) if res[0] > 1 => {
                    let address = u64::from(d[10]) | u64::from(d[11]) << 32;
                    Some((super::placed_key(address, res), Some((address, *res))))
                }
                view @ (View::Unordered(..) | View::Placed(true, ..)) => {
                    let (at, len) = self.host.view_buffer(view)?;
                    if marks::textured(at as usize, len as usize) {
                        writes.push((None, at as usize, at as usize + len as usize));
                    }
                    None
                }
                _ => None,
            };
            records.iter().map(&mut shown).collect()
        };
        writes.sort_unstable();
        writes.dedup();
        writes.truncate(WRITES - self.once.keeps.writes.len().min(WRITES));
        self.once.keeps.writes.append(&mut writes);
        let stamp = self.sync_serial.saturating_add(1);
        self.once.forget_before(stamp);
        let (mut seen, mut looks, mut left) = (FastSet::default(), Vec::new(), self.once.keeps.left);
        for (&(heap, index), shown) in entries.iter().zip(shown) {
            let Some((key, placed)) = shown else { continue };
            // A buffer of the title's, or a texture that is neither made nor to be made.
            if placed.is_none() && !self.host.knows(key) && !self.pending.contains_key(&key) && !self.host.is_covered(key) {
                continue;
            }
            let (heap, index) = (&heaps[heap as usize], index as usize);
            // A covered copy that is held and shown keeps its picture (`kept.rs`), as for all other work.
            let gone = self.host.texture_at(key).is_none() || self.host.is_covered(key) && heap.shows_at(index) != Some(key);
            if gone {
                self.make_for_heap_read(key, placed);
                if heap.shows_at(index) != Some(key) {
                    self.host.mirror_index(heap, index);
                }
            }
            if !seen.insert(key) {
                continue;
            }
            let owner = self.owner_of(key);
            let owner = self.sharing_object(owner).unwrap_or(owner);
            if owner != key && !seen.insert(owner) {
                continue;
            }
            self.keep_source(key, owner, gone, stamp, &mut left, &mut looks, counts);
        }
        self.keep_unheard(looks, stamp, &mut left, counts);
        self.once.keeps.left = left;
    }

    /// The submission being made reads texture `key` through the heap, which sync `last` was the last to before it.
    pub(super) fn read_before(&mut self, key: usize, last: Option<u64>) {
        let stamp = self.sync_serial.saturating_add(1);
        let lacks = || self.trimmed.contains(&key) || self.shrunk.contains(&key) || self.incoming.is_coming(key);
        if self.once.keeps.on
            && let Some(last) = last.filter(|&l| l < stamp)
            && lacks()
        {
            self.once.keeps.before.insert(key, (stamp, last));
        }
    }

    /// Whether work the GPU still has to do reads the copy of texture `key`, which sync `last` was the last to name in
    /// a heap: it would meet another host texture in that entry before it has it, and read nothing (`swap.rs`).
    fn in_flight(&self, key: usize, last: Option<u64>) -> bool {
        if !self.incoming.swap.on || !self.work_runs() {
            return false;
        }
        if self.textures.get(&key).is_some_and(|t| t.last_named_epoch > self.retired_epoch) {
            return true;
        }
        // The first look after it had its work's mark, or a later one.
        let marks = &self.once.keeps.marks;
        let mark = last.and_then(|last| marks.get(marks.partition_point(|m| m.0 > last).checked_sub(1)?)?.1);
        mark.is_some_and(|m| !self.host.backend.work_done(m))
    }

    #[allow(clippy::too_many_arguments)]
    fn keep_source(&mut self, key: usize, owner: usize, gone: bool, stamp: u64, left: &mut usize, looks: &mut Vec<(u64, usize, bool)>, counts: &mut Counts) {
        let Some(t) = self.textures.get_mut(&owner) else {
            counts.empty += u64::from(gone);
            return;
        };
        t.used = self.budget.serial.saturating_add(1);
        let (own, bytes) = (t.kept_from_memory() || t.info.render_target() || t.info.written_kind(), t.sync_size());
        let last = self.heap_read.insert(owner, stamp);
        self.heap_read.insert(key, stamp);
        let last = match last {
            Some(at) if at == stamp => self.once.keeps.before.get(&owner).filter(|b| b.0 == stamp).map(|b| b.1),
            last => last,
        };
        if own {
            // What the GPU drew there is no copy of title memory.
            return;
        }
        counts.sources += 1;
        let t = &self.textures[&owner];
        let lack = Lack {
            empty: gone || t.uploads == 0,
            small: self.shrunk.contains(&owner),
            coarse: self.trimmed.contains(&owner)
                && mapped_mip_drop(&t.info, &self.host.memory(), t.info.dropped_levels()).is_some_and(|d| d < t.dropped),
            behind: self.marks.suspects.contains_key(&owner),
            turn: self.incoming.is_coming(owner),
        };
        for (n, lacks) in [
            (&mut counts.empty, lack.empty),
            (&mut counts.small, lack.small),
            (&mut counts.coarse, lack.coarse),
            (&mut counts.behind, lack.behind),
            (&mut counts.turn, lack.turn),
        ] {
            *n += u64::from(lacks);
        }
        // Of one never filled no more is read than there is, submission after submission.
        let bytes = if t.uploads > 0 { bytes } else { self.host.memory().mapped_len(t.info.memory as usize, bytes) };
        let flies = !lack.empty && self.in_flight(owner, last);
        // What waits for its turn, as far as anybody heard, is the same picture with other levels.
        let turn = lack.turn && !(flies && self.incoming.swap.is_current(owner));
        if t.uploads > 0 && !lack.behind && !turn {
            looks.push((self.once.keeps.looked.get(&owner).copied().unwrap_or(0), owner, flies));
        }
        if flies && !lack.behind && !turn {
            if lack.small || lack.coarse || lack.turn {
                counts.flight += 1;
                self.make_whole(owner, false);
            }
        } else if lack.empty || lack.small || lack.coarse || lack.behind || lack.turn {
            self.keep_whole(owner, lack.behind || lack.turn, flies, bytes, stamp, left, counts);
        }
    }

    /// The sync of `stamp` makes texture `key` whole, and reads it again with `read`, out of turn. If it `flies`,
    /// new contents go into the copy that is shown, and finer levels wait.
    #[allow(clippy::too_many_arguments)]
    fn keep_whole(&mut self, key: usize, read: bool, flies: bool, bytes: usize, stamp: u64, left: &mut usize, counts: &mut Counts) {
        if *left == 0 {
            counts.put_off += 1;
            return;
        }
        *left = left.saturating_sub(bytes);
        counts.bytes += bytes as u64;
        if !flies {
            self.once.read_out_of_turn(key, stamp);
        }
        self.make_whole(key, read);
    }

    /// Compares the sources nothing was heard of with their memory: a changed one is read again.
    fn keep_unheard(&mut self, mut looks: Vec<(u64, usize, bool)>, stamp: u64, left: &mut usize, counts: &mut Counts) {
        looks.sort_unstable();
        counts.unseen += looks.len().saturating_sub(LOOKS) as u64;
        looks.truncate(LOOKS);
        let pools = self.host.memory();
        for (_, key, flies) in looks {
            let Some(t) = self.textures.get(&key) else { continue };
            let bytes = t.sync_size();
            let same = marks::same(&pools, t, &mut self.marks.scratch);
            self.once.keeps.looked.insert(key, stamp);
            let mut changed = same == Some(false);
            if !changed {
                self.once.keeps.asked.remove(&key);
            } else if let Some(now) = marks::now(&pools, t, &mut self.marks.scratch) {
                changed = self.once.keeps.asked.insert(key, now) != Some(now) || !self.incoming.is_coming(key);
            }
            if changed {
                counts.silent += 1;
                self.keep_whole(key, true, flies, bytes, stamp, left, counts);
            }
        }
        if self.once.keeps.asked.len() > 1024 {
            self.once.keeps.asked.clear();
        }
        let looked = &mut self.once.keeps.looked;
        if looked.len() > 4096 {
            looked.retain(|_, at| stamp.saturating_sub(*at) < super::HEAP_READ_KEEP);
        }
    }
}

impl<B: PresentBackend + DescriptorBackend> Keeps<B> {
    /// How many things it remembers.
    #[cfg(test)]
    pub(super) fn remembered(&self) -> usize {
        self.looked.len() + self.asked.len() + self.writes.len() + self.marks.len() + self.before.len()
    }

    fn say(&mut self) {
        if self.said.elapsed().as_secs() < 10 {
            return;
        }
        self.said = Instant::now();
        let c = std::mem::take(&mut self.counts);
        tracing::info!(
            picture = self.picture,
            submissions = c.submissions,
            kept_work = c.work,
            kept_waiting = c.waiting,
            kept_sources = c.sources,
            kept_empty = c.empty,
            kept_small = c.small,
            kept_coarse = c.coarse,
            kept_behind = c.behind,
            kept_silent = c.silent,
            kept_turn = c.turn,
            kept_flight = c.flight,
            kept_put_off = c.put_off,
            kept_unseen = c.unseen,
            kept_kib = c.bytes >> 10,
            kept_written = c.written,
            kept_us = c.time.as_micros() as u64,
            kept_us_longest = c.longest.as_micros() as u64,
            "work whose result is kept, since the last line"
        );
    }
}

#[cfg(test)]
#[path = "keeps_tests.rs"]
mod tests;
