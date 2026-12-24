//! A command list on the native host: the calls a title makes on its list (`SetPipelineState`,
//! `SetComputeRoot*`, `Dispatch`, `CopyBufferRegion`, `ClearRenderTargetView`, `DrawInstanced`, ...)
//! recorded as they arrive and turned into backend passes at submission ([`super::host::NativeHost::execute`]).
//!
//! Title addresses are kept as addresses: they resolve to GPU buffers when the list is submitted, by
//! which time the pool observer has told us about every mapping the title made.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use baremetal_backend::backend::{RootArgs, RootLayout, RootParam};
use baremetal_backend::resources::{
    ClearRect, DrawCall, DrawState, GraphicsBackend, HeapKind, Topology, Viewport,
};

/// `(record, pool_generation, resources_epoch)` of a heap entry whose mirror attempt has not completed yet.
type PendingMirror = ([u8; 12], u64, u64);

use super::typed_entries::{self, TypedEntries};

pub type MirrorStamps = super::entries::Entries<super::host::MirrorStamp>;
use super::entries::Entries;

/// Per-entry bitsets of buffer views written by `NativeHost::mirror` that have not yet materialized
/// a backend `texture_buffer` view (`typed`: all typed and 4-, 8-, or 16-byte structured views;
/// `explicit`: `stride == 0` typed views). Two bits per entry (~10 KiB for a 40,000-entry heap).
#[derive(Default)]
pub struct PendingTyped {
    typed: Vec<u64>,
    explicit: Vec<u64>,
    explicit_count: usize,
    /// The batch leaves typed candidates ordered even after their pending bits are drained.
    batch_ordered: Option<BTreeSet<usize>>,
}

impl PendingTyped {
    pub(super) fn new(track_batch: bool) -> Self {
        Self { batch_ordered: track_batch.then(BTreeSet::new), ..Self::default() }
    }

    pub(super) fn batch_ordered(&self, range: std::ops::Range<usize>) -> impl Iterator<Item = usize> + '_ {
        self.batch_ordered.iter().flat_map(move |slots| slots.range(range.clone()).copied())
    }

    pub fn set(&mut self, index: usize, is_typed: bool, is_explicit: bool) {
        if let Some(slots) = &mut self.batch_ordered {
            if is_typed {
                slots.insert(index);
            } else {
                slots.remove(&index);
            }
        }
        let word = index >> 6;
        if !is_typed && word >= self.typed.len() {
            return;
        }
        if word >= self.typed.len() {
            self.typed.resize(word + 1, 0);
            self.explicit.resize(word + 1, 0);
        }
        let bit = 1u64 << (index & 63);
        if is_typed {
            self.typed[word] |= bit;
        } else {
            self.typed[word] &= !bit;
        }
        let was_explicit = (self.explicit[word] & bit) != 0;
        let now_explicit = is_typed && is_explicit;
        if now_explicit && !was_explicit {
            self.explicit[word] |= bit;
            self.explicit_count += 1;
        } else if !now_explicit && was_explicit {
            self.explicit[word] &= !bit;
            self.explicit_count -= 1;
        }
    }

    pub fn contains(&self, index: usize) -> bool {
        self.typed
            .get(index >> 6)
            .is_some_and(|w| (w >> (index & 63)) & 1 != 0)
    }

    pub fn count(&self) -> usize {
        self.typed.iter().map(|w| w.count_ones() as usize).sum()
    }

    pub fn is_explicit(&self, index: usize) -> bool {
        self.explicit.get(index >> 6).is_some_and(|w| (w >> (index & 63)) & 1 != 0)
    }

    pub fn has_explicit(&self) -> bool {
        self.explicit_count > 0
    }

    pub(super) fn has_slot_metadata(&self, index: usize) -> bool {
        self.contains(index)
            || self.is_explicit(index)
            || self.batch_ordered.as_ref().is_some_and(|slots| slots.contains(&index))
    }

    /// Takes the mark of entry `index` off; whether it had one.
    pub(super) fn take(&mut self, index: usize) -> bool {
        let (word, bit) = (index >> 6, 1u64 << (index & 63));
        let Some(typed) = self.typed.get_mut(word).filter(|w| **w & bit != 0) else { return false };
        *typed &= !bit;
        if self.explicit[word] & bit != 0 {
            self.explicit[word] &= !bit;
            self.explicit_count -= 1;
        }
        true
    }

    pub fn drain_range(&mut self, start: usize, end: usize, out: &mut Vec<usize>) {
        let end = end.min(self.typed.len() * 64);
        if start >= end {
            return;
        }
        let (first_w, last_w) = (start >> 6, (end - 1) >> 6);
        for w in first_w..=last_w {
            let lo = if w == first_w { start & 63 } else { 0 };
            let hi = if w == last_w { ((end - 1) & 63) + 1 } else { 64 };
            let hi_mask = if hi == 64 { u64::MAX } else { (1u64 << hi) - 1 };
            let mask = hi_mask & !((1u64 << lo) - 1);
            let mut bits = self.typed[w] & mask;
            if bits == 0 {
                continue;
            }
            self.typed[w] &= !mask;
            let ex = self.explicit[w] & mask;
            if ex != 0 {
                self.explicit[w] &= !mask;
                self.explicit_count -= ex.count_ones() as usize;
            }
            while bits != 0 {
                let b = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                out.push(w * 64 + b);
            }
        }
    }

    pub fn drain_explicit(&mut self, out: &mut Vec<usize>) {
        if self.explicit_count == 0 {
            return;
        }
        self.explicit_count = 0;
        for (w, slot) in self.explicit.iter_mut().enumerate() {
            let mut bits = std::mem::take(slot);
            if bits == 0 {
                continue;
            }
            self.typed[w] &= !bits;
            while bits != 0 {
                let b = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                out.push(w * 64 + b);
            }
        }
    }
}

/// A heap the title wrote views into: `start` is its descriptor memory (title addresses).
pub struct NativeHeap<B: GraphicsBackend> {
    pub heap: B::Heap,
    pub kind: HeapKind,
    pub start: u64,
    pub count: usize,
    /// View pairs of the pool-offset contract ([`super::addr`]) written into the heap's reserved
    /// entries so far, and the pairs' epoch they were written in.
    pub pairs: std::cell::Cell<(u64, usize)>,
    pub(super) guest: std::cell::RefCell<super::host::GuestHeap>,
    /// The page table built for this heap (its view indices are the heap's own) and the pool-table
    /// generation it is current for.
    pub table: std::cell::RefCell<Option<(u64, Rc<super::addr::Pages<B>>)>>,
    /// CPU visibility checked separately from the pool mappings and run stamp.
    pub table_visibility: std::cell::Cell<u64>,
    /// The view-stride table (the translator's root SRV `t255`: a dword an entry, see
    /// `NativeHost::view_strides`), made the first time a shader needs it and kept current by
    /// every mirrored write after that.
    pub strides: std::cell::RefCell<Option<Rc<super::addr::Pages<B>>>>,
    /// The view addresses (the translator's root SRV `t1` of the memory space: four dwords an
    /// entry, see `NativeHost::view_addresses`), made the first time a shader reads them and kept
    /// current by every mirrored write after that.
    pub addresses: std::cell::RefCell<Option<Rc<super::addr::Pages<B>>>>,
    /// Successful mirrors, including the mappings/resource identities they resolved against.
    pub mirrored: std::cell::RefCell<MirrorStamps>,
    /// Entries whose last mirror attempt could not complete yet, keyed by `(record, pool_gen, res_gen)`
    /// so unchanged entries are retried only once the pool table or registered resources change.
    pub pending_mirror: std::cell::RefCell<Entries<PendingMirror>>,
    pub images: std::cell::RefCell<Shown>,
    /// The entries that stopped showing a texture because it was given up.
    pub emptied: std::cell::RefCell<EmptiedEntries>,
    /// The entries that show a host-memory buffer (`NativeHost::own_buffer`), by buffer key.
    pub own_buffers: std::cell::RefCell<OwnShown>,
    /// The entries that show a buffer view through a span buffer (`NativeHost::span`): which
    /// span, and which of its buffers. Written again when the title maps the range differently.
    pub spanned: std::cell::RefCell<Entries<super::host::SpanRef>>,
    /// The entries given the null view because their buffer view's memory was not mapped, with
    /// the view's range: tried again when the pool table changes over that range
    /// (`NativeHost::refresh_spans`).
    pub unmapped: std::cell::RefCell<std::collections::BTreeMap<usize, (u64, u64)>>,
    /// Those `unmapped` had no room for, by the page they wait for.
    pub waiting: std::cell::RefCell<super::waiting_views::WaitingViews>,
    /// The entries that show a plane of a depth texture's writable twin (an unordered access
    /// view of the depth texture, `NativeHost::twin_plane`), with the depth texture's key.
    pub twin_uavs: std::cell::RefCell<Entries<usize>>,
    /// Colour reads that follow an existing twin, without marking it written.
    pub twin_srvs: std::cell::RefCell<Entries<usize>>,
    /// The entries that show a depth texture itself (a shader resource view), with its key:
    /// what a use reads once the texture has a twin.
    pub depth_srvs: std::cell::RefCell<Entries<usize>>,
    /// With `BAREMETAL_TRACE_HEAP_SET`: the frame (+1; 0: never) each entry was last inside a table a
    /// draw or dispatch bound (diagnostics).
    pub used: std::cell::RefCell<Vec<u32>>,
    /// Buffer views over title memory, by entry: their range and the signature of the title's
    /// mappings under it when the entry was written ([`super::memory::PoolTable::signature`]):
    /// `Some` for a view one pool run holds or a wrap of the title's own pages, `None` for the
    /// null view a gap left. The host mirrors such an entry again when that changes
    /// (`NativeHost::follow_title_pages`).
    pub title_views: std::cell::RefCell<TitleViews>,
    /// Unmaterialized `texture_buffer` entry bits set by `NativeHost::mirror` and promoted lazily
    /// at draw or dispatch when a bound shader uses DXIL `TypedBuffer` operations.
    pub typed_pending: std::cell::RefCell<PendingTyped>,
    /// Whether the title's records of this heap can be read with plain loads
    /// (`NativeHost::records_readable`).
    pub records: std::cell::Cell<Records>,
    /// `BAREMETAL_TRACE_DESCRIPTORS` (#15): the entries last attempted from a record that could
    /// not be read, with what that attempt left them compared with. Here, they go with the heap.
    pub(crate) unread: super::descriptor_trace::Unread,
}

/// Entries that show nothing since the texture they showed was given up: a bit each, which may stay set once
/// the entry shows something again ([`Self::clear`] is its reader's to call).
#[derive(Default)]
pub struct EmptiedEntries(Vec<u64>);

impl EmptiedEntries {
    pub fn set(&mut self, index: usize) {
        if self.0.len() <= index / 64 {
            self.0.resize(index / 64 + 1, 0);
        }
        self.0[index / 64] |= 1 << (index % 64);
    }

    pub fn clear(&mut self, index: usize) {
        if let Some(bits) = self.0.get_mut(index / 64) {
            *bits &= !(1 << (index % 64));
        }
    }

    /// The bits of the 64 entries from `index` on.
    pub fn from(&self, index: usize) -> u64 {
        let word = |i: usize| self.0.get(i).copied().unwrap_or(0);
        let (at, by) = (index / 64, index % 64);
        word(at) >> by | if by == 0 { 0 } else { word(at + 1) << (64 - by) }
    }
}

/// How the host may read a heap's descriptor records (the title's memory at `NativeHeap::start`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Records {
    /// Memory the title placed the heap in, or of unknown origin: `Some((scope, readable))`
    /// once the whole range was asked of the kernel in preparation scope `scope`.
    Title(Option<(u64, bool)>),
    /// Memory the descriptor heap object itself owns: mapped until the title releases the heap,
    /// which reaches `NativeHost::drop_heap` first, under the host's lock.
    Owned,
    /// The title released the heap: lists that still bind it read through the kernel.
    Released,
}

/// A heap buffer view over title memory: its address, length and the signature of the mappings
/// under it when written (see [`NativeHeap::title_views`]).
pub type TitleView = (u64, u64, Option<u64>);

/// Title ranges `(address, length)` of views written into heap entries that showed another range or
/// none, for `NativeHost::settle_viewed_pages` to take.
pub type Fresh = std::rc::Rc<std::cell::RefCell<Vec<(u64, u64)>>>;

/// [`NativeHeap::title_views`]: the entries, read as [`Entries`], and an index of them by address,
/// so `NativeHost::follow_title_pages` finds the views over the ranges the pool table changed
/// without walking all of them (up to ~800,000 in a world run). The mirror path writes these
/// entries for nearly every remirror, so a write only notes a new entry or a change of bucket
/// (`moved`), and nothing on a remove: the index is brought up to date by the next look
/// ([`Self::near_moved`]), which also drops the indices it finds stale. An ordered index kept by every
/// write cost ~35 times a bare [`Entries`] write and made each remirror slower (PR #220).
pub struct TitleViews {
    entries: Entries<TitleView>,
    /// Entries that need placing at the next look, in the order they were written: the index and
    /// the bucket of the view ([`Self::note`]). One entry can be here several times.
    moved: Vec<(u32, u32)>,
    /// The views shorter than [`Self::SMALL`] by MiB of address. An index there may be stale
    /// (its entry removed or moved since) or repeated: a look checks each against `entries`.
    small: std::collections::BTreeMap<u64, Vec<usize>>,
    /// Many thousands of slots can show the same large view. Test a bounded
    /// set of distinct large ranges once per look. Stale members are checked
    /// against the live entry before they can become candidates.
    large_ranges: std::collections::BTreeMap<(u64, u64), Vec<usize>>,
    /// A heap with many distinct keys falls back to one flat list until rebuild.
    flat_large: bool,
    large: Vec<usize>,
    /// All index memberships. Past twice the entries, the next look rebuilds them.
    held: usize,
    /// `moved` outgrew the entries (writes without a look): the next look rebuilds the index.
    rebuild: bool,
    /// Where new ranges are noted (`BAREMETAL_POOL_RUNS_VIEWED`).
    fresh: Option<Fresh>,
}

impl TitleViews {
    const SMALL: u64 = 1 << 20;
    /// So many distinct large ranges are kept apart: a look passes over each that no change meets
    /// without a look at the slots that show it (some 35,000 in a world frame).
    /// Fewer in the tests, which go past it.
    const RANGES: usize = if cfg!(test) { 512 } else { 4096 };
    /// The host page a view's wrap is rounded out to (`NativeHost::alias_range`).
    pub(super) const PAGE: u64 = 1 << 14;
    /// Slack over the entry count before `moved` or `held` count as too long.
    const SLACK: usize = 4096;

    pub fn new(count: usize, dense: bool) -> Self {
        Self {
            entries: Entries::new(count, dense),
            moved: Vec::new(),
            small: Default::default(),
            large_ranges: Default::default(),
            flat_large: false,
            large: Vec::new(),
            held: 0,
            rebuild: false,
            fresh: None,
        }
    }

    /// Notes each range written over another, or into an empty entry, in `fresh`.
    pub fn noting(mut self, fresh: Option<Fresh>) -> Self {
        self.fresh = fresh;
        self
    }

    /// Whether `(addr, len)` is kept in `small`: short, and with a wrap range that cannot overflow.
    #[inline]
    pub(super) fn is_small(addr: u64, len: u64) -> bool {
        addr != 0 && len != 0 && len < Self::SMALL && addr < u64::MAX - 2 * Self::SMALL
    }

    /// Short views use their starting MiB. Large views use their exact address and length until fallback.
    #[inline]
    fn bucket(addr: u64, len: u64) -> Option<u64> {
        Self::is_small(addr, len).then_some(addr >> 20)
    }

    pub fn insert(&mut self, index: usize, view: TitleView) -> Option<TitleView> {
        let old = self.entries.insert(index, view);
        if let Some(fresh) = &self.fresh
            && old.is_none_or(|o| (o.0, o.1) != (view.0, view.1))
        {
            fresh.borrow_mut().push((view.0, view.1));
        }
        // A look reads the live range even when its end crosses into the next MiB.
        if !self.rebuild && old.is_none_or(|o| {
            // Two large views can belong to different lists even when
            // both have no short-view bucket.
            (o.0, o.1) != (view.0, view.1)
                && match (Self::bucket(o.0, o.1), Self::bucket(view.0, view.1)) {
                    (None, None) => !self.flat_large,
                    (before, after) => before != after,
                }
        }) {
            self.moved.push(Self::note(index, view.0, view.1));
            if self.moved.len() > self.entries.len() + Self::SLACK {
                self.moved.clear();
                self.rebuild = true;
            }
        }
        old
    }

    /// The index keeps the entry until a look finds it stale.
    pub fn remove(&mut self, index: &usize) -> Option<TitleView> { self.entries.remove(index) }

    /// What `moved` keeps of a written view. The bucket goes with the index, so that the next look
    /// can place a short view without reading its entry again (tens of thousands lie spread over
    /// the heap's table each frame). [`Self::LOOK`]: the look reads the entry.
    #[inline]
    fn note(index: usize, addr: u64, len: u64) -> (u32, u32) {
        let bucket = Self::bucket(addr, len).and_then(|mib| u32::try_from(mib).ok()).unwrap_or(Self::LOOK);
        match u32::try_from(index) {
            Ok(index) if index != Self::LOOK => (index, bucket),
            _ => (Self::LOOK, Self::LOOK),
        }
    }

    /// No MiB of a title address, and no slot of a heap.
    const LOOK: u32 = u32::MAX;

    /// Places what was written since the last look. A view that moved on, or went, since it was
    /// noted leaves a stale index in its bucket, as a move after the look would: scans check each
    /// index against its live entry, and give each found index once.
    fn place_moved(&mut self) {
        let moved = std::mem::take(&mut self.moved);
        let mut rest = moved.iter().peekable();
        while let Some(&(index, bucket)) = rest.next() {
            if bucket == Self::LOOK {
                if index == Self::LOOK {
                    // A slot too far out to note: the walk below finds it.
                    self.rebuild = true;
                    break;
                }
                let index = index as usize;
                if let Some(&view) = self.entries.get(&index) { self.place(index, view); }
                continue;
            }
            // Neighbours in the order of writing mostly share a bucket: it is looked up once.
            let list = self.small.entry(u64::from(bucket)).or_default();
            let before = list.len();
            list.push(index as usize);
            while let Some(&(index, _)) = rest.next_if(|m| m.1 == bucket) {
                list.push(index as usize);
            }
            self.held += list.len() - before;
        }
        self.moved = moved;
        self.moved.clear();
    }

    /// Indexes `index` under its view's address (`small`) or with the long ones (`large`).
    fn place(&mut self, index: usize, (addr, len, _): TitleView) {
        match Self::bucket(addr, len) {
            Some(mib) => self.small.entry(mib).or_default().push(index),
            None if self.flat_large => self.large.push(index),
            None => {
                self.large_ranges.entry((addr, len)).or_default().push(index);
                if self.large_ranges.len() > Self::RANGES {
                    // The count of pending memberships is unchanged. The normal
                    // scan below drops stale or newly small members before use.
                    self.flat_large = true;
                    for mut list in std::mem::take(&mut self.large_ranges).into_values() {
                        self.large.append(&mut list);
                    }
                }
            }
        }
        self.held += 1;
    }

    /// Whether so much of the index is stale that the next look makes it anew.
    fn overfull(&self) -> bool {
        self.rebuild || self.held > 2 * self.entries.len() + Self::SLACK
    }

    /// Makes the index anew from the entries: what [`Self::place`] makes of them one by one, in their order.
    /// One look in about 70 does it, for all 800,000 views: on the phone, build 2141, that was 13 to 15% of the
    /// time of all looks, in one frame of a recording. So the lists of the short views keep their memory, and
    /// a view finds its list by a hash of the bucket, not down the tree.
    fn reindex(&mut self) {
        self.large.clear();
        self.large_ranges.clear();
        self.flat_large = false;
        (self.held, self.rebuild) = (0, false);
        let mut lists: Vec<(u64, Vec<usize>)> = std::mem::take(&mut self.small).into_iter().collect();
        lists.iter_mut().for_each(|(_, list)| list.clear());
        let mut list_of: baremetal_core::fast_hash::FxHashMap<u64, usize> = lists.iter().enumerate().map(|(n, &(mib, _))| (mib, n)).collect();
        let mut large = Vec::new();
        let mut last = (u64::MAX, 0);
        for (i, &view) in self.entries.iter() {
            let Some(mib) = Self::bucket(view.0, view.1) else {
                large.push((i, view));
                continue;
            };
            if last.0 != mib {
                let n = *list_of.entry(mib).or_insert_with(|| {
                    lists.push((mib, Vec::new()));
                    lists.len() - 1
                });
                last = (mib, n);
            }
            lists[last.1].1.push(i);
            self.held += 1;
        }
        self.small = lists.into_iter().filter(|(_, list)| !list.is_empty()).collect();
        large.into_iter().for_each(|(i, view)| self.place(i, view));
    }

    /// Pages reached by [first, last] in a two-MiB window, in bytes relative to its start.
    /// A view shorter than one MiB can cross into the next bucket, but no farther.
    #[inline]
    fn page_bits(first: u64, last: u64) -> u128 {
        (u128::MAX << (first / Self::PAGE)) & (u128::MAX >> (127 - (last / Self::PAGE).min(127)))
    }

    /// A search result can name the same descriptor many times.
    /// Preserve ascending slot order. Bound scratch space by density and by 128 KiB,
    /// even for heaps with a few slots far outside their original extent.
    fn ordered_unique(indices: &mut Vec<usize>) {
        if indices.len() >= 256 {
            if indices.is_sorted() {
                indices.dedup();
                return;
            }
            let mut low = usize::MAX;
            let mut high = 0;
            for &i in indices.iter() {
                low = low.min(i);
                high = high.max(i);
            }
            let words = (high - low) / 64 + 1;
            if words <= indices.len().min(16_384) {
                let mut present = vec![0u64; words];
                for &i in indices.iter() {
                    let bit = i - low;
                    present[bit / 64] |= 1u64 << (bit % 64);
                }
                indices.clear();
                for (word, mut bits) in present.into_iter().enumerate() {
                    while bits != 0 {
                        indices.push(low + word * 64 + bits.trailing_zeros() as usize);
                        bits &= bits - 1;
                    }
                }
                return;
            }
        }
        indices.sort_unstable();
        indices.dedup();
    }

    /// Discard stale slots during the walk, as a write can move a view between buckets.
    fn scan_bucket(
        entries: &Entries<TitleView>,
        mib: u64,
        list: &mut Vec<usize>,
        found: &mut Vec<usize>,
        keep: &mut impl FnMut(TitleView) -> bool,
        reaches: impl Fn(u64, u64) -> bool,
    ) {
        list.retain(|&i| match entries.get(&i) {
            Some(&v @ (addr, len, _)) if Self::is_small(addr, len) && addr >> 20 == mib => {
                if reaches(addr, len) && keep(v) { found.push(i); }
                true
            }
            _ => false,
        });
    }

    /// The entries, in index order and once each, whose view may touch one of `changes` (sorted
    /// title ranges `(start, end)`): every large one, and exactly those small ones whose wrap
    /// range (rounded out to host pages) intersects a change. The caller checks the large ones.
    #[cfg(test)]
    pub fn near(&mut self, changes: &[(usize, usize)]) -> Vec<usize> {
        self.near_where(changes, None::<fn(u64, u64) -> Option<u64>>, |_, _| true)
    }

    /// Skip disjoint groups of large views. Check short views with their address and signature in hand.
    /// Exclude an entry before sorting and looking it up a second time
    /// only when that exact range has the same signature. Preserve the
    /// original ordering for every rewrite.
    pub(super) fn near_moved(
        &mut self,
        changes: &[(usize, usize)],
        mut signature: impl FnMut(u64, u64) -> Option<u64>,
    ) -> Vec<usize> {
        // A bucket spans 64 starting pages. Both ends must match, even
        // when the next bucket reuses the same slot. No reuse across looks.
        let mut cache = [(u64::MAX, 0, None); 64];
        let mut misses = 0;
        self.near_where(changes, Some(&mut signature), |(addr, len, was), signature| {
            // After a wholesale remap, let the ordered pass do the rest.
            if misses == 64 {
                return true;
            }
            // is_small guarantees a nonempty range without overflow.
            let page = addr / Self::PAGE;
            let last = (addr + len - 1) / Self::PAGE;
            let entry = &mut cache[(page + 17 * (last - page)) as usize % 64];
            if (entry.0, entry.1) != (page, last) {
                *entry = (page, last, signature.as_mut().and_then(|now| now(addr, len)));
            }
            if entry.2 == was {
                misses = 0;
                return false;
            }
            misses += 1;
            true
        })
    }

    /// Pages used by the host alias signature and the large-range overlap check.
    pub(super) fn page_range(addr: u64, len: u64) -> Option<(u64, u64)> {
        if addr == 0 || len == 0 {
            return None;
        }
        let end = addr.checked_add(len)?.checked_add(Self::PAGE - 1)? & !(Self::PAGE - 1);
        Some((addr & !(Self::PAGE - 1), end))
    }

    /// A valid range disjoint from the sorted, merged edits would be rejected by
    /// the host. Retain invalid or overflowing ranges for its existing handling.
    fn large_disjoint(addr: u64, len: u64, changes: &[(usize, usize)]) -> bool {
        let Some((lo, hi)) = Self::page_range(addr, len) else { return false };
        let i = changes.partition_point(|&(_, b)| b as u64 <= lo);
        changes.get(i).is_none_or(|&(a, _)| a as u64 >= hi)
    }

