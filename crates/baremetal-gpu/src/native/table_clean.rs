//! Clean tables are valid only while preparing one submission. Plain title stores have no
//! notification; the next submission must read the records again, even with unchanged epochs.
//! Entries found clean are kept as ranges, so a table overlapping earlier ones reads only the rest.
use baremetal_core::fast_hash::HashMap;
use std::{cell::{Cell, RefCell, RefMut}, collections::BTreeMap, ops::Range};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Dependencies {
    pub memory: u64,
    pub resources: u64,
    pub spans: u64,
}

pub(super) type Table = (u64, *const (), usize, usize); // title address, heap identity, first, end

type Heap = (u64, *const ());

/// The entries of one heap found clean under one set of dependencies: disjoint, merged ranges
/// `start -> end`. A mark under other dependencies replaces them (older marks are only dropped).
#[derive(Default)]
struct Clean {
    dependencies: Option<Dependencies>,
    ranges: BTreeMap<usize, usize>,
    written: HashMap<(usize, usize), Written>,
}

#[derive(Default)]
pub(super) struct Written {
    pub records: Vec<[u8; 12]>,
    pub keys: Vec<usize>,
    pub written_epoch: u64,
}

#[derive(Default)]
pub(super) struct CleanTables {
    active: Cell<bool>,
    entries: RefCell<HashMap<Heap, Clean>>,
    /// Tables the ordered (batched) path read only in part: the slots it still has to settle.
    partial: RefCell<HashMap<Table, (Dependencies, Range<usize>)>>,
    scratch: RefCell<Vec<(usize, usize)>>,
    /// Cleared ones, for the next tables.
    room: RefCell<Vec<Written>>,
}

pub(super) struct Preparation<'a>(&'a CleanTables);

impl Drop for Preparation<'_> {
    fn drop(&mut self) {
        self.0.active.set(false);
        self.0.clear();
    }
}

impl CleanTables {
    /// Heaps whose maps are kept from one submission to the next, and written tables.
    const HEAPS: usize = 16;
    const ROOM: usize = 1024;

    /// Forgets every table. The memory it was noted in stays for the next submission.
    fn clear(&self) {
        let mut entries = self.entries.borrow_mut();
        for clean in entries.values_mut() {
            clean.dependencies = None;
            clean.ranges.clear();
            self.make_room(clean);
        }
        if entries.len() > Self::HEAPS {
            entries.clear();
        }
        self.partial.borrow_mut().clear();
    }

    fn make_room(&self, clean: &mut Clean) {
        let mut room = self.room.borrow_mut();
        for (_, mut written) in clean.written.drain() {
            if room.len() < Self::ROOM {
                written.records.clear();
                written.keys.clear();
                written.written_epoch = 0;
                room.push(written);
            }
        }
    }

