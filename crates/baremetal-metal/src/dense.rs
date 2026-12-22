//! Dense descriptor-heap ownership: what each entry names, as a small id into a per-heap slab of
//! allocations with reference counts, instead of a hash map by entry index and another by
//! allocation pointer. An entry that keeps naming an allocation the heap already holds (the pool
//! buffer of every buffer view into one pool) costs an index and an increment: no hash, no retain,
//! no allocation.
//!
//! The residency rules of `Heap::commit_set` are kept by construction:
//! - each allocation carries the membership Metal last saw (`committed`); [`Dense::reconcile`]
//!   compares it with the desired one (`count != 0`) and issues at most one add or one remove per
//!   allocation, never both, never an add of a member or a remove of a non-member;
//! - an allocation no entry names any more stays owned by its slab slot until
//!   [`Dense::finish_commit`], which the caller runs only after the set was published, so a
//!   pending removal always names a live object and its address cannot be reused meanwhile.
use baremetal_core::fast_hash::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

const PAGE: usize = 4096;

/// Read-only texture entries by heap slot. Buffer and null writes also clear
/// this flag, often tens of thousands of times between presentations. Keep
/// empty heaps allocation-free and allocate 512 bytes per touched page.
pub(crate) struct ReadOnly {
    pages: Vec<Option<Box<[u64; PAGE / 64]>>>,
    slots: usize,
    count: usize,
}

impl ReadOnly {
    pub(crate) fn new(slots: usize) -> Self {
        Self { pages: Vec::new(), slots, count: 0 }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub(crate) fn insert(&mut self, index: usize) -> bool {
        debug_assert!(index < self.slots);
        if self.pages.is_empty() {
            self.pages.resize_with(self.slots.div_ceil(PAGE), || None);
        }
        let page = self.pages[index / PAGE].get_or_insert_with(|| Box::new([0; PAGE / 64]));
        let word = &mut page[index % PAGE / 64];
        let bit = 1u64 << (index % 64);
        let changed = *word & bit == 0;
        *word |= bit;
        self.count += usize::from(changed);
        changed
    }

    pub(crate) fn remove(&mut self, &index: &usize) -> bool {
        let Some(Some(page)) = self.pages.get_mut(index / PAGE) else { return false };
        let word = &mut page[index % PAGE / 64];
        let bit = 1u64 << (index % 64);
        if *word & bit == 0 { return false; }
        *word &= !bit;
        self.count -= 1;
        true
    }

    pub(crate) fn contains(&self, &index: &usize) -> bool {
        self.pages.get(index / PAGE).and_then(Option::as_ref)
            .is_some_and(|p| p[index % PAGE / 64] & (1u64 << (index % 64)) != 0)
    }
}

/// Pages and their bytes made by every live heap (`BAREMETAL_TRACE_MEMORY`).
static PAGES: AtomicUsize = AtomicUsize::new(0);
static PAGE_BYTES: AtomicUsize = AtomicUsize::new(0);

/// The pages all live dense heaps have made, and their bytes.
#[cfg(target_vendor = "apple")]
pub(crate) fn pages_live() -> (usize, usize) {
    (PAGES.load(Relaxed), PAGE_BYTES.load(Relaxed))
}
/// Allocations remembered without hashing: the pools a ring heap's fresh entries alternate over.
const RECENT: usize = 4;

/// How much a heap's residency set may hold ([`Dense::reconcile_within`]): bytes in all, bytes
/// added at one commit, and the device's free bytes under which a commit adds nothing. On the phone a set that held nearly all of the GPU's memory (6.3
/// GB of 11, file-backed pool windows included) hung in the kernel while a commit at world entry
/// wired gigabytes with 170 MB free (Boot C, launch 1797575482).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SetLimit {
    pub bytes: u64,
    pub step: u64,
    pub floor: u64,
}

impl SetLimit {
    /// No limit: every allocation entries name is in the set.
    pub const NONE: SetLimit = SetLimit { bytes: u64::MAX, step: u64::MAX, floor: 0 };

    /// Bytes a commit may add: what one kernel call wires. 256 MiB at world entry, with about 150
    /// MB free, hung as a whole set had (build 1752, launch 1797581105).
    pub const STEP: u64 = 64 << 20;
    /// Free memory of the device under which a commit adds nothing (it removes what goes, and is
    /// tried again), unless the switch gives another: both hangs came in commits that added while
    /// 110 to 180 MB was free.
    pub const FREE_FLOOR: u64 = 300 << 20;

    /// The limit for a device of `memory` bytes: none from 32 GiB (the Macs that have sets by
    /// default), else three eighths of the memory, and [`Self::STEP`] added a commit.
    pub fn for_memory(memory: u64) -> SetLimit {
        if memory == 0 || memory >= 32 << 30 {
            return SetLimit::NONE;
        }
        SetLimit { bytes: memory / 8 * 3, step: Self::STEP, floor: Self::FREE_FLOOR }
    }

    /// This limit for a commit made with `free` bytes of the device free (`None`: not known):
    /// under its floor it adds nothing; no limit stays none.
    pub fn admitting(self, free: Option<u64>) -> SetLimit {
        match free {
            Some(free) if self != SetLimit::NONE && free < self.floor => SetLimit { step: 0, ..self },
            _ => self,
        }
    }

    /// A gone-run cleanup may retire allocations but should not force pending
    /// admissions into the driver. A small positive step still admits one large object.
    pub fn retirement_only(self) -> Self {
        Self { step: 0, ..self }
    }

    /// The limit `BAREMETAL_METAL_RESIDENCY_SETS` asks for: `heap:<cap>[:<floor>]` (or `pool:`, the
    /// same with the pool's queue set) in MiB, that
    /// much in all ([`Self::STEP`] added a commit) and no adds under that much free (0: never held
    /// back for memory). An empty, 0 or bad cap takes [`Self::for_memory`]'s, a missing or bad
    /// floor [`Self::FREE_FLOOR`]; no limit (32 GiB and up, unless a cap is given) takes no floor.
    pub fn for_switch(asked: Option<&str>, memory: u64) -> SetLimit {
        let mut limit = SetLimit::for_memory(memory);
        let Some(value) = asked.and_then(|v| {
            let v = v.trim();
            v.strip_prefix("heap:").or_else(|| v.strip_prefix("pool:")).or_else(|| v.strip_prefix("pool-relief:"))
        }) else {
            return limit;
        };
        let mut mib = value.split(':').map(|n| n.trim().parse::<u64>().ok());
        if let Some(cap) = mib.next().flatten().filter(|&cap| cap > 0) {
            limit = SetLimit { bytes: cap.saturating_mul(1 << 20), step: Self::STEP, floor: Self::FREE_FLOOR };
        }
        if let Some(floor) = mib.next().flatten().filter(|_| limit != SetLimit::NONE) {
            limit.floor = floor.saturating_mul(1 << 20);
        }
        limit
    }
}

/// Whether a heap set's commit may wait (`gfx::Metal::commit_heap`): while the last commit that
/// changed it was less than `gap` ago (`since_published`; `None`: never, so the first goes at once).
/// Every commit waits so, the steps of a set still filling and the release of retired allocations
/// included: launch 1797637683 froze at world entry in a commit, with 9 commits a frame (510 ms of
/// them) under the title lock, 1,500 entries changing a frame. Meanwhile the passes name what the
/// set does not hold themselves (`each_outside`).
pub fn commit_may_wait(since_published: Option<std::time::Duration>, gap: std::time::Duration) -> bool {
    since_published.is_some_and(|t| t < gap)
}

/// What a bind (a title thread writing descriptors) does once its heap's retired allocations and
/// views pass the bound (`gfx`'s `RETIRED_OBJECTS`), `retired` of them in all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Retired {
    /// The set has no changes: the retired views go, which asks nothing of the kernel.
    FlushViews,
    /// The next commit of a pass that uses the heap releases them (on the submit thread, at most
    /// a commit gap later); the bind does not commit.
    Wait,
    /// A heap no pass commits (written, never drawn with) holds them past `ceiling`: the bind
    /// commits, as the only bound left.
    Commit,
}

pub fn on_retired(dirty: bool, retired: usize, ceiling: usize) -> Retired {
    match (dirty, retired > ceiling) {
        (false, _) => Retired::FlushViews,
        (true, false) => Retired::Wait,
        (true, true) => Retired::Commit,
    }
}

/// What a reconciliation did, and what it left out of the set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reconciled {
    pub adds: u64,
    pub removes: u64,
    /// The bytes the set holds after it.
    pub bytes: u64,
    /// Allocations entries name that the set does not hold, and their bytes.
    pub outside: usize,
    pub outside_bytes: u64,
    /// The same by the kind the caller tells (`kind`: 0 to 3, asked once an allocation; Metal's
    /// heaps: bit 0 a texture, bit 1 over title memory, `crate::memory_trace::allocation_kind`).
    pub outside_kinds: [(usize, u64); 4],
    /// Commit again soon: an allocation left out had room but not this commit's step, or this
    /// commit added some by their own sizes while Metal's count of the set may leave more room.
    pub again: bool,
}

struct Slot<V> {
    /// Index into `allocations`; 0 names nothing.
    allocation: u32,
    view: Option<V>,
}

struct Allocation<R> {
    key: usize,
    resource: R,
    /// Entries naming it: the desired membership is `count != 0`.
    count: usize,
    /// Whether the residency set holds it as of the last reconciliation.
    committed: bool,
    /// Its kind for [`Reconciled::outside_kinds`], once asked.
    kind: Option<u8>,
}

/// What one entry write changed, for the heap's dirty flag and typed-view count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Change {
    /// An allocation went from no entries to one.
    pub added: bool,
    /// An allocation lost its last entry.
    pub retired: bool,
}