    /// `signature`: a range's signature now, by which the large views are kept or not. None: all.
    fn near_where<S: FnMut(u64, u64) -> Option<u64>>(
        &mut self, changes: &[(usize, usize)], mut signature: Option<S>, mut keep: impl FnMut(TitleView, &mut Option<S>) -> bool,
    ) -> Vec<usize> {
        if !self.rebuild { self.place_moved(); }
        self.moved.clear();
        if self.overfull() { self.reindex(); }
        let entries = &self.entries;
        let before = self.large.len();
        let mut found = Vec::new();
        // A range's signature now, asked once a look; None: no change touches the range.
        let mut known: baremetal_core::fast_hash::HashMap<(u64, u64), Option<Option<u64>>> = Default::default();
        let mut last = None;
        self.large.retain(|&i| match entries.get(&i) {
            Some(&(a, l, was)) if !Self::is_small(a, l) => {
                let keep = match signature.as_mut() {
                    None => true,
                    Some(signature) => {
                        let now = match last {
                            Some((range, now)) if range == (a, l) => now,
                            _ => *known.entry((a, l)).or_insert_with(|| (!Self::large_disjoint(a, l, changes)).then(|| signature(a, l))),
                        };
                        last = Some(((a, l), now));
                        now.is_some_and(|now| now != was)
                    }
                };
                if keep { found.push(i); }
                true
            }
            _ => false,
        });
        let mut dropped = before - self.large.len();
        self.large_ranges.retain(|&(addr, len), list| {
            if signature.is_some() && Self::large_disjoint(addr, len, changes) {
                return true;
            }
            // Asked once for the thousands of slots that can show the range. Those that show it as
            // it is now are left out here, with their entry in hand, not after a sort of them all.
            let now = signature.as_mut().map(|now| now(addr, len));
            let count = list.len();
            list.retain(|&i| match entries.get(&i) {
                Some(&(a, l, was)) if (a, l) == (addr, len) => {
                    if now != Some(was) { found.push(i); }
                    true
                }
                _ => false,
            });
            dropped += count - list.len();
            !list.is_empty()
        });
        // Every short view starts in the bucket holding a changed page or the one before.
        // Collect all changes touching those two MiB before scanning a bucket. Fragmented
        // mappings then visit each list just once, without sorting unrelated short views.
        let mut next = 0;
        let mut from = 0;
        for &(a, b) in changes {
            if a >= b { continue; }
            let lo = ((a as u64 >> 20).saturating_sub(1)).max(next);
            let hi = (b as u64 - 1) >> 20;
            if lo > hi { continue; }
            next = hi + 1;
            for (&mib, list) in self.small.range_mut(lo..=hi) {
                let base = mib << 20;
                while from < changes.len() && changes[from].1 as u64 <= base {
                    from += 1;
                }
                let mut changed = 0;
                for &(start, end) in &changes[from..] {
                    let first = (start as u64).saturating_sub(base);
                    if first >= 2 * Self::SMALL { break; }
                    if start < end && end as u64 > base {
                        changed |= Self::page_bits(first, end as u64 - 1 - base);
                    }
                }
                let before = list.len();
                if changed as u64 == u64::MAX {
                    // Every starting page is affected, regardless of where the view ends.
                    Self::scan_bucket(entries, mib, list, &mut found, &mut |v| keep(v, &mut signature), |_, _| true);
                } else if changed != 0 {
                    let first = changed.trailing_zeros();
                    let end = 128 - changed.leading_zeros();
                    if changed.count_ones() == end - first {
                        // A single run of changed pages only needs two address comparisons.
                        let lo = base + u64::from(first) * Self::PAGE;
                        let hi = base + u64::from(end) * Self::PAGE;
                        Self::scan_bucket(entries, mib, list, &mut found, &mut |v| keep(v, &mut signature), |addr, len| {
                            addr < hi && addr + len > lo
                        });
                    } else {
                        Self::scan_bucket(entries, mib, list, &mut found, &mut |v| keep(v, &mut signature), |addr, len| {
                            let first = addr - base;
                            Self::page_bits(first, first + len - 1) & changed != 0
                        });
                    }
                }
                dropped += before - list.len();
            }
        }
        self.held -= dropped;
        Self::ordered_unique(&mut found);
        found
    }
}

impl std::ops::Deref for TitleViews {
    type Target = Entries<TitleView>;
    fn deref(&self) -> &Entries<TitleView> { &self.entries }
}

/// The title texture each heap entry shows, in both directions. A ring can
/// reuse one slot for many frames before the texture itself goes away.
pub struct Shown {
    pub(super) of: SlotOwners,
    /// The entries cleared when a texture was released, by its object's address.
    gone: baremetal_core::fast_hash::HashMap<usize, Vec<usize>>,
}

impl Shown {
    pub fn new(count: usize, dense: bool) -> Self {
        Self { of: SlotOwners::new(count, dense), gone: Default::default() }
    }
}

/// The host-memory buffer each heap entry shows.
pub struct OwnShown {
    pub(super) of: SlotOwners,
}

impl OwnShown {
    pub fn new(count: usize, dense: bool) -> Self {
        Self { of: SlotOwners::new(count, dense) }
    }
}

/// The slots a resource was put in, some of which may show something else by now (`live` do show it)
/// or be listed twice. A single slot and a few neighbouring slots are common: kept inline, larger
/// lists in a vector.
struct Holders {
    live: usize,
    listed: Listed,
}

enum Listed {
    Small { used: u8, slots: [u32; 7] },
    Many(Vec<u32>),
}

impl Holders {
    fn new() -> Self {
        Self { live: 0, listed: Listed::Small { used: 0, slots: [0; 7] } }
    }

    fn as_slice(&self) -> &[u32] {
        match &self.listed {
            Listed::Small { used, slots } => &slots[..*used as usize],
            Listed::Many(slots) => slots,
        }
    }

    fn push(&mut self, index: u32) {
        match &mut self.listed {
            Listed::Small { used, slots } if (*used as usize) < slots.len() => {
                slots[*used as usize] = index;
                *used += 1;
            }
            Listed::Small { slots, .. } => {
                let mut v = Vec::with_capacity(slots.len() * 2 + 2);
                v.extend_from_slice(slots);
                v.push(index);
                self.listed = Listed::Many(v);
            }
            Listed::Many(slots) => slots.push(index),
        }
    }

    /// The listed slots that `slots` says show `resource`, once each and in order.
    fn current(&self, slots: &Entries<usize>, resource: usize) -> Vec<usize> {
        let mut now: Vec<usize> = self.as_slice().iter().map(|&i| i as usize)
            .filter(|i| slots.get(i) == Some(&resource)).collect();
        now.sort_unstable();
        now.dedup();
        debug_assert_eq!(now.len(), self.live);
        now
    }
}

/// What each slot shows, and for each resource the slots it was put in. All writes, including quick
/// and guest clears, also settle the previous resource's count. No resource or buffer is retained.
///
/// A slot that goes on to show something else stays in the old resource's list until that is read or
/// has grown past its live slots: a ring heap's slots change hands thousands of times a frame, and
/// taking each out of the middle of a list wrote to another slot, anywhere in the heap.
pub(super) struct SlotOwners {
    slots: Entries<usize>,
    reverse: baremetal_core::fast_hash::FxHashMap<usize, Holders>,
}

impl SlotOwners {
    fn new(count: usize, dense: bool) -> Self {
        Self { slots: Entries::new(count, dense), reverse: Default::default() }
    }

    pub(super) fn get(&self, index: &usize) -> Option<&usize> { self.slots.get(index) }
    pub(super) fn is_empty(&self) -> bool { self.slots.is_empty() }

    fn unlink(&mut self, resource: usize) {
        let std::collections::hash_map::Entry::Occupied(mut entry) = self.reverse.entry(resource)
            else { unreachable!("shown entry has an owner") };
        entry.get_mut().live -= 1;
        if entry.get().live == 0 { entry.remove(); }
    }

    pub(super) fn remove(&mut self, index: &usize) {
        if let Some(old) = self.slots.remove(index) {
            self.unlink(old);
        }
    }

    pub(super) fn set(&mut self, index: usize, resource: Option<usize>) {
        let Some(resource) = resource else { return self.remove(&index) };
        let old = self.slots.insert(index, resource);
        if old == Some(resource) { return; }
        let holders = self.reverse.entry(resource).or_insert_with(Holders::new);
        holders.live += 1;
        holders.push(u32::try_from(index).expect("a heap's slots have 32-bit numbers"));
        if holders.as_slice().len() > 3 * holders.live + 16 {
            let now = holders.current(&self.slots, resource);
            holders.listed = Listed::Many(now.into_iter().map(|i| i as u32).collect());
        }
        if let Some(old) = old {
            self.unlink(old);
        }
    }

    /// The slots that show `resource`, in order.
    fn of(&self, resource: usize) -> Vec<usize> {
        self.reverse.get(&resource).map(|h| h.current(&self.slots, resource)).unwrap_or_default()
    }

    fn take(&mut self, resource: usize) -> Vec<usize> {
        let listed = self.of(resource);
        self.reverse.remove(&resource);
        for index in &listed {
            self.slots.remove(index);
        }
        listed
    }
}

impl<B: GraphicsBackend> NativeHeap<B> {
    /// Entry `index` now shows title texture `resource` (`None`: a buffer or a sampler).
    pub fn shows(&self, index: usize, resource: Option<usize>) {
        self.images.borrow_mut().of.set(index, resource);
    }

    pub fn mark_mirrored(&self, index: usize, stamp: super::host::MirrorStamp) {
        let mut pending = self.pending_mirror.borrow_mut();
        if !pending.is_empty() { pending.remove(&index); }
        self.mirrored.borrow_mut().insert(index, stamp);
    }

    pub fn shown(&self, index: usize) -> Option<usize> {
        self.images.borrow().of.get(&index).copied()
    }

    /// Every entry that shows a title texture, with the texture's key (`BAREMETAL_TRACE_STALE`).
    pub fn shown_entries(&self) -> Vec<(usize, usize)> {
        self.images.borrow().of.slots.iter().map(|(i, &resource)| (i, resource)).collect()
    }

    /// Whether an entry shows title texture `resource`.
    pub fn shows_texture(&self, resource: usize) -> bool {
        self.images.borrow().of.reverse.contains_key(&resource)
    }

    /// The entries that show title texture `resource`, which they stop showing.
    pub fn take_entries(&self, resource: usize) -> Vec<usize> {
        let Shown { of, gone } = &mut *self.images.borrow_mut();
        let listed = of.take(resource);
        let mut emptied = self.emptied.borrow_mut();
        listed.iter().for_each(|&i| emptied.set(i));
        if listed.is_empty() {
            gone.remove(&resource);
        } else {
            gone.insert(resource, listed.clone());
        }
        listed
    }

    /// The title texture entry `index` shows now, if any.
    pub fn shows_at(&self, index: usize) -> Option<usize> {
        self.images.borrow().of.get(&index).copied()
    }

    /// The entries that show title texture `resource` now.
    pub fn entries_of(&self, resource: usize) -> Vec<usize> {
        self.images.borrow().of.of(resource)
    }

    /// The entries [`Self::take_entries`] took when the texture last at `resource` was released,
    /// without removing them yet (`register_texture` drops their stamps first; `remirror_shown`
    /// takes and re-mirrors them once the texture's depth and mip metadata are set).
    pub fn gone_of(&self, resource: usize) -> Vec<usize> {
        self.images.borrow().gone.get(&resource).cloned().unwrap_or_default()
    }

    /// The entries [`Self::take_entries`] took when the texture last at `resource` was released,
    /// once: the title has made a texture at that address again.
    pub fn take_gone(&self, resource: usize) -> Vec<usize> {
        self.images.borrow_mut().gone.remove(&resource).unwrap_or_default()
    }

    /// Entry `index` now shows host-memory buffer `resource` (`None`: anything else).
    pub fn shows_own(&self, index: usize, resource: Option<usize>) {
        self.own_buffers.borrow_mut().of.set(index, resource);
    }

    #[cfg(any(target_vendor = "apple", test))]
    #[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
    pub(super) fn shows_own_at(&self, index: usize) -> bool {
        self.own_buffers.borrow().of.get(&index).is_some()
    }

    /// The entries that show host-memory buffer `resource`, which they stop showing.
    pub fn take_own_entries(&self, resource: usize) -> Vec<usize> {
        self.own_buffers.borrow_mut().of.take(resource)
    }
}

/// How a translated title shader's arguments are laid out (`baremetal_shader::emit::HostShader`):
/// one block of root constants for the user data, then the root constant, shader resource and
/// unordered access views it reads, as addresses. Without it, the title's root parameters go to the
/// shader as they are, in order (shaders compiled for the native host).
#[derive(Clone, Debug, Default)]
pub struct Binding {
    /// Dwords of the user-data block (a multiple of 4).
    pub dwords: usize,
    pub user_data: Vec<baremetal_shader::emit::UserData>,
    /// Title root parameter indices of the root CBVs, SRVs and UAVs, in this order, with their
    /// kind ([`View`]).
    pub views: Vec<(u8, View)>,
    /// The shader finds title memory through the page table (`t0` of the memory space), which
    /// follows the views in the argument buffer, and the heap's reserved view pairs.
    pub memory: bool,
    /// The shader reads views' title addresses or texture sizes from their descriptors: the
    /// heap's view addresses (`t1` of the memory space) follow the page table, if any.
    pub view_addresses: bool,
    /// The shader's 64-bit image atomics take lock words (`emit`, "Atomic locks"): a zeroed
    /// buffer of `VIEW_WRITES_BYTES` (`u1` of the memory space) follows the view addresses.
    pub atomic_locks: bool,
    /// The pixel stage's own arguments, when the pipeline has a pixel shader that reads any
    /// (a stage has an argument block of its own; this one is the vertex stage's).
    pub ps: Option<Rc<Binding>>,
    /// Some user data takes the heap index of a view of a root view's buffer (and the address's
    /// offset in it): the heap needs the view pairs.
    pub root_views: bool,
    /// The shader's immediate samplers, as [`RootLayout::static_samplers`] declares them.
    pub static_samplers: Vec<[u32; 10]>,
    /// Minimum descriptor-table entries needed per `RootType::Table` root slot: `(slot, count)`.
    pub table_entries: Vec<(u8, usize)>,
    /// Whether the shader's DXIL uses `TypedBuffer` operations (`bufferLoad`, `bufferStore`, or
    /// `getDimensions` on a `TypedBuffer` handle).
    pub typed_buffers: bool,
    /// Whether the shader both uses `TypedBuffer` operations and indexes
    /// `ResourceDescriptorHeap` directly (`HostShader::heap`).
    pub heap_typed_buffers: bool,
    /// The table entries the shader (of a draw: both stages) opens as typed buffers; `None`: not
    /// known, so any its tables reach may be one (`BAREMETAL_TYPED_VIEWS`).
    pub typed_entries: Option<super::typed_entries::TypedEntries>,
    /// The table entries the shader (of a draw: both stages) takes any view or sampler from or reads
    /// the words of; `None`: not known, so it may be any its tables reach (`BAREMETAL_TABLE_REACH`).
    pub table_reads: Option<super::typed_entries::TypedEntries>,
    /// Whether the shader takes views from the resource heap at indices it computes
    /// (`HostShader::heap`): which ones, no table says (`bake.rs`).
    pub heap: bool,
    /// Resource-heap entries this stage may dereference when residency sets are off.
    pub heap_access: StageHeapAccess,
    /// This compute stage uses only raw/structured buffers, CBVs and samplers.
    pub buffer_only: bool,
    /// A compute stage (`buffer_only` or not).
    pub compute: bool,
    /// The stage marks the title pages its lookups reach (`Options::memory_uses`): the host binds
    /// the marks after the other arguments (`super::use_marks`).
    pub memory_uses: bool,
    /// Texture indices loaded from a table SRV at a draw-constant byte offset.
    pub texture_indices: Vec<StageTextureIndex>,
    /// The other texture indices the stage samples through that a draw's constants and buffers give.
    pub texture_words: TextureWords,
    /// Those a pixel's number picks from the records of a table whose record size is read as well
    /// ([`WordStep::Record`]): the layers the ground's pages are composed of.
    pub texture_records: TextureWords,
    /// Pixel stage's resource-heap access when the render pipeline has a pixel shader (kept even
    /// when `ps` is `None` because the pixel shader had no user-data or root views of its own).
    pub ps_heap_access: Option<StageHeapAccess>,
    /// The mesh program runs as more than one pass (`MeshPipelineDesc::more`): this binding
    /// describes its first pass only.
    pub split_mesh: bool,
    /// The pipeline's name (its shaders' hashes), for diagnostics.
    pub name: Rc<str>,
    /// A compute pipeline that reads a texture once and never again (`textures/once.rs`).
    pub reads: super::textures::once::Reads,
    /// In how many pictures it ran lately: work not done in every one keeps its result (`textures/keeps.rs`).
    pub runs: super::textures::once::Runs,
    /// A described pipeline's rectangle-list variant whose vertex shader fetches stage-in
    /// attributes (`state::rect_strip`): its draws are four-vertex strip instances, a rectangle
    /// each, as a guessed pipeline's rectangles are.
    pub rect_strip: bool,
    #[doc(hidden)]
    pub bake_meta_cache: BakeMetaCell,
}

#[derive(Debug, Default)]
pub(crate) struct BakeMeta {
    pub is_heap_draw: bool,
    pub has_tex_idx: bool,
    pub root_cbv_mask: u64,
    pub table_max_entries: [u16; 16],
    pub ps_sbuf_masks: [u64; 16],
    /// The table entries any stage reads: the root slot, an entry of its table that is a multiple of 64, and
    /// a bit for each of the 64 from there on. People's programs read past the 180th.
    pub table_reads: Box<[(u8, u32, u64)]>,
    /// The entries the stages declare of each root slot's table, if all that their code reads of
    /// tables is known and lies in them (`table_reach`).
    pub table_declared: Option<[u16; 16]>,
    /// The entries opened as typed buffers and the declared ones no code names, if both are known.
    pub typed_or_unnamed: Option<TypedEntries>,
}

#[doc(hidden)]
#[derive(Debug, Default)]
pub struct BakeMetaCell(std::cell::OnceCell<BakeMeta>);

impl Clone for BakeMetaCell {
    fn clone(&self) -> Self {
        Self(std::cell::OnceCell::new())
    }
}

impl Binding {
    pub(crate) fn bake_meta(&self) -> &BakeMeta {
        self.bake_meta_cache.0.get_or_init(|| {
            let is_heap_draw = self.heap
                || self.ps.as_ref().is_some_and(|p| p.heap)
                || self.ps_heap_access.as_ref().is_some_and(|a| a.unbounded);
            let has_tex_idx = !self.texture_indices.is_empty()
                || self.ps.as_ref().is_some_and(|p| !p.texture_indices.is_empty());
            let mut root_cbv_mask = 0u64;
            for &(vs, vk) in self.views.iter().chain(self.ps.iter().flat_map(|p| p.views.iter())) {
                if vk == View::Cbv && vs < 64 {
                    root_cbv_mask |= 1u64 << vs;
                }
            }
            let mut table_max_entries = [16u16; 16];
            for &(slot, n) in self.table_entries.iter().chain(self.ps.iter().flat_map(|p| p.table_entries.iter())) {
                if let Some(cur) = table_max_entries.get_mut(usize::from(slot)) {
                    let clamped = n.min(u16::MAX as usize) as u16;
                    if clamped > *cur {
                        *cur = clamped;
                    }
                }
            }
            let mut ps_sbuf_masks = [0u64; 16];
            if let Some(a) = &self.ps_heap_access {
                for el in &a.bounded {
                    if let StageHeapElem::Table { slot, offset, writes: false } = el
                        && *offset < 64
                        && let Some(m) = ps_sbuf_masks.get_mut(usize::from(*slot))
                    {
                        *m |= 1u64 << *offset;
                    }
                }
            }
            let mut table_reads: Vec<(u8, u32, u64)> = Vec::new();
            for el in self.heap_access.bounded.iter().chain(self.ps_heap_access.iter().flat_map(|a| &a.bounded)) {
                if let &StageHeapElem::Table { slot, offset, writes: false } = el {
                    let (from, bit) = (offset / 64 * 64, 1u64 << (offset % 64));
                    match table_reads.iter_mut().find(|r| (r.0, r.1) == (slot, from)) {
                        Some(r) => r.2 |= bit,
                        None => table_reads.push((slot, from, bit)),
                    }
                }
            }
            let mut declared = [0u16; 16];
            let mut fits = !self.split_mesh;
            for &(slot, n) in self.table_entries.iter().chain(self.ps.iter().flat_map(|p| p.table_entries.iter())) {
                match (declared.get_mut(usize::from(slot)), u16::try_from(n)) {
                    (Some(cur), Ok(n)) => *cur = n.max(*cur),
                    _ => fits = false,
                }
            }
            let reads = self.table_reads.filter(|r| fits && r.within(&declared));
            BakeMeta {
                table_reads: table_reads.into(),
                table_declared: reads.map(|_| declared),
                typed_or_unnamed: reads.zip(self.typed_entries).and_then(|(reads, typed)| typed.with_unnamed(&reads, &declared)),
                is_heap_draw,
                has_tex_idx,
                root_cbv_mask,
                table_max_entries,
                ps_sbuf_masks,
            }
        })
    }
}

/// The most words a sampled heap index's per-lane selects and phis are followed through.
const TEXTURE_INDEX_WORDS: usize = 64;

/// One raw buffer dword that a translated stage uses as a sampled texture index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct StageTextureIndex {
    pub table: u8,
    pub entry: u32,
    pub constants: u8,
    pub dword: u32,
    pub mask: u32,
    pub byte_offset: u32,
    /// `(table, entry)`: the offset's base is dword `dword` of this raw table view rather than
    /// of root constants `constants` (a character's per-figure block offset, #230).
    pub base_view: Option<(u8, u32)>,
    /// Nonzero: the offset also adds a lane's material slot times this many bytes, so the
    /// index may be at any of [`TEXTURE_INDEX_SLOTS`] such offsets (#230).
    pub stride: u32,
    /// Found only by #230's wider analysis (a word a lane picks among several, a view base or a
    /// slot stride): followed only with `BAREMETAL_TABLE_TEXTURE_INDICES_FROM_VIEWS`.
    pub wide: bool,
}

/// One step of the arithmetic a stage finds texture indices by; the numbers are of earlier steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WordStep {
    Const(u32),
    /// Dword `dword` of root constants `slot`.
    Root { slot: u8, dword: u32 },
    /// The dword at the byte offset step `at` gives in the raw buffer view (or constant buffer) of
    /// entry `entry` of root table `table`.
    Word { table: u8, entry: u32, at: u16 },
    /// A number that differs from pixel to pixel, which picks a material's slot: each of the first
    /// [`TEXTURE_INDEX_SLOTS`] in turn, or each record of the table it is multiplied by the record size of.
    Slot,
    /// The bytes of a record of the buffer view of entry `entry` of root table `table`, as the host's table of
    /// record sizes has them; `or` where that says 0.
    Record { table: u8, entry: u32, or: u32 },
    Add(u16, u16),
    Sub(u16, u16),
    Mul(u16, u16),
    And(u16, u16),
    Or(u16, u16),
    Shl(u16, u16),
    LShr(u16, u16),
}

impl WordStep {
    /// The steps it reads.
    fn of(self) -> [Option<u16>; 2] {
        match self {
            WordStep::Const(_) | WordStep::Root { .. } | WordStep::Slot | WordStep::Record { .. } => [None; 2],
            WordStep::Word { at, .. } => [Some(at), None],
            WordStep::Add(a, b) | WordStep::Sub(a, b) | WordStep::Mul(a, b) | WordStep::And(a, b) | WordStep::Or(a, b)
            | WordStep::Shl(a, b) | WordStep::LShr(a, b) => [Some(a), Some(b)],
        }
    }

    fn renumbered(self, to: impl Fn(u16) -> u16) -> Self {
        use WordStep::*;
        match self {
            Const(_) | Root { .. } | Slot | Record { .. } => self,
            Word { table, entry, at } => Word { table, entry, at: to(at) },
            Add(a, b) => Add(to(a), to(b)),
            Sub(a, b) => Sub(to(a), to(b)),
            Mul(a, b) => Mul(to(a), to(b)),
            And(a, b) => And(to(a), to(b)),
            Or(a, b) => Or(to(a), to(b)),
            Shl(a, b) => Shl(to(a), to(b)),
            LShr(a, b) => LShr(to(a), to(b)),
        }
    }
}

/// The texture indices a stage samples through that no [`StageTextureIndex`] says: words found through
/// words of other buffers, at any arithmetic a processor can do for the whole draw (a person's material
/// number times 100 bytes, that number itself read from the person's block), or for each material slot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextureWords {
    /// Each step after those it reads: first those that say where the material is (`whole` of them),
    /// then the index words and what differs from slot to slot.
    steps: Vec<WordStep>,
    whole: u16,
    /// The steps before `whole` that a later one reads: with the same values the same textures are named.
    edge: Vec<u16>,
    /// The steps whose value is a texture index.
    pub indices: Vec<u16>,
    /// Whether an index differs from slot to slot.
    slots: bool,
    /// The record sizes a slot is multiplied by: the slots are the records of their tables.
    records: Vec<u16>,
    /// With such records, a number of all of the above: programs that read the same words of the same tables
    /// have the same. 0 without.
    shape: u64,
    /// Samples whose index the analysis follows neither here nor in [`Binding::texture_indices`].
    pub lost: u32,
}