    pub fn begin(&self, enabled: bool) -> Preparation<'_> {
        self.clear();
        self.active.set(enabled);
        Preparation(self)
    }

    #[cfg(test)]
    pub fn contains(&self, table: Table, dependencies: Dependencies) -> bool {
        self.gaps(table, dependencies).is_empty()
    }

    /// The parts of `table` not known clean under `dependencies`, in order. Give the vector back
    /// to [`Self::recycle`] when done.
    pub fn gaps(&self, (addr, id, first, end): Table, dependencies: Dependencies) -> Vec<(usize, usize)> {
        let mut gaps = std::mem::take(&mut *self.scratch.borrow_mut());
        gaps.clear();
        if first >= end {
            return gaps;
        }
        let entries = self.entries.borrow();
        let clean = entries.get(&(addr, id)).filter(|c| self.active.get() && c.dependencies == Some(dependencies));
        let Some(clean) = clean else {
            gaps.push((first, end));
            return gaps;
        };
        // Disjoint merged ranges have strictly increasing ends. Walk back from
        // one upper bound, then restore the order in which mirrors must run.
        let mut until = end;
        for (&a, &b) in clean.ranges.range(..end).rev() {
            if b <= first {
                break;
            }
            if b < until {
                gaps.push((b, until));
            }
            until = a;
            if until <= first {
                break;
            }
        }
        if first < until {
            gaps.push((first, until));
        }
        gaps.reverse();
        gaps
    }

    pub fn recycle(&self, gaps: Vec<(usize, usize)>) {
        *self.scratch.borrow_mut() = gaps;
    }

    pub fn mark(&self, (addr, id, first, end): Table, dependencies: Dependencies) {
        if !self.active.get() || first >= end {
            return;
        }
        self.partial.borrow_mut().remove(&(addr, id, first, end));
        let mut entries = self.entries.borrow_mut();
        let clean = entries.entry((addr, id)).or_default();
        if clean.dependencies != Some(dependencies) {
            clean.ranges.clear();
            self.make_room(clean);
            clean.dependencies = Some(dependencies);
        }
        // Extend the left neighbour in place. Only absorbed ranges to
        // its right need removing. No temporary list of touching keys.
        let mut merged_end = end;
        while let Some((&a, b)) = clean.ranges.range_mut(..=end).next_back()
            && *b >= first
        {
            if a <= first {
                *b = (*b).max(merged_end);
                return;
            }
            merged_end = merged_end.max(*b);
            clean.ranges.remove(&a);
        }
        clean.ranges.insert(first, merged_end);
    }

    pub fn written(
        &self,
        (addr, id, first, end): Table,
        dependencies: Dependencies,
    ) -> Option<RefMut<'_, Written>> {
        if !self.active.get() {
            return None;
        }
        RefMut::filter_map(self.entries.borrow_mut(), |entries| {
            let clean = entries.get_mut(&(addr, id))?;
            if clean.dependencies != Some(dependencies)
                || !clean.ranges.range(..=first).next_back().is_some_and(|(_, &e)| e >= end)
            {
                return None;
            }
            Some(clean.written.entry((first, end)).or_insert_with(|| self.room.borrow_mut().pop().unwrap_or_default()))
        }).ok()
    }

    /// Takes `table` out of the clean ranges and notes the `ordered` slots the batched path settled.
    pub fn mark_partial(&self, table: Table, dependencies: Dependencies, ordered: Range<usize>) {
        if !self.active.get() {
            return;
        }
        let (addr, id, first, end) = table;
        if let Some(clean) = self.entries.borrow_mut().get_mut(&(addr, id)) {
            Self::cut(clean, first, end);
        }
        self.partial.borrow_mut().insert(table, (dependencies, ordered));
    }

    pub fn ordered_slots(&self, table: Table, dependencies: Dependencies) -> Option<Range<usize>> {
        match self.partial.borrow().get(&table) {
            Some((saved, ordered)) if self.active.get() && *saved == dependencies => Some(ordered.clone()),
            _ => None,
        }
    }

    pub fn invalidate(&self, heap: u64, first: usize, end: usize) {
        if !self.active.get() {
            return;
        }
        for (&(addr, _), clean) in self.entries.borrow_mut().iter_mut() {
            if addr == heap {
                Self::cut(clean, first, end);
            }
        }
        self.partial.borrow_mut().retain(|&(h, _, a, b), _| h != heap || end <= a || b <= first);
    }

    fn cut(clean: &mut Clean, first: usize, end: usize) {
        clean.written.retain(|&(a, b), _| end <= a || b <= first);
        let hit: Vec<(usize, usize)> = clean
            .ranges
            .range(..end)
            .rev()
            .take_while(|&(_, &e)| e > first)
            .map(|(&s, &e)| (s, e))
            .collect();
        for (s, e) in hit {
            clean.ranges.remove(&s);
            if s < first {
                clean.ranges.insert(s, first);
            }
            if end < e {
                clean.ranges.insert(end, e);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn boundaries_dependencies_and_overlapping_writes() {
        let clean = CleanTables::default();
        let deps = Dependencies { memory: 1, resources: 2, spans: 3 };
        let heap = std::ptr::dangling::<()>();
        let table = (100, heap, 4, 16);
        clean.mark(table, deps);
        assert!(!clean.contains(table, deps));
        {
            let _scope = clean.begin(true);
            clean.mark(table, deps);
            assert!(clean.contains(table, deps));
            assert!(!clean.contains((100, heap, 4, 17), deps));
            assert!(!clean.contains((101, heap, 4, 16), deps));
            assert!(!clean.contains((100, std::ptr::null(), 4, 16), deps));
            for changed in [Dependencies { memory: 2, ..deps }, Dependencies { resources: 3, ..deps }, Dependencies { spans: 4, ..deps }] {
                assert!(!clean.contains(table, changed));
            }
            for range in [(100, 0, 4), (100, 16, 20), (101, 4, 16)] {
                clean.invalidate(range.0, range.1, range.2);
                assert!(clean.contains(table, deps));
            }
            for range in [(3, 5), (15, 17), (5, 6), (0, 20)] {
                clean.mark(table, deps);
                clean.invalidate(100, range.0, range.1);
                assert!(!clean.contains(table, deps));
            }
            clean.mark(table, deps);
            clean.mark_partial(table, deps, 2..3);
            assert!(!clean.contains(table, deps));
            assert_eq!(clean.ordered_slots(table, deps), Some(2..3));
            assert_eq!(clean.ordered_slots(table, Dependencies { memory: 2, ..deps }), None);
            clean.invalidate(100, 8, 9);
            assert_eq!(clean.ordered_slots(table, deps), None);
            clean.mark(table, deps);
        }
        assert!(!clean.contains(table, deps));
        let _scope = clean.begin(true);
        assert!(!clean.contains(table, deps));
    }

    #[test]
    fn overlapping_tables_leave_only_the_unread_part() {
        let clean = CleanTables::default();
        let deps = Dependencies { memory: 1, resources: 2, spans: 3 };
        let _scope = clean.begin(true);
        let h = std::ptr::dangling::<()>();
        assert_eq!(clean.gaps((7, h, 10, 26), deps), [(10, 26)]);
        clean.mark((7, h, 10, 26), deps);
        assert_eq!(clean.gaps((7, h, 14, 30), deps), [(26, 30)]);
        assert_eq!(clean.gaps((7, h, 4, 12), deps), [(4, 10)]);
        assert_eq!(clean.gaps((7, h, 4, 40), deps), [(4, 10), (26, 40)]);
        assert!(clean.gaps((7, h, 12, 20), deps).is_empty());
        assert_eq!(clean.gaps((8, h, 12, 20), deps), [(12, 20)]);
        clean.mark((7, h, 30, 40), deps);
        clean.mark((7, h, 26, 30), deps);
        assert!(clean.gaps((7, h, 10, 40), deps).is_empty());
        clean.invalidate(7, 20, 22);
        assert_eq!(clean.gaps((7, h, 10, 40), deps), [(20, 22)]);
        assert!(clean.gaps((7, h, 10, 20), deps).is_empty() && clean.gaps((7, h, 22, 40), deps).is_empty());
        let other = Dependencies { spans: 4, ..deps };
        assert_eq!(clean.gaps((7, h, 10, 12), other), [(10, 12)]);
        clean.mark((7, h, 10, 12), other);
        assert_eq!(clean.gaps((7, h, 10, 40), deps), [(10, 40)], "marks under other dependencies replace the old");
    }

    /// What one submission noted is gone in the next, though its memory is used again.
    #[test]
    fn a_new_scope_starts_as_one_never_used() {
        let kept = CleanTables::default();
        let mut n = 0x9e37_79b9_7f4a_7c15u64;
        let mut below = |m: usize| {
            n ^= n << 13;
            n ^= n >> 7;
            n ^= n << 17;
            (n >> 11) as usize % m
        };
        let mut found = 0;
        for _ in 0..600 {
            let fresh = CleanTables::default();
            let _scopes = (kept.begin(true), fresh.begin(true));
            for _ in 0..below(80) {
                let first = below(6) * 8;
                let table = (1 + below(12) as u64, std::ptr::without_provenance(1 + below(2)), first, first + 1 + below(20));
                let deps = Dependencies { memory: below(8) as u64 / 7, resources: 1, spans: 1 };
                match below(6) {
                    0..3 => [&kept, &fresh].iter().for_each(|t| t.mark(table, deps)),
                    3 => [&kept, &fresh].iter().for_each(|t| t.invalidate(table.0, table.2, table.3)),
                    _ => {}
                }
                let (a, b) = (kept.written(table, deps), fresh.written(table, deps));
                assert_eq!(a.is_some(), b.is_some());
                if let (Some(mut a), Some(mut b)) = (a, b) {
                    assert_eq!((&a.records, &a.keys, a.written_epoch), (&b.records, &b.keys, b.written_epoch));
                    let note = below(200);
                    for w in [&mut *a, &mut *b] {
                        w.records.push([note as u8; 12]);
                        w.keys.push(note);
                        w.written_epoch = note as u64;
                    }
                    found += 1;
                }
                assert_eq!(kept.gaps(table, deps), fresh.gaps(table, deps));
            }
        }
        assert!(found > 2000, "{found}");
    }

    #[test]
    fn disabled_never_skips() {
        let clean = CleanTables::default();
        let _scope = clean.begin(false);
        let deps = Dependencies { memory: 1, resources: 1, spans: 1 };
        let h = std::ptr::dangling::<()>();
        clean.mark((1, h, 0, 16), deps);
        assert!(!clean.contains((1, h, 0, 16), deps));
    }

    #[test]
    fn gaps_stay_ascending_across_bridges_and_suffixes() {
        let clean = CleanTables::default();
        let _scope = clean.begin(true);
        let deps = Dependencies { memory: 1, resources: 2, spans: 3 };
        let id = std::ptr::dangling::<()>();
        let t = |a, b| (7, id, a, b);
        for (a, b) in [(20, 27), (40, 50), (2, 7), (12, 14), (29, 31)] {
            clean.mark(t(a, b), deps);
        }
        assert_eq!(clean.gaps(t(3, 41), deps), [(7, 12), (14, 20), (27, 29), (31, 40)]);
        clean.mark(t(7, 29), deps);
        assert_eq!(clean.gaps(t(0, 60), deps), [(0, 2), (31, 40), (50, 60)]);
        clean.mark(t(30, 40), deps);
        clean.invalidate(7, 11, 41);
        assert_eq!(clean.gaps(t(8, 53), deps), [(11, 41), (50, 53)]);
        assert_eq!(clean.gaps(t(7, 45), Dependencies { memory: 2, ..deps }), [(7, 45)]);
    }
}