/// Slab IDs that have live entries but no published membership. During a
/// deferred commit only a small fraction of the heap usually needs naming.
/// One bit per slab ID, ordered like the original allocation walk.
#[derive(Default)]
struct Outside {
    words: Vec<u64>,
    count: usize,
}

impl Outside {
    fn insert(&mut self, id: u32) {
        let word = id as usize / 64;
        if word >= self.words.len() {
            self.words.resize(word + 1, 0);
        }
        let mask = 1u64 << (id % 64);
        debug_assert_eq!(self.words[word] & mask, 0);
        self.words[word] |= mask;
        self.count += 1;
    }

    fn remove(&mut self, id: u32) {
        let word = &mut self.words[id as usize / 64];
        let mask = 1u64 << (id % 64);
        debug_assert_ne!(*word & mask, 0);
        *word &= !mask;
        self.count -= 1;
    }
}

pub(crate) struct Dense<R, V> {
    pages: Vec<Option<Box<[Slot<V>]>>>,
    len: usize,
    /// For each allocation id, how many of its slots lie at or above
    /// the title boundary. Empty until the first partial query. Keeping
    /// this separate avoids touching the counts on ordinary title writes.
    boundary: usize,
    suffix: Vec<usize>,
    /// Slot 0 is never used: id 0 means "names nothing".
    allocations: Vec<Option<Allocation<R>>>,
    outside: std::cell::OnceCell<Outside>,
    free: Vec<u32>,
    ids: HashMap<usize, u32>,
    recent: [u32; RECENT],
    entries: usize,
    typed: usize,
    /// Allocations with entries (the old `alloc_counts.len()`).
    live: usize,
    /// Allocations with no entry, still owned for a pending reconciliation.
    retired: usize,
    /// Views of overwritten or cleared entries waiting for a commit, owned until [`Self::finish_commit`].
    views: Vec<V>,
    /// Whether retired allocations wait for a commit (a residency set exists). Without one they
    /// are released at once, as the per-encoder naming needs nothing kept.
    keep_retired: bool,
}

impl<R, V> Drop for Dense<R, V> {
    fn drop(&mut self) {
        let bytes: usize = self.pages.iter().flatten().map(|p| std::mem::size_of_val(&**p)).sum();
        PAGES.fetch_sub(self.pages_made(), Relaxed);
        PAGE_BYTES.fetch_sub(bytes, Relaxed);
    }
}

impl<R, V> Dense<R, V> {
    pub fn new(len: usize, keep_retired: bool) -> Self {
        Self {
            pages: std::iter::repeat_with(|| None).take(len.div_ceil(PAGE)).collect(),
            len,
            boundary: len,
            suffix: Vec::new(),
            allocations: vec![None],
            outside: std::cell::OnceCell::new(),
            free: Vec::new(),
            ids: HashMap::default(),
            recent: [0; RECENT],
            entries: 0,
            typed: 0,
            live: 0,
            retired: 0,
            views: Vec::new(),
            keep_retired,
        }
    }

    #[inline]
    fn slot(&self, index: usize) -> Option<&Slot<V>> {
        self.pages.get(index / PAGE)?.as_ref()?.get(index % PAGE)
    }

    /// The allocation key, resource and view of entry `index`, if it names an allocation.
    #[inline]
    pub fn get(&self, index: usize) -> Option<(usize, &R, Option<&V>)> {
        let slot = self.slot(index)?;
        let a = self.allocations[slot.allocation as usize].as_ref()?;
        Some((a.key, &a.resource, slot.view.as_ref()))
    }

    /// A scoped pass names the allocation unless the heap's set already holds it.
    /// The slot directly indexes the same allocation that `committed(key)` would
    /// find by hashing the resource pointer. Read its current membership here.
    #[inline]
    pub(crate) fn to_name(&self, index: usize, has_set: bool) -> Option<&R> {
        let slot = self.slot(index)?;
        let a = self.allocations[slot.allocation as usize].as_ref()?;
        (!has_set || !a.committed).then_some(&a.resource)
    }

    /// Whether entry `index` names allocation `key` with no view: the raw-buffer rewrite.
    #[inline]
    pub fn is_raw(&self, index: usize, key: usize) -> bool {
        self.slot(index).is_some_and(|slot| {
            slot.view.is_none() && self.allocations[slot.allocation as usize].as_ref().is_some_and(|a| a.key == key)
        })
    }

    /// Every entry that names an allocation, in index order.
    pub fn iter(&self) -> impl Iterator<Item = (usize, usize, &R, Option<&V>)> {
        let allocations = &self.allocations;
        self.pages.iter().enumerate().flat_map(move |(p, page)| {
            page.iter().flat_map(|slots| slots.iter().enumerate()).filter_map(move |(i, slot)| {
                let a = allocations[slot.allocation as usize].as_ref()?;
                Some((p * PAGE + i, a.key, &a.resource, slot.view.as_ref()))
            })
        })
    }

    /// The entries that name one of allocations `keys`, in index order: none, without a look at
    /// the slots, where the heap holds none of them; else one compare a slot made.
    pub fn entries_of(&self, keys: &[usize]) -> Vec<usize> {
        let ids: Vec<u32> = keys
            .iter()
            .filter_map(|key| self.ids.get(key).copied())
            .filter(|&id| self.allocations[id as usize].as_ref().is_some_and(|a| a.count != 0))
            .collect();
        if ids.is_empty() {
            return Vec::new();
        }
        let mut wanted = vec![false; self.allocations.len()];
        ids.iter().for_each(|&id| wanted[id as usize] = true);
        let mut found = Vec::new();
        for (p, slots) in self.pages.iter().enumerate() {
            let Some(slots) = slots else { continue };
            found.extend(slots.iter().enumerate().filter(|(_, s)| wanted[s.allocation as usize]).map(|(i, _)| p * PAGE + i));
        }
        found
    }

    /// Which allocations an entry in [0, below) names. The title heap ends
    /// at a stable boundary before the host-only view pairs. Repeated release
    /// checks at that boundary need only one count per allocation.
    pub fn named_below(&mut self, keys: &[usize], below: usize) -> Vec<bool> {
        if below == 0 || self.entries == 0 || keys.is_empty() {
            return vec![false; keys.len()];
        }
        let all = below >= self.len;
        if !all && below != self.boundary {
            // A retirement batch may consist entirely of already released
            // buffers. It cannot require any live entry to be examined.
            if !keys.iter().any(|key| self.ids.get(key).is_some_and(|&id| {
                self.allocations[id as usize].as_ref().is_some_and(|a| a.count != 0)
            })) {
                return vec![false; keys.len()];
            }
            self.count_suffix(below);
        }
        keys.iter().map(|key| {
            self.ids.get(key).is_some_and(|&id| {
                let total = self.allocations[id as usize].as_ref().expect("held allocation").count;
                total > if all { 0 } else { self.suffix[id as usize] }
            })
        }).collect()
    }

    /// Move the split from the nearest known count: the current boundary,
    /// the empty prefix, or the full heap. Usually only the suffix that
    /// holds the host's view pairs needs to be walked, once per heap.
    fn count_suffix(&mut self, below: usize) {
        self.suffix.resize(self.allocations.len(), 0);
        let mut from = self.boundary;
        if from.abs_diff(below) > below.min(self.len - below) {
            from = if below < self.len - below { 0 } else { self.len };
            if from == self.len {
                self.suffix.fill(0);
            } else {
                for (n, a) in self.suffix.iter_mut().zip(&self.allocations) {
                    *n = a.as_ref().map_or(0, |a| a.count);
                }
            }
        }
        let (lo, hi) = (from.min(below), from.max(below));
        for p in lo / PAGE..hi.div_ceil(PAGE) {
            let Some(page) = &self.pages[p] else { continue };
            let base = p * PAGE;
            for slot in &page[lo.saturating_sub(base)..page.len().min(hi - base)] {
                if slot.allocation == 0 { continue; }
                let n = &mut self.suffix[slot.allocation as usize];
                if from > below { *n += 1; } else { *n -= 1; }
            }
        }
        self.boundary = below;
    }

    /// The allocations entries name, with how many name each.
    pub fn counts(&self) -> impl Iterator<Item = (usize, usize, &R)> {
        self.allocations.iter().flatten().filter(|a| a.count != 0).map(|a| (a.key, a.count, &a.resource))
    }

    /// The pages of slots this heap has made.
    pub fn pages_made(&self) -> usize { self.pages.iter().flatten().count() }
    pub fn entries(&self) -> usize { self.entries }
    pub fn typed(&self) -> usize { self.typed }
    pub fn live(&self) -> usize { self.live }
    pub fn retired(&self) -> usize { self.retired }
    pub fn retired_views(&self) -> usize { self.views.len() }

    /// The keys the residency set holds as of the last reconciliation.
    #[cfg(test)]
    pub fn membership(&self) -> std::collections::HashSet<usize> {
        self.allocations.iter().flatten().filter(|a| a.committed).map(|a| a.key).collect()
    }

    /// The slab id of allocation `key`, made (with no entries yet) if the heap does not hold it.
    #[inline]
    fn id(&mut self, key: usize, make: impl FnOnce() -> R) -> u32 {
        for i in 0..RECENT {
            let id = self.recent[i];
            if id != 0 && self.allocations[id as usize].as_ref().is_some_and(|a| a.key == key) {
                if i != 0 { self.recent.swap(0, i); }
                return id;
            }
        }
        self.id_slow(key, make)
    }