impl TextureWords {
    /// The most steps kept for one stage.
    const MOST: usize = 1024;

    pub(crate) fn step(&mut self, step: WordStep) -> Option<u16> {
        if let Some(at) = self.steps.iter().position(|s| *s == step) {
            return Some(at as u16);
        }
        (self.steps.len() < Self::MOST).then(|| {
            self.steps.push(step);
            self.steps.len() as u16 - 1
        })
    }

    /// The words found: steps nothing reads left out, and the others in the order of [`Self::steps`].
    pub(crate) fn done(self) -> Self {
        let n = self.steps.len();
        // What each step is needed for, and whether it differs from slot to slot.
        let (mut used, mut inner, mut lane) = (vec![false; n], vec![false; n], vec![false; n]);
        for &i in &self.indices {
            used[usize::from(i)] = true;
        }
        for i in (0..n).rev() {
            if !used[i] {
                continue;
            }
            for of in self.steps[i].of().into_iter().flatten().map(usize::from) {
                (used[of], inner[of]) = (true, true);
            }
        }
        for i in 0..n {
            lane[i] = self.steps[i] == WordStep::Slot || self.steps[i].of().into_iter().flatten().any(|o| lane[usize::from(o)]);
        }
        let first = |i: usize| inner[i] && !lane[i];
        let order: Vec<usize> = (0..n).filter(|&i| used[i] && first(i)).chain((0..n).filter(|&i| used[i] && !first(i))).collect();
        let whole = order.iter().filter(|&&i| first(i)).count();
        let mut to = vec![0u16; n];
        for (new, &old) in order.iter().enumerate() {
            to[old] = new as u16;
        }
        let number = |i: u16| to[usize::from(i)];
        let steps: Vec<WordStep> = order.iter().map(|&i| self.steps[i].renumbered(number)).collect();
        let mut edge: Vec<u16> = steps[whole..].iter().flat_map(|s| s.of()).flatten().filter(|&o| usize::from(o) < whole).collect();
        edge.sort_unstable();
        edge.dedup();
        let mut indices: Vec<u16> = self.indices.iter().map(|&i| number(i)).collect();
        indices.sort_unstable();
        indices.dedup();
        let slots = self.indices.iter().any(|&i| lane[usize::from(i)]);
        let mut records = Vec::new();
        for s in &steps {
            if let WordStep::Mul(a, b) = *s
                && steps[usize::from(a)] == WordStep::Slot
                && matches!(steps[usize::from(b)], WordStep::Record { .. })
                && !records.contains(&b)
            {
                records.push(b);
            }
        }
        let shape = if records.is_empty() {
            0
        } else {
            use std::hash::BuildHasher;
            std::hash::BuildHasherDefault::<std::hash::DefaultHasher>::default().hash_one((&steps, whole, &indices)) | 1
        };
        Self { steps, whole: whole as u16, edge, indices, slots, records, shape, lost: self.lost }
    }

    /// Whether they are of the records of a table.
    pub(crate) fn of_records(&self) -> bool {
        !self.records.is_empty()
    }

    /// The buffer views (table and entry) read for each slot.
    pub(crate) fn slot_views(&self) -> impl Iterator<Item = (u8, u32)> + '_ {
        self.steps[usize::from(self.whole)..].iter().filter_map(|s| match *s {
            WordStep::Word { table, entry, .. } => Some((table, entry)),
            _ => None,
        })
    }

    /// The words that read no record size, and those that do ([`Binding::texture_records`]).
    fn parted(self) -> (Self, Self) {
        let mut sized = vec![false; self.steps.len()];
        for (i, s) in self.steps.iter().enumerate() {
            sized[i] = matches!(s, WordStep::Record { .. }) || s.of().into_iter().flatten().any(|o| sized[usize::from(o)]);
        }
        let of = |want: bool| {
            let indices = self.indices.iter().copied().filter(|&i| sized[usize::from(i)] == want).collect();
            Self { indices, lost: if want { 0 } else { self.lost }, ..self.clone() }.done()
        };
        (of(false), of(true))
    }

    /// The texture indices for a draw: `root` gives a dword of its root constants, `word` the dword at a
    /// byte offset of the buffer of a table's entry, `sizes` the bytes of a record of that buffer and of all of
    /// it; `found` gets each index and the slot it is of. An index
    /// one of whose words cannot be read is left out. Once it is known where the material is, `again` is asked,
    /// with a number of that place, whether to go on. `values` is kept between calls for its room.
    pub fn follow(
        &self,
        values: &mut Vec<Option<u32>>,
        mut root: impl FnMut(u8, u32) -> Option<u32>,
        mut word: impl FnMut(u8, u32, u32) -> Option<u32>,
        mut sizes: impl FnMut(u8, u32) -> Option<(u32, u32)>,
        again: impl FnOnce(u64) -> bool,
        mut found: impl FnMut(u32, u32),
    ) {
        values.clear();
        values.resize(self.steps.len(), None);
        let mut run = |from: usize, to: usize, lane: u32, slots: &mut u32, values: &mut Vec<Option<u32>>| {
            for i in from..to {
                let of = |n: u16| values[usize::from(n)];
                let two = |a: u16, b: u16| Some((of(a)?, of(b)?));
                values[i] = match self.steps[i] {
                    WordStep::Const(k) => Some(k),
                    WordStep::Root { slot, dword } => root(slot, dword),
                    WordStep::Word { table, entry, at } => of(at).and_then(|at| word(table, entry, at)),
                    WordStep::Slot => Some(lane),
                    WordStep::Record { table, entry, or } => sizes(table, entry).and_then(|(size, bytes)| {
                        let size = if size == 0 { or } else { size };
                        let records = bytes.checked_div(size)?;
                        if self.records.contains(&(i as u16)) && records <= TEXTURE_INDEX_RECORDS {
                            *slots = records.max(*slots);
                        }
                        Some(size)
                    }),
                    // A slot picks a record of this table, if it has that many and is one that is followed.
                    WordStep::Mul(a, b)
                        if self.records.contains(&b)
                            && self.steps[usize::from(a)] == WordStep::Slot
                            && let WordStep::Record { table, entry, .. } = self.steps[usize::from(b)] =>
                    {
                        of(b).filter(|&size| {
                            let records = sizes(table, entry).map_or(0, |(_, bytes)| bytes / size);
                            records <= TEXTURE_INDEX_RECORDS && lane < records
                        }).map(|size| lane * size)
                    }
                    WordStep::Add(a, b) => two(a, b).map(|(a, b)| a.wrapping_add(b)),
                    WordStep::Sub(a, b) => two(a, b).map(|(a, b)| a.wrapping_sub(b)),
                    WordStep::Mul(a, b) => two(a, b).map(|(a, b)| a.wrapping_mul(b)),
                    WordStep::And(a, b) => two(a, b).map(|(a, b)| a & b),
                    WordStep::Or(a, b) => two(a, b).map(|(a, b)| a | b),
                    WordStep::Shl(a, b) => two(a, b).and_then(|(a, b)| a.checked_shl(b)),
                    WordStep::LShr(a, b) => two(a, b).and_then(|(a, b)| a.checked_shr(b)),
                };
            }
        };
        let whole = usize::from(self.whole);
        let mut slots = 0;
        run(0, whole, 0, &mut slots, values);
        let program = if self.shape != 0 { self.shape } else { self as *const Self as u64 };
        let place = self.edge.iter().fold(program, |h, &e| {
            let value = values[usize::from(e)].map_or(u64::MAX, u64::from);
            (h.rotate_left(5) ^ value).wrapping_mul(0x517c_c1b7_2722_0a95)
        });
        if !again(place) {
            return;
        }
        let slots = match (self.slots, self.records.is_empty()) {
            (false, _) => 1,
            (true, true) => TEXTURE_INDEX_SLOTS,
            // At least once, for the indices no slot is in.
            (true, false) => slots.max(1),
        };
        for lane in 0..slots {
            run(whole, self.steps.len(), lane, &mut 0, values);
            for &n in &self.indices {
                if let Some(index) = values[usize::from(n)] {
                    found(index, lane);
                }
            }
        }
    }
}

/// The material slots a [`StageTextureIndex`] with a stride is followed over.
pub const TEXTURE_INDEX_SLOTS: u32 = 16;

/// The records of a table that is followed at most: the ground's table of materials has 107, that of the eyes 130.
/// Of a larger one nothing is named. The records of all things in the world are in one of 65,535 (cars, layered
/// materials): which few of them a pixel picks is not known, and the first ones are other things'.
pub const TEXTURE_INDEX_RECORDS: u32 = 256;

/// One statically bounded resource-heap access of a translated shader stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StageHeapElem {
    /// Entry `offset` (in 32-byte resource descriptors) past root parameter `slot`'s `Root::Table`.
    Table { slot: u8, offset: u32, writes: bool },
    /// Pool-offset contract view pairs `[heap.count .. heap.count + 2 * pairs)`.
    Pairs { writes: bool },
    /// A root SRV/UAV heap index filled into this user-data dword at submit.
    RootPair { dword: u32, writes: bool },
    /// Fixed constant heap index `index`.
    Fixed { index: u32, writes: bool },
}

/// Resource-heap access summary of a single shader stage (`Binding::of`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StageHeapAccess {
    /// Whether this stage has any unbounded resource-heap read or write.
    pub unbounded: bool,
    /// Whether any unbounded resource-heap handle in this stage is an unordered-access view.
    pub unbounded_writes: bool,
    /// Deduplicated statically-bounded resource-heap accesses of this stage.
    pub bounded: Vec<StageHeapElem>,
}

impl Default for StageHeapAccess {
    fn default() -> Self {
        StageHeapAccess {
            unbounded: true,
            unbounded_writes: true,
            bounded: Vec::new(),
        }
    }
}

impl StageHeapAccess {
    pub(super) fn bound_root_pairs(&self, root: &RootArgs) -> Option<Vec<(usize, bool)>> {
        let mut views = Vec::new();
        for &elem in &self.bounded {
            match elem {
                StageHeapElem::RootPair { dword, writes } => {
                    let at = dword as usize * 4;
                    let index = u32::from_le_bytes(root.0.get(at..at + 4)?.try_into().ok()?);
                    views.push((index as usize, writes));
                }
                StageHeapElem::Pairs { .. } => return None,
                _ => {}
            }
        }
        Some(views)
    }
}

/// A root view's kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    Cbv,
    Srv,
    Uav,
}

impl Binding {
    pub fn of(shader: &baremetal_shader::emit::HostShader) -> Binding {
        let info = analyze_dxil(&shader.dxil, &shader.user_data, shader.stage == baremetal_shader::HwStage::Cs);
        let typed_buffers = info.typed_buffers;
        Binding {
            dwords: shader.user_data_dwords() as usize,
            user_data: shader.user_data.clone(),
            views: shader
                .root_cbvs
                .iter()
                .map(|&r| (r, View::Cbv))
                .chain(shader.root_srvs.iter().map(|&r| (r, View::Srv)))
                .chain(shader.root_uavs.iter().map(|&r| (r, View::Uav)))
                .collect(),
            memory: shader.memory,
            view_addresses: shader.view_addresses,
            // The host translates without write marks: `view_marks` is the lock words.
            atomic_locks: shader.view_marks,
            ps: None,
            root_views: shader.user_data.iter().any(|u| {
                u.root == baremetal_shader::RootType::Descriptor
                    && u.dword >= baremetal_shader::emit::ROOT_SRV_VIEW
            }),
            static_samplers: shader
                .static_samplers
                .iter()
                .map(|s| {
                    // Anisotropic filtering with a point mip filter becomes linear-mip, as on
                    // D3D12 devices without it.
                    let [u, v, w] = s.address;
                    [s.filter_for_host(false), u, v, w, s.mip_lod_bias.to_bits(), s.max_anisotropy, s.comparison, s.border, s.min_lod.to_bits(), s.max_lod.to_bits()]
                })
                .collect(),
            table_entries: shader
                .table_entries
                .iter()
                .map(|&(slot, count)| (slot, count as usize))
                .collect(),
            typed_buffers,
            heap_typed_buffers: typed_buffers && shader.heap,
            typed_entries: info.typed_entries,
            table_reads: info.table_reads,
            heap: shader.heap,
            heap_access: info.heap_access,
            buffer_only: info.buffer_only,
            compute: shader.stage == baremetal_shader::HwStage::Cs,
            // The only `memory_writes` this host takes (`shaders::unsupported`).
            memory_uses: shader.memory_writes,
            texture_indices: info.texture_indices,
            texture_words: info.texture_words,
            texture_records: info.texture_records,
            ps_heap_access: None,
            split_mesh: false,
            name: "".into(),
            reads: Default::default(),
            runs: Default::default(),
            rect_strip: false,
            bake_meta_cache: BakeMetaCell::default(),
        }
    }

    /// The root signature the converter lays the argument buffer out by, in the order
    /// `NativeHost::translated_args` fills it: the user-data block, the views, the page table, the
    /// view addresses.
    /// `None` when the shader has no arguments (it takes its own signature, if it has one).
    pub fn layout(&self) -> Option<RootLayout> {
        use baremetal_shader::emit::{MEMORY_SPACE, ROOT_CBV_SPACE, USER_DATA_SPACE};
        let mut params = Vec::new();
        if self.dwords > 0 {
            params.push(RootParam::Constants {
                register: 0,
                space: USER_DATA_SPACE,
                dwords: self.dwords as u32,
            });
        }
        for &(slot, kind) in &self.views {
            let (register, space) = (u32::from(slot), ROOT_CBV_SPACE);
            params.push(match kind {
                View::Cbv => RootParam::Cbv { register, space },
                View::Srv => RootParam::Srv { register, space },
                View::Uav => RootParam::Uav { register, space },
            });
        }
        if self.memory {
            params.push(RootParam::Srv {
                register: 0,
                space: MEMORY_SPACE,
            });
        }
        if self.view_addresses {
            params.push(RootParam::Srv {
                register: 1,
                space: MEMORY_SPACE,
            });
        }
        if self.atomic_locks {
            params.push(RootParam::Uav {
                register: baremetal_shader::emit::VIEW_WRITES,
                space: MEMORY_SPACE,
            });
        }
        if self.memory_uses {
            params.push(RootParam::Uav { register: 0, space: MEMORY_SPACE });
        }
        (!params.is_empty() || !self.static_samplers.is_empty()).then(|| RootLayout {
            params,
            // Memory no mapped pool holds is read through a view of size 0.
            bounds_checked: true,
            static_samplers: self.static_samplers.clone(),
        })
    }
}

struct DxilInfo {
    typed_buffers: bool,
    typed_entries: Option<TypedEntries>,
    table_reads: Option<TypedEntries>,
    buffer_only: bool,
    heap_access: StageHeapAccess,
    texture_indices: Vec<StageTextureIndex>,
    texture_words: TextureWords,
    texture_records: TextureWords,
}

/// Inspects a DXBC-wrapped DXIL module emitted by `baremetal-shader` for:
/// 1. `TypedBuffer` operations (`dx.op.bufferLoad.*`, `dx.op.bufferStore.*`, or `dx.op.getDimensions`
///    on `ResourceProperties` kind `10`), and
/// 2. Every resource `dx.op.createHandleFromHeap` / `dx.op.annotateHandle` call, proving which heap
///    entries are statically bounded (`Table`, `Pairs`, `Fixed`) vs unbounded (`unbounded`), and
///    which table entries are opened as typed buffers (`typed_entries`), and
/// 3. Every read of the view addresses, which with 2 gives the table entries the program can
///    read at all (`table_reads`).
///
/// Defaults conservatively on unrecognized or abbreviated bitcode.
fn analyze_dxil(dxil: &[u8], user_data: &[baremetal_shader::emit::UserData], prove_buffer_only: bool) -> DxilInfo {
    baremetal_backend::dxil::dxil_bitcode(dxil)
        .and_then(|bc| {
            let info = scan_dxil_info(bc, user_data, prove_buffer_only);
            if info.is_none() && prove_buffer_only {
                // A program the scope check cannot decode can still use legacy binding analysis.
                scan_dxil_info(bc, user_data, false)
            } else {
                info
            }
        })
        .unwrap_or(DxilInfo {
            typed_buffers: true,
            typed_entries: None,
            table_reads: None,
            buffer_only: false,
            heap_access: StageHeapAccess::default(),
            texture_indices: Vec::new(),
            texture_words: TextureWords::default(),
            texture_records: TextureWords::default(),
        })
}

fn decode_signed(raw: u64) -> i64 {
    if raw & 1 == 0 {
        (raw >> 1) as i64
    } else {
        -((raw >> 1) as i64)
    }
}

fn dedup_stage_elems(elems: &mut Vec<StageHeapElem>) {
    let key = |e: &StageHeapElem| match *e {
        StageHeapElem::Table { slot, offset, writes } => (0u8, slot, offset, !writes),
        StageHeapElem::Pairs { writes } => (1, 0, 0, !writes),
        StageHeapElem::RootPair { dword, writes } => (1, 1, dword, !writes),
        StageHeapElem::Fixed { index, writes } => (2, 0, index, !writes),
    };
    elems.sort_unstable_by_key(key);
    elems.dedup_by(|b, a| {
        let ka = key(a);
        let kb = key(b);
        (ka.0, ka.1, ka.2) == (kb.0, kb.1, kb.2)
    });
}