    #[cold]
    fn id_slow(&mut self, key: usize, make: impl FnOnce() -> R) -> u32 {
        let id = match self.ids.get(&key) {
            Some(id) => *id,
            None => {
                let a = Some(Allocation { key, resource: make(), count: 0, committed: false, kind: None });
                let id = match self.free.pop() {
                    Some(id) => {
                        self.allocations[id as usize] = a;
                        id
                    }
                    None => {
                        let id = u32::try_from(self.allocations.len()).expect("allocation slab fits u32");
                        self.allocations.push(a);
                        if !self.suffix.is_empty() { self.suffix.push(0); }
                        id
                    }
                };
                self.ids.insert(key, id);
                // No entry yet: the caller's increment takes it out of the retired count again.
                self.retired += 1;
                id
            }
        };
        self.recent.rotate_right(1);
        self.recent[0] = id;
        id
    }

    /// Entry `index` now names allocation `key` (none: nothing) through `view`. `make` produces
    /// the owned resource only when the heap does not hold `key` yet (a retired allocation not
    /// yet reconciled is still held, so naming it again cancels its removal).
    #[inline]
    pub fn set(&mut self, index: usize, key: Option<usize>, make: impl FnOnce() -> R, view: Option<V>) -> Change {
        assert!(index < self.len, "descriptor index {index} out of {}", self.len);
        let page = &mut self.pages[index / PAGE];
        if page.is_none() {
            if key.is_none() { return Change::default(); }
            let first = index - index % PAGE;
            let made: Box<[Slot<V>]> = (0..PAGE.min(self.len - first)).map(|_| Slot { allocation: 0, view: None }).collect();
            PAGES.fetch_add(1, Relaxed);
            PAGE_BYTES.fetch_add(std::mem::size_of_val(&*made), Relaxed);
            *page = Some(made);
        }
        let old_id = page.as_ref().expect("made")[index % PAGE].allocation;
        let old_key = self.allocations[old_id as usize].as_ref().map(|a| a.key);
        let new_id = if old_key == key { old_id } else { key.map_or(0, |k| self.id(k, make)) };
        let mut change = Change::default();
        if old_id != new_id {
            if new_id != 0 {
                let a = self.allocations[new_id as usize].as_mut().expect("named allocation");
                if a.count == 0 {
                    self.retired -= 1;
                    self.live += 1;
                    change.added = true;
                    if !a.committed && let Some(outside) = self.outside.get_mut() {
                        outside.insert(new_id);
                    }
                }
                a.count += 1;
            }
            if old_id != 0 {
                let a = self.allocations[old_id as usize].as_mut().expect("counted allocation");
                a.count -= 1;
                if a.count == 0 {
                    self.retired += 1;
                    self.live -= 1;
                    change.retired = true;
                    if !a.committed && let Some(outside) = self.outside.get_mut() {
                        outside.remove(old_id);
                    }
                }
            }
            if index >= self.boundary {
                if new_id != 0 { self.suffix[new_id as usize] += 1; }
                if old_id != 0 { self.suffix[old_id as usize] -= 1; }
            }
            self.entries = self.entries + usize::from(new_id != 0) - usize::from(old_id != 0);
        }
        let slot = &mut self.pages[index / PAGE].as_mut().expect("made")[index % PAGE];
        slot.allocation = new_id;
        if slot.view.is_some() || view.is_some() {
            self.typed = self.typed + usize::from(view.is_some()) - usize::from(slot.view.is_some());
            let old_view = std::mem::replace(&mut slot.view, view);
            // Any overwritten or cleared view waits for the commit when residency sets are on,
            // even if another entry still keeps its backing allocation resident.
            if self.keep_retired && let Some(old_view) = old_view {
                self.views.push(old_view);
            }
        }
        if change.retired && !self.keep_retired { drop(self.release(old_id)); }
        change
    }

    /// Slab slot `id` has no entry and nothing pending in Metal: the heap lets the object go.
    fn release(&mut self, id: u32) -> R {
        let a = self.allocations[id as usize].take().expect("a retired allocation");
        assert!(a.count == 0 && !a.committed, "only an allocation Metal no longer holds is released");
        debug_assert!(self.suffix.is_empty() || self.suffix[id as usize] == 0);
        self.ids.remove(&a.key);
        self.free.push(id);
        self.retired -= 1;
        for recent in &mut self.recent {
            if *recent == id { *recent = 0; }
        }
        a.resource
    }

    /// Brings Metal's membership to the desired one: one `add` for each allocation with entries
    /// the set does not hold, one `remove` for each it holds that has none. The caller publishes
    /// the set (if either count is not 0) and only then calls [`Self::finish_commit`].
    #[cfg(test)]
    pub fn reconcile(&mut self, add: impl FnMut(&R), remove: impl FnMut(&R)) -> (u64, u64) {
        let r = self.reconcile_within(SetLimit::NONE, None, |_| 0, |_| 0, add, remove);
        (r.adds, r.removes)
    }

    /// [`Self::reconcile`] with the set held to `limit` (`size`: an allocation's bytes): one
    /// `remove` for each member no entry names, then one `add` for each named allocation the set
    /// does not hold, the smallest first, while the set stays within `limit.bytes` and this commit
    /// adds no more than `limit.step` (one at least; none with a step of 0). An allocation left out is not in the set:
    /// the passes that reach it name it themselves ([`Self::each_outside`]); it is added at a later
    /// commit once there is room. A member stays until no entry names it.
    ///
    /// `held`: what the set holds as Metal counts it (`MTLResidencySet::allocatedSize`), the room
    /// measured from it. Members' own sizes count memory they share (a texture over a buffer, pool
    /// windows over the same pages) once each, and summed came to about twice Metal's count: the
    /// phone's set stopped at half its limit (build 1711, launch 1797579433). Added allocations
    /// are counted by their own sizes, so a commit adds at most what fits, and the next one, with
    /// Metal's new count, adds more ([`Reconciled::again`]). `None`: the members' sizes summed.
    pub fn reconcile_within(
        &mut self,
        limit: SetLimit,
        held: Option<u64>,
        size: impl Fn(&R) -> u64,
        kind: impl Fn(&R) -> usize,
        mut add: impl FnMut(&R),
        mut remove: impl FnMut(&R),
    ) -> Reconciled {
        let mut r = Reconciled::default();
        let mut wanted: Vec<(u64, u32)> = Vec::new();
        for (id, a) in self.allocations.iter_mut().enumerate() {
            let Some(a) = a else { continue };
            match (a.committed, a.count != 0) {
                (true, false) => {
                    remove(&a.resource);
                    r.removes += 1;
                    a.committed = false;
                }
                (true, true) if held.is_none() => r.bytes += size(&a.resource),
                (false, true) => wanted.push((size(&a.resource), id as u32)),
                _ => {}
            }
        }
        if let Some(held) = held {
            r.bytes = held;
        }
        // Ordering is immaterial when no allocation can be admitted.
        if limit.step != 0 {
            wanted.sort_unstable();
        }
        let mut added = 0u64;
        for (bytes, id) in wanted {
            let a = self.allocations[id as usize].as_mut().expect("a wanted allocation");
            let room = r.bytes.saturating_add(bytes) <= limit.bytes;
            if room && limit.step != 0 && (r.adds == 0 || added.saturating_add(bytes) <= limit.step) {
                add(&a.resource);
                a.committed = true;
                if let Some(outside) = self.outside.get_mut() {
                    outside.remove(id);
                }
                r.adds += 1;
                r.bytes += bytes;
                added += bytes;
            } else {
                r.outside += 1;
                r.outside_bytes += bytes;
                let at = *a.kind.get_or_insert_with(|| kind(&a.resource).min(3) as u8);
                let k = &mut r.outside_kinds[usize::from(at)];
                k.0 += 1;
                k.1 += bytes;
                r.again |= room;
            }
        }
        r.again |= held.is_some() && r.adds != 0 && r.outside != 0;
        r
    }

    /// Under wired pressure (`pool_relief::wired_excess`): the largest members leave the set until
    /// it holds at most `target` bytes, by `held` (Metal's count) less what leaves, or the members'
    /// own sizes summed. They are then outside it: a pass that reaches one names it itself
    /// ([`Self::each_outside`]), as one a capped set leaves out. How many left, and their bytes.
    pub fn shed_to(&mut self, target: u64, held: Option<u64>, size: impl Fn(&R) -> u64, mut remove: impl FnMut(&R)) -> (usize, u64) {
        let mut members: Vec<(u64, u32)> = self
            .allocations
            .iter()
            .enumerate()
            .filter_map(|(id, a)| a.as_ref().filter(|a| a.committed && a.count != 0).map(|a| (size(&a.resource), id as u32)))
            .collect();
        let mut bytes = held.unwrap_or_else(|| members.iter().map(|m| m.0).sum());
        members.sort_unstable_by(|a, b| b.cmp(a));
        let (mut left, mut gone) = (0, 0u64);
        for (bytes_of, id) in members {
            if bytes <= target {
                break;
            }
            let a = self.allocations[id as usize].as_mut().expect("a member");
            remove(&a.resource);
            a.committed = false;
            if let Some(outside) = self.outside.get_mut() {
                outside.insert(id);
            }
            bytes = bytes.saturating_sub(bytes_of);
            left += 1;
            gone += bytes_of;
        }
        (left, gone)
    }

    /// Whether allocation `key` is in the set as of the last reconciliation.
    pub fn committed(&self, key: usize) -> bool {
        self.ids.get(&key).is_some_and(|&id| self.allocations[id as usize].as_ref().is_some_and(|a| a.committed))
    }

    /// Each allocation entries name that the set does not hold (left out by the limit, or named
    /// since the last reconciliation): what a pass that reaches it names itself.
    pub fn each_outside(&self, mut f: impl FnMut(usize, &R)) {
        // Scoped passes and heaps without a residency set need no index.
        // Start tracking only when an unbounded pass first needs the list.
        let outside = self.outside.get_or_init(|| {
            let mut set = Outside::default();
            for (id, a) in self.allocations.iter().enumerate() {
                if a.as_ref().is_some_and(|a| a.count != 0 && !a.committed) {
                    set.insert(id as u32);
                }
            }
            set
        });
        if outside.count > self.allocations.len() / 4 {
            self.allocations.iter().flatten().filter(|a| a.count != 0 && !a.committed).for_each(|a| f(a.key, &a.resource));
            return;
        }
        if outside.count == 0 {
            return;
        }
        for (word, &bits) in outside.words.iter().enumerate() {
            let mut remaining = bits;
            while remaining != 0 {
                let id = 64 * word + remaining.trailing_zeros() as usize;
                let a = self.allocations[id].as_ref().expect("live allocation outside the set");
                debug_assert!(a.count != 0 && !a.committed);
                f(a.key, &a.resource);
                remaining &= remaining - 1;
            }
        }
    }

    /// The reconciled membership is published (or had no difference): the heap lets its retired
    /// objects and their views go, and returns them. Work submitted before may still read them
    /// (the caller keeps them until it has finished).
    pub fn finish_commit(&mut self) -> (Vec<R>, Vec<V>) {
        let mut gone = Vec::new();
        if self.retired != 0 {
            for id in 1..self.allocations.len() {
                if self.allocations[id].as_ref().is_some_and(|a| a.count == 0) {
                    gone.push(self.release(id as u32));
                }
            }
        }
        debug_assert_eq!(self.retired, 0);
        (gone, std::mem::take(&mut self.views))
    }

    /// Drains views of overwritten or cleared entries without reconciling allocations (when no
    /// residency-set membership changed).
    pub fn take_retired_views(&mut self) -> Vec<V> {
        std::mem::take(&mut self.views)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::residency::{reconcile, replace};
    use std::{collections::{HashMap, HashSet}, rc::Rc};

    #[test]
    fn cleanup_retires_old_views_without_admitting_unrelated_allocations() {
        let mut d = Dense::<u64, usize>::new(4098, true);
        let full = SetLimit { bytes: 256 << 20, step: 64 << 20, floor: 0 };
        let none = full.retirement_only();
        d.set(0, Some(11), || 80 << 20, Some(1));
        d.set(1, Some(12), || 16 << 20, None);
        let mut adds = Vec::new();
        let mut removes = Vec::new();
        let initial = d.reconcile_within(full, None, |r| *r, |_| 0, |r| adds.push(*r), |_| panic!());
        assert_eq!(initial.adds, 1);
        d.finish_commit();
        let rest = d.reconcile_within(full, None, |r| *r, |_| 0, |r| adds.push(*r), |_| panic!());
        assert_eq!(rest.adds, 1, "ordinary admission may exceed the step for its first object");
        d.finish_commit();
        assert!(d.committed(11) && d.committed(12));
        d.each_outside(|_, _| panic!());
        // A new allocation occupies exactly the slot of the old typed view.
        d.set(0, Some(13), || 90 << 20, Some(2));
        d.set(4097, Some(14), || 4 << 20, None);
        let r = d.reconcile_within(none, Some(96 << 20), |r| *r, |_| 0,
                                   |_| panic!("cleanup admitted an allocation"), |r| removes.push(*r));
        assert_eq!((r.adds, r.removes, r.outside, r.again), (0, 1, 2, true));
        assert_eq!(removes, [80 << 20]);
        assert!(d.committed(12));
        assert_eq!((d.retired(), d.retired_views()), (1, 1));
        let kept = d.finish_commit();
        assert_eq!(kept, (vec![80 << 20], vec![1]));
        let mut outside = Vec::new();
        d.each_outside(|k, _| outside.push(k));
        outside.sort_unstable();
        assert_eq!(outside, [13, 14]);
        assert_eq!(d.to_name(0, true), Some(&(90 << 20)));
        assert_eq!(d.to_name(1, true), None);
        let r = d.reconcile_within(none, None, |r| *r, |_| 0, |_| panic!(), |_| panic!());
        assert_eq!((r.adds, r.removes, r.outside, r.again), (0, 0, 2, true));
        d.finish_commit();
        // Reuse the released id. An ordinary bind considers the pending work again.
        d.set(4096, Some(15), || 8 << 20, None);
        adds.clear();
        for _ in 0..2 {
            d.reconcile_within(full, None, |r| *r, |_| 0, |r| adds.push(*r), |_| panic!());
            d.finish_commit();
        }
        assert_eq!(adds, [4 << 20, 8 << 20, 90 << 20]);
        d.each_outside(|_, _| panic!());
        assert_eq!(d.to_name(4096, true), None);
        assert!(d.committed(13) && d.committed(14) && d.committed(15));
    }

    #[test]
    fn scoped_entries_follow_allocation_membership_through_reuse_and_pressure() {
        let mut d = Dense::<usize, usize>::new(3 * PAGE + 1, true);
        let check = |d: &Dense<usize, usize>| {
            for i in [0, 1, PAGE - 1, PAGE, 2 * PAGE, 3 * PAGE, 3 * PAGE + 1, usize::MAX] {
                for has_set in [false, true] {
                    let old = d.get(i).and_then(|(key, r, _)| (!has_set || !d.committed(key)).then_some(r));
                    assert_eq!(d.to_name(i, has_set), old, "slot {i}, set {has_set}");
                }
            }
        };
        check(&d);
        d.set(0, Some(7), || 70, None);
        d.set(PAGE, Some(7), || unreachable!(), Some(33));
        d.set(3 * PAGE, Some(9), || 90, None);
        check(&d);
        d.reconcile(|_| {}, |_| {});
        d.finish_commit();
        check(&d);
        d.set(0, Some(8), || 80, None);
        d.set(PAGE, None, || unreachable!(), None);
        check(&d);
        // A reference restored before the commit still uses the committed allocation.
        d.set(1, Some(7), || unreachable!(), Some(44));
        check(&d);
        d.set(1, None, || unreachable!(), None);
        d.reconcile(|_| {}, |_| {});
        d.finish_commit();
        d.set(PAGE - 1, Some(7), || 71, None);
        assert_eq!(d.to_name(PAGE - 1, true), Some(&71));
        check(&d);
        d.shed_to(80, Some(170), |r| *r as u64, |_| {});
        assert_eq!(d.to_name(3 * PAGE, true), Some(&90));
        check(&d);
    }

    #[test]
    fn read_only_flags_match_per_slot_membership_across_sparse_pages() {
        let size = PAGE * 233 + 93;
        let mut slots = ReadOnly::new(size);
        let mut reference = HashSet::new();
        assert!(!slots.remove(&(size - 1)));
        assert!(slots.pages.is_empty());
        assert!(slots.insert(size - 1));
        assert_eq!(slots.pages.iter().flatten().count(), 1);
        reference.insert(size - 1);
        let mut state = 103u32;
        for _ in 0..50_000 {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            let i = ((state >> 8) as usize) % size;
            for index in [i, i / 2048, 0, 63, 64, PAGE - 1, PAGE, size - 1] {
                if state & 2 == 0 {
                    assert_eq!(slots.insert(index), reference.insert(index));
                } else {
                    assert_eq!(slots.remove(&index), reference.remove(&index));
                }
                assert_eq!(slots.contains(&index), reference.contains(&index));
                assert_eq!(slots.count, reference.len());
            }
        }
        for i in 0..size {
            assert_eq!(slots.remove(&i), reference.remove(&i));
        }
        assert!(slots.is_empty());
        assert!(!slots.contains(&size));
    }

    /// The old maps and the dense state under the same random writes: counts after every write,
    /// the adds and removes of every commit, and the committed membership.
    /// A heap of `entries` entries over `allocations` allocations (keys 1..), some entries empty,
    /// some with views: the shape a release round looks through.
    fn heap(entries: usize, allocations: usize, seed: u64) -> Dense<Rc<usize>, Rc<usize>> {
        let mut dense = Dense::<Rc<usize>, Rc<usize>>::new(entries, true);
        let mut x = seed;
        for index in 0..entries {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let roll = (x >> 33) as usize;
            if roll.is_multiple_of(7) {
                continue;
            }
            let key = 1 + roll % allocations;
            let view = roll.is_multiple_of(5).then(|| Rc::new(index));
            dense.set(index, Some(key), || Rc::new(key), view);
        }
        dense
    }

    #[test]
    fn outside_index_matches_ordered_walk_across_pending_edits_and_reused_ids() {
        let mut d = Dense::<usize, ()>::new(3072, true);
        let check = |d: &Dense<usize, ()>| {
            let reference: Vec<_> = d.allocations.iter().enumerate().filter_map(|(i, a)| {
                let a = a.as_ref()?;
                (a.count != 0 && !a.committed).then_some((i, a.key, a.resource))
            }).collect();
            let mut actual = Vec::new();
            d.each_outside(|key, resource| actual.push((key, *resource)));
            assert_eq!(actual, reference.iter().map(|&(_, k, r)| (k, r)).collect::<Vec<_>>());
            let outside = d.outside.get().unwrap();
            assert_eq!(outside.count, reference.len());
            let bits: usize = outside.words.iter().map(|w| w.count_ones() as usize).sum();
            assert_eq!(bits, reference.len());
            for &(i, _, _) in &reference {
                assert_ne!(outside.words[i / 64] & (1 << (i % 64)), 0);
            }
        };
        for i in 0..3072 {
            let key = i % 2048;
            d.set(i, Some(key), || key * 7, None);
        }
        assert!(d.outside.get().is_none());
        check(&d);
        d.reconcile(|_| {}, |_| {});
        d.finish_commit();
        check(&d);
        let mut seed = 1021u64;
        for round in 0..120 {
            for _ in 0..128 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let index = (seed >> 32) as usize % 3072;
                let k = seed as usize % 2551;
                d.set(index, (k % 5 != 0).then_some(k), || k * 7, None);
            }
            check(&d);
            if round % 4 == 0 {
                d.shed_to(1360, None, |_| 1, |_| {});
                check(&d);
            }
            let limit = SetLimit { bytes: 2048, step: if round % 3 == 0 { 0 } else { 256 }, floor: 0 };
            d.reconcile_within(limit, None, |_| 1, |_| 0, |_| {}, |_| {});
            check(&d);
            d.finish_commit();
            check(&d);
        }
    }