fn scan_dxil_info(
    bc: &[u8],
    user_data: &[baremetal_shader::emit::UserData],
    prove_buffer_only: bool,
) -> Option<DxilInfo> {
    use baremetal_shader::RootType;
    use baremetal_shader::emit::{
        HEAP_VIEWS, MEMORY_SPACE, ROOT_CBV_SPACE, ROOT_SRV_VIEW, ROOT_UAV_VIEW, USER_DATA_SPACE, VIEW_STRIDE_BITS, VIEW_STRIDES,
    };

    #[derive(Clone, Copy)]
    enum PendingStruct {
        None,
        Props,
        Bind,
    }

    #[derive(Clone, Copy)]
    enum Node {
        Other,
        UserCbv,
        Or(u32, u32),
        MemoryTable,
        /// The view addresses (`t1` of the memory space): the words of the heap's entries.
        ViewWords,
        UserRow(u32),
        UserDword(u32),
        MemLoadVec,
        RawHandle(u32),
        TextureHandle(u32),
        /// A heap view of another kind.
        OtherHandle,
        /// Words read from a heap view.
        Loaded,
        RawLoad { index: u32, offset: u32 },
        RawWord { index: u32, offset: u32 },
        RawBits { index: u32, offset: u32 },
        MemLoadF32,
        PairIndex,
        Add(u32, u32),
        Sub(u32, u32),
        LShr(u32, u32),
        Shl(u32, u32),
        Mul(u32, u32),
        And(u32, u32),
        Select(u32, u32),
        Phi(u32, u16),
        /// A value as the first lane, or another one, has it.
        First(u32),
    }

    /// In place of a heap index: the host's own table of the record sizes of the heap's views.
    const RECORD_SIZES: u32 = u32::MAX;

    struct HeapHandle {
        id: u32,
        index: u32,
        annotated: bool,
        writes: bool,
        sampled: bool,
        typed: bool,
    }

    use baremetal_backend::dxil::BitReader;

    let total_bits = bc.len().checked_mul(8)?;
    let mut r = BitReader { words: bc, bit: 0 };
    if r.bits(2, total_bits)? != 1 || r.vbr(8, total_bits)? != 8 {
        return None;
    }
    let mod_w = r.vbr(4, total_bits)? as u32;
    r.align32();
    let mod_words = r.bits(32, total_bits)? as usize;
    let mod_end = r.bit.checked_add(mod_words.checked_mul(32)?)?;
    if mod_end > total_bits {
        return None;
    }

    let mut void_ty: Option<u64> = None;
    let mut props_ty: Option<u64> = None;
    let mut bind_ty: Option<u64> = None;
    let mut func_types: Vec<Option<(bool, u32)>> = Vec::new();
    let mut defined_func_tys: Vec<u64> = Vec::new();
    let mut func_idx = 0usize;
    let mut value_base = 0u64;
    let mut const_int: Vec<Option<u32>> = Vec::new();
    let mut res_props: Vec<Option<u32>> = Vec::new();
    let mut res_bind: Vec<Option<(u32, u32, u8)>> = Vec::new();
    let mut has_typed_props = false;
    let mut has_buf_load_store = false;
    let mut has_get_dims = false;
    let mut buffer_only = prove_buffer_only;
    let mut typed_set = Some(TypedEntries::default());
    let mut read_set = Some(TypedEntries::default());
    let mut seen_symtab = false;
    let mut fn_create_from_binding: Option<u64> = None;
    let mut fn_create_from_heap: Option<u64> = None;
    let mut fn_annotate: Option<u64> = None;
    let mut fn_cbuf_load_i32: Option<u64> = None;
    let mut fn_raw_buf_load_f32: Option<u64> = None;
    let mut fn_first_lane: Option<u64> = None;
    let mut fn_lane_at: Option<u64> = None;
    let mut texture_reads = Vec::new();
    let mut stage_unbounded = false;
    let mut stage_unbounded_writes = false;
    let mut stage_bounded: Vec<StageHeapElem> = Vec::new();
    let mut texture_indices = Vec::new();
    let mut texture_words = TextureWords::default();
    let mut scratch = Vec::new();
    let mut ops = Vec::new();

    while r.bit < mod_end {
        match r.bits(mod_w, mod_end)? {
            0 => break,
            3 => {
                let code = r.vbr(6, mod_end)?;
                let n = r.vbr(6, mod_end)? as usize;
                ops.clear();
                for _ in 0..n {
                    ops.push(r.vbr(6, mod_end)?);
                }
                if code == 7 {
                    value_base += 1;
                } else if code == 8 {
                    value_base += 1;
                    if ops.len() >= 3 && ops[2] == 0 {
                        defined_func_tys.push(ops[0]);
                    }
                }
            }
            1 => {
                let sub_id = r.vbr(8, mod_end)?;
                let sub_w = r.vbr(4, mod_end)? as u32;
                r.align32();
                let sub_words = r.bits(32, mod_end)? as usize;
                let sub_end = r.bit.checked_add(sub_words.checked_mul(32)?)?;
                if sub_end > mod_end {
                    return None;
                }
                match sub_id {
                    // TYPE_BLOCK: locate `void`, `ResourceProperties`, `ResBind`, and function types.
                    17 => {
                        let (mut ty_idx, mut pending) = (0u64, PendingStruct::None);
                        while r.bit < sub_end {
                            match r.bits(sub_w, sub_end)? {
                                0 => break,
                                3 => {
                                    let code = r.vbr(6, sub_end)?;
                                    let n = r.vbr(6, sub_end)? as usize;
                                    if code == 19 {
                                        scratch.clear();
                                        for _ in 0..n {
                                            scratch.push(r.vbr(6, sub_end)? as u8);
                                        }
                                        pending = if scratch == b"dx.types.ResourceProperties" {
                                            PendingStruct::Props
                                        } else if scratch == b"dx.types.ResBind" {
                                            PendingStruct::Bind
                                        } else {
                                            PendingStruct::None
                                        };
                                    } else {
                                        ops.clear();
                                        for _ in 0..n {
                                            ops.push(r.vbr(6, sub_end)?);
                                        }
                                        if code != 1 {
                                            let fty = if code == 2 {
                                                void_ty = Some(ty_idx);
                                                None
                                            } else if code == 20 {
                                                match pending {
                                                    PendingStruct::Props => props_ty = Some(ty_idx),
                                                    PendingStruct::Bind => bind_ty = Some(ty_idx),
                                                    PendingStruct::None => {}
                                                }
                                                None
                                            } else if code == 21 && ops.len() >= 2 {
                                                Some((Some(ops[1]) == void_ty, (ops.len() - 2) as u32))
                                            } else {
                                                None
                                            };
                                            func_types.push(fty);
                                            pending = PendingStruct::None;
                                            ty_idx += 1;
                                        }
                                    }
                                }
                                _ => return None,
                            }
                        }
                        r.bit = sub_end;
                    }
                    // CONSTANTS_BLOCK: record integer constants, `ResourceProperties`, and `ResBind`.
                    11 => {
                        let mut cur_ty = None;
                        while r.bit < sub_end {
                            match r.bits(sub_w, sub_end)? {
                                0 => break,
                                3 => {
                                    let code = r.vbr(6, sub_end)?;
                                    let n = r.vbr(6, sub_end)? as usize;
                                    ops.clear();
                                    for _ in 0..n {
                                        ops.push(r.vbr(6, sub_end)?);
                                    }
                                    if code == 1 && !ops.is_empty() {
                                        cur_ty = Some(ops[0]);
                                    } else if code == 2 {
                                        const_int.push(Some(0));
                                        res_props.push((cur_ty == props_ty && props_ty.is_some()).then_some(0));
                                        res_bind.push((cur_ty == bind_ty && bind_ty.is_some()).then_some((0, 0, 0)));
                                    } else if code == 4 && !ops.is_empty() {
                                        let val = decode_signed(ops[0]) as u32;
                                        const_int.push(Some(val));
                                        res_props.push(None);
                                        res_bind.push(None);
                                    } else if code == 7 {
                                        let int_at = |id: u64, ci: &[Option<u32>]| {
                                            id.checked_sub(value_base)
                                                .and_then(|k| ci.get(k as usize).copied().flatten())
                                        };
                                        let p = if cur_ty == props_ty && props_ty.is_some() && !ops.is_empty() {
                                            int_at(ops[0], &const_int)
                                        } else {
                                            None
                                        };
                                        if let Some(p0) = p && (p0 & 0xFF) == 10 {
                                            has_typed_props = true;
                                        }
                                        let b = if cur_ty == bind_ty && bind_ty.is_some() && ops.len() >= 4 {
                                            match (int_at(ops[0], &const_int), int_at(ops[2], &const_int), int_at(ops[3], &const_int)) {
                                                (Some(lo), Some(sp), Some(cl)) => Some((lo, sp, cl as u8)),
                                                _ => None,
                                            }
                                        } else {
                                            None
                                        };
                                        const_int.push(None);
                                        res_props.push(p);
                                        res_bind.push(b);
                                    } else {
                                        const_int.push(None);
                                        res_props.push(None);
                                        res_bind.push(None);
                                    }
                                }
                                _ => return None,
                            }
                        }
                        r.bit = sub_end;
                    }
                    // VALUE_SYMTAB_BLOCK: inspect kept `dx.op.*` declarations.
                    14 => {
                        seen_symtab = true;
                        while r.bit < sub_end {
                            match r.bits(sub_w, sub_end)? {
                                0 => break,
                                3 => {
                                    let code = r.vbr(6, sub_end)?;
                                    let n = r.vbr(6, sub_end)? as usize;
                                    if code == 1 && n >= 1 {
                                        let val_id = r.vbr(6, sub_end)?;
                                        scratch.clear();
                                        for _ in 1..n {
                                            scratch.push(r.vbr(6, sub_end)? as u8);
                                        }
                                        if scratch.starts_with(b"dx.op.bufferLoad.")
                                            || scratch.starts_with(b"dx.op.bufferStore.")
                                        {
                                            has_buf_load_store = true;
                                        } else if scratch == b"dx.op.getDimensions" {
                                            has_get_dims = true;
                                        } else if scratch == b"dx.op.createHandleFromBinding" {
                                            fn_create_from_binding = Some(val_id);
                                        } else if scratch == b"dx.op.createHandleFromHeap" {
                                            fn_create_from_heap = Some(val_id);
                                        } else if scratch.starts_with(b"dx.op.createHandle") {
                                            buffer_only = false;
                                            typed_set = None;
                                            read_set = None;
                                        } else if scratch == b"dx.op.annotateHandle" {
                                            fn_annotate = Some(val_id);
                                        } else if scratch == b"dx.op.cbufferLoadLegacy.i32" {
                                            fn_cbuf_load_i32 = Some(val_id);
                                        } else if scratch == b"dx.op.waveReadLaneFirst.i32" {
                                            fn_first_lane = Some(val_id);
                                        } else if scratch == b"dx.op.waveReadLaneAt.i32" {
                                            fn_lane_at = Some(val_id);
                                        } else if scratch == b"dx.op.rawBufferLoad.f32" {
                                            fn_raw_buf_load_f32 = Some(val_id);
                                        } else if scratch.starts_with(b"dx.op.textureLoad.")
                                            || scratch.starts_with(b"dx.op.textureGather")
                                            || scratch.starts_with(b"dx.op.sample")
                                        {
                                            texture_reads.push(val_id);
                                        }
                                    } else {
                                        for _ in 0..n {
                                            r.vbr(6, sub_end)?;
                                        }
                                    }
                                }
                                _ => return None,
                            }
                        }
                        r.bit = sub_end;
                    }
                    // FUNCTION_BLOCK: trace every resource `createHandleFromHeap` index expression.
                    12 => {
                        if !seen_symtab {
                            return None;
                        }
                        let fty = *defined_func_tys.get(func_idx)?;
                        func_idx += 1;
                        if fn_create_from_heap.is_none() {
                            typed_set = None;
                            read_set = None;
                        }
                        if fn_create_from_heap.is_none() && !buffer_only {
                            r.bit = sub_end;
                            continue;
                        }
                        let (_, n_params) = (*func_types.get(fty as usize)?)?;
                        let inst_base = value_base
                            .checked_add(const_int.len() as u64)?
                            .checked_add(u64::from(n_params))?;
                        let mut inst_id = inst_base;
                        let mut nodes: Vec<Node> = Vec::new();
                        let mut phi_args: Vec<u32> = Vec::new();
                        let mut heap_handles: Vec<HeapHandle> = Vec::new();
                        let mut unannotated = Vec::new();
                        let mut root_handles = typed_entries::RootHandles::default();
                        // The byte offsets of the dwords read from the view addresses.
                        let mut word_reads: Vec<u32> = Vec::new();
                        // The heap indices samplers are taken at.
                        let mut sampler_reads: Vec<u32> = Vec::new();
                        // The values each cast, extracted value and call is made of (the others
                        // have theirs in their node), one after another, and where each ends.
                        let (mut parts, mut parts_end) = (Vec::new(), Vec::new());

                        let const_raw = |id: u64| -> Option<u32> {
                            id.checked_sub(value_base)
                                .and_then(|k| const_int.get(k as usize).copied().flatten())
                        };
                        let props_raw = |id: u64| -> Option<u32> {
                            id.checked_sub(value_base)
                                .and_then(|k| res_props.get(k as usize).copied().flatten())
                        };
                        let bind_raw = |id: u64| -> Option<(u32, u32, u8)> {
                            id.checked_sub(value_base)
                                .and_then(|k| res_bind.get(k as usize).copied().flatten())
                        };

                        while r.bit < sub_end {
                            match r.bits(sub_w, sub_end)? {
                                0 => break,
                                3 => {
                                    let code = r.vbr(6, sub_end)?;
                                    let n = r.vbr(6, sub_end)? as usize;
                                    ops.clear();
                                    for _ in 0..n {
                                        ops.push(r.vbr(6, sub_end)?);
                                    }
                                    let node_at = |id: u32, nodes: &[Node]| -> Option<Node> {
                                        u64::from(id)
                                            .checked_sub(inst_base)
                                            .and_then(|k| nodes.get(k as usize).copied())
                                    };
                                    match code {
                                        1 | 10 | 11 | 44 => {}
                                        2 => {
                                            if ops.len() < 3 {
                                                return None;
                                            }
                                            let a = u32::try_from(inst_id.checked_sub(ops[0])?).ok()?;
                                            let b = u32::try_from(inst_id.checked_sub(ops[1])?).ok()?;
                                            let node = match ops[2] {
                                                0 => Node::Add(a, b),
                                                1 => Node::Sub(a, b),
                                                2 => Node::Mul(a, b),
                                                7 => Node::Shl(a, b),
                                                8 => Node::LShr(a, b),
                                                10 => Node::And(a, b),
                                                11 => Node::Or(a, b),
                                                _ => Node::Other,
                                            };
                                            nodes.push(node);
                                            inst_id += 1;
                                        }
                                        3 => {
                                            if ops.is_empty() {
                                                return None;
                                            }
                                            let v = u32::try_from(inst_id.checked_sub(ops[0])?).ok()?;
                                            let node = match node_at(v, &nodes) {
                                                Some(Node::MemLoadF32) => Node::PairIndex,
                                                Some(Node::RawWord { index, offset }) if ops.get(2) == Some(&11) => {
                                                    Node::RawBits { index, offset }
                                                }
                                                _ => Node::Other,
                                            };
                                            nodes.push(node);
                                            inst_id += 1;
                                        }
                                        26 => {
                                            if ops.len() < 2 {
                                                return None;
                                            }
                                            let agg = u32::try_from(inst_id.checked_sub(ops[0])?).ok()?;
                                            let idx = ops[1];
                                            let node = match node_at(agg, &nodes) {
                                                Some(Node::UserRow(row)) if idx < 4 => {
                                                    Node::UserDword(row * 4 + idx as u32)
                                                }
                                                Some(Node::MemLoadVec) if idx == 0 => Node::MemLoadF32,
                                                Some(Node::RawLoad { index, offset }) if idx == 0 => {
                                                    Node::RawWord { index, offset }
                                                }
                                                _ => Node::Other,
                                            };
                                            nodes.push(node);
                                            inst_id += 1;
                                        }
                                        29 => {
                                            if ops.len() < 3 {
                                                return None;
                                            }
                                            let t = u32::try_from(inst_id.checked_sub(ops[0])?).ok()?;
                                            let f = u32::try_from(inst_id.checked_sub(ops[1])?).ok()?;
                                            nodes.push(Node::Select(t, f));
                                            inst_id += 1;
                                        }
                                        16 => {
                                            if ops.is_empty() || !(ops.len() - 1).is_multiple_of(2) {
                                                return None;
                                            }
                                            let pairs = (ops.len() - 1) / 2;
                                            let start = u32::try_from(phi_args.len()).ok()?;
                                            let len = u16::try_from(pairs).ok()?;
                                            for k in 0..pairs {
                                                let srel = decode_signed(ops[1 + 2 * k]);
                                                let target = i64::try_from(inst_id).ok()?.checked_sub(srel)?;
                                                phi_args.push(u32::try_from(target).ok()?);
                                            }
                                            nodes.push(Node::Phi(start, len));
                                            inst_id += 1;
                                        }
                                        20 | 28 | 38 | 43 | 46 => {
                                            nodes.push(Node::Other);
                                            inst_id += 1;
                                        }
                                        34 => {
                                            if ops.len() < 4 || ops[1] & (1 << 15) == 0 {
                                                return None;
                                            }
                                            let (is_void, _) = (*func_types.get(ops[2] as usize)?)?;
                                            let callee = inst_id.checked_sub(ops[3])?;
                                            if is_void {
                                                continue;
                                            }
                                            let arg = |k: usize| -> Option<u64> {
                                                inst_id.checked_sub(*ops.get(4 + k)?)
                                            };
                                            // The view addresses are only given their kind and read a dword at a
                                            // time; a heap handle has the form of the one kind of call known.
                                            if Some(callee) == fn_create_from_heap {
                                                read_set = read_set.filter(|_| ops.len() == 8);
                                            } else if Some(callee) == fn_annotate {
                                                read_set = read_set.filter(|_| ops.len() == 7);
                                            } else if ops[4..].iter().any(|&o| {
                                                inst_id.checked_sub(o).and_then(|id| u32::try_from(id).ok())
                                                    .and_then(|id| node_at(id, &nodes))
                                                    .is_some_and(|n| matches!(n, Node::ViewWords))
                                            }) {
                                                let dword = Some(callee) == fn_raw_buf_load_f32 && ops.len() == 10
                                                    && const_raw(arg(4)?) == Some(1);
                                                read_set = read_set.filter(|_| dword);
                                                word_reads.push(u32::try_from(arg(2).unwrap_or(0)).ok()?);
                                            }
                                            // A typed buffer that is no heap entry, or a call
                                            // of another form: the entries are not known.
                                            if Some(callee) == fn_create_from_binding {
                                                root_handles.made(inst_id);
                                                typed_set = typed_set.filter(|_| ops.len() == 8);
                                            } else if Some(callee) == fn_create_from_heap {
                                                typed_set = typed_set.filter(|_| ops.len() == 8);
                                            } else if Some(callee) == fn_annotate {
                                                let kind = arg(2).and_then(props_raw).map(|p| p & 0xff);
                                                let root = root_handles.may_be_typed(arg(1)?, matches!(kind, None | Some(10)));
                                                typed_set = typed_set.filter(|_| ops.len() == 7 && !root);
                                            }
                                            // The emitter creates every resource handle through
                                            // these two ops and annotates it in the same function.
                                            // Kind 10 (typed buffers) can use a Metal texture view.
                                            if buffer_only {
                                                if Some(callee) == fn_create_from_binding || Some(callee) == fn_create_from_heap {
                                                    unannotated.push(inst_id);
                                                } else if Some(callee) == fn_annotate {
                                                    let props = arg(2).and_then(props_raw);
                                                    buffer_only = ops.len() == 7 && matches!(props.map(|p| p & 0xff), Some(11..=14));
                                                    let handle = arg(1)?;
                                                    if let Some(i) = unannotated.iter().position(|&id| id == handle) {
                                                        unannotated.swap_remove(i);
                                                    } else {
                                                        buffer_only = false;
                                                    }
                                                }
                                            }
                                            let node = if Some(callee) == fn_create_from_binding && ops.len() == 8 {
                                                match bind_raw(arg(1)?) {
                                                    Some((0, USER_DATA_SPACE, 2)) => Node::UserCbv,
                                                    Some((0, MEMORY_SPACE, 0)) => Node::MemoryTable,
                                                    Some((slot, ROOT_CBV_SPACE, 0)) if slot == u32::from(VIEW_STRIDES) => Node::RawHandle(RECORD_SIZES),
                                                    Some((1, MEMORY_SPACE, 0)) => Node::ViewWords,
                                                    _ => Node::Other,
                                                }
                                            } else if Some(callee) == fn_annotate && ops.len() == 7 {
                                                let h_val = u32::try_from(arg(1)?).ok()?;
                                                let p_val = arg(2)?;
                                                let props = props_raw(p_val);
                                                let is_uav = props.is_none_or(|p| p & 0x1000 != 0);
                                                let kind = props.map(|p| p & 0xff);
                                                let mut node = Node::Other;
                                                if let Some(handle) = heap_handles.iter_mut().find(|h| h.id == h_val) {
                                                    handle.annotated = true;
                                                    handle.writes |= is_uav;
                                                    handle.typed |= matches!(kind, None | Some(10));
                                                    node = if !is_uav && kind == Some(11) {
                                                        Node::RawHandle(handle.index)
                                                    } else {
                                                        Node::OtherHandle
                                                    };
                                                }
                                                match node_at(h_val, &nodes) {
                                                    Some(Node::UserCbv) => Node::UserCbv,
                                                    Some(Node::MemoryTable) => Node::MemoryTable,
                                                    Some(Node::RawHandle(RECORD_SIZES)) => Node::RawHandle(RECORD_SIZES),
                                                    Some(Node::ViewWords) => Node::ViewWords,
                                                    _ if !is_uav && matches!(kind, Some(1..=9)) => {
                                                        Node::TextureHandle(h_val)
                                                    }
                                                    _ => node,
                                                }
                                            } else if Some(callee) == fn_cbuf_load_i32 && ops.len() == 7 {
                                                let cbv_h = u32::try_from(arg(1)?).ok()?;
                                                match (node_at(cbv_h, &nodes), const_raw(arg(2)?)) {
                                                    (Some(Node::UserCbv), Some(row)) => Node::UserRow(row),
                                                    _ => Node::Other,
                                                }
                                            } else if Some(callee) == fn_raw_buf_load_f32 && ops.len() == 10 {
                                                let srv_h = u32::try_from(arg(1)?).ok()?;
                                                match node_at(srv_h, &nodes) {
                                                    Some(Node::MemoryTable) => Node::MemLoadVec,
                                                    Some(Node::RawHandle(index)) if const_raw(arg(4)?) == Some(1) => {
                                                        Node::RawLoad { index, offset: u32::try_from(arg(2)?).ok()? }
                                                    }
                                                    Some(Node::RawHandle(_) | Node::TextureHandle(_) | Node::OtherHandle) => {
                                                        Node::Loaded
                                                    }
                                                    _ => Node::Other,
                                                }
                                            } else if (Some(callee) == fn_first_lane && ops.len() == 6) || (Some(callee) == fn_lane_at && ops.len() == 7) {
                                                Node::First(u32::try_from(arg(1)?).ok()?)
                                            } else if Some(callee) == fn_create_from_heap && ops.len() == 8 {
                                                let idx_val = u32::try_from(arg(1)?).ok()?;
                                                match const_raw(arg(2)?) {
                                                    Some(1) => sampler_reads.push(idx_val),
                                                    Some(0) => {
                                                        let h_id = u32::try_from(inst_id).ok()?;
                                                        heap_handles.push(HeapHandle {
                                                            id: h_id, index: idx_val, annotated: false, writes: false, sampled: false, typed: false,
                                                        });
                                                    }
                                                    heap => {
                                                        let h_id = u32::try_from(inst_id).ok()?;
                                                        heap_handles.push(HeapHandle {
                                                            id: h_id, index: idx_val, annotated: true, writes: true, sampled: false,
                                                            // True of another width: a sampler's.
                                                            typed: heap != Some(u32::MAX),
                                                        });
                                                    }
                                                }
                                                Node::Other
                                            } else {
                                                if texture_reads.contains(&callee)
                                                    && let Some(h) = arg(1).and_then(|id| u32::try_from(id).ok())
                                                    && let Some(Node::TextureHandle(original)) = node_at(h, &nodes)
                                                    && let Some(handle) = heap_handles.iter_mut().find(|h| h.id == original)
                                                {
                                                    handle.sampled = true;
                                                }
                                                Node::Other
                                            };
                                            nodes.push(node);
                                            inst_id += 1;
                                        }
                                        _ => return None,
                                    }
                                    if parts_end.len() < nodes.len() {
                                        let of = match code {
                                            3 | 26 => &ops[..1],
                                            34 => &ops[4..],
                                            _ => &[],
                                        };
                                        let ids = of.iter().filter_map(|&o| (inst_id - 1).checked_sub(o).filter(|&v| v >= inst_base));
                                        parts.extend(ids.filter_map(|v| u32::try_from(v).ok()));
                                        parts_end.push(parts.len());
                                    }
                                }
                                _ => return None,
                            }
                        }
                        r.bit = sub_end;
                        buffer_only &= unannotated.is_empty();
                        typed_set = typed_set.filter(|_| root_handles.all_known());

                        let node_of = |id: u32| -> Option<Node> {
                            u64::from(id)
                                .checked_sub(inst_base)
                                .and_then(|k| nodes.get(k as usize).copied())
                        };
                        fn eval_const(
                            v: u32,
                            depth: u8,
                            value_base: u64,
                            const_int: &[Option<u32>],
                            inst_base: u64,
                            nodes: &[Node],
                        ) -> Option<u32> {
                            if depth > 16 {
                                return None;
                            }
                            if let Some(c) = u64::from(v)
                                .checked_sub(value_base)
                                .and_then(|k| const_int.get(k as usize).copied().flatten())
                            {
                                return Some(c);
                            }
                            let n = u64::from(v)
                                .checked_sub(inst_base)
                                .and_then(|k| nodes.get(k as usize).copied())?;
                            match n {
                                Node::Add(a, b) => Some(
                                    eval_const(a, depth + 1, value_base, const_int, inst_base, nodes)?
                                        .wrapping_add(eval_const(b, depth + 1, value_base, const_int, inst_base, nodes)?),
                                ),
                                Node::Sub(a, b) => Some(
                                    eval_const(a, depth + 1, value_base, const_int, inst_base, nodes)?
                                        .wrapping_sub(eval_const(b, depth + 1, value_base, const_int, inst_base, nodes)?),
                                ),
                                Node::And(a, b) => Some(
                                    eval_const(a, depth + 1, value_base, const_int, inst_base, nodes)?
                                        & eval_const(b, depth + 1, value_base, const_int, inst_base, nodes)?,
                                ),
                                Node::LShr(a, b) => {
                                    let s = eval_const(b, depth + 1, value_base, const_int, inst_base, nodes)?;
                                    (s < 32).then(|| {
                                        eval_const(a, depth + 1, value_base, const_int, inst_base, nodes)
                                            .map(|x| x >> s)
                                    })?
                                }
                                _ => None,
                            }
                        }
                        fn eval_table_bytes(
                            v: u32,
                            depth: u8,
                            user_data: &[baremetal_shader::emit::UserData],
                            value_base: u64,
                            const_int: &[Option<u32>],
                            inst_base: u64,
                            nodes: &[Node],
                        ) -> Option<(u8, u32)> {
                            if depth > 16 {
                                return None;
                            }
                            let n = u64::from(v)
                                .checked_sub(inst_base)
                                .and_then(|k| nodes.get(k as usize).copied())?;
                            match n {
                                Node::UserDword(ud_idx) => user_data
                                    .iter()
                                    .find(|u| u.index == ud_idx && u.root == RootType::Table && u.dword == 0)
                                    .map(|u| (u.slot, 0)),
                                Node::Add(a, b) => {
                                    if let (Some((slot, off)), Some(k)) = (
                                        eval_table_bytes(a, depth + 1, user_data, value_base, const_int, inst_base, nodes),
                                        eval_const(b, depth + 1, value_base, const_int, inst_base, nodes),
                                    ) {
                                        Some((slot, off.wrapping_add(k)))
                                    } else if let (Some(k), Some((slot, off))) = (
                                        eval_const(a, depth + 1, value_base, const_int, inst_base, nodes),
                                        eval_table_bytes(b, depth + 1, user_data, value_base, const_int, inst_base, nodes),
                                    ) {
                                        Some((slot, off.wrapping_add(k)))
                                    } else {
                                        None
                                    }
                                }
                                Node::Sub(a, b) => {
                                    let (slot, off) = eval_table_bytes(
                                        a, depth + 1, user_data, value_base, const_int, inst_base, nodes,
                                    )?;
                                    let k = eval_const(b, depth + 1, value_base, const_int, inst_base, nodes)?;
                                    Some((slot, off.wrapping_sub(k)))
                                }
                                _ => None,
                            }
                        }
                        #[allow(clippy::too_many_arguments)]
                        fn resolve_index(
                            v: u32,
                            writes: bool,
                            user_data: &[baremetal_shader::emit::UserData],
                            value_base: u64,
                            const_int: &[Option<u32>],
                            inst_base: u64,
                            nodes: &[Node],
                            phi_args: &[u32],
                            visiting: &mut Vec<u32>,
                            seen: &mut Vec<u32>,
                            out: &mut Vec<StageHeapElem>,
                        ) -> bool {
                            if seen.contains(&v) {
                                return true;
                            }
                            if out.len() > 128 {
                                return false;
                            }
                            if let Some(c) = eval_const(v, 0, value_base, const_int, inst_base, nodes) {
                                out.push(StageHeapElem::Fixed { index: c, writes });
                                seen.push(v);
                                return true;
                            }
                            let Some(n) = u64::from(v)
                                .checked_sub(inst_base)
                                .and_then(|k| nodes.get(k as usize).copied())
                            else {
                                return false;
                            };
                            let ok = match n {
                                Node::PairIndex => {
                                    out.push(StageHeapElem::Pairs { writes });
                                    true
                                }
                                Node::Add(a, b) => {
                                    let node_a = u64::from(a).checked_sub(inst_base).and_then(|k| nodes.get(k as usize).copied());
                                    let node_b = u64::from(b).checked_sub(inst_base).and_then(|k| nodes.get(k as usize).copied());
                                    let is_pair_plus_one = (matches!(node_a, Some(Node::PairIndex))
                                        && eval_const(b, 0, value_base, const_int, inst_base, nodes) == Some(1))
                                        || (eval_const(a, 0, value_base, const_int, inst_base, nodes) == Some(1)
                                            && matches!(node_b, Some(Node::PairIndex)));
                                    if is_pair_plus_one {
                                        out.push(StageHeapElem::Pairs { writes });
                                    }
                                    is_pair_plus_one
                                }
                                Node::UserDword(ud_idx) => {
                                    let is_root_pair = user_data.iter().any(|u| {
                                        u.index == ud_idx
                                            && u.root == RootType::Descriptor
                                            && matches!(u.dword, ROOT_SRV_VIEW | ROOT_UAV_VIEW)
                                    });
                                    if is_root_pair {
                                        out.push(StageHeapElem::RootPair { dword: ud_idx, writes });
                                    }
                                    is_root_pair
                                }
                                Node::LShr(addr, shift)
                                    if eval_const(shift, 0, value_base, const_int, inst_base, nodes) == Some(5) =>
                                {
                                    if let Some((slot, byte_off)) = eval_table_bytes(
                                        addr, 0, user_data, value_base, const_int, inst_base, nodes,
                                    ) && (byte_off as i32) >= 0
                                    {
                                        out.push(StageHeapElem::Table {
                                            slot,
                                            offset: byte_off >> 5,
                                            writes,
                                        });
                                        true
                                    } else {
                                        false
                                    }
                                }
                                Node::Select(t, f) => {
                                    resolve_index(t, writes, user_data, value_base, const_int, inst_base, nodes, phi_args, visiting, seen, out)
                                        && resolve_index(f, writes, user_data, value_base, const_int, inst_base, nodes, phi_args, visiting, seen, out)
                                }
                                Node::Phi(start, len) => {
                                    if len == 0 || visiting.contains(&v) {
                                        return false;
                                    }
                                    visiting.push(v);
                                    let args = &phi_args[start as usize..start as usize + usize::from(len)];
                                    let all_ok = args.iter().all(|&arg| {
                                        resolve_index(arg, writes, user_data, value_base, const_int, inst_base, nodes, phi_args, visiting, seen, out)
                                    });
                                    visiting.pop();
                                    all_ok
                                }
                                _ => false,
                            };
                            if ok {
                                seen.push(v);
                            }
                            ok
                        }

                        let constant = |v| eval_const(v, 0, value_base, &const_int, inst_base, &nodes);
                        let skip_null_guard = |v| match node_of(v) {
                            Some(Node::Select(t, f)) if constant(t) == Some(HEAP_VIEWS - 1) => f,
                            _ => v,
                        };
                        fn strip_adds(
                            mut v: u32,
                            node: impl Fn(u32) -> Option<Node>,
                            constant: impl Fn(u32) -> Option<u32>,
                        ) -> Option<(u32, u32)> {
                            let mut offset = 0u32;
                            for _ in 0..16 {
                                let Some(Node::Add(a, b)) = node(v) else { return Some((v, offset)); };
                                if let Some(k) = constant(a) {
                                    offset = offset.wrapping_add(k);
                                    v = b;
                                } else {
                                    offset = offset.wrapping_add(constant(b)?);
                                    v = a;
                                }
                            }
                            None
                        }
                        // The raw table view a heap index names: (table slot, entry).
                        let raw_view = |index: u32| -> Option<(u8, u32)> {
                            let Node::LShr(table_byte, table_shift) = node_of(skip_null_guard(index))? else {
                                return None;
                            };
                            if constant(table_shift) != Some(5) {
                                return None;
                            }
                            let (table, table_offset) = eval_table_bytes(
                                table_byte, 0, user_data, value_base, &const_int, inst_base, &nodes,
                            )?;
                            if !table_offset.is_multiple_of(32) || (table_offset as i32) < 0 {
                                return None;
                            }
                            Some((table, table_offset >> 5))
                        };
                        // One raw dword load: its offset is a constant past a root constant or
                        // past a dword at a fixed offset of another raw table view (#230).
                        // Reject offsets that depend on lane values or additional data.
                        let loaded_word = |word: u32, picked: bool| -> Option<StageTextureIndex> {
                            let Node::RawBits { index, offset } = node_of(word)? else { return None };
                            let (table, entry) = raw_view(index)?;
                            // Constants, one base and at most one lane term `slot << k`, possibly
                            // or-ed with a constant below `1 << k` (#230).
                            let mut terms = vec![offset];
                            let (mut base, mut byte_offset, mut stride) = (None, 0u32, 0u32);
                            let lane = |v: u32| -> Option<u32> {
                                let Node::Shl(x, k) = node_of(v)? else { return None };
                                let k = constant(k)?;
                                (constant(x).is_none() && (2..=8).contains(&k)).then_some(1 << k)
                            };
                            for _ in 0..32 {
                                let Some(t) = terms.pop() else { break };
                                if let Some(k) = constant(t) {
                                    byte_offset = byte_offset.wrapping_add(k);
                                    continue;
                                }
                                match node_of(t)? {
                                    Node::Add(a, b) => terms.extend([a, b]),
                                    _ if stride == 0 && lane(t).is_some() => stride = lane(t)?,
                                    Node::Or(a, b) if stride == 0 => {
                                        let (l, c) = if constant(a).is_some() { (b, a) } else { (a, b) };
                                        let (l, c) = (lane(l)?, constant(c)?);
                                        if c >= l {
                                            return None;
                                        }
                                        stride = l;
                                        byte_offset = byte_offset.wrapping_add(c);
                                    }
                                    _ if base.is_none() => base = Some(t),
                                    _ => return None,
                                }
                            }
                            if !terms.is_empty() {
                                return None;
                            }
                            let base = base?;
                            let (base, mask) = match node_of(base)? {
                                Node::And(a, b) if constant(b) == Some(!3) => (a, !3),
                                Node::And(a, b) if constant(a) == Some(!3) => (b, !3),
                                _ => (base, u32::MAX),
                            };
                            let (constants, dword, base_view) = match node_of(base)? {
                                Node::UserDword(ud_idx) => {
                                    let data =
                                        user_data.iter().find(|u| u.index == ud_idx && u.root == RootType::Constants)?;
                                    (data.slot, data.dword, None)
                                }
                                Node::RawBits { index, offset } => {
                                    let at = constant(offset)?;
                                    if !at.is_multiple_of(4) {
                                        return None;
                                    }
                                    (0, at / 4, Some(raw_view(index)?))
                                }
                                _ => return None,
                            };
                            let wide = picked || base_view.is_some() || stride != 0;
                            Some(StageTextureIndex { table, entry, constants, dword, mask, byte_offset, base_view, stride, wide })
                        };
                        // The root constants' dword a user-data dword is.
                        let root_dword = |word: u32| {
                            user_data.iter().find(|u| u.index == word && u.root == RootType::Constants).map(|u| (u.slot, u.dword))
                        };
                        // The size of a record of a raw table view, as the translator reads it: the
                        // view's dword of the host's table, or a constant where that is 0.
                        let record_size = |v: u32| -> Option<WordStep> {
                            let (v, or) = match node_of(v)? {
                                Node::Select(k, v) => (v, constant(k).filter(|&k| k != 0)?),
                                _ => (v, 0),
                            };
                            let Node::And(word, bits) = node_of(v)? else { return None };
                            let Node::RawBits { index: RECORD_SIZES, offset } = node_of(word)? else { return None };
                            let Node::Mul(view, bytes) = node_of(offset)? else { return None };
                            if (constant(bits), constant(bytes)) != (Some(VIEW_STRIDE_BITS), Some(4)) {
                                return None;
                            }
                            let (table, entry) = raw_view(view)?;
                            Some(WordStep::Record { table, entry, or })
                        };
                        // The number of bits every value a phi merges is shifted up by.
                        let one_shift = |v: u32| -> Option<u32> {
                            let Node::Phi(start, len) = node_of(v)? else { return None };
                            let mut of = phi_args.iter().skip(start as usize).take(usize::from(len)).map(|&a| match node_of(a)? {
                                Node::Shl(_, k) => constant(k),
                                _ => None,
                            });
                            let first = of.next()??;
                            of.all(|k| k == Some(first)).then_some(first)
                        };
                        // Recognize the translated 32-byte resource-heap index of a loaded word,
                        // or of each of the words a lane picks from (a material slot's, #230).
                        // Whether it has that form.
                        let loaded_textures = |index, out: &mut Vec<StageTextureIndex>, words_out: &mut TextureWords| -> bool {
                            // The host's null in its place unless the view there is of the kind sampled.
                            let guarded = match node_of(index) {
                                Some(Node::Select(index, null)) if constant(null).is_some() => Some(skip_null_guard(index)),
                                _ => None,
                            };
                            let Some(Node::LShr(address, shift)) = node_of(guarded.unwrap_or(index)) else { return false };
                            let Some((shifted, add)) = strip_adds(address, node_of, constant) else { return false };
                            if add != 0 || constant(shift) != Some(5) {
                                return false;
                            }
                            // The shifted word itself, or the first lane's of it (all lanes', for a helper lane).
                            let mut shifts = vec![shifted];
                            let mut words = Vec::new();
                            for _ in 0..TEXTURE_INDEX_WORDS {
                                let Some(v) = shifts.pop() else { break };
                                match node_of(v) {
                                    Some(Node::First(x)) => shifts.push(x),
                                    Some(Node::Select(t, f)) => shifts.extend([t, f]),
                                    Some(Node::Shl(word, up)) if constant(up) == Some(5) => words.push((word, guarded.is_some() || shifted != v)),
                                    _ => return false,
                                }
                            }
                            if !shifts.is_empty() {
                                return false;
                            }
                            words.sort_unstable();
                            words.dedup();
                            for _ in 0..TEXTURE_INDEX_WORDS {
                                let Some((w, picked)) = words.pop() else { return true };
                                match node_of(w) {
                                    Some(Node::Select(t, f)) => words.extend([(t, true), (f, true)]),
                                    Some(Node::First(x)) => words.push((x, true)),
                                    Some(Node::Phi(start, len)) => words.extend(
                                        phi_args.iter().skip(start as usize).take(usize::from(len)).map(|&a| (a, true)),
                                    ),
                                    _ => {
                                        let exact = loaded_word(w, picked);
                                        out.extend(exact);
                                        if exact.is_none_or(|e| e.wide) {
                                            let mut lane = None;
                                            let of = uniform(w, 0, &node_of, &constant, &raw_view, &root_dword, &one_shift, &record_size, &mut lane, words_out);
                                            match of {
                                                Some(n) => words_out.indices.push(n),
                                                None if exact.is_none() => words_out.lost += 1,
                                                None => {}
                                            }
                                        }
                                    }
                                }
                            }
                            true
                        };
                        /// The step of `out` that gives value `v`, if it is made of constants, root constants
                        /// and words of buffers, and of one number `lane` that differs from pixel to pixel and
                        /// picks a slot: scaled to 4 bytes or more. Buffer words below it are not taken for one.
                        #[allow(clippy::too_many_arguments)]
                        fn uniform(
                            v: u32,
                            depth: u8,
                            node: &dyn Fn(u32) -> Option<Node>,
                            constant: &dyn Fn(u32) -> Option<u32>,
                            raw_view: &dyn Fn(u32) -> Option<(u8, u32)>,
                            root: &dyn Fn(u32) -> Option<(u8, u32)>,
                            one_shift: &dyn Fn(u32) -> Option<u32>,
                            record_size: &dyn Fn(u32) -> Option<WordStep>,
                            lane: &mut Option<u32>,
                            out: &mut TextureWords,
                        ) -> Option<u16> {
                            if let Some(k) = constant(v) {
                                return out.step(WordStep::Const(k));
                            }
                            if depth > 24 {
                                return None;
                            }
                            if let Some(size) = record_size(v) {
                                return out.step(size);
                            }
                            // A record of a table, by a number that differs from pixel to pixel: all of them in
                            // turn, whatever list that number is read from.
                            if let Some(Node::Mul(a, b)) = node(v)
                                && let Some((x, size)) = record_size(b).map(|s| (a, s)).or_else(|| Some((b, record_size(a)?)))
                            {
                                let before = *lane;
                                let one = uniform(x, depth + 1, node, constant, raw_view, root, one_shift, record_size, lane, out);
                                let x = match one.filter(|_| *lane == before) {
                                    Some(one) => one,
                                    None if before.is_some_and(|l| l != x) => return None,
                                    None => {
                                        *lane = Some(x);
                                        out.step(WordStep::Slot)?
                                    }
                                };
                                let size = out.step(size)?;
                                return out.step(WordStep::Mul(x, size));
                            }
                            let mut of =
                                |v, out: &mut TextureWords| uniform(v, depth + 1, node, constant, raw_view, root, one_shift, record_size, lane, out);
                            let step = match node(v)? {
                                Node::UserDword(word) => root(word).map(|(slot, dword)| WordStep::Root { slot, dword })?,
                                Node::RawBits { index, offset } => {
                                    let (table, entry) = raw_view(index)?;
                                    WordStep::Word { table, entry, at: of(offset, out)? }
                                }
                                Node::Add(a, b) => WordStep::Add(of(a, out)?, of(b, out)?),
                                Node::Sub(a, b) => WordStep::Sub(of(a, out)?, of(b, out)?),
                                Node::And(a, b) => WordStep::And(of(a, out)?, of(b, out)?),
                                Node::Or(a, b) => WordStep::Or(of(a, out)?, of(b, out)?),
                                Node::LShr(a, b) => WordStep::LShr(of(a, out)?, of(b, out)?),
                                Node::First(a) => return of(a, out),
                                Node::Select(a, b) => {
                                    // A helper lane's own, or the first lane's of the same.
                                    let same = matches!(node(b), Some(Node::First(f)) if f == a);
                                    return if same { of(a, out) } else { None };
                                }
                                Node::Shl(a, k) | Node::Mul(a, k) => {
                                    let shifts = matches!(node(v), Some(Node::Shl(..)));
                                    let whole = of(a, out).and_then(|a| Some((a, of(k, out)?)));
                                    let (a, k) = match whole {
                                        Some(whole) => whole,
                                        None => {
                                            // A factor may stand on either side.
                                            let (x, k) = match (constant(k), constant(a)) {
                                                (Some(k), _) => (a, k),
                                                (None, Some(a)) if !shifts => (k, a),
                                                _ => return None,
                                            };
                                            let fits = if shifts { (2..=8).contains(&k) } else { (4..=4096).contains(&k) && k.is_multiple_of(4) };
                                            if !fits || lane.is_some_and(|l| l != x) {
                                                return None;
                                            }
                                            *lane = Some(x);
                                            (out.step(WordStep::Slot)?, out.step(WordStep::Const(k))?)
                                        }
                                    };
                                    if shifts { WordStep::Shl(a, k) } else { WordStep::Mul(a, k) }
                                }
                                Node::Phi(..) => {
                                    let k = one_shift(v).filter(|k| (2..=8).contains(k) && lane.is_none_or(|l| l == v))?;
                                    *lane = Some(v);
                                    WordStep::Shl(out.step(WordStep::Slot)?, out.step(WordStep::Const(k))?)
                                }
                                _ => return None,
                            };
                            out.step(step)
                        }
                        // What a heap index is made of (`typed_entries::in_a_table`).
                        let made_of = |v: u32, out: &mut Vec<u32>| -> bool {
                            let Some(node) = node_of(v) else { return const_raw(u64::from(v)).is_some() };
                            // The host's own table is none of the title's words.
                            let node = match node {
                                Node::RawHandle(RECORD_SIZES) | Node::RawLoad { index: RECORD_SIZES, .. }
                                | Node::RawWord { index: RECORD_SIZES, .. } | Node::RawBits { index: RECORD_SIZES, .. } => Node::Other,
                                node => node,
                            };
                            match node {
                                Node::Add(a, b) | Node::Sub(a, b) | Node::And(a, b) | Node::Or(a, b)
                                | Node::Shl(a, b) | Node::LShr(a, b) | Node::Select(a, b) => out.extend([a, b]),
                                Node::Phi(start, len) => {
                                    out.extend(phi_args.iter().skip(start as usize).take(usize::from(len)));
                                    return len != 0;
                                }
                                Node::First(a) => out.push(a),
                                // A table's address, or a root constant's or another heap's word.
                                Node::UserDword(word) => {
                                    let mut data = user_data.iter().filter(|u| u.index == word).peekable();
                                    return data.peek().is_some() && data.all(|u| u.root != RootType::Table);
                                }
                                // Words the title wrote to memory.
                                Node::RawHandle(_) | Node::TextureHandle(_) | Node::OtherHandle | Node::Loaded
                                | Node::RawLoad { .. } | Node::RawWord { .. } | Node::RawBits { .. }
                                | Node::MemLoadVec | Node::MemLoadF32 | Node::PairIndex => {}
                                Node::Other => {
                                    let k = (u64::from(v) - inst_base) as usize;
                                    let of = &parts[k.checked_sub(1).map_or(0, |k| parts_end[k])..parts_end[k]];
                                    out.extend(of);
                                    return !of.is_empty();
                                }
                                Node::UserCbv | Node::UserRow(_) | Node::MemoryTable | Node::Mul(..) | Node::ViewWords => return false,
                            }
                            true
                        };
                        let mut visiting = Vec::new();
                        let mut seen = Vec::new();
                        let mut local = Vec::new();
                        for handle in heap_handles {
                            let writes = !handle.annotated || handle.writes;
                            let idx_id = skip_null_guard(handle.index);
                            let followed = handle.sampled && !writes && loaded_textures(idx_id, &mut texture_indices, &mut texture_words);
                            visiting.clear();
                            seen.clear();
                            local.clear();
                            let bounded = resolve_index(
                                idx_id,
                                writes,
                                user_data,
                                value_base,
                                &const_int,
                                inst_base,
                                &nodes,
                                &phi_args,
                                &mut visiting,
                                &mut seen,
                                &mut local,
                            );
                            if (handle.typed || !handle.annotated) && let Some(mut set) = typed_set {
                                let named = if bounded {
                                    local.iter().all(|e| match *e {
                                        StageHeapElem::Table { slot, offset, .. } => set.add(slot, offset),
                                        // Where an index past the heap ends up: the host's null.
                                        StageHeapElem::Fixed { index, .. } if index == HEAP_VIEWS - 1 => true,
                                        _ => {
                                            set.elsewhere = true;
                                            true
                                        }
                                    })
                                } else {
                                    set.elsewhere = true;
                                    !typed_entries::in_a_table(idx_id, made_of)
                                };
                                typed_set = named.then_some(set);
                            }
                            if let Some(mut set) = read_set {
                                let named = if bounded {
                                    local.iter().all(|e| match *e {
                                        StageHeapElem::Table { slot, offset, .. } => set.add(slot, offset),
                                        _ => true,
                                    })
                                } else {
                                    !typed_entries::in_a_table(idx_id, made_of)
                                };
                                read_set = named.then_some(set);
                            }
                            if bounded {
                                stage_bounded.extend_from_slice(&local);
                            } else {
                                texture_words.lost += u32::from(handle.sampled && !writes && !followed);
                                stage_unbounded = true;
                                stage_unbounded_writes |= writes;
                            }
                        }
                        // A sampler is an entry of 16 bytes: of a table at a fixed place, or at an index
                        // made of other words. One a lane or the title's data picks in a table is any.
                        'samplers: for index in sampler_reads {
                            let (mut open, mut done) = (vec![index], Vec::new());
                            while let Some(v) = open.pop() {
                                if done.contains(&v) || constant(v).is_some() {
                                    continue;
                                }
                                let named = match node_of(v) {
                                    _ if done.len() > 128 => false,
                                    Some(Node::Select(a, b)) => {
                                        open.extend([a, b]);
                                        true
                                    }
                                    Some(Node::Phi(start, len)) if len != 0 => {
                                        open.extend(phi_args.iter().skip(start as usize).take(usize::from(len)));
                                        true
                                    }
                                    Some(Node::LShr(address, four))
                                        if constant(four) == Some(4)
                                            && let Some((slot, at)) = eval_table_bytes(
                                                address, 0, user_data, value_base, &const_int, inst_base, &nodes,
                                            ) =>
                                    {
                                        (at as i32) >= 0 && read_set.as_mut().is_some_and(|set| set.add(slot, at >> 4))
                                    }
                                    _ => !typed_entries::in_a_table(v, made_of),
                                };
                                if !named {
                                    read_set = None;
                                    break 'samplers;
                                }
                                done.push(v);
                            }
                        }
                        // A dword of an entry's words: at `index << 5` and a constant.
                        for at in word_reads {
                            let Some(mut set) = read_set else { break };
                            let entry = strip_adds(at, node_of, constant).and_then(|(base, add)| match node_of(base)? {
                                Node::Shl(index, five) if constant(five) == Some(5) => Some((skip_null_guard(index), add >> 5)),
                                _ => None,
                            });
                            visiting.clear();
                            seen.clear();
                            local.clear();
                            let named = if let Some((index, add)) = entry
                                && resolve_index(
                                    index, false, user_data, value_base, &const_int, inst_base, &nodes, &phi_args,
                                    &mut visiting, &mut seen, &mut local,
                                )
                            {
                                local.iter().all(|e| match *e {
                                    StageHeapElem::Table { slot, offset, .. } => set.add(slot, offset.wrapping_add(add)),
                                    _ => true,
                                })
                            } else {
                                constant(at).is_some() || !typed_entries::in_a_table(at, made_of)
                            };
                            read_set = named.then_some(set);
                        }
                    }
                    _ => r.bit = sub_end,
                }
            }
            _ => return None,
        }
    }
    dedup_stage_elems(&mut stage_bounded);
    let (texture_words, texture_records) = texture_words.parted();
    texture_indices.sort_unstable();
    texture_indices.dedup();
    let typed_buffers = has_buf_load_store || (has_get_dims && has_typed_props);
    let complete = seen_symtab && func_idx != 0 && func_idx == defined_func_tys.len();
    Some(DxilInfo {
        typed_buffers,
        typed_entries: if typed_buffers { typed_set.filter(|_| complete) } else { Some(TypedEntries::default()) },
        table_reads: read_set.filter(|_| complete),
        buffer_only: buffer_only && complete,
        heap_access: StageHeapAccess {
            unbounded: stage_unbounded,
            unbounded_writes: stage_unbounded_writes,
            bounded: stage_bounded,
        },
        texture_indices,
        texture_words,
        texture_records,
    })
}