    #[test]
    #[ignore = "synthetic unbounded residency timing"]
    fn outside_membership_timing() {
        use std::{hint::black_box, time::Instant};
        let mut d = heap(824_000, 34_000, 1021);
        for count in [34_000, 17_000, 4096, 512, 128, 8, 0] {
            let limit = SetLimit { bytes: 34_000 - count, step: u64::MAX, floor: 0 };
            d.reconcile_within(limit, None, |_| 1, |_| 0, |_| {}, |_| {});
            d.finish_commit();
            let mut baseline = Vec::new();
            let mut candidate = Vec::new();
            let mut times = [vec![], vec![]];
            for trial in 0..23 {
                for which in [trial % 2, 1 - trial % 2] {
                    let out = if which == 0 { &mut baseline } else { &mut candidate };
                    let start = Instant::now();
                    for _ in 0..32 {
                        out.clear();
                        let d = black_box(&d);
                        if which == 0 {
                            d.allocations.iter().flatten().filter(|a| a.count != 0 && !a.committed)
                                .for_each(|a| out.push(a.key));
                        } else {
                            d.each_outside(|key, _| out.push(key));
                        }
                        black_box(&*out);
                    }
                    if trial >= 2 { times[which].push(start.elapsed().as_nanos() / 32); }
                }
                assert_eq!(baseline, candidate);
            }
            let [old, new] = times.map(|mut v| { v.sort_unstable(); v[10] });
            eprintln!("unbounded: live={} outside={} old_ns={old} new_ns={new}", d.live(), candidate.len());
        }
    }

    /// Compare the slot lookup only, before grouping resources or calling Metal.
    #[test]
    #[ignore = "synthetic scoped residency timing"]
    fn scoped_membership_timing() {
        use std::{hint::black_box, time::Instant};
        let mut d = heap(824_000, 34_000, 9);
        let indices: Vec<_> = (0..4096).flat_map(|i| {
            let start = (i * 12577) % (824_000 - 16);
            start..start + 16
        }).collect();
        for (has_set, budget) in [(false, 0), (true, 17_000), (true, 34_000)] {
            if has_set {
                let limit = SetLimit { bytes: budget, step: u64::MAX, floor: 0 };
                d.reconcile_within(limit, None, |_| 1, |_| 0, |_| {}, |_| {});
                d.finish_commit();
                // Even an uncapped heap needs scoped declarations while new entries
                // await publication. A fully committed clean heap bypasses this scan.
                if budget == 34_000 {
                    for (n, &i) in indices.iter().step_by(512).enumerate() {
                        let key = 34_001 + n;
                        d.set(i, Some(key), || Rc::new(key), None);
                    }
                }
            }
            let scan = |direct, out: &mut Vec<usize>| {
                out.clear();
                for &i in black_box(&indices) {
                    let named = if direct {
                        d.to_name(i, has_set)
                    } else {
                        d.get(i).and_then(|(key, r, _)| (!has_set || !d.committed(key)).then_some(r))
                    };
                    if let Some(r) = named { out.push(**r); }
                }
            };
            let mut expected = Vec::new();
            scan(false, &mut expected);
            let mut actual = Vec::with_capacity(indices.len());
            let mut times = [vec![], vec![]];
            for trial in 0..21 {
                for which in [trial % 2, 1 - trial % 2] {
                    let start = Instant::now();
                    scan(which == 1, &mut actual);
                    times[which].push(start.elapsed().as_nanos());
                    assert_eq!(actual, expected);
                }
            }
            let [old, direct] = times.map(|mut v| { v.sort_unstable(); v[10] });
            eprintln!("scoped: budget={budget} slots={} named={} old_ns={old} direct_ns={direct}", indices.len(), expected.len());
        }
    }

    /// No limit from 32 GiB, as before; below it three eighths of the memory, 64 MiB a commit.
    #[test]
    fn the_set_limit_follows_the_memory() {
        assert_eq!(SetLimit::for_memory(48 << 30), SetLimit::NONE);
        assert_eq!(SetLimit::for_memory(0), SetLimit::NONE);
        let phone = SetLimit::for_memory(11_700 << 20);
        assert_eq!(phone.bytes, (11_700u64 << 20) / 8 * 3);
        assert_eq!(phone.step, 64 << 20);
    }

    /// A set held to a limit takes the smallest allocations first and leaves the largest to the
    /// passes; with room again (a member's last entry goes) one left out is added.
    #[test]
    fn a_capped_set_takes_the_smallest_and_leaves_the_largest_to_the_passes() {
        let mut dense = Dense::<Rc<usize>, Rc<usize>>::new(PAGE, true);
        for (index, size) in [100usize, 5, 40, 60, 1].into_iter().enumerate() {
            dense.set(index, Some(size), || Rc::new(size), None);
        }
        let limit = SetLimit { bytes: 110, step: u64::MAX, floor: 0 };
        let r = dense.reconcile_within(limit, None, |r| **r as u64, |_| 0, |_| {}, |_| {});
        assert_eq!((r.adds, r.bytes, r.outside, r.outside_bytes), (4, 106, 1, 100));
        let mut outside = Vec::new();
        dense.each_outside(|key, _| outside.push(key));
        assert_eq!(outside, [100]);
        assert!(dense.committed(5) && dense.committed(60) && !dense.committed(100));
        // The 60 goes: still no room for the 100 (46 + 100 > 110).
        dense.set(3, None, || unreachable!(), None);
        let r = dense.reconcile_within(limit, None, |r| **r as u64, |_| 0, |_| {}, |_| {});
        assert_eq!((r.adds, r.removes, r.outside), (0, 1, 1));
        dense.finish_commit();
        // A larger limit: the 100 comes in, once.
        let r = dense.reconcile_within(SetLimit { bytes: 200, step: u64::MAX, floor: 0 }, None, |r| **r as u64, |_| 0, |_| {}, |_| {});
        assert_eq!((r.adds, r.outside, r.bytes), (1, 0, 146));
    }

    /// Under wired pressure the largest members go to the passes until the set is under the target,
    /// and a commit that adds nothing keeps them out; once the pressure is gone they come back.
    #[test]
    fn a_set_under_wired_pressure_gives_its_largest_members_to_the_passes() {
        let mut dense = Dense::<Rc<usize>, Rc<usize>>::new(PAGE, true);
        for (index, size) in [100usize, 5, 40, 60, 1].into_iter().enumerate() {
            dense.set(index, Some(size), || Rc::new(size), None);
        }
        let all = SetLimit::NONE;
        let r = dense.reconcile_within(all, None, |r| **r as u64, |_| 0, |_| {}, |_| {});
        assert_eq!((r.adds, r.bytes), (5, 206));
        // 206 held, the excess 100: the 100 goes, nothing more.
        let mut removed = Vec::new();
        let (left, bytes) = dense.shed_to(106, Some(206), |r| **r as u64, |r| removed.push(**r));
        assert_eq!((left, bytes, removed), (1, 100, vec![100]));
        let r = dense.reconcile_within(SetLimit { step: 0, ..all }, Some(106), |r| **r as u64, |_| 0, |_| {}, |_| {});
        assert_eq!((r.adds, r.outside, r.outside_bytes), (0, 1, 100), "kept out while nothing is added");
        let mut outside = Vec::new();
        dense.each_outside(|key, _| outside.push(key));
        assert_eq!(outside, [100], "the passes name it");
        // A larger excess takes the next largest, one at a time, until under the target.
        let (left, bytes) = dense.shed_to(10, Some(106), |r| **r as u64, |_| {});
        assert_eq!((left, bytes), (2, 100), "the 60 and the 40");
        assert!(dense.committed(5) && dense.committed(1));
        // The pressure gone: they come back.
        let r = dense.reconcile_within(all, Some(6), |r| **r as u64, |_| 0, |_| {}, |_| {});
        assert_eq!((r.adds, r.outside), (3, 0));
    }

    /// Under random writes and commits with a limit: each commit adds or removes an allocation at
    /// most once; the set Metal was told about is the committed one, within the limit and the
    /// step; and every allocation entries name is either in it or left to the passes, never both,
    /// never neither, which together are what a set with no limit holds.
    #[test]
    fn a_capped_set_and_the_passes_cover_every_named_allocation_once() {
        let mut dense = Dense::<Rc<usize>, Rc<usize>>::new(2 * PAGE, true);
        let limit = SetLimit { bytes: 3_000, step: 700, floor: 0 };
        let metal = std::cell::RefCell::new(HashSet::<usize>::new());
        let mut x = 5u64;
        for round in 0..400 {
            for _ in 0..40 {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let roll = (x >> 33) as usize;
                let index = roll % (2 * PAGE);
                if roll.is_multiple_of(3) {
                    dense.set(index, None, || unreachable!(), None);
                } else {
                    let size = 1 + roll % 400;
                    dense.set(index, Some(size), || Rc::new(size), None);
                }
            }
            let calls = std::cell::RefCell::new(HashMap::<usize, u32>::new());
            let added = std::cell::Cell::new(0u64);
            let held: u64 = metal.borrow().iter().map(|&k| k as u64).sum();
            let r = dense.reconcile_within(
                limit,
                Some(held),
                |r| **r as u64,
                |r| **r % 2,
                |a| {
                    *calls.borrow_mut().entry(**a).or_default() += 1;
                    added.set(added.get() + **a as u64);
                    assert!(metal.borrow_mut().insert(**a), "added twice");
                },
                |a| { *calls.borrow_mut().entry(**a).or_default() += 1; assert!(metal.borrow_mut().remove(&**a), "removed a non-member"); },
            );
            assert!(calls.borrow().values().all(|&n| n == 1), "round {round}: one add or one remove an allocation a commit");
            assert!(r.adds <= 1 || added.get() <= limit.step, "round {round}: {} added past the step", added.get());
            dense.finish_commit();
            let metal = metal.borrow();
            let named: HashSet<usize> = dense.iter().map(|(_, key, ..)| key).collect();
            let mut outside = HashSet::new();
            dense.each_outside(|key, _| assert!(outside.insert(key)));
            for (index, key, resource, _) in dense.iter() {
                assert_eq!(dense.to_name(index, true), outside.contains(&key).then_some(resource));
            }
            assert!(metal.is_disjoint(&outside), "round {round}: named twice");
            assert_eq!(metal.union(&outside).copied().collect::<HashSet<_>>(), named, "round {round}: one missed");
            assert!(metal.iter().all(|&k| dense.committed(k)) && outside.iter().all(|&k| !dense.committed(k)));
            let held: u64 = metal.iter().map(|&k| k as u64).sum();
            assert!(held <= r.bytes, "removals only lower what the set holds");
            assert!(held <= limit.bytes, "round {round}: {held} over the limit");
            assert_eq!(outside.len(), r.outside);
            assert_eq!(r.outside_kinds.iter().map(|k| k.0).sum::<usize>(), r.outside);
            assert_eq!(r.outside_kinds.iter().map(|k| k.1).sum::<u64>(), r.outside_bytes);
        }
    }

    /// Every commit waits until the gap after the last one that changed the set, a filling set's
    /// steps and the release of retired allocations included (launch 1797637683 froze at world
    /// entry in one of 9 commits a frame); the first goes at once.
    #[test]
    fn every_commit_waits_for_the_gap_after_the_last() {
        let (gap, ms) = (std::time::Duration::from_millis(500), std::time::Duration::from_millis);
        assert!(commit_may_wait(Some(ms(100)), gap));
        assert!(commit_may_wait(Some(ms(499)), gap));
        assert!(!commit_may_wait(Some(ms(500)), gap), "the gap has passed");
        assert!(!commit_may_wait(None, gap), "never committed: the heap buffer goes in first");
        assert!(!commit_may_wait(Some(ms(100)), std::time::Duration::ZERO), "the device tests commit at once");
    }

    /// A title thread's bind never commits a heap's set for its retired objects, unless the heap
    /// is one no pass commits and they pass the ceiling.
    #[test]
    fn a_bind_leaves_retired_objects_to_the_next_pass_up_to_the_ceiling() {
        assert_eq!(on_retired(false, 513, 8192), Retired::FlushViews, "no set changes: views only");
        assert_eq!(on_retired(false, 9000, 8192), Retired::FlushViews);
        assert_eq!(on_retired(true, 513, 8192), Retired::Wait, "past the bound: the next pass commits");
        assert_eq!(on_retired(true, 8192, 8192), Retired::Wait);
        assert_eq!(on_retired(true, 8193, 8192), Retired::Commit, "a heap no pass commits");
    }

    /// While a commit waits, the passes name what was named since the last one (`each_outside`),
    /// and an entry cleared and written again in between changes nothing at the next commit.
    #[test]
    fn what_waits_for_a_commit_is_named_by_the_passes_and_churn_in_between_cancels() {
        let mut dense = Dense::<Rc<usize>, Rc<usize>>::new(64, true);
        for index in 0..8 {
            dense.set(index, Some(100 + index), || Rc::new(100 + index), None);
        }
        let r = dense.reconcile_within(SetLimit::NONE, None, |r| **r as u64, |_| 0, |_| {}, |_| {});
        dense.finish_commit();
        assert_eq!((r.adds, r.outside), (8, 0));
        let outside = |d: &Dense<Rc<usize>, Rc<usize>>| {
            let mut keys = Vec::new();
            d.each_outside(|key, _| keys.push(key));
            keys.sort_unstable();
            keys
        };
        assert!(outside(&dense).is_empty(), "the set holds everything");
        // Between commits: entry 0 cleared and written again with its allocation, entry 9 new.
        dense.set(0, None, || unreachable!(), None);
        dense.set(0, Some(100), || Rc::new(100), None);
        dense.set(9, Some(200), || Rc::new(200), None);
        assert_eq!(outside(&dense), [200], "only the new allocation is named by the passes");
        let (adds, removes) = (std::cell::Cell::new(0), std::cell::Cell::new(0));
        let r = dense.reconcile_within(SetLimit::NONE, None, |r| **r as u64, |_| 0, |_| adds.set(adds.get() + 1), |_| removes.set(removes.get() + 1));
        dense.finish_commit();
        assert_eq!((adds.get(), removes.get(), r.outside), (1, 0, 0), "the churn of entry 0 cancelled");
        assert!(outside(&dense).is_empty());
    }

    /// What a set leaves out, by the four kinds the caller tells (Metal's heaps: buffer or
    /// texture, over title memory or not). Each allocation's kind is asked once: heaps leave out
    /// some 13,000 allocations a commit at world entry (launch 1797605634).
    #[test]
    fn what_a_set_leaves_out_is_counted_by_four_kinds_each_asked_once() {
        let mut dense = Dense::<Rc<usize>, Rc<usize>>::new(64, true);
        for index in 0..40 {
            let size = 10 + index;
            dense.set(index, Some(size), || Rc::new(size), None);
        }
        let asked = std::cell::Cell::new(0);
        let kind = |r: &Rc<usize>| {
            asked.set(asked.get() + 1);
            **r % 5
        };
        let none = SetLimit { bytes: 0, step: 0, floor: 0 };
        for _ in 0..3 {
            let r = dense.reconcile_within(none, None, |r| **r as u64, kind, |_| {}, |_| {});
            dense.finish_commit();
            assert_eq!(r.outside, 40);
            let want = |k: usize| {
                let sizes: Vec<u64> = (10..50u64).filter(|s| (*s as usize % 5).min(3) == k).collect();
                (sizes.len(), sizes.iter().sum::<u64>())
            };
            assert_eq!(r.outside_kinds, [want(0), want(1), want(2), want(3)], "kind 4 counts as 3");
        }
        assert_eq!(asked.get(), 40, "each allocation's kind is asked once over three commits");
    }

    /// Under the free-memory floor a commit adds nothing, removes what goes and asks to commit
    /// again; above it, it adds again. No limit is not held back.
    #[test]
    fn a_commit_adds_nothing_while_free_memory_is_low_and_asks_again() {
        let limit = SetLimit { bytes: 1_000, step: 100, floor: SetLimit::FREE_FLOOR };
        assert_eq!(limit.admitting(Some(SetLimit::FREE_FLOOR - 1)).step, 0);
        assert_eq!(limit.admitting(Some(SetLimit::FREE_FLOOR)), limit);
        assert_eq!(limit.admitting(None), limit);
        assert_eq!(SetLimit::NONE.admitting(Some(0)), SetLimit::NONE);
        let mut dense = Dense::<Rc<usize>, Rc<usize>>::new(PAGE, true);
        for (index, size) in [10usize, 20, 30].into_iter().enumerate() {
            dense.set(index, Some(size), || Rc::new(size), None);
        }
        let r = dense.reconcile_within(limit, Some(0), |r| **r as u64, |_| 0, |_| {}, |_| {});
        assert_eq!((r.adds, r.outside), (3, 0));
        dense.finish_commit();
        // Low on memory: the 20 goes, the 40 that came waits, and the commit asks again.
        dense.set(1, None, || unreachable!(), None);
        dense.set(3, Some(40), || Rc::new(40), None);
        let low = limit.admitting(Some(100 << 20));
        let r = dense.reconcile_within(low, Some(40), |r| **r as u64, |_| 0, |_| {}, |_| {});
        assert_eq!((r.adds, r.removes, r.outside, r.again), (0, 1, 1, true));
        dense.finish_commit();
        let r = dense.reconcile_within(limit.admitting(Some(1 << 30)), Some(40), |r| **r as u64, |_| 0, |_| {}, |_| {});
        assert_eq!((r.adds, r.outside, r.again), (1, 0, false));
    }

    /// `heap:<MiB>` sets the limit; `heap`, other values and a bad number take the memory's.
    #[test]
    fn the_switch_value_sets_the_limit_or_leaves_the_memorys() {
        let memory = 11_700u64 << 20;
        let floor = SetLimit::FREE_FLOOR;
        assert_eq!(SetLimit::for_switch(Some("heap:5500"), memory), SetLimit { bytes: 5500 << 20, step: 64 << 20, floor });
        assert_eq!(SetLimit::for_switch(Some(" heap: 300 "), 48 << 30).bytes, 300 << 20);
        for other in [None, Some("heap"), Some("heap:"), Some("heap:lots"), Some("heap:0"), Some("1"), Some("0"), Some("heap:0:x")] {
            assert_eq!(SetLimit::for_switch(other, memory), SetLimit::for_memory(memory), "{other:?}");
        }
    }