/// A compute pipeline and the group size its shader was written with (`numthreads`).
pub struct ComputePso<B: GraphicsBackend> {
    pub pso: B::Pipeline,
    pub threads: [usize; 3],
    pub binding: Option<Binding>,
}

/// One root parameter as the title set it.
pub enum Root<B: GraphicsBackend> {
    Constants(Vec<u32>),
    /// A root SRV, UAV or CBV: a title address.
    View(u64),
    /// A descriptor table: heap and the index of its first entry.
    Table(Rc<NativeHeap<B>>, usize),
}

impl<B: GraphicsBackend> Clone for Root<B> {
    fn clone(&self) -> Self {
        match self {
            Root::Constants(c) => Root::Constants(c.clone()),
            Root::View(a) => Root::View(*a),
            Root::Table(h, i) => Root::Table(h.clone(), *i),
        }
    }
}

type Heaps<B> = (Option<Rc<NativeHeap<B>>>, Option<Rc<NativeHeap<B>>>);

pub struct Targets<B: GraphicsBackend> {
    pub color: Vec<Rc<B::Texture>>,
    pub depth: Option<Rc<B::Texture>>,
}

impl<B: GraphicsBackend> Clone for Targets<B> {
    fn clone(&self) -> Self {
        Targets {
            color: self.color.clone(),
            depth: self.depth.clone(),
        }
    }
}