    /// `heap:<cap>:<floor>` sets the free-memory floor too, in MiB (0: never held back); an empty
    /// cap keeps the memory's, a bad floor the default. A Mac with no limit takes no floor.
    #[test]
    fn the_switch_value_sets_the_free_memory_floor() {
        let memory = 11_700u64 << 20;
        let phone = SetLimit::for_memory(memory);
        assert_eq!(phone.floor, 300 << 20, "plain heap keeps today's floor");
        let both = SetLimit::for_switch(Some("heap:3000:150"), memory);
        assert_eq!(both, SetLimit { bytes: 3000 << 20, step: 64 << 20, floor: 150 << 20 });
        assert_eq!(SetLimit::for_switch(Some("heap::200"), memory), SetLimit { floor: 200 << 20, ..phone });
        assert_eq!(SetLimit::for_switch(Some(" heap: 3000 : 0 "), memory).floor, 0);
        assert_eq!(SetLimit::for_switch(Some("heap:3000:lots"), memory).floor, 300 << 20);
        assert_eq!(SetLimit::for_switch(Some("heap::200"), 48 << 30), SetLimit::NONE);
        assert_eq!(SetLimit::for_switch(Some("heap:3000:200"), 48 << 30).floor, 200 << 20);
        assert_eq!(SetLimit::for_switch(Some("pool:3000:150"), memory), both, "pool: is held as heap: is");
        assert_eq!(SetLimit::for_switch(Some("pool-relief:3000:150"), memory), both, "and pool-relief:");
        // The floor is what a commit is held back under.
        assert_eq!(both.admitting(Some((150 << 20) - 1)).step, 0);
        assert_eq!(both.admitting(Some(150 << 20)), both);
        assert_eq!(SetLimit { floor: 0, ..both }.admitting(Some(0)).step, 64 << 20);
    }

    /// Members count memory they share once each, Metal once: here Metal's count of a member is
    /// half its own size. Measured from Metal's count, the set climbs commit by commit toward the
    /// limit (asking to commit again while it adds and leaves some out), never past it by Metal's
    /// count, and each commit adds an allocation once; by the members' own sizes alone it would
    /// have stopped at half.
    #[test]
    fn a_capped_set_climbs_by_metals_count_toward_its_limit() {
        let mut dense = Dense::<Rc<usize>, Rc<usize>>::new(PAGE, true);
        for index in 0..200 {
            let size = 10 + index;
            dense.set(index, Some(size), || Rc::new(size), None);
        }
        let limit = SetLimit { bytes: 8_000, step: u64::MAX, floor: 0 };
        let metals = |k: usize| k as u64 / 2;
        let metal = std::cell::RefCell::new(HashSet::<usize>::new());
        let (mut last, mut commits) = (0u64, 0);
        loop {
            let held: u64 = metal.borrow().iter().map(|&k| metals(k)).sum();
            let r = dense.reconcile_within(
                limit,
                Some(held),
                |r| **r as u64,
                |_| 0,
                |a| assert!(metal.borrow_mut().insert(**a), "added twice"),
                |_| unreachable!("nothing goes"),
            );
            dense.finish_commit();
            commits += 1;
            let now: u64 = metal.borrow().iter().map(|&k| metals(k)).sum();
            assert!(now <= limit.bytes && now >= last, "commit {commits}: {last} -> {now}");
            last = now;
            if !r.again {
                break;
            }
            assert!(commits < 40, "it settles");
        }
        let by_own_sizes: u64 = {
            let mut sizes: Vec<u64> = (10..210).collect();
            sizes.sort_unstable();
            let mut held = 0;
            sizes.into_iter().take_while(|&s| { held += s; held <= limit.bytes }).map(metals_of).sum()
        };
        fn metals_of(s: u64) -> u64 { s / 2 }
        assert!(commits > 1 && last > 2 * by_own_sizes - 200 && last > 7_500, "{commits} commits: {last}, own sizes alone {by_own_sizes}");
    }

    /// `named_below` answers what asking `entries_of` key by key answers, below any bound, for
    /// keys named, not named, unknown and asked twice.
    #[test]
    fn named_below_answers_as_entries_of_key_by_key() {
        for (entries, allocations, seed) in [(3 * PAGE + 17, 500, 1), (PAGE, 4000, 2), (10, 3, 3)] {
            let mut dense = heap(entries, allocations, seed);
            // Some allocations lose every entry; one key is asked for that the heap never held.
            for index in (0..entries).step_by(11) {
                dense.set(index, None, || unreachable!(), None);
            }
            let keys: Vec<usize> = (1..=allocations + 2).chain([5, 5, 1]).collect();
            for below in [0, 1, entries / 3, entries - 1, entries, entries + 100] {
                let one_by_one: Vec<bool> = keys.iter().map(|&k| dense.entries_of(&[k]).iter().any(|&i| i < below)).collect();
                assert_eq!(dense.named_below(&keys, below), one_by_one, "entries {entries}, below {below}");
            }
        }
    }

    #[test]
    fn named_below_follows_writes_across_the_pair_boundary_and_slab_reuse() {
        for keep in [false, true] {
            let mut dense = Dense::<usize, usize>::new(3 * PAGE + 5, keep);
            let split = 2 * PAGE + 3;
            let keys = [9, 9, 10, 11, 12, 13];
            let check = |d: &mut Dense<usize, usize>, limit: usize| {
                let expected: Vec<_> = keys.iter().map(|&key| {
                    d.entries_of(&[key]).iter().any(|&i| i < limit)
                }).collect();
                assert_eq!(d.named_below(&keys, limit), expected);
            };
            for i in [0, split - 1, split, split + 1, 3 * PAGE + 4] {
                dense.set(i, Some(9), || 9, Some(i));
            }
            check(&mut dense, split);
            for i in [split - 1, 0, split, split + 1, 3 * PAGE + 4] {
                dense.set(i, None, || unreachable!(), None);
                check(&mut dense, split);
            }
            if keep { dense.finish_commit(); }
            dense.set(split, Some(10), || 10, None);
            dense.set(split - 1, Some(11), || 11, None);
            for limit in [split, usize::MAX, split, 0, 1, PAGE, PAGE + 1, split, split + 1] {
                check(&mut dense, limit);
            }
            let mut seed = 53u32;
            for n in 0..10_000 {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let index = seed as usize % dense.len;
                let key = 9 + (seed >> 25) as usize % 5;
                let owner = (n % 6 != 0).then_some(key);
                dense.set(index, owner, || key, (n % 3 == 0).then_some(index));
                if n % 57 == 0 { check(&mut dense, split); }
                if n % 317 == 0 { check(&mut dense, index); }
                if keep && n % 263 == 0 { dense.finish_commit(); }
            }
            check(&mut dense, split);
        }
    }

    /// The phone's release round, timed: about 800 buffers asked for over 824,000 entries naming
    /// 34,000 allocations, key by key as the round asked, then in one look. Run with
    /// `cargo test --release -p baremetal-metal --lib named_below_timing -- --ignored --nocapture`.
    #[test]
    #[ignore = "a timing, not a check"]
    fn named_below_timing() {
        let (entries, allocations) = (824_000, 34_000);
        let mut dense = heap(entries, allocations, 9);
        let keys: Vec<usize> = (0..800).map(|k| 1 + (k * 41) % allocations).collect();
        let started = std::time::Instant::now();
        let one_by_one: Vec<bool> = keys.iter().map(|&k| dense.entries_of(&[k]).iter().any(|&i| i < entries)).collect();
        let by_key = started.elapsed();
        let started = std::time::Instant::now();
        let once = dense.named_below(&keys, entries);
        let one_look = started.elapsed();
        assert_eq!(once, one_by_one);
        let started = std::time::Instant::now();
        let scan = dense.entries_of(&keys[..1]);
        let one_scan = started.elapsed();
        eprintln!(
            "named_below_timing: {} keys over {entries} entries: key by key {:.1} ms ({:.3} ms a scan, {} found for the first), one look {:.3} ms",
            keys.len(),
            by_key.as_secs_f64() * 1e3,
            one_scan.as_secs_f64() * 1e3,
            scan.len(),
            one_look.as_secs_f64() * 1e3
        );
    }

    #[test]
    fn pages_made_counts_pages_with_an_entry() {
        let mut dense = Dense::<Rc<usize>, Rc<usize>>::new(10 * PAGE, false);
        assert_eq!(dense.pages_made(), 0);
        dense.set(7 * PAGE + 3, Some(1), || Rc::new(1), None);
        assert_eq!(dense.pages_made(), 1);
    }