impl<B: GraphicsBackend> Targets<B> {
    pub(super) fn same(&self, o: &Targets<B>) -> bool {
        self.color.len() == o.color.len()
            && self
                .color
                .iter()
                .zip(&o.color)
                .all(|(a, b)| Rc::ptr_eq(a, b))
            && match (&self.depth, &o.depth) {
                (Some(a), Some(b)) => Rc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
    }
}

/// Target and independent depth/stencil clear values (`None` preserves a plane).
type DepthClear<T> = (Rc<T>, Option<f32>, Option<u8>);

pub enum Cmd<B: GraphicsBackend> {
    Dispatch {
        pso: Rc<ComputePso<B>>,
        root: Vec<Option<Root<B>>>,
        heaps: Heaps<B>,
        groups: [usize; 3],
        /// The thread counts of a dispatch that gives them (`DispatchX` with thread dimensions),
        /// for the pipeline's lanes to start EXEC by; `u32::MAX` for any other dispatch.
        threads: [u32; 3],
        /// `ExecuteIndirect`: the title address of the group counts, read on the GPU.
        indirect: Option<u64>,
        /// `ExecuteIndirect` with a count buffer: its title address and this record's index.
        count: Option<(u64, u32)>,
        /// `ExecuteIndirect`: `(stride, n)`, this record and the `n - 1` that follow it `stride`
        /// bytes apart, each run as its own dispatch (count index one more each); `(0, 1)` else.
        records: (u32, u32),
    },
    Copy {
        dst: u64,
        src: u64,
        len: usize,
    },
    Fill {
        dst: u64,
        len: usize,
        value: u8,
    },
    /// A bottom-of-pipe value write: the low `bytes` bytes of `value` (`super::value_writes`).
    Write {
        at: u64,
        value: u64,
        bytes: u8,
    },
    CopyTexture {
        src: Rc<B::Texture>,
        src_mip: usize,
        src_slice: usize,
        src_origin: [usize; 3],
        size: [usize; 3],
        dst: Rc<B::Texture>,
        dst_mip: usize,
        dst_slice: usize,
        dst_origin: [usize; 3],
    },
    CopyBufferToTexture {
        src: u64,
        len: usize,
        row_pitch: usize,
        slice_pitch: usize,
        size: [usize; 3],
        dst: Rc<B::Texture>,
        dst_mip: usize,
        dst_slice: usize,
        dst_origin: [usize; 3],
    },
    CopyTextureToBuffer {
        src: Rc<B::Texture>,
        src_mip: usize,
        src_slice: usize,
        src_origin: [usize; 3],
        size: [usize; 3],
        dst: u64,
        len: usize,
        row_pitch: usize,
        slice_pitch: usize,
    },
    Clear {
        color: Option<(Rc<B::Texture>, [f64; 4])>,
        depth: Option<DepthClear<B::Texture>>,
        rects: Option<Rc<[ClearRect]>>,
    },
    Draw {
        pso: Rc<B::RenderPipeline>,
        binding: Option<Rc<Binding>>,
        topology: Topology,
        root: Vec<Option<Root<B>>>,
        heaps: Heaps<B>,
        targets: Targets<B>,
        vertex: Vec<(usize, u64, u32)>,
        index: Option<(u64, u32, bool)>,
        state: DrawState,
        call: DrawCall,
        /// `ExecuteIndirect`: the title address of the argument record, read on the GPU (`call`
        /// gives only its kind).
        indirect: Option<u64>,
        /// `ExecuteIndirect` with a count buffer: its title address and this record's index.
        count: Option<(u64, u32)>,
        /// As [`Cmd::Dispatch`]'s: the records of one `ExecuteIndirect`, each its own draw.
        records: (u32, u32),
    },
    /// A resource barrier, enhanced barrier group, or pipeline sync recorded by the title.
    Barrier,
    #[cfg(target_vendor = "apple")]
    Ambient {
        request: super::ambient::Request,
        root: Vec<Option<Root<B>>>,
        sky: Option<Rc<B::Texture>>,
    },
    /// MetalFX beside the title's FidelityFX (#745): the root its main pass read its inputs
    /// through, and the root of its output pass.
    #[cfg(target_vendor = "apple")]
    Upscale {
        constants: super::metalfx::Constants,
        inputs: Vec<Option<Root<B>>>,
        root: Vec<Option<Root<B>>>,
    },
    /// `BAREMETAL_SMOOTH`: the planes the title's upscaler read through `root` are kept, under
    /// `number`.
    #[cfg(target_vendor = "apple")]
    Planes { number: u64, root: Vec<Option<Root<B>>> },
    /// `BAREMETAL_OWN_LIGHT`: a command the plan names stood here, or follows.
    Own(Rc<super::own_light::Mark<B>>),
}

impl<B: GraphicsBackend> Cmd<B> {
    /// Counts marker visits in queue order, including repeated submissions of the recording.
    pub(super) fn submit_barrier(&self) -> bool {
        let barrier = matches!(self, Self::Barrier);
        #[cfg(target_vendor = "apple")]
        if barrier {
            baremetal_metal::frame_time::count(baremetal_metal::frame_time::Metric::BarrierMarkersSubmitted, 1);
        }
        barrier
    }
}

impl<B: GraphicsBackend> Clone for Cmd<B> {
    fn clone(&self) -> Self {
        match self {
            Cmd::Dispatch {
                pso,
                root,
                heaps,
                groups,
                threads,
                indirect,
                count,
                records,
            } => Cmd::Dispatch {
                pso: pso.clone(),
                root: root.clone(),
                heaps: heaps.clone(),
                groups: *groups,
                threads: *threads,
                indirect: *indirect,
                count: *count,
                records: *records,
            },
            Cmd::Copy { dst, src, len } => Cmd::Copy {
                dst: *dst,
                src: *src,
                len: *len,
            },
            Cmd::Fill { dst, len, value } => Cmd::Fill {
                dst: *dst,
                len: *len,
                value: *value,
            },
            Cmd::Write { at, value, bytes } => Cmd::Write { at: *at, value: *value, bytes: *bytes },
            Cmd::CopyTexture {
                src,
                src_mip,
                src_slice,
                src_origin,
                size,
                dst,
                dst_mip,
                dst_slice,
                dst_origin,
            } => Cmd::CopyTexture {
                src: src.clone(),
                src_mip: *src_mip,
                src_slice: *src_slice,
                src_origin: *src_origin,
                size: *size,
                dst: dst.clone(),
                dst_mip: *dst_mip,
                dst_slice: *dst_slice,
                dst_origin: *dst_origin,
            },
            Cmd::CopyBufferToTexture {
                src,
                len,
                row_pitch,
                slice_pitch,
                size,
                dst,
                dst_mip,
                dst_slice,
                dst_origin,
            } => Cmd::CopyBufferToTexture {
                src: *src,
                len: *len,
                row_pitch: *row_pitch,
                slice_pitch: *slice_pitch,
                size: *size,
                dst: dst.clone(),
                dst_mip: *dst_mip,
                dst_slice: *dst_slice,
                dst_origin: *dst_origin,
            },
            Cmd::CopyTextureToBuffer {
                src,
                src_mip,
                src_slice,
                src_origin,
                size,
                dst,
                len,
                row_pitch,
                slice_pitch,
            } => Cmd::CopyTextureToBuffer {
                src: src.clone(),
                src_mip: *src_mip,
                src_slice: *src_slice,
                src_origin: *src_origin,
                size: *size,
                dst: *dst,
                len: *len,
                row_pitch: *row_pitch,
                slice_pitch: *slice_pitch,
            },
            Cmd::Clear { color, depth, rects } => Cmd::Clear {
                color: color.clone(),
                depth: depth.clone(),
                rects: rects.clone(),
            },
            Cmd::Draw {
                pso,
                binding,
                topology,
                root,
                heaps,
                targets,
                vertex,
                index,
                state,
                call,
                indirect,
                count,
                records,
            } => Cmd::Draw {
                pso: pso.clone(),
                binding: binding.clone(),
                topology: *topology,
                root: root.clone(),
                heaps: heaps.clone(),
                targets: targets.clone(),
                vertex: vertex.clone(),
                index: *index,
                state: *state,
                call: *call,
                indirect: *indirect,
                count: *count,
                records: *records,
            },
            Cmd::Barrier => Cmd::Barrier,
            #[cfg(target_vendor = "apple")]
            Cmd::Ambient { request, root, sky } => Cmd::Ambient {
                request: *request,
                root: root.clone(),
                sky: sky.clone(),
            },
            #[cfg(target_vendor = "apple")]
            Cmd::Upscale { constants, inputs, root } => Cmd::Upscale {
                constants: *constants,
                inputs: inputs.clone(),
                root: root.clone(),
            },
            #[cfg(target_vendor = "apple")]
            Cmd::Planes { number, root } => Cmd::Planes { number: *number, root: root.clone() },
            Cmd::Own(mark) => Cmd::Own(mark.clone()),
        }
    }
}

/// The state a title sets between commands.
struct State<B: GraphicsBackend> {
    compute: Option<Rc<ComputePso<B>>>,
    graphics: Option<(Rc<B::RenderPipeline>, Topology)>,
    graphics_binding: Option<Rc<Binding>>,
    compute_root: Vec<Option<Root<B>>>,
    graphics_root: Vec<Option<Root<B>>>,
    #[cfg(target_vendor = "apple")]
    compute_root_gen: u64,
    #[cfg(target_vendor = "apple")]
    graphics_root_gen: u64,
    heaps: Heaps<B>,
    targets: Targets<B>,
    vertex: BTreeMap<usize, (u64, u32)>,
    #[cfg(target_vendor = "apple")]
    vertex_gen: u64,
    index: Option<(u64, u32, bool)>,
    draw: DrawState,
}

/// The most groups one direct dispatch or mesh dispatch may ask for in all, and the most
/// instances and vertices (or indices) in all one direct draw may: the GPU gate's limits on an
/// indirect record (baremetal-metal `GATE`), kept on direct calls too (#20). A count past them is
/// what a title left unfinished or misread; Metal would run it, and the queue (and on a 16 GB Mac
/// the WindowServer, then the kernel) waits for ever. A guard of ours, not a console rule. Guess:
/// none of the title's direct calls comes near (9,192 groups at most in its indirect records here).
pub(crate) const MAX_GROUPS: u64 = 1 << 22;
pub(crate) const MAX_INSTANCES: u64 = 1 << 20;
pub(crate) const MAX_VERTICES: u64 = 1 << 26;

/// The kinds of direct work the caps drop (`capped`): dispatch, draw, mesh dispatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Capped {
    Dispatch,
    Draw,
    Mesh,
}

static CAPPED: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Whether direct `groups` ask for more than [`MAX_GROUPS`] in all.
pub(crate) fn groups_over_cap(groups: [u64; 3]) -> bool {
    groups.iter().map(|&g| u128::from(g)).product::<u128>() > u128::from(MAX_GROUPS)
}

/// The kind of a direct draw call over the caps, if it is.
pub(crate) fn draw_over_cap(call: &DrawCall) -> Option<Capped> {
    let many = |vertices: u32, instances: u32| {
        u64::from(instances) > MAX_INSTANCES || u64::from(vertices) * u64::from(instances) > MAX_VERTICES
    };
    match *call {
        DrawCall::Arrays { vertex_count, instance_count, .. } => many(vertex_count, instance_count).then_some(Capped::Draw),
        DrawCall::Indexed { index_count, instance_count, .. } => many(index_count, instance_count).then_some(Capped::Draw),
        DrawCall::Mesh { groups } => groups_over_cap(groups.map(u64::from)).then_some(Capped::Mesh),
        // An indirect record's draw (#13): its counts are only known on the GPU, past the caps.
        DrawCall::Rects | DrawCall::InstancedRect => None,
    }
}

/// Counts one call of `kind` dropped by the caps; the first of each kind is logged with what it
/// asked for. Returns whether this one was logged.
pub(crate) fn note_capped(kind: Capped, asked: &dyn std::fmt::Debug) -> bool {
    let first = CAPPED[kind as usize].fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0;
    if first {
        tracing::warn!(
            ?kind,
            ?asked,
            max_groups = MAX_GROUPS,
            max_instances = MAX_INSTANCES,
            max_vertices = MAX_VERTICES,
            "a direct call asks for more work than any of the title's should: it runs nothing (logged once per kind; the count is `capped_*` in the stats line)"
        );
    }
    first
}

/// Drops empty and oversized direct dispatches. Indirect records use the GPU gate.
pub(super) fn skip_direct_dispatch(groups: [usize; 3]) -> bool {
    if groups.contains(&0) {
        return true;
    }
    if groups_over_cap(groups.map(|g| g as u64)) {
        note_capped(Capped::Dispatch, &groups);
        return true;
    }
    false
}

/// Drops empty and oversized direct draws and mesh dispatches.
pub(super) fn skip_direct_draw(call: &DrawCall) -> bool {
    let empty = match *call {
        DrawCall::Arrays { vertex_count, instance_count, .. } => {
            vertex_count == 0 || instance_count == 0
        }
        DrawCall::Indexed { index_count, instance_count, .. } => {
            index_count == 0 || instance_count == 0
        }
        DrawCall::Mesh { groups } => groups.contains(&0),
        DrawCall::Rects | DrawCall::InstancedRect => false,
    };
    if empty {
        return true;
    }
    if let Some(kind) = draw_over_cap(call) {
        note_capped(kind, call);
        return true;
    }
    false
}

/// Direct dispatches, draws and mesh dispatches the caps dropped so far.
#[cfg(target_vendor = "apple")]
pub(crate) fn capped() -> [u64; 3] {
    CAPPED.each_ref().map(|c| c.load(std::sync::atomic::Ordering::Relaxed))
}

pub struct NativeList<B: GraphicsBackend> {
    pub(super) cmds: Vec<Cmd<B>>,
    /// Pass-trace lines (`BAREMETAL_TRACE_PASSES`), each with the command count when it was recorded;
    /// empty unless the trace's window is open.
    pub(super) notes: Vec<(usize, String)>,
    /// How many of the commands are value writes.
    pub(super) value_writes: usize,
    #[cfg(any(test, target_vendor = "apple"))]
    heap_work: std::cell::Cell<Option<bool>>,
    state: State<B>,
}

fn set<B: GraphicsBackend>(root: &mut Vec<Option<Root<B>>>, slot: usize, value: Root<B>) {
    if root.len() <= slot {
        root.resize_with(slot + 1, || None);
    }
    root[slot] = Some(value);
}

impl<B: GraphicsBackend> Default for NativeList<B> {
    fn default() -> Self {
        NativeList {
            cmds: Vec::new(),
            notes: Vec::new(),
            value_writes: 0,
            #[cfg(any(test, target_vendor = "apple"))]
            heap_work: std::cell::Cell::new(None),
            state: State {
                compute: None,
                graphics: None,
                graphics_binding: None,
                compute_root: Vec::new(),
                graphics_root: Vec::new(),
                #[cfg(target_vendor = "apple")]
                compute_root_gen: 1,
                #[cfg(target_vendor = "apple")]
                graphics_root_gen: 1,
                heaps: (None, None),
                targets: Targets {
                    color: Vec::new(),
                    depth: None,
                },
                vertex: BTreeMap::new(),
                #[cfg(target_vendor = "apple")]
                vertex_gen: 1,
                index: None,
                draw: DrawState::default(),
            },
        }
    }
}

impl<B: GraphicsBackend> NativeList<B> {
    /// Append an ambient pass only when the corresponding draw or dispatch was recorded.
    #[cfg(target_vendor = "apple")]
    pub(super) fn ambient_after(
        &mut self, request: super::ambient::Request, previous_len: usize, empty_dispatch: bool,
    ) {
        let added = &self.cmds[previous_len..];
        let command = if request.stage.is_sky() {
            let Some(Cmd::Draw { targets, .. }) = added.last() else { return };
            let Some(sky) = targets.color.first() else { return };
            Cmd::Ambient { request, root: Vec::new(), sky: Some(sky.clone()) }
        } else {
            let root = added.iter().rev().find_map(|command| match command {
                Cmd::Dispatch { root, .. } => Some(root),
                _ => None,
            }).or_else(|| empty_dispatch.then_some(&self.state.compute_root));
            let Some(root) = root else { return };
            Cmd::Ambient { request, root: root.clone(), sky: None }
        };
        self.cmds.push(command);
    }

    /// The graphics root parameters and binding the next draw takes (for traces).
    #[cfg(any(test, target_vendor = "apple"))]
    pub(super) fn graphics_args(&self) -> (&[Option<Root<B>>], Option<&Binding>) {
        (&self.state.graphics_root, self.state.graphics_binding.as_deref())
    }

    /// The resource heap `SetDescriptorHeaps` bound last: the one a shader that takes views
    /// from the heap at indices it computes reads.
    #[cfg(target_vendor = "apple")]
    pub(super) fn resource_heap(&self) -> Option<&Rc<NativeHeap<B>>> {
        self.state.heaps.0.as_ref()
    }

    /// The compute root parameters the next dispatch takes (for traces).
    #[cfg(any(test, target_vendor = "apple"))]
    pub(super) fn compute_args(&self) -> &[Option<Root<B>>] {
        &self.state.compute_root
    }

    /// The bound compute pipeline's shader binding (for traces).
    #[cfg(target_vendor = "apple")]
    pub(super) fn compute_binding(&self) -> Option<&Binding> {
        self.state.compute.as_ref().and_then(|p| p.binding.as_ref())
    }

    /// Replacing scalar root state is local to this list, except when it would drop a table's
    /// shared Rc. Inspecting the discriminant does not touch that Rc's reference count.
    #[cfg(target_vendor = "apple")]
    pub(super) fn plain_root(&self, compute: bool, slot: usize) -> bool {
        let roots = if compute { &self.state.compute_root } else { &self.state.graphics_root };
        !matches!(roots.get(slot), Some(Some(Root::Table(..))))
    }

    #[cfg(target_vendor = "apple")]
    pub(super) fn take_root_table(&mut self, compute: bool, slot: usize) -> Option<Root<B>> {
        let (roots, epoch) = if compute {
            (&mut self.state.compute_root, &mut self.state.compute_root_gen)
        } else {
            (&mut self.state.graphics_root, &mut self.state.graphics_root_gen)
        };
        let entry = roots.get_mut(slot)?;
        if matches!(entry, Some(Root::Table(..))) {
            *epoch += 1;
            entry.take()
        } else {
            None
        }
    }

    #[cfg(target_vendor = "apple")]
    pub(super) fn take_all_root_tables(&mut self, compute: bool) -> Vec<(usize, Rc<NativeHeap<B>>, usize)> {
        let (roots, epoch) = if compute {
            (&mut self.state.compute_root, &mut self.state.compute_root_gen)
        } else {
            (&mut self.state.graphics_root, &mut self.state.graphics_root_gen)
        };
        let mut out = Vec::new();
        for (slot, entry) in roots.iter_mut().enumerate() {
            if matches!(entry, Some(Root::Table(..)))
                && let Some(Root::Table(h, idx)) = entry.take()
            {
                out.push((slot, h, idx));
            }
        }
        if !out.is_empty() {
            *epoch += 1;
        }
        out
    }

    #[cfg(target_vendor = "apple")]
    pub(super) fn take_heaps(&mut self) -> Heaps<B> {
        std::mem::take(&mut self.state.heaps)
    }

    #[cfg(any(test, target_vendor = "apple"))]
    pub(super) fn current_targets(&self) -> &Targets<B> {
        &self.state.targets
    }

    /// `OMSetRenderTargets` with a set made before; `None` binds no attachment.
    #[cfg(any(test, target_vendor = "apple"))]
    pub(super) fn set_targets(&mut self, targets: Option<Targets<B>>) {
        self.state.targets = targets.unwrap_or(Targets { color: Vec::new(), depth: None });
    }

    #[cfg(target_vendor = "apple")]
    pub(super) fn compute_roots(&self) -> (&[Option<Root<B>>], u64) {
        (&self.state.compute_root, self.state.compute_root_gen)
    }

    #[cfg(target_vendor = "apple")]
    pub(super) fn graphics_roots(&self) -> (&[Option<Root<B>>], u64) {
        (&self.state.graphics_root, self.state.graphics_root_gen)
    }

    #[cfg(target_vendor = "apple")]
    pub(super) fn vertex_state(&self) -> (&BTreeMap<usize, (u64, u32)>, u64) {
        (&self.state.vertex, self.state.vertex_gen)
    }

    #[cfg(target_vendor = "apple")]
    pub(super) fn draw_state(&self, mesh: bool) -> (Option<(u64, u32, bool)>, DrawState) {
        (if mesh { None } else { self.state.index }, self.state.draw)
    }

    #[cfg(target_vendor = "apple")]
    pub(super) fn with_cmds_and_notes(&self, cmds: Vec<Cmd<B>>) -> NativeList<B> {
        NativeList {
            cmds,
            notes: self.notes.clone(),
            ..NativeList::default()
        }
    }

    #[cfg(any(test, target_vendor = "apple"))]
    pub(super) fn cmds_len(&self) -> usize {
        self.cmds.len()
    }

    #[cfg(any(test, target_vendor = "apple"))]
    pub(super) fn merge_cmds(&mut self, mut insertions: Vec<(usize, Cmd<B>)>) {
        if insertions.is_empty() {
            return;
        }
        if self.cmds.is_empty() {
            self.cmds = insertions.into_iter().map(|(_, cmd)| cmd).collect();
            return;
        }
        let existing = std::mem::take(&mut self.cmds);
        let mut merged = Vec::with_capacity(existing.len() + insertions.len());
        let mut ins = insertions.drain(..).peekable();
        for (idx, cmd) in existing.into_iter().enumerate() {
            while ins.peek().is_some_and(|(pos, _)| *pos <= idx) {
                merged.push(ins.next().expect("peeked").1);
            }
            merged.push(cmd);
        }
        for (_, cmd) in ins {
            merged.push(cmd);
        }
        self.cmds = merged;
        #[cfg(any(test, target_vendor = "apple"))]
        self.heap_work.set(None);
    }

    #[cfg(any(test, target_vendor = "apple"))]
    pub(crate) fn has_heap_work(&self) -> bool {
        if let Some(has) = self.heap_work.get() {
            return has;
        }
        let has = self.cmds.iter().any(|c| match c {
            Cmd::Draw { binding: Some(b), heaps: (Some(_), _), .. } => b.bake_meta().is_heap_draw,
            Cmd::Dispatch { pso, heaps: (Some(_), _), .. } => {
                pso.binding.as_ref().is_some_and(|b| b.bake_meta().is_heap_draw)
            }
            _ => false,
        });
        self.heap_work.set(Some(has));
        has
    }

    /// `Reset`: forget everything recorded and set.
    pub fn reset(&mut self) {
        *self = NativeList::default();
    }

    pub fn is_empty(&self) -> bool {
        !self.cmds.iter().any(|c| !matches!(c, Cmd::Barrier))
    }

    pub fn barrier(&mut self) {
        self.cmds.push(Cmd::Barrier);
        #[cfg(target_vendor = "apple")]
        baremetal_metal::frame_time::count(baremetal_metal::frame_time::Metric::BarrierMarkersRecorded, 1);
    }

    #[cfg(target_vendor = "apple")]
    pub(super) fn ends_with_barrier(&self) -> bool {
        matches!(self.cmds.last(), Some(Cmd::Barrier))
    }

    #[cfg(all(test, target_vendor = "apple"))]
    pub(crate) fn cmd_count(&self) -> usize {
        self.cmds.len()
    }

    /// What was recorded so far as a list of its own, leaving this one empty with its state kept
    /// (the title goes on recording after a wait with the pipeline and root arguments it had set).
    pub fn cut(&mut self) -> NativeList<B> {
        NativeList {
            cmds: std::mem::take(&mut self.cmds),
            notes: std::mem::take(&mut self.notes),
            value_writes: std::mem::take(&mut self.value_writes),
            ..NativeList::default()
        }
    }

    /// A copy of the recorded commands (a title may reset and re-record a list it submitted).
    pub fn snapshot(&self) -> NativeList<B> {
        NativeList {
            cmds: self.cmds.clone(),
            notes: self.notes.clone(),
            value_writes: self.value_writes,
            ..NativeList::default()
        }
    }

    /// A write of `value`'s low `bytes` (little endian, 8 at most) at title address `at`, in order
    /// with the rest of the list on the GPU (bottom-of-pipe value writes).
    pub fn write_value(&mut self, at: u64, value: u64, bytes: usize) {
        if bytes > 0 {
            self.cmds.push(Cmd::Write { at, value, bytes: bytes.min(8) as u8 });
            self.value_writes += 1;
        }
    }

    /// `SetDescriptorHeaps`.
    pub fn set_heaps(
        &mut self,
        resource: Option<&Rc<NativeHeap<B>>>,
        sampler: Option<&Rc<NativeHeap<B>>>,
    ) {
        self.state.heaps = (resource.cloned(), sampler.cloned());
    }

    pub fn set_compute_pipeline(&mut self, pso: &Rc<ComputePso<B>>) {
        self.state.compute = Some(pso.clone());
    }

    pub fn set_graphics_pipeline(&mut self, pso: &Rc<B::RenderPipeline>, topology: Topology) {
        self.state.graphics = Some((pso.clone(), topology));
        self.state.graphics_binding = None;
    }

    /// The argument layout of the graphics pipeline set last (a translated title shader's).
    pub fn set_graphics_binding(&mut self, binding: Option<Rc<Binding>>) {
        self.state.graphics_binding = binding;
    }

    /// `SetComputeRoot32BitConstants` (the whole parameter).
    pub fn set_compute_root_constants(&mut self, slot: usize, words: &[u32]) {
        #[cfg(target_vendor = "apple")]
        {
            self.state.compute_root_gen += 1;
        }
        set(
            &mut self.state.compute_root,
            slot,
            Root::Constants(words.to_vec()),
        );
    }

    /// `SetComputeRoot32BitConstant(s)` / `SetGraphicsRoot32BitConstant(s)` at `offset` words into
    /// the parameter: the words before it keep what was set (zero if nothing was).
    pub fn set_root_constants_at(&mut self, compute: bool, slot: usize, offset: usize, words: &[u32]) {
        #[cfg(target_vendor = "apple")]
        {
            if compute {
                self.state.compute_root_gen += 1;
            } else {
                self.state.graphics_root_gen += 1;
            }
        }
        let root = if compute {
            &mut self.state.compute_root
        } else {
            &mut self.state.graphics_root
        };
        if let Some(Some(Root::Constants(all))) = root.get_mut(slot) {
            if all.len() < offset + words.len() {
                all.resize(offset + words.len(), 0);
            }
            all[offset..offset + words.len()].copy_from_slice(words);
            return;
        }
        let mut all = vec![0; offset + words.len()];
        all[offset..offset + words.len()].copy_from_slice(words);
        set(root, slot, Root::Constants(all));
    }

    /// `SetComputeRootShaderResourceView` / `UnorderedAccessView` / `ConstantBufferView`.
    pub fn set_compute_root_view(&mut self, slot: usize, address: u64) {
        #[cfg(target_vendor = "apple")]
        {
            self.state.compute_root_gen += 1;
        }
        set(&mut self.state.compute_root, slot, Root::View(address));
    }

    /// `SetComputeRootDescriptorTable`.
    pub fn set_compute_root_table(&mut self, slot: usize, heap: &Rc<NativeHeap<B>>, index: usize) {
        #[cfg(target_vendor = "apple")]
        {
            self.state.compute_root_gen += 1;
        }
        set(
            &mut self.state.compute_root,
            slot,
            Root::Table(heap.clone(), index),
        );
    }

    pub fn set_graphics_root_constants(&mut self, slot: usize, words: &[u32]) {
        #[cfg(target_vendor = "apple")]
        {
            self.state.graphics_root_gen += 1;
        }
        set(
            &mut self.state.graphics_root,
            slot,
            Root::Constants(words.to_vec()),
        );
    }

    /// The graphics root views set (slot, title address), for diagnostics.
    pub fn graphics_root_views(&self) -> Vec<(usize, u64)> {
        let views = self.state.graphics_root.iter().enumerate();
        views.filter_map(|(slot, r)| match r {
            Some(Root::View(address)) => Some((slot, *address)),
            _ => None,
        })
        .collect()
    }

    pub fn set_graphics_root_view(&mut self, slot: usize, address: u64) {
        #[cfg(target_vendor = "apple")]
        {
            self.state.graphics_root_gen += 1;
        }
        set(&mut self.state.graphics_root, slot, Root::View(address));
    }

    pub fn set_graphics_root_table(&mut self, slot: usize, heap: &Rc<NativeHeap<B>>, index: usize) {
        #[cfg(target_vendor = "apple")]
        {
            self.state.graphics_root_gen += 1;
        }
        set(
            &mut self.state.graphics_root,
            slot,
            Root::Table(heap.clone(), index),
        );
    }

    /// `Dispatch`. Needs the compute pipeline set.
    pub fn dispatch(&mut self, x: u32, y: u32, z: u32) -> Result<(), String> {
        self.dispatch_from([x as usize, y as usize, z as usize], [u32::MAX; 3], None, None)
    }

    /// `DispatchX` with thread counts, of a pipeline translated for them
    /// (`baremetal_shader::emit::Options::thread_counts`): whole groups, rounded up, whose threads
    /// past the counts start with EXEC off.
    pub fn dispatch_threads(&mut self, threads: [u32; 3]) -> Result<(), String> {
        let per = self.state.compute.as_ref().ok_or("dispatch without a compute pipeline")?.threads;
        let groups = std::array::from_fn(|d| (threads[d] as usize).div_ceil(per[d]));
        self.dispatch_from(groups, threads, None, None)
    }

    /// One dispatch of `ExecuteIndirect`: its group counts are the three words at title address
    /// `record`, read on the GPU.
    pub fn dispatch_indirect(&mut self, record: u64) -> Result<(), String> {
        self.dispatch_from([0; 3], [u32::MAX; 3], Some(record), None)
    }

    /// Record `index` of an `ExecuteIndirect` of dispatches with a count buffer at title address
    /// `count`: it runs only if `index` is below the count, read on the GPU when it runs.
    pub fn dispatch_indirect_counted(
        &mut self,
        record: u64,
        count: u64,
        index: u32,
    ) -> Result<(), String> {
        self.dispatch_from([0; 3], [u32::MAX; 3], Some(record), Some((count, index)))
    }

    fn dispatch_from(
        &mut self,
        groups: [usize; 3],
        threads: [u32; 3],
        indirect: Option<u64>,
        count: Option<(u64, u32)>,
    ) -> Result<(), String> {
        let pso = self
            .state
            .compute
            .clone()
            .ok_or("dispatch without a compute pipeline")?;
        if indirect.is_none() && skip_direct_dispatch(groups) {
            return Ok(());
        }
        self.cmds.push(Cmd::Dispatch {
            pso,
            root: self.state.compute_root.clone(),
            heaps: self.state.heaps.clone(),
            groups,
            threads,
            indirect,
            count,
            records: (0, 1),
        });
        Ok(())
    }

    /// `CopyBufferRegion` between title addresses. Runs on the GPU, in order with the rest.
    pub fn copy_buffer_region(&mut self, dst: u64, src: u64, len: usize) {
        if len > 0 {
            self.cmds.push(Cmd::Copy { dst, src, len });
        }
    }

    /// A byte fill of title memory (the console's `FillMemoryX`).
    pub fn fill(&mut self, dst: u64, len: usize, value: u8) {
        if len > 0 {
            self.cmds.push(Cmd::Fill { dst, len, value });
        }
    }

    /// Texture-to-texture region copy, ordered on the GPU with the rest of the list.
    #[allow(clippy::too_many_arguments)]
    pub fn copy_texture_region(
        &mut self,
        src: &Rc<B::Texture>,
        src_mip: usize,
        src_slice: usize,
        src_origin: [usize; 3],
        size: [usize; 3],
        dst: &Rc<B::Texture>,
        dst_mip: usize,
        dst_slice: usize,
        dst_origin: [usize; 3],
    ) {
        if size.contains(&0) {
            return;
        }
        self.cmds.push(Cmd::CopyTexture {
            src: src.clone(),
            src_mip,
            src_slice,
            src_origin,
            size,
            dst: dst.clone(),
            dst_mip,
            dst_slice,
            dst_origin,
        });
    }

    /// Linear buffer footprint to texture region copy, ordered on the GPU.
    #[allow(clippy::too_many_arguments)]
    pub fn copy_buffer_to_texture(
        &mut self,
        src: u64,
        len: usize,
        row_pitch: usize,
        slice_pitch: usize,
        size: [usize; 3],
        dst: &Rc<B::Texture>,
        dst_mip: usize,
        dst_slice: usize,
        dst_origin: [usize; 3],
    ) {
        if len == 0 || size.contains(&0) {
            return;
        }
        self.cmds.push(Cmd::CopyBufferToTexture {
            src,
            len,
            row_pitch,
            slice_pitch,
            size,
            dst: dst.clone(),
            dst_mip,
            dst_slice,
            dst_origin,
        });
    }

    /// Texture region to linear buffer footprint copy, ordered on the GPU.
    #[allow(clippy::too_many_arguments)]
    pub fn copy_texture_to_buffer(
        &mut self,
        src: &Rc<B::Texture>,
        src_mip: usize,
        src_slice: usize,
        src_origin: [usize; 3],
        size: [usize; 3],
        dst: u64,
        len: usize,
        row_pitch: usize,
        slice_pitch: usize,
    ) {
        if len == 0 || size.contains(&0) {
            return;
        }
        self.cmds.push(Cmd::CopyTextureToBuffer {
            src: src.clone(),
            src_mip,
            src_slice,
            src_origin,
            size,
            dst,
            len,
            row_pitch,
            slice_pitch,
        });
    }

    /// `OMSetRenderTargets`.
    pub fn set_render_targets(&mut self, color: &[Rc<B::Texture>], depth: Option<&Rc<B::Texture>>) {
        self.state.targets = Targets {
            color: color.to_vec(),
            depth: depth.cloned(),
        };
    }

    #[cfg(all(test, target_vendor = "apple"))]
    pub(super) fn color_targets(&self) -> &[Rc<B::Texture>] {
        &self.state.targets.color
    }

    #[cfg(all(test, target_vendor = "apple"))]
    pub(super) fn depth_target(&self) -> Option<&Rc<B::Texture>> {
        self.state.targets.depth.as_ref()
    }

    /// `ClearRenderTargetView`. shortcut: each clear is a render pass of its own (load action
    /// clear); folding it into the following draws' pass saves one pass per clear.
    pub fn clear_render_target(&mut self, target: &Rc<B::Texture>, color: [f32; 4]) {
        self.clear_render_target_exact(target, color.map(f64::from));
    }

    /// The same, to a clear colour in doubles: an integer target's 32-bit values exactly.
    pub fn clear_render_target_exact(&mut self, target: &Rc<B::Texture>, color: [f64; 4]) {
        self.cmds.push(Cmd::Clear {
            color: Some((target.clone(), color)),
            depth: None,
            rects: None,
        });
    }

    pub fn clear_render_target_rects(
        &mut self,
        target: &Rc<B::Texture>,
        color: [f32; 4],
        rects: &[ClearRect],
    ) {
        self.clear_render_target_rects_exact(target, color.map(f64::from), rects);
    }

    pub fn clear_render_target_rects_exact(
        &mut self,
        target: &Rc<B::Texture>,
        color: [f64; 4],
        rects: &[ClearRect],
    ) {
        self.cmds.push(Cmd::Clear {
            color: Some((target.clone(), color)),
            depth: None,
            rects: Some(Rc::from(rects)),
        });
    }

    pub fn clear_depth(&mut self, target: &Rc<B::Texture>, depth: f32) {
        self.clear_depth_stencil(target, Some(depth), None);
    }

    /// Clear only the requested planes; absent values preserve their contents.
    pub fn clear_depth_stencil(
        &mut self,
        target: &Rc<B::Texture>,
        depth: Option<f32>,
        stencil: Option<u8>,
    ) {
        if depth.is_some() || stencil.is_some() {
            self.cmds.push(Cmd::Clear {
                color: None,
                depth: Some((target.clone(), depth, stencil)),
                rects: None,
            });
        }
    }

    /// `RSSetViewports` (the first viewport; the host draws into one).
    pub fn set_viewport(&mut self, viewport: Option<Viewport>) {
        self.state.draw.viewport = viewport;
    }

    /// `RSSetScissorRects` (the first rectangle): left, top, right, bottom.
    pub fn set_scissor(&mut self, rect: Option<[i32; 4]>) {
        self.state.draw.scissor = rect;
    }

    /// `OMSetStencilRef`.
    pub fn set_stencil_ref(&mut self, reference: u32) {
        self.state.draw.stencil_ref = reference;
    }

    /// `OMSetSampleMaskX`: the single-sample Metal target uses sample 0 of each pixel.
    #[cfg(target_vendor = "apple")]
    pub fn set_sample_mask(&mut self, mask: u64) {
        let pixels = (0..4).fold(0, |bits, pixel| bits | (((mask >> (16 * pixel)) & 1) as u8) << pixel);
        self.state.draw.quad_sample_mask = (pixels != 0xf).then_some(pixels);
    }

    /// `OMSetBlendFactor`.
    pub fn set_blend_factor(&mut self, factor: [f32; 4]) {
        self.state.draw.blend_factor = factor;
    }

    /// `IASetVertexBuffers` for one slot: the title address of its data (the stride is the pipeline's).
    pub fn set_vertex_buffer(&mut self, slot: usize, address: u64) {
        self.set_vertex_buffer_sized(slot, address, u32::from(address != 0));
    }

    /// `IASetVertexBuffers` for one slot with its `SizeInBytes`.
    pub fn set_vertex_buffer_sized(&mut self, slot: usize, address: u64, size: u32) {
        let changed = if address == 0 || size == 0 {
            self.state.vertex.remove(&slot).is_some()
        } else {
            self.state.vertex.insert(slot, (address, size)) != Some((address, size))
        };
        #[cfg(target_vendor = "apple")]
        if changed {
            self.state.vertex_gen += 1;
        }
        #[cfg(not(target_vendor = "apple"))]
        let _ = changed;
    }

    /// The address bound as vertex buffer `slot`, if any (for the target trace).
    pub fn vertex_buffer_address(&self, slot: usize) -> Option<u64> {
        self.state.vertex.get(&slot).map(|&(addr, _)| addr)
    }

    pub fn set_index_buffer(&mut self, address: u64, wide: bool) {
        self.set_index_buffer_sized(address, u32::from(address != 0), wide);
    }

    /// `IASetIndexBuffer` with its `SizeInBytes`.
    pub fn set_index_buffer_sized(&mut self, address: u64, size: u32, wide: bool) {
        if address == 0 || size == 0 {
            self.state.index = None;
        } else {
            self.state.index = Some((address, size, wide));
        }
    }

    /// The bound index buffer: address, size and whether indices are 32-bit.
    pub fn index_buffer(&self) -> Option<(u64, u32, bool)> {
        self.state.index
    }

    pub fn clear_index_buffer(&mut self) {
        self.state.index = None;
    }

    fn draw_call(&mut self, call: DrawCall) -> Result<(), String> {
        self.draw_from(call, None, None)
    }

    /// One draw of `ExecuteIndirect`: its counts are the record at title address `record`
    /// (`D3D12_DRAW_INDEXED_ARGUMENTS` when `indexed`, else `D3D12_DRAW_ARGUMENTS`), read on the GPU.
    pub fn draw_indirect(&mut self, record: u64, indexed: bool) -> Result<(), String> {
        self.draw_indirect_from(record, indexed, None)
    }

    /// Record `index` of an `ExecuteIndirect` of draws with a count buffer at title address
    /// `count`: it draws only if `index` is below the count, read on the GPU when it runs.
    pub fn draw_indirect_counted(
        &mut self,
        record: u64,
        indexed: bool,
        count: u64,
        index: u32,
    ) -> Result<(), String> {
        self.draw_indirect_from(record, indexed, Some((count, index)))
    }

    /// One rectangle-list draw of `ExecuteIndirect` (`DrawCall::Rects`): the record at title
    /// address `record`, with `count` as [`Self::draw_indirect_counted`]'s.
    pub fn draw_rects_indirect(&mut self, record: u64, count: Option<(u64, u32)>) -> Result<(), String> {
        self.draw_from(DrawCall::Rects, Some(record), count)
    }

    /// One indexed rectangle-list draw of `ExecuteIndirect` whose index buffer holds one
    /// rectangle (`DrawCall::InstancedRect`), with `count` as [`Self::draw_indirect_counted`]'s.
    pub fn draw_one_rect_indirect(&mut self, record: u64, count: Option<(u64, u32)>) -> Result<(), String> {
        self.draw_from(DrawCall::InstancedRect, Some(record), count)
    }

    fn draw_indirect_from(
        &mut self,
        record: u64,
        indexed: bool,
        count: Option<(u64, u32)>,
    ) -> Result<(), String> {
        let call = if indexed {
            DrawCall::Indexed {
                index_count: 0,
                instance_count: 0,
                first_index: 0,
                base_vertex: 0,
                first_instance: 0,
                wide: self
                    .state
                    .index
                    .ok_or("indexed draw without an index buffer")?
                    .2,
            }
        } else {
            DrawCall::Arrays {
                vertex_count: 0,
                instance_count: 0,
                first_vertex: 0,
                first_instance: 0,
            }
        };
        self.draw_from(call, Some(record), count)
    }

    fn draw_from(
        &mut self,
        call: DrawCall,
        indirect: Option<u64>,
        count: Option<(u64, u32)>,
    ) -> Result<(), String> {
        let (pso, topology) = self
            .state
            .graphics
            .as_ref()
            .ok_or("draw without a graphics pipeline")?;
        if indirect.is_none() && skip_direct_draw(&call) {
            return Ok(());
        }
        self.cmds.push(Cmd::Draw {
            pso: pso.clone(),
            binding: self.state.graphics_binding.clone(),
            topology: *topology,
            root: self.state.graphics_root.clone(),
            heaps: self.state.heaps.clone(),
            targets: self.state.targets.clone(),
            // A mesh dispatch reads no vertex or index buffers: stale ones are not resolved.
            vertex: if matches!(call, DrawCall::Mesh { .. }) {
                Vec::new()
            } else {
                self.state.vertex.iter().map(|(&slot, &(addr, size))| (slot, addr, size)).collect()
            },
            index: if matches!(call, DrawCall::Mesh { .. }) { None } else { self.state.index },
            state: self.state.draw,
            call,
            indirect,
            count,
            records: (0, 1),
        });
        Ok(())
    }

    /// The `n` records of one `ExecuteIndirect`, at title address `first` and `stride` bytes apart,
    /// as one command: `record` records the first (with count index 0), and the command is
    /// widened to all `n`. The host prepares it once and runs each record as its own draw or
    /// dispatch, as `n` calls of `record` at each record (index `i`) would.
    pub fn indirect_records(
        &mut self,
        first: u64,
        stride: u32,
        n: u32,
        count: Option<u64>,
        record: impl FnOnce(&mut Self, u64, Option<(u64, u32)>) -> Result<(), String>,
    ) -> Result<(), String> {
        if n == 0 {
            return Ok(());
        }
        let before = self.cmds.len();
        record(self, first, count.map(|c| (c, 0)))?;
        if self.cmds.len() > before
            && let Some(Cmd::Draw { records, .. } | Cmd::Dispatch { records, .. }) = self.cmds.last_mut()
        {
            *records = (stride, n);
        }
        Ok(())
    }

    pub fn draw_instanced(
        &mut self,
        vertices: u32,
        instances: u32,
        first_vertex: u32,
        first_instance: u32,
    ) -> Result<(), String> {
        self.draw_call(DrawCall::Arrays {
            vertex_count: vertices,
            instance_count: instances,
            first_vertex,
            first_instance,
        })
    }

    /// `DispatchMesh` of a mesh pipeline.
    pub fn dispatch_mesh(&mut self, x: u32, y: u32, z: u32) -> Result<(), String> {
        self.draw_call(DrawCall::Mesh { groups: [x, y, z] })
    }

    /// One `DispatchMesh` of `ExecuteIndirect`: its group counts are the record at title address
    /// `record`, read on the GPU; with `count`, only if the record's index is below the count.
    /// `groups` is `[0; 3]`, or `[0, 1, 1]` for a `DispatchMeshX` record (x only, see `DrawCall`).
    pub fn dispatch_mesh_indirect(&mut self, record: u64, count: Option<(u64, u32)>, groups: [u32; 3]) -> Result<(), String> {
        self.draw_from(DrawCall::Mesh { groups }, Some(record), count)
    }

    pub fn draw_indexed_instanced(
        &mut self,
        indices: u32,
        instances: u32,
        first_index: u32,
        base_vertex: i32,
        first_instance: u32,
    ) -> Result<(), String> {
        let wide = self
            .state
            .index
            .ok_or("indexed draw without an index buffer")?
            .2;
        self.draw_call(DrawCall::Indexed {
            index_count: indices,
            instance_count: instances,
            first_index,
            base_vertex,
            first_instance,
            wide,
        })
    }
}

/// The caps on direct work (#20), on a list of the CPU-only `Recording` backend: no GPU runs.
#[cfg(all(test, target_vendor = "apple"))]
mod cap_tests {
    use super::*;
    use crate::native::host::mirror_tests::Recording;

    fn list() -> NativeList<Recording> {
        let mut l = NativeList::<Recording>::default();
        l.set_compute_pipeline(&Rc::new(ComputePso { pso: (), threads: [64, 1, 1], binding: None }));
        l.set_graphics_pipeline(&Rc::new(()), Topology::Triangles);
        l.set_index_buffer(0x1000, true);
        l
    }

    #[test]
    fn quad_sample_mask_is_captured_per_draw_and_reset_with_the_list() {
        let mut l = list();
        l.set_sample_mask(0x0000_ffff_0000_ffff);
        l.draw_instanced(3, 1, 0, 0).unwrap();
        l.set_sample_mask(0xffff_0000_ffff_0000);
        l.draw_indexed_instanced(3, 1, 0, 0, 0).unwrap();
        l.set_sample_mask(0x0002_0002_0002_0002);
        l.dispatch_mesh(1, 1, 1).unwrap();
        l.set_sample_mask(u64::MAX);
        l.draw_instanced(3, 1, 0, 0).unwrap();
        let masks: Vec<_> = l.cmds.iter().map(|cmd| match cmd {
            Cmd::Draw { state, .. } => state.quad_sample_mask,
            _ => panic!("expected a draw"),
        }).collect();
        assert_eq!(masks, [Some(0b0101), Some(0b1010), Some(0), None]);
        l.set_sample_mask(0);
        l.reset();
        assert_eq!(l.state.draw.quad_sample_mask, None);
    }

    #[test]
    fn work_up_to_the_caps_is_recorded() {
        let mut l = list();
        l.dispatch(1 << 11, 1 << 11, 1).unwrap();
        l.dispatch(9192, 1, 1).unwrap();
        l.draw_instanced(1 << 6, 1 << 20, 0, 0).unwrap();
        l.draw_indexed_instanced(1 << 26, 1, 0, 0, 0).unwrap();
        l.dispatch_mesh(1 << 22, 1, 1).unwrap();
        assert_eq!(l.cmds.len(), 5);
    }

    #[test]
    fn a_direct_call_past_a_cap_records_nothing_and_is_counted() {
        let before = capped();
        let mut l = list();
        // The garbage of #20's record, as direct counts.
        l.dispatch(3_190_467_240, 1_051_372_204, 2_139_095_039).unwrap();
        l.dispatch(1 << 11, 1 << 11, 2).unwrap();
        l.dispatch_threads([u32::MAX, u32::MAX, 1]).unwrap();
        l.draw_instanced(3, 864_026_624, 0, 0).unwrap();
        l.draw_instanced((1 << 26) + 1, 1, 0, 0).unwrap();
        l.draw_indexed_instanced(1 << 14, 1 << 13, 0, 0, 0).unwrap();
        l.dispatch_mesh(1 << 11, 1 << 11, 2).unwrap();
        assert!(l.cmds.is_empty());
        let after = capped();
        assert!(after[Capped::Dispatch as usize] >= before[Capped::Dispatch as usize] + 3);
        assert!(after[Capped::Draw as usize] >= before[Capped::Draw as usize] + 3);
        assert!(after[Capped::Mesh as usize] >= before[Capped::Mesh as usize] + 1);
    }

    #[test]
    fn a_capped_draw_still_needs_its_pipeline() {
        let mut l = NativeList::<Recording>::default();
        assert!(l.draw_instanced(3, u32::MAX, 0, 0).is_err());
        assert!(l.dispatch(u32::MAX, u32::MAX, u32::MAX).is_err());
    }

    #[test]
    fn the_caps_are_on_the_product_and_do_not_overflow() {
        assert!(!groups_over_cap([MAX_GROUPS, 1, 1]));
        assert!(groups_over_cap([MAX_GROUPS + 1, 1, 1]));
        assert!(groups_over_cap([u64::from(u32::MAX); 3]));
        assert!(!groups_over_cap([0, u64::from(u32::MAX), u64::from(u32::MAX)]));
        let arrays = |v, i| DrawCall::Arrays { vertex_count: v, instance_count: i, first_vertex: 0, first_instance: 0 };
        assert_eq!(draw_over_cap(&arrays(u32::MAX, u32::MAX)), Some(Capped::Draw));
        assert_eq!(draw_over_cap(&arrays(1, (1 << 20) + 1)), Some(Capped::Draw));
        assert_eq!(draw_over_cap(&arrays(1 << 6, 1 << 20)), None);
        assert_eq!(draw_over_cap(&DrawCall::Rects), None);
    }

    /// One log line per kind: only the first call of a kind is logged.
    #[test]
    fn only_the_first_capped_call_of_a_kind_is_logged() {
        // Whichever test caps a mesh dispatch first logs it; after that none is.
        note_capped(Capped::Mesh, &"first");
        assert!(!note_capped(Capped::Mesh, &"second"));
        assert!(!note_capped(Capped::Mesh, &"third"));
    }
}

#[cfg(test)]
mod slot_owner_tests {
    use super::SlotOwners;

    #[test]
    fn shared_slots_are_found_exactly_after_moves_and_clears() {
        for dense in [true, false] {
            let mut owners = SlotOwners::new(4096, dense);
            let mut model = vec![None; 4100];
            for (i, m) in model.iter_mut().enumerate() {
                *m = Some(0);
                owners.set(i, *m);
            }
            // Start with a large shared list, remove it out of order and
            // repeatedly move its entries to and from smaller lists.
            let mut seed = 123u32;
            for n in 0..40_000 {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let i = seed as usize % model.len();
                let r = (seed >> 18) as usize % 257;
                if n % 53 == 0 {
                    let mut taken = Vec::new();
                    for (j, slot) in model.iter_mut().enumerate() {
                        if *slot == Some(r) {
                            *slot = None;
                            taken.push(j);
                        }
                    }
                    assert_eq!(owners.take(r), taken);
                } else {
                    model[i] = (n % 7 != 0).then_some(r);
                    owners.set(i, model[i]);
                }
                if n % 977 == 0 {
                    let mut count = 0;
                    for (&key, list) in &owners.reverse {
                        let expected: Vec<_> = (0..model.len()).filter(|&j| model[j] == Some(key)).collect();
                        assert_eq!(owners.of(key), expected);
                        assert!(list.live > 0 && list.live == expected.len());
                        assert!(list.as_slice().len() <= 3 * 4100 + 16, "stale slots are dropped");
                        count += list.live;
                    }
                    assert_eq!(count, owners.slots.len());
                    assert_eq!(count, model.iter().flatten().count());
                }
            }
            // One slot going back and forth fills no list.
            for n in 0..10_000 { owners.set(7, Some(500 + n % 2)); }
            assert!(owners.reverse.get(&501).unwrap().as_slice().len() <= 19 && !owners.reverse.contains_key(&500));
            owners.set(7, None);
            for key in 0..257 { owners.take(key); }
            assert!(owners.is_empty() && owners.reverse.is_empty());
        }
    }
}

#[cfg(test)]
mod title_view_tests {
    use super::TitleViews;

    #[test]
    fn ordered_slots_match_sort_with_duplicates_at_boundaries_and_in_sparse_heaps() {
        let check = |mut slots: Vec<usize>| {
            let mut sorted = slots.clone();
            sorted.sort_unstable();
            sorted.dedup();
            TitleViews::ordered_unique(&mut slots);
            assert_eq!(slots, sorted);
        };
        for n in [0usize, 1, 255, 256, 257, 4096, 16385] {
            check((0..n).map(|i| i / 3).collect());
            check((0..n).map(|i| usize::MAX - i % 131).collect());
            for stride in [1, 2, 61, 63, 64, 65, 129] {
                let mut slots = (0..n).map(|i| (i * 131 % n) * stride + 37).collect::<Vec<_>>();
                check(slots.clone());
                slots.extend([usize::MAX, 0, usize::MAX, 1]);
                check(slots);
            }
        }
    }

    #[test]
    fn repeated_large_views_follow_both_edges_and_move_without_stale_membership() {
        let (mib, page) = (TitleViews::SMALL, TitleViews::PAGE);
        let change = |a: u64| [(a as usize, a as usize + 1)];
        for dense in [false, true] {
            let mut v = TitleViews::new(4096, dense);
            for i in (0..4096).rev() {
                v.insert(i, (mib + 1, mib, Some(i as u64)));
            }
            let all: Vec<_> = (0..4096).collect();
            let scan = |v: &mut TitleViews, a| v.near_moved(&change(a), |_, _| Some(u64::MAX));
            assert!(scan(&mut v, mib - 1).is_empty());
            assert_eq!(scan(&mut v, mib), all);
            assert_eq!(scan(&mut v, 2 * mib + page - 1), all);
            assert!(scan(&mut v, 2 * mib + page).is_empty());
            v.insert(9, (5 * mib, mib, None));
            v.insert(2, (5 * mib, mib, None));
            v.remove(&1);
            v.insert(8, (5 * mib, mib, None));
            v.insert(8, (9 * mib, mib, Some(99)));
            assert_eq!(scan(&mut v, 5 * mib), [2, 9]);
            assert_eq!(scan(&mut v, 9 * mib), [8]);
            assert_eq!(scan(&mut v, mib), all.into_iter()
                .filter(|i| ![1, 2, 8, 9].contains(i)).collect::<Vec<_>>());
            v.insert(8, (0, mib, None));
            v.insert(1, (u64::MAX - 7, mib, None));
            v.insert(9, (mib, 0, Some(1)));
            assert_eq!(scan(&mut v, 11 * mib), [1, 8, 9]);
        }
    }