    #[test]
    fn random_sequences_match_old_maps_and_retain_through_commit() {
        const SLOTS: usize = 8195;
        let mut dense = Dense::<Rc<usize>, Rc<usize>>::new(SLOTS, true);
        let mut slots: Vec<Option<(usize, bool)>> = vec![None; SLOTS];
        let (mut counts, mut retired, mut membership) = (HashMap::new(), HashMap::new(), HashSet::new());
        // One object per key while the old maps hold it, as one Metal object has one address.
        let mut objects: HashMap<usize, Rc<usize>> = HashMap::new();
        let mut seed = 0x243f6a8885a308d3u64;
        let mut commits = 0;
        for n in 0..200_000 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            // Fewer slots than keys (both ends and across a page boundary), so allocations do
            // lose their last entry between commits.
            let i = match (seed >> 20) as usize % 14 { 12 => 0, 13 => SLOTS - 1, w => 4090 + w };
            let key = (!(seed >> 16).is_multiple_of(4)).then_some((seed >> 32) as usize % 23);
            let typed = key.is_some() && (seed >> 40).is_multiple_of(3);
            let resource = key.map(|k| objects.entry(k).or_insert_with(|| Rc::new(k)).clone());
            let (added, gone) = replace(&mut counts, slots[i].map(|(k, _)| k), key.zip(resource.as_ref()));
            let old_retired = gone.is_some();
            if let Some((id, r)) = gone { retired.insert(id, r); }
            let made = std::cell::Cell::new(false);
            let change = dense.set(i, key, || { made.set(true); resource.clone().expect("a key") }, typed.then(|| Rc::new(n)));
            assert_eq!(change, Change { added, retired: old_retired });
            if made.get() { assert!(added, "an object is taken only for an allocation the heap did not hold"); }
            slots[i] = key.map(|k| (k, typed));
            assert_eq!(dense.get(i).map(|(k, r, v)| (k, **r, v.is_some())), key.map(|k| (k, k, typed)));
            if n % 64 == 0 {
                assert_eq!(dense.counts().map(|(k, n, _)| (k, n)).collect::<HashMap<_, _>>(), counts.iter().map(|(&k, (n, _))| (k, *n)).collect());
                assert_eq!(dense.live(), counts.len());
                assert_eq!(dense.entries(), slots.iter().flatten().count());
                assert_eq!(dense.typed(), slots.iter().flatten().filter(|s| s.1).count());
                assert_eq!(dense.iter().map(|(i, k, _, v)| (i, (k, v.is_some()))).collect::<Vec<_>>(),
                    slots.iter().enumerate().filter_map(|(i, s)| s.map(|s| (i, s))).collect::<Vec<_>>());
            }
            // Every member, old and new, is owned until the commit that removes it.
            for id in &membership { assert!(counts.contains_key(id) || retired.contains_key(id)); }
            if n % 37 == 0 || n == 199_999 {
                let (mut adds, mut removes) = (HashSet::new(), HashSet::new());
                let before = dense.membership();
                dense.reconcile(
                    |r| { assert!(adds.insert(**r), "added twice"); assert!(!before.contains(&**r), "added a member"); },
                    |r| { assert!(removes.insert(**r), "removed twice"); assert!(before.contains(&**r), "removed a non-member"); },
                );
                assert!(adds.is_disjoint(&removes));
                let (mut old_adds, mut old_removes) = (HashSet::new(), HashSet::new());
                reconcile(&counts, &mut membership, &retired, |r| { old_adds.insert(**r); }, |r| { old_removes.insert(**r); });
                commits += usize::from(!old_removes.is_empty());
                assert_eq!((adds, removes), (old_adds, old_removes));
                assert_eq!(dense.membership(), membership);
                dense.finish_commit();
                retired.clear();
                assert_eq!((dense.retired(), dense.retired_views()), (0, 0));
                objects.retain(|k, _| counts.contains_key(k));
            }
        }
        assert!(commits > 100, "the sequence must exercise removals: {commits}");
    }

    #[test]
    fn retirement_readdition_recycling_and_same_pool_do_not_clone() {
        let mut dense = Dense::<Rc<usize>, Rc<usize>>::new(8195, true);
        let resource = Rc::new(7);
        let weak = Rc::downgrade(&resource);
        dense.set(4096, Some(7), || resource.clone(), None);
        dense.set(8194, Some(7), || panic!("the heap already holds it"), None);
        dense.set(4096, Some(7), || panic!("same allocation"), None);
        assert!(dense.is_raw(4096, 7) && !dense.is_raw(4096, 8) && !dense.is_raw(0, 7));
        assert_eq!(Rc::strong_count(&resource), 2);
        assert_eq!(dense.reconcile(|_| {}, |_| unreachable!()), (1, 0));
        dense.finish_commit();
        drop(resource);
        dense.set(4096, None, || unreachable!(), None);
        assert_eq!(dense.set(8194, None, || unreachable!(), None), Change { added: false, retired: true });
        assert!(weak.upgrade().is_some(), "owned until the removal is committed");
        // Named again before the commit: the removal is cancelled, with the object the heap kept.
        assert_eq!(dense.set(0, Some(7), || panic!("retired allocation reused"), None), Change { added: true, retired: false });
        assert_eq!(dense.reconcile(|_| unreachable!(), |_| unreachable!()), (0, 0));
        dense.finish_commit();
        dense.set(0, None, || unreachable!(), None);
        assert_eq!(dense.reconcile(|_| unreachable!(), |_| assert!(weak.upgrade().is_some())), (0, 1));
        assert!(weak.upgrade().is_some());
        dense.finish_commit();
        assert!(weak.upgrade().is_none());
        // The slab slot and the recent list do not resurrect the old key.
        dense.set(0, Some(8), || Rc::new(8), None);
        assert_eq!(dense.counts().map(|(k, n, _)| (k, n)).collect::<Vec<_>>(), [(8, 1)]);
        assert!(dense.get(8194).is_none());
    }

    /// What a host letting buffers go asks (`ResourceBackend::entries_naming`): the entries that
    /// name them, raw or through a view, across pages and in order; none for one no entry names
    /// any more (a retired allocation waiting for its commit) or one the heap never held.
    #[test]
    fn entries_of_finds_raw_and_viewed_entries_of_the_allocations_asked_for() {
        let mut dense = Dense::<Rc<usize>, Rc<usize>>::new(3 * PAGE, true);
        let (a, b, c) = (Rc::new(1), Rc::new(2), Rc::new(3));
        dense.set(2 * PAGE + 5, Some(1), || a.clone(), None);
        dense.set(3, Some(1), || unreachable!(), Some(Rc::new(10)));
        dense.set(4, Some(2), || b.clone(), None);
        dense.set(PAGE, Some(3), || c.clone(), None);
        assert_eq!(dense.entries_of(&[1]), [3, 2 * PAGE + 5]);
        assert_eq!(dense.entries_of(&[3, 1]), [3, PAGE, 2 * PAGE + 5]);
        assert_eq!(dense.entries_of(&[2]), [4]);
        assert!(dense.entries_of(&[99]).is_empty());
        assert!(dense.entries_of(&[]).is_empty());
        // Entry 4 now names allocation 1: 2 has no entry, though the heap holds it until the commit.
        dense.set(4, Some(1), || unreachable!(), None);
        assert_eq!(dense.retired(), 1);
        assert!(dense.entries_of(&[2]).is_empty());
        assert_eq!(dense.entries_of(&[2, 1]), [3, 4, 2 * PAGE + 5]);
        dense.set(3, None, || unreachable!(), None);
        assert_eq!(dense.entries_of(&[1]), [4, 2 * PAGE + 5]);
    }

    #[test]
    fn views_wait_with_their_retired_allocation_and_no_set_releases_at_once() {
        let mut dense = Dense::<Rc<usize>, Rc<usize>>::new(4, true);
        let (buffer, view) = (Rc::new(1), Rc::new(2));
        dense.set(0, Some(1), || buffer.clone(), Some(view.clone()));
        dense.set(1, Some(1), || unreachable!(), None);
        assert_eq!(dense.typed(), 1);
        // Another entry still names the buffer: the replaced view still waits for finish_commit.
        dense.set(0, Some(1), || unreachable!(), None);
        assert_eq!((Rc::strong_count(&view), dense.retired_views(), dense.typed()), (2, 1, 0));
        dense.set(1, Some(1), || unreachable!(), Some(view.clone()));
        dense.set(0, None, || unreachable!(), None);
        dense.set(1, None, || unreachable!(), None);
        assert_eq!((dense.retired(), dense.retired_views(), Rc::strong_count(&view), Rc::strong_count(&buffer)), (1, 2, 3, 2));
        dense.reconcile(|_| unreachable!(), |_| unreachable!());
        dense.finish_commit();
        assert_eq!((Rc::strong_count(&view), Rc::strong_count(&buffer)), (1, 1));

        let mut unset = Dense::<Rc<usize>, Rc<usize>>::new(4, false);
        unset.set(0, Some(1), || buffer.clone(), Some(view.clone()));
        unset.set(0, None, || unreachable!(), None);
        assert_eq!((unset.retired(), unset.retired_views(), Rc::strong_count(&view), Rc::strong_count(&buffer)), (0, 0, 1, 1));
        unset.set(3, Some(1), || buffer.clone(), None);
        assert_eq!(unset.counts().count(), 1);
    }

    #[test]
    fn overwritten_or_cleared_view_waits_for_commit_even_when_allocation_stays_live() {
        let mut dense = Dense::<Rc<usize>, Rc<usize>>::new(4, true);
        let (buffer, view1, view2) = (Rc::new(1), Rc::new(2), Rc::new(3));
        dense.set(0, Some(1), || buffer.clone(), Some(view1.clone()));
        dense.set(1, Some(1), || unreachable!(), None);
        assert_eq!(dense.reconcile(|_| {}, |_| unreachable!()), (1, 0));
        dense.finish_commit();
        assert_eq!(dense.typed(), 1);

        // Overwrite with a raw entry while slot 1 still holds allocation 1 (`!change.retired`),
        // and drain it through the views-only fast path without reconciling allocations.
        let change = dense.set(0, Some(1), || unreachable!(), None);
        assert!(!change.retired);
        assert_eq!(dense.retired_views(), 1);
        assert_eq!(Rc::strong_count(&view1), 2);
        let flushed = dense.take_retired_views();
        assert_eq!((flushed.len(), dense.retired_views(), Rc::strong_count(&view1)), (1, 0, 2));
        drop(flushed);
        assert_eq!(Rc::strong_count(&view1), 1);

        // Replace a typed view with another typed view, then clear it while slot 1 stays live.
        let change = dense.set(0, Some(1), || unreachable!(), Some(view2.clone()));
        assert!(!change.retired);
        let change = dense.set(0, None, || unreachable!(), None);
        assert!(!change.retired);
        assert_eq!(dense.retired_views(), 1);
        assert_eq!(Rc::strong_count(&view2), 2);

        dense.reconcile(|_| unreachable!(), |_| unreachable!());
        dense.finish_commit();
        assert_eq!((dense.retired_views(), Rc::strong_count(&view1), Rc::strong_count(&view2)), (0, 1, 1));
    }
}