    #[test]
    fn diverse_large_views_preserve_moves_and_sort_order_when_the_index_falls_back() {
        let mib = TitleViews::SMALL;
        for dense in [false, true] {
            let mut v = TitleViews::new(2048, dense);
            for i in (0..1024).rev() {
                v.insert(i, ((i as u64 + 1) * mib, mib, None));
            }
            let scan = |v: &mut TitleViews| v.near_moved(&[(1, 4096 * mib as usize)], |_, _| Some(u64::MAX));
            assert_eq!(scan(&mut v), (0..1024).collect::<Vec<_>>());
            assert!(v.flat_large && v.large_ranges.is_empty());
            v.insert(400, (2 * mib, 8, Some(3)));
            v.insert(13, (2000 * mib, mib, None));
            v.remove(&44);
            assert_eq!(scan(&mut v), (0..1024).filter(|i| *i != 44).collect::<Vec<_>>());
            for i in 0..1024 {
                if i != 13 { v.remove(&i); }
            }
            for _ in 0..=TitleViews::SLACK + 2 {
                v.insert(33, (8 * mib, mib, None));
                v.remove(&33);
            }
            assert!(v.near_moved(&[(1, 2)], |_, _| Some(u64::MAX)).is_empty());
            assert!(!v.flat_large);
            let at = 2000 * mib as usize;
            assert_eq!(v.near_moved(&[(at, at + 1)], |_, _| Some(u64::MAX)), [13]);
        }
    }

    #[test]
    fn page_comparisons_preserve_changes_gaps_and_mixed_ranges() {
        let (mib, page) = (TitleViews::SMALL, TitleViews::PAGE);
        let changes = [(0, 4 * mib as usize)];
        for dense in [true, false] {
            let mut views = TitleViews::new(12, dense);
            for (i, entry) in [
                (1, page - 1, Some(0)),       // First page through its last byte.
                (mib + 1, 8, Some(1)),        // Same cache slot, different page.
                (mib + 3, 8, Some(2)),        // Same page, different signature.
                (mib + 8, page - 8, Some(1)),
                (mib + page, 8, None),        // Still a gap.
                (mib + page, 16, Some(1)),    // Newly unmapped.
                (2 * mib - 1, 2, Some(2)),    // Crosses a page boundary.
                (2 * mib + 1, 8, None),       // Newly mapped.
                (2 * mib, 1, Some(2)),
                (mib, mib, Some(1)),          // Large view.
                (0, 3, None),                 // Invalid range.
            ].into_iter().enumerate() {
                views.insert(i, entry);
            }
            let (mut calls, mut large) = (0, 0);
            let result = views.near_moved(&changes, |addr, len| {
                if addr == 0 { return None; }
                if len < mib { calls += 1 } else { large += 1 }
                (addr != mib + page).then_some(addr / mib)
            });
            assert_eq!((calls, large), (5, 1));
            assert_eq!(result, [2, 5, 6, 7]);
            views.remove(&2);
            views.insert(3, (mib + page, 2, None));
            assert_eq!(views.near_moved(&changes, |_, _| None), [0, 1, 5, 6, 8, 9]);
            assert_eq!(views.near(&changes), [0, 1, 3, 4, 5, 6, 7, 8, 9, 10]);
        }
    }

    #[test]
    fn rewrites_in_the_same_bucket_update_the_view_without_reindexing() {
        let (mib, page) = (TitleViews::SMALL, TitleViews::PAGE);
        for dense in [true, false] {
            let mut views = TitleViews::new(4, dense);
            views.insert(0, (mib, 1, None));
            views.insert(2, (2 * mib, 1, None));
            let mut prior = None;
            for (next, queued) in [
                (Some((mib, 1, None)), true),
                (Some((2 * mib - 1, 2, Some(1))), false),
                (Some((2 * mib - 1, 1, Some(2))), false),
                (Some((2 * mib, 1, None)), true),
                (Some((2 * mib, mib, None)), true),
                (Some((2 * mib, mib, Some(5))), false),
                // A different large range must move lists, including a null range.
                (Some((3 * mib, mib, None)), true),
                (Some((0, 0, None)), true),
                (Some((0, 0, Some(6))), false),
                (Some((1, 1, None)), true),
                (None, false),
                (Some((1, 1, None)), true),
            ] {
                let old = match next {
                    Some(view) => views.insert(1, view),
                    None => views.remove(&1),
                };
                assert_eq!(old, prior);
                prior = next;
                assert_eq!(views.get(&1).copied(), next);
                assert_eq!(views.moved.iter().any(|m| m.0 == 1), queued);
                for at in (0..3 * mib).step_by(page as usize) {
                    let expected: Vec<_> = views.iter().filter_map(|(i, &(a, n, _))| {
                        (a == 0 || n == 0 || n >= mib || (a < at + page && a + n > at)).then_some(i)
                    }).collect();
                    assert_eq!(views.near(&[(at as usize, at as usize + 1)]), expected);
                }
            }
        }
    }

    #[test]
    fn a_fragmented_change_keeps_exact_page_hits_across_bucket_edges() {
        let mib = TitleViews::SMALL;
        let page = TitleViews::PAGE;
        for dense in [true, false] {
            let mut views = TitleViews::new(512, dense);
            for i in 0..256 {
                let addr = i as u64 * page + page - 1;
                views.insert(i, (addr, 1, None));
            }
            // Starts on page 63. Includes page 127, the last bit of the first window.
            views.insert(256, (mib - 1, mib - 1, None));
            views.insert(257, (3 * mib - 1, 2, None));
            views.insert(258, (mib - 1, mib, None));
            views.insert(259, (u64::MAX - 1, 9, None));
            views.insert(260, (0, 1, None));
            let changes = [(1, 2), (64 * page, 64 * page + 1), (127 * page, 128 * page),
                (192 * page, 192 * page + 1)];
            let changes = changes.map(|(a, b)| (a as usize, b as usize));
            assert_eq!(views.near(&changes), [0, 64, 127, 192, 256, 257, 258, 259, 260]);
            views.remove(&64);
            views.insert(127, (3 * mib + 17, 4, None));
            views.insert(127, (3 * mib + 19, 4, Some(1)));
            views.insert(256, (mib - 1, 1, None));
            assert_eq!(views.near(&changes), [0, 127, 192, 257, 258, 259, 260]);
            let end = 2 * mib as usize;
            assert_eq!(views.near(&[(end, end + 1)]), [128, 258, 259, 260]);
            assert_eq!(views.near(&[]), [258, 259, 260]);
        }
    }

    #[test]
    fn near_matches_alias_pages_at_both_edges_of_a_bucket() {
        let page = TitleViews::PAGE;
        let m = TitleViews::SMALL;
        let base = 4 * m;
        for dense in [true, false] {
            let mut views = TitleViews::new(1024, dense);
            let mut expected_ranges = Vec::new();
            for offset in [0, 1, page - 1, page, m - page, m - 1] {
                for n in [1, page - 1, page, page + 1, m - 1] {
                    let addr = base + offset;
                    assert!(TitleViews::is_small(addr, n));
                    views.insert(expected_ranges.len(), (addr, n, None));
                    expected_ranges.push((addr & !(page - 1), (addr + n).next_multiple_of(page)));
                }
            }
            for i in 0..=128 {
                let edge = base + i * page;
                for (a, b) in [(edge - 1, edge), (edge, edge + 1), (edge - 1, edge + 1)] {
                    let expected: Vec<_> = expected_ranges.iter().enumerate()
                        .filter_map(|(index, &(lo, hi))| (lo < b && a < hi).then_some(index))
                        .collect();
                    assert_eq!(views.near(&[(a as usize, b as usize)]), expected);
                }
            }
        }
    }

    #[test]
    fn changed_page_masks_agree_with_a_full_walk_after_repeated_moves() {
        let page = TitleViews::PAGE;
        let mib = TitleViews::SMALL;
        let mut state = 13u64;
        let mut rand = || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            state >> 13
        };
        for dense in [true, false] {
            let mut views = TitleViews::new(1024, dense);
            for round in 0..192 {
                for _ in 0..128 {
                    let i = rand() as usize % 1024;
                    if rand() % 8 == 0 {
                        views.remove(&i);
                    } else {
                        let a = rand() % (32 * mib);
                        let len = rand() % (mib + 7 * page);
                        views.insert(i, (a, len, Some(round)));
                    }
                }
                let mut changes = Vec::new();
                let mut start = (rand() % mib) as usize;
                while start < (34 * mib) as usize {
                    let end = start + (rand() % (mib * 3) + 1) as usize;
                    changes.push((start, end));
                    start = end + (rand() % (mib * 2) + 1) as usize;
                }
                let expected: Vec<_> = views.iter().filter_map(|(i, &(addr, len, _))| {
                    if !TitleViews::is_small(addr, len) { return Some(i); }
                    let first = addr & !(page - 1);
                    let end = (addr + len).next_multiple_of(page);
                    changes.iter().any(|&(a, b)| (a as u64) < end && first < b as u64).then_some(i)
                }).collect();
                assert_eq!(views.near(&changes), expected, "round {round}, dense {dense}");
            }
        }
    }

    /// The address index follows inserts, removes and moves: a range query finds the live views
    /// near it and every large one, never an entry removed or moved away.
    #[test]
    fn the_address_index_finds_only_live_views_near_a_change() {
        for dense in [true, false] {
            let mut v = TitleViews::new(16, dense);
            v.insert(0, (0x10_0000, 256, None));
            v.insert(1, (0x40_0000, 256, Some(1)));
            v.insert(2, (0x80_0000, 64 << 20, Some(2)));
            v.insert(3, (0, 0, None));
            assert_eq!(v.near(&[(0x10_0000, 0x10_4000)]), [0, 2, 3]);
            // A new signature over the same range, then a move far away.
            v.insert(1, (0x40_0000, 256, Some(9)));
            assert_eq!(v.near(&[(0x40_0000, 0x40_4000)]), [1, 2, 3]);
            v.insert(1, (0x900_0000, 256, Some(1)));
            assert_eq!(v.near(&[(0x40_0000, 0x40_4000)]), [2, 3], "dense {dense}: the old address stayed indexed");
            assert_eq!(v.near(&[(0x900_0000, 0x900_4000)]), [1, 2, 3]);
            v.remove(&0);
            v.remove(&2);
            v.remove(&2);
            assert_eq!(v.near(&[(0x10_0000, 0x10_4000)]), [3], "dense {dense}: a removed view stayed indexed");
            // A view starting in the page a change ends in, or ending just past its start.
            v.insert(4, (0x20_3f00, 0x200, None));
            v.insert(5, (0x1f_0000, 0x1_0001, None));
            assert_eq!(v.near(&[(0x20_0000, 0x20_0100)]), [3, 4, 5]);
            assert_eq!((v.len(), v.get(&1).copied()), (4, Some((0x900_0000, 256, Some(1)))));
        }
    }

    /// Writes between looks reach the index at the next look, also when there were too many to
    /// note one by one (the index is rebuilt), and stale indices do not pile up: a removed entry
    /// written again over the same range is found, and the index holds a bounded count.
    #[test]
    fn writes_between_looks_are_indexed_by_the_next_look() {
        let page = |a: usize| [(a, a + 0x4000)];
        for dense in [true, false] {
            let mut v = TitleViews::new(64, dense);
            v.insert(0, (0x10_0000, 256, None));
            v.insert(1, (0x40_0000, 256, None));
            assert_eq!(v.near(&page(0x10_0000)), [0]);
            // Removed, then written again over the same range before the next look.
            v.remove(&0);
            v.insert(0, (0x10_0000, 256, Some(3)));
            assert_eq!(v.near(&page(0x10_0000)), [0], "dense {dense}: a view written again was lost");
            // More moves than `moved` keeps, between two looks.
            for k in 0..2 * TitleViews::SLACK as u64 {
                v.insert(1, (0x100_0000 + (k << 20), 256, None));
            }
            assert!(v.rebuild && v.moved.is_empty());
            let last = 0x100_0000 + ((2 * TitleViews::SLACK as u64 - 1) << 20);
            assert_eq!(v.near(&page(last as usize)), [1], "dense {dense}: the rebuilt index lost a move");
            assert_eq!(v.near(&page(0x40_0000)), [] as [usize; 0]);
            // Moves with a look between each: the stale indices are dropped or rebuilt away.
            for k in 0..4 * TitleViews::SLACK as u64 {
                v.insert(1, (0x100_0000 + ((k % 64) << 20), 256, None));
                v.near(&page(0x100_0000 + (((k as usize + 7) % 64) << 20)));
            }
            assert!(v.held <= 2 * v.len() + TitleViews::SLACK, "dense {dense}: {} indices held", v.held);
            assert_eq!(v.near(&page(0x100_0000 + (63 << 20))), [1]);
        }
    }
}

#[cfg(test)]
mod title_view_cost {
    use super::{Entries, TitleView, TitleViews};
    use std::time::Instant;

    /// A look finds what a walk of every entry finds: each view whose pages meet a change and whose
    /// signature is not the one it was written with, once, in slot order. Through random writes
    /// (short and large views, far addresses, invalid ranges, slots written again and again between
    /// two looks), removes, and more kinds of large view than the index lists apart.
    #[test]
    fn a_look_finds_what_a_walk_of_every_view_finds() {
        const SLOTS: u64 = 1400;
        let mut seed = 0x51_7cc1_b727_220au64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let (mib, page) = (TitleViews::SMALL, TitleViews::PAGE);
        for round in 0..6 {
            let mut v = TitleViews::new(SLOTS as usize, round % 2 == 0);
            let many_large = round >= 3;
            let (mut fallen_back, mut found) = (false, 0);
            for look in 0..400u64 {
                // Some looks follow so many writes that the index is made anew.
                let writes = if look % 97 == 96 { 6000 } else { next() % 90 };
                for _ in 0..writes {
                    let slot = (next() % SLOTS) as usize;
                    let at = 7 * mib + next() % (24 * mib);
                    let view = match next() % 100 {
                        0..12 => { v.remove(&slot); continue; }
                        12..14 => (0, next() % 3, None),
                        14..16 => (u64::MAX - next() % 5000, 1 + next() % 9000, Some(next() % 3)),
                        16..18 => ((1 << 53) + at, 64, Some(next() % 3)),
                        18..80 if many_large => (at, mib + next() % (6 * mib), Some(next() % 3)),
                        18..40 => (7 * mib + next() % 4 * mib, 8 * mib, Some(next() % 3)),
                        _ => (at, 1 + next() % (100 << 10), Some(next() % 3)),
                    };
                    v.insert(slot, view);
                }
                let mut changes: Vec<(usize, usize)> = Vec::new();
                let mut from = 6 * mib;
                for _ in 0..next() % 5 {
                    from += (1 + next() % 300) * page;
                    let end = from + (1 + next() % 20) * page;
                    changes.push((from as usize, end as usize));
                    from = end;
                }
                let signature = |addr: u64, len: u64| {
                    let (lo, hi) = TitleViews::page_range(addr, len)?;
                    Some((lo / page + hi / page + look) % 3)
                };
                let expected: Vec<usize> = v.iter().filter(|&(_, &(a, l, was))| {
                    let touched = TitleViews::page_range(a, l)
                        .is_none_or(|(lo, hi)| changes.iter().any(|&(s, e)| (s as u64) < hi && e as u64 > lo));
                    touched && signature(a, l) != was
                }).map(|(i, _)| i).collect();
                let got = v.near_moved(&changes, signature);
                // The ordered pass of the caller drops what is as it was: after 64 changed views in
                // a row the look leaves the rest of the short ones to it.
                let kept: Vec<usize> = got.iter().copied().filter(|i| v.get(i).is_some_and(|&(a, l, was)| signature(a, l) != was)).collect();
                assert_eq!(kept, expected, "round {round}, look {look}");
                assert!(got.is_sorted_by(|a, b| a < b));
                assert!(got.iter().all(|i| v.get(i).is_some_and(|&(a, l, was)| TitleViews::is_small(a, l) || signature(a, l) != was)),
                    "a large view that is as it was goes to the ordered pass");
                fallen_back |= v.flat_large;
                found += got.len();
            }
            assert!(found > 1000 && fallen_back == many_large, "round {round}: {found} found, fallen back {fallen_back}");
        }
    }

    /// What a look costs as the phone's world frames ask for it: 800,000 short views, 35,000
    /// that show one of `BENCH_RANGES` large ranges, 12,000 written between two looks in runs of
    /// neighbours, and a change of a few pages under which no view's mapping changes. Timing only.
    #[test]
    #[ignore = "timing, run by hand"]
    fn looks_between_a_frames_submissions_timed() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        const COUNT: usize = 1 << 20;
        let mut v = TitleViews::new(COUNT, true);
        let small = |r: u64| (0x7_0000_0000 + ((r % (12 << 30)) & !255), 256 + (r >> 40) % (64 << 10), Some(1));
        for i in 0..800_000 { v.insert(i, small(next())); }
        let ranges = std::env::var("BENCH_RANGES").ok().and_then(|r| r.parse().ok()).unwrap_or(2000);
        let large: Vec<_> = (0..ranges).map(|_| (0x7_0000_0000 + (next() % (11 << 30) & !0xffff), (1 << 20) + (next() % (15 << 20) & !0xffff), Some(1))).collect();
        for i in 0..35_000 { v.insert(800_000 + i, large[(next() % ranges) as usize]); }
        let change = [(0x7_0800_0000usize, 0x7_0800_4000usize), (0x7_4800_0000, 0x7_4808_0000)];
        v.near_moved(&change, |_, _| Some(1));
        let number = |name: &str, usual: usize| std::env::var(name).ok().and_then(|n| n.parse().ok()).unwrap_or(usual);
        let one_by_one = number("BENCH_ONE_BY_ONE", 0) != 0;
        // Enough for some looks that make the index anew: one in about 70, and it costs many times a usual one.
        let mut looks = Vec::new();
        let mut anew = Vec::new();
        for _ in 0..number("BENCH_LOOKS", 800) {
            let mut written = 0;
            for _ in 0..600 { v.insert(800_000 + (next() % 35_000) as usize, large[(next() % ranges) as usize]); }
            while written < 12_000 {
                let (slot, at) = ((next() % 799_900) as usize, next());
                for k in 0..1 + next() % 24 {
                    v.insert(slot + k as usize, small(at + k * 4096));
                    written += 1;
                }
            }
            let due = v.rebuild || v.held + v.moved.len() > 2 * v.entries.len() + TitleViews::SLACK;
            let t = Instant::now();
            // As it was made anew before: every entry placed by itself.
            if due && one_by_one {
                v.place_all();
                v.moved.clear();
            }
            // What the host does with what a look gives it.
            let mut known = baremetal_core::fast_hash::HashMap::<(u64, u64), Option<u64>>::default();
            let got = v.near_moved(&change, |a, l| *known.entry((a, l)).or_insert(Some(1)));
            let moved = got.iter().filter(|i| v.get(i).is_some_and(|&(a, l, was)| *known.entry((a, l)).or_insert(Some(1)) != was)).count();
            looks.push(t.elapsed().as_nanos() as f64 / 1e6);
            if due { anew.push(*looks.last().unwrap()); }
            assert_eq!(moved, 0);
        }
        looks.sort_by(f64::total_cmp);
        let sum = |ms: &[f64]| ms.iter().sum::<f64>();
        // A frame pays the mean: the median leaves out the looks that make the index anew.
        println!(
            "RESULT a look: mean {:.3} ms, median {:.3} ms, best {:.3} ms; {} of {} made the index anew, {:.1} ms each, {:.0}% of all the time",
            sum(&looks) / looks.len() as f64, looks[looks.len() / 2], looks[0],
            anew.len(), looks.len(), sum(&anew) / anew.len().max(1) as f64, 100.0 * sum(&anew) / sum(&looks),
        );
        let mut both = [Vec::new(), Vec::new()];
        for _ in 0..5 {
            for (one_by_one, ms) in both.iter_mut().enumerate() {
                let t = Instant::now();
                if one_by_one == 1 { v.place_all() } else { v.reindex() }
                ms.push(t.elapsed().as_nanos() as f64 / 1e6);
            }
        }
        let [ours, one_by_one] = both.map(|mut ms| { ms.sort_by(f64::total_cmp); ms[2] });
        println!("RESULT the index anew: {ours:.1} ms, one by one {one_by_one:.1} ms (median of 5)");
    }

    impl TitleViews {
        /// [`Self::reindex`] as it was: every entry placed by itself.
        fn place_all(&mut self) {
            self.small.clear();
            self.large.clear();
            self.large_ranges.clear();
            self.flat_large = false;
            (self.held, self.rebuild) = (0, false);
            let all: Vec<(usize, TitleView)> = self.entries.iter().map(|(i, &v)| (i, v)).collect();
            all.into_iter().for_each(|(i, v)| self.place(i, v));
        }
    }

    /// The index made anew is the one that placing every entry by itself makes, whatever it held before: views
    /// that moved or went, buckets nothing is in any more, few large ranges or more than are kept apart.
    #[test]
    fn an_index_made_anew_is_the_one_of_every_entry_placed() {
        let mut seed = 0x1234_5678_9abc_def1u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for (round, ranges) in [(0, 0u64), (1, 40), (2, 2000)] {
            let mut v = TitleViews::new(20_000, round != 1);
            for step in 0..4 {
                // The buckets of a step are only partly those of the step before.
                for _ in 0..30_000 {
                    let slot = next() as usize % 20_000;
                    let r = next();
                    match r % 8 {
                        0 => { v.remove(&slot); }
                        1 if ranges > 0 => { v.insert(slot, (0x9_0000_0000 + (r >> 8) % ranges * (4 << 20), 2 << 20, Some(r))); }
                        // Kept with the large ones: no memory, or none at all.
                        2 => { v.insert(slot, (0, 256, None)); }
                        _ => { v.insert(slot, (0x7_0000_0000 + (step * 100 + (r >> 8) % 300) * (1 << 20) + (r >> 40) % (1 << 20), 256, Some(r))); }
                    }
                }
                if step % 2 == 0 { v.place_moved(); }
                v.moved.clear();
                let of = |v: &TitleViews| (v.small.clone(), v.large_ranges.clone(), v.large.clone(), v.flat_large, v.held, v.rebuild);
                v.reindex();
                let ours = of(&v);
                assert!(ours.0.len() > 200 && ours.4 == v.entries.len() && ours.3 == (ranges == 2000), "round {round}, step {step}");
                v.place_all();
                assert!(ours == of(&v), "round {round}, step {step}");
            }
        }
    }

    /// What the mirror path pays per `title_views` write (`TitleViews::insert` and `remove`)
    /// against a bare `Entries` (`title_views` before the address index), on a heap of 1 Mi
    /// entries holding ~800,000 followed views, where most writes move a view to another address
    /// (the worst case: a new signature over the same range costs nothing more). Also the same
    /// writes with a look (`near`, a few changed pages) every 1,000 writes. Timing only:
    /// `cargo test --release -p baremetal-gpu title_view_cost -- --ignored --nocapture`.
    #[test]
    #[ignore = "timing, run by hand"]
    fn title_view_writes_cost_about_what_entries_writes_do() {
        const COUNT: usize = 1 << 20;
        const OPS: usize = 4_000_000;
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut write = || {
            let r = next();
            let addr = 0x7_0000_0000 + (((r >> 24) % (16 << 30)) & !255);
            let len = if r % 20_000 == 0 { 32 << 20 } else { 256 + (r >> 8) % (64 << 10) };
            // One write in eight is a remove (the entry became a texture, or not followed).
            ((r % COUNT as u64) as usize, (r >> 3) % 8 != 0, (addr, len & !3, Some(r)))
        };
        let fill: Vec<_> = (0..COUNT).map(|i| (i, true, write().2)).filter(|&(i, ..)| i % 5 != 0).collect();
        let ops: Vec<(usize, bool, TitleView)> = (0..OPS).map(|_| write()).collect();
        let changes: Vec<Vec<(usize, usize)>> = (0..OPS / 1000)
            .map(|_| {
                let a = (0x7_0000_0000 + ((next() % (16 << 30)) & !0xffff)) as usize;
                vec![(a, a + 0x1_0000)]
            })
            .collect();
        let mut entries = Entries::new(COUNT, true);
        let mut views = TitleViews::new(COUNT, true);
        for &(i, _, v) in &fill {
            entries.insert(i, v);
            views.insert(i, v);
        }
        let ns = |t: Instant| t.elapsed().as_nanos() as f64 / OPS as f64;
        let t = Instant::now();
        for &(i, add, v) in &ops {
            if add { entries.insert(i, v); } else { entries.remove(&i); }
        }
        let bare = ns(t);
        let t = Instant::now();
        for &(i, add, v) in &ops {
            if add { views.insert(i, v); } else { views.remove(&i); }
        }
        let indexed = ns(t);
        let (mut found, t) = (0, Instant::now());
        for (k, &(i, add, v)) in ops.iter().enumerate() {
            if add { views.insert(i, v); } else { views.remove(&i); }
            if k % 1000 == 999 { found += views.near(&changes[k / 1000]).len(); }
        }
        let looked = ns(t);
        println!(
            "per write: Entries {bare:.1} ns, TitleViews {indexed:.1} ns, TitleViews with a look every 1,000 writes {looked:.1} ns ({} views held, {found} found)",
            views.len()
        );
        assert_eq!(entries.len(), views.len());
    }
}
