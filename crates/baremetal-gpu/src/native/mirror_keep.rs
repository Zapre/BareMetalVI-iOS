//! Descriptor snapshots and image slots that outlive edits of the pool table (`BAREMETAL_MIRROR_KEEP`).
//!
//! **Why.** A descriptor snapshot (`mirror_cache`) and an image's heap slot were good for one generation of the pool
//! table: any page the title mapped anywhere dropped them all. The title edits the table some 70 times in a heavy
//! frame, from its own threads, also while its command lists are executed. A phone's heavy frames made 7,400
//! descriptors again on average that showed what they had shown before (up to 140,000 in one frame), of about 2,800
//! distinct records.
//!
//! **What a snapshot follows** ([`Depends`]). A record is a ticket: it names one view for good, until the view is
//! retired. So a fresh mirror of it differs from the last only where
//! - the resource it names changed: the host's texture, the levels left out of it, its depth texture or writable
//!   twin, a buffer object's address. Each of these moves the resource's version ([`NativeHost::resources_changed`]);
//! - the title's pages under a buffer view were mapped differently ([`PageMarks`]), or the run of pool pages that
//!   shows them is another one now;
//! - anything at all, as before, for what is shown through a span or a wrap of title pages, by no main run, or names
//!   a counter besides its resource ([`Depends::Table`]).
//!
//! An image's entry does not follow the title's pages: the host's texture is memory of its own, made and filled apart
//! from the heap (`textures`), and whatever makes another one registers it, which moves the version. A slot that
//! shows an image keeps its stamp the same way ([`buffer_epoch::Follows::Image`]).
//!
//! **Retention.** Snapshots hold their backend allocations. A resource that changes or goes takes its snapshots with
//! it at once ([`KeyIndex`]), as do a released pool and a gone run's buffer, so nothing is held longer than the host
//! itself holds it. Records the title stopped using go when the cache is full ([`NativeHost::evict_unused`]).
//!
//! **`verify`** decides as before, and where this rule would have kept a snapshot or a slot it compares it with the
//! one made again ([`NativeHost::compare_kept`]).
use super::mirror_cache::{CachedMirror, PrepMode};
use super::*;
use baremetal_backend::backend::ComputeBackend;
use std::rc::Weak;

/// Snapshots by record.
type Snapshots<B> = CacheMap<[u8; 12], CachedMirror<<B as DescriptorBackend>::Descriptor, <B as ComputeBackend>::Buffer>>;

/// What has to stay as it was for a snapshot to show what a fresh mirror of its record would show.
pub(super) enum Depends<Buf> {
    /// The pool table's generation and what its stamp follows: the rule without the switch.
    Table,
    /// Its record alone: a sampler, a null view of no buffer object.
    Record,
    /// The resource its stamp names: an image, a null view of a buffer object.
    Resource,
    /// The title's pages under it, the buffer that shows them, and the buffer object its stamp names, if any.
    Pool(PoolView<Buf>),
}

/// A buffer view that one buffer over a pool holds.
pub(super) struct PoolView<Buf> {
    /// Its title addresses, `[start, end)`.
    start: u64,
    end: u64,
    /// Where it lies in its pool.
    pool: usize,
    at: u64,
    len: u64,
    /// The buffer it was written over. The snapshot's own entry holds the allocation.
    buf: Weak<Buf>,
    /// [`super::super::regions::Regions::generation`] when that buffer was last seen to be the run's.
    runs: Cell<u64>,
    /// The frame the idle policy of the runs last heard of the view.
    asked: Cell<u32>,
}

const PAGE_SHIFT: u32 = 16;
const CHUNK_SHIFT: u32 = 10;
const CHUNK_PAGES: usize = 1 << CHUNK_SHIFT;

/// 64 MiB of title addresses: the generations their mappings last changed at.
#[derive(Default)]
struct Chunk {
    /// All of it at once.
    whole: u64,
    /// The latest of `whole` and `pages`.
    latest: u64,
    /// By 64 KiB page.
    pages: Option<Box<[u64; CHUNK_PAGES]>>,
}

/// When each 64 KiB of title addresses was last mapped differently, as a generation of the pool table, from the
/// table's change log. Edits read together count as made at the last one's generation: a view may be found changed
/// that was not, never the other way round.
#[derive(Default)]
pub(super) struct PageMarks {
    cursor: Option<crate::native::memory::Cursor>,
    /// The log was lost up to here: nothing is known of the edits before.
    floor: u64,
    chunks: CacheMap<u64, Chunk>,
}

impl PageMarks {
    /// Reads the log up to `memory` or later, and returns the generation reached.
    fn reach(&mut self, table: &PoolTable, memory: u64) -> u64 {
        let Some(cursor) = &mut self.cursor else {
            let cursor = table.cursor();
            self.floor = cursor.generation();
            self.cursor = Some(cursor);
            return self.floor;
        };
        if cursor.generation() >= memory {
            return cursor.generation();
        }
        match table.changes(cursor) {
            Some(ranges) => {
                let at = cursor.generation();
                for (start, end) in ranges {
                    Self::mark(&mut self.chunks, start as u64, end as u64, at);
                }
            }
            None => {
                self.floor = cursor.generation();
                self.chunks.clear();
            }
        }
        cursor.generation()
    }

    fn mark(chunks: &mut CacheMap<u64, Chunk>, start: u64, end: u64, at: u64) {
        if start >= end {
            return;
        }
        let last = (end - 1) >> PAGE_SHIFT;
        let mut page = start >> PAGE_SHIFT;
        while page <= last {
            let key = page >> CHUNK_SHIFT;
            let first = (page as usize) % CHUNK_PAGES;
            let until = last.min((key << CHUNK_SHIFT) + (CHUNK_PAGES as u64 - 1));
            let chunk = chunks.entry(key).or_default();
            chunk.latest = at;
            if until - page == CHUNK_PAGES as u64 - 1 {
                chunk.whole = at;
            } else {
                let pages = chunk.pages.get_or_insert_with(|| Box::new([0; CHUNK_PAGES]));
                pages[first..=(until as usize) % CHUNK_PAGES].fill(at);
            }
            page = until + 1;
        }
    }

    /// Whether `[start, end)` is known to be mapped now as at generation `proven`.
    fn unchanged(&self, start: u64, end: u64, proven: u64) -> bool {
        if proven < self.floor || start >= end {
            return false;
        }
        let last = (end - 1) >> PAGE_SHIFT;
        let mut page = start >> PAGE_SHIFT;
        while page <= last {
            let key = page >> CHUNK_SHIFT;
            let until = last.min((key << CHUNK_SHIFT) + (CHUNK_PAGES as u64 - 1));
            if let Some(chunk) = self.chunks.get(&key)
                && chunk.latest > proven
            {
                let (a, b) = ((page as usize) % CHUNK_PAGES, (until as usize) % CHUNK_PAGES);
                if chunk.whole > proven
                    || chunk.pages.as_ref().is_some_and(|p| p[a..=b].iter().any(|&at| at > proven))
                {
                    return false;
                }
            }
            page = until + 1;
        }
        true
    }
}

/// The records of the snapshots that name a resource, by its key. Links of snapshots that went stay until the index
/// is made again or the resource changes: a record that is found is looked up in the cache, and asked for its key there.
#[derive(Default)]
struct KeyIndex {
    heads: Vec<u32>,
    links: Vec<(usize, [u8; 12], u32)>,
}

impl KeyIndex {
    const BUCKETS: usize = 4096;

    fn bucket(key: usize) -> usize {
        ((key as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (64 - Self::BUCKETS.ilog2())) as usize
    }

    fn insert(&mut self, key: usize, record: [u8; 12]) {
        if self.heads.is_empty() {
            self.heads.resize(Self::BUCKETS, 0);
        }
        let head = &mut self.heads[Self::bucket(key)];
        self.links.push((key, record, *head));
        *head = self.links.len() as u32;
    }

    /// Calls `each` with every record of `key`, whose links go: a resource that changes again and again does not make
    /// each change dearer than the last.
    fn take(&mut self, key: usize, mut each: impl FnMut([u8; 12])) {
        let bucket = Self::bucket(key);
        let Some(&head) = self.heads.get(bucket) else { return };
        // The last link left in the chain, whose next one is `at`.
        let (mut at, mut before) = (head, 0);
        while at != 0 {
            let (named, record, next) = self.links[at as usize - 1];
            if named == key {
                match before {
                    0 => self.heads[bucket] = next,
                    n => self.links[n as usize - 1].2 = next,
                }
                each(record);
            } else {
                before = at;
            }
            at = next;
        }
    }

    fn clear(&mut self) {
        self.heads.fill(0);
        self.links.clear();
    }
}

/// What finds the snapshots an event ends, beside the cache itself.
#[derive(Default)]
pub(super) struct Kept {
    pages: PageMarks,
    keys: KeyIndex,
    /// The records of the snapshots that follow the whole pool table ([`Depends::Table`]).
    table: Vec<[u8; 12]>,
    /// The runs' generation at the last look for snapshots of gone ones.
    runs: Option<u64>,
}

impl Kept {
    fn note<E, Buf>(&mut self, c: &CachedMirror<E, Buf>) {
        if matches!(c.depends, Depends::Table) {
            self.table.push(c.stamp.record);
        }
        // No resource is at key 0: a view of none, which nothing changes.
        if let Some((key, _)) = c.stamp.resources
            && key != 0
        {
            self.keys.insert(key, c.stamp.record);
        }
    }

    fn index<E, Buf>(&mut self, cache: &CacheMap<[u8; 12], CachedMirror<E, Buf>>) {
        self.keys.clear();
        self.table.clear();
        for c in cache.values() {
            self.note(c);
        }
    }
}

#[cfg(test)]
thread_local! {
    /// The frame snapshots are used in, for tests (the title's own frame otherwise).
    pub(super) static FRAME: Cell<Option<u32>> = const { Cell::new(None) };
}

pub(super) fn frame() -> u32 {
    #[cfg(test)]
    if let Some(frame) = FRAME.with(Cell::get) {
        return frame;
    }
    crate::frame::current() as u32
}

/// Slots and snapshots `verify` compared, and those that differed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Compared {
    pub same: u64,
    pub other_object: u64,
    pub different: u64,
    /// They differed, and the title changed meanwhile what they show: no fault of the rule's.
    pub raced: u64,
}

impl<B: DescriptorBackend> NativeHost<B> {
    #[inline]
    pub(super) fn keeps_mirrors(&self) -> bool {
        self.mirror_keep != PrepMode::Off
    }

    /// [`Self::mirror_record_made`], and with `verify` what the kept rule would have left alone or replayed against
    /// what it made.
    pub(super) fn mirror_record_typed(
        &self, heap: &NativeHeap<B>, index: usize, record: [u8; 12], memory: u64, epoch: u64, promote_typed: bool,
    ) -> Result<bool, String> {
        if self.mirror_keep != PrepMode::Verify {
            return self.mirror_record_made(heap, index, record, memory, epoch, promote_typed);
        }
        let slot = self.slot_to_compare(heap, index, record, epoch);
        let result = self.mirror_record_made(heap, index, record, memory, epoch, promote_typed);
        self.compare_kept(heap, index, slot, record, memory, matches!(result, Ok(true)));
        result
    }

    /// What the snapshot of the entry just written follows: `view`, decoded as `decoded`, stamped with `stamp`;
    /// `shown`: the buffer over a pool the view was written over, if it was.
    pub(super) fn depends_on(
        &self,
        view: &crate::descriptor::View,
        decoded: &Decoded,
        stamp: &MirrorStamp,
        shown: Option<&(Rc<B::Buffer>, *const u8)>,
    ) -> Depends<B::Buffer> {
        use crate::descriptor::View;
        if !self.keeps_mirrors() {
            return Depends::Table;
        }
        // The stamp's version says all there is to know of the resource the view names. No resource is at key 0.
        let versioned = stamp.resources.is_some_and(|(key, version)| (key == 0) == (version == 0));
        match decoded {
            Decoded::Sampler { .. } => Depends::Record,
            Decoded::Image { resource, .. } if versioned && stamp.resources.is_some_and(|(key, _)| key == *resource && key != 0) => {
                Depends::Resource
            }
            Decoded::Buffer { addr: 0, .. } if stamp.fixed_null => Depends::Record,
            Decoded::Buffer { addr: 0, .. } if versioned => Depends::Resource,
            Decoded::Buffer { addr, size } if *addr != 0 && (versioned || matches!(view, View::Constant(..) | View::Placed(..))) => {
                shown.and_then(|(buf, ptr)| self.pool_view(*addr, *size, buf, *ptr)).map_or(Depends::Table, Depends::Pool)
            }
            _ => Depends::Table,
        }
    }

    /// `[addr, addr + size)`, shown at `ptr` through `buf`: `None` unless that is a pool's memory, and `buf` the
    /// buffer any view of it gets while the runs stay as they are.
    fn pool_view(&self, addr: u64, size: u32, buf: &Rc<B::Buffer>, ptr: *const u8) -> Option<PoolView<B::Buffer>> {
        // Views by chunk mark their chunks live each time they are resolved.
        if self.regions.is_none() && self.live.is_some() {
            return None;
        }
        let len = u64::from(size).max(1);
        let end = addr.checked_add(len)?;
        let m = self.memory.mapping_at(addr)?;
        let at = m.offset + (addr - m.at);
        if (m.base as u64).wrapping_add(at) != ptr as u64 {
            return None;
        }
        let runs = match &self.regions {
            None => 0,
            Some(regions) => {
                let regions = regions.borrow();
                // A run made for this range alone ages by itself (`Regions::hold`).
                let (from, bytes) = regions.held(m.pool, at, len)?;
                if !self.windows.borrow().get(&(m.pool, from as usize, bytes as usize)).is_some_and(|b| Rc::ptr_eq(b, buf)) {
                    return None;
                }
                regions.generation()
            }
        };
        Some(PoolView { start: addr, end, pool: m.pool, at, len, buf: Rc::downgrade(buf), runs: Cell::new(runs), asked: Cell::new(frame()) })
    }

    /// Whether a view of `view`'s pages made now would name the same buffer.
    #[inline]
    fn run_shows(&self, view: &PoolView<B::Buffer>) -> bool {
        let Some(regions) = &self.regions else {
            // A pool's buffer lives as long as the pool, whose release edits its mappings.
            return view.buf.strong_count() != 0;
        };
        let regions = regions.borrow();
        if view.runs.get() == regions.generation() {
            return true;
        }
        let Some((from, bytes)) = regions.held(view.pool, view.at, view.len) else { return false };
        // A run made again has another buffer. The weak reference keeps an address from standing for two.
        if !self.windows.borrow().get(&(view.pool, from as usize, bytes as usize)).is_some_and(|b| std::ptr::eq(Rc::as_ptr(b), view.buf.as_ptr())) {
            return false;
        }
        view.runs.set(regions.generation());
        true
    }

    /// Whether `c` shows what a fresh mirror of its record would write into `heap` at the pool table's generation
    /// `memory` and resources epoch `epoch`.
    pub(super) fn kept_current(
        &self,
        heap: &NativeHeap<B>,
        c: &CachedMirror<B::Descriptor, B::Buffer>,
        memory: u64,
        epoch: u64,
    ) -> bool {
        if c.kind != heap.kind {
            return false;
        }
        let stamp = &c.stamp;
        match &c.depends {
            Depends::Record if stamp.fixed_null => return true,
            Depends::Table => return self.span_current(c) && self.stamp_current(stamp, memory, epoch),
            Depends::Record | Depends::Resource | Depends::Pool(_) => {}
        }
        if stamp.epoch.get() != epoch {
            if stamp.resources.is_some_and(|(key, version)| self.resource_version(key) != version) {
                return false;
            }
            stamp.epoch.set(epoch);
        }
        if let Depends::Pool(view) = &c.depends
            && !self.run_shows(view)
        {
            return false;
        }
        if c.proven.get() >= memory {
            return true;
        }
        let mut proven = memory;
        if let Depends::Pool(view) = &c.depends {
            let mut kept = self.mirror_kept.borrow_mut();
            proven = kept.pages.reach(&self.memory, memory);
            if !kept.pages.unchanged(view.start, view.end, c.proven.get()) {
                return false;
            }
        }
        // A view retired since shows nothing, whatever it named.
        if crate::descriptor::view_records().get(stamp.record).is_err() {
            return false;
        }
        c.proven.set(proven);
        true
    }

    /// Whether the span `c` shows its view through, if it does, is the one the host has now.
    pub(super) fn span_current(&self, c: &CachedMirror<B::Descriptor, B::Buffer>) -> bool {
        c.span.is_none_or(|(key, version)| self.spans.borrow().get(&key).is_some_and(|s| s.version == version))
    }

    /// The stamp of a slot `c` is written into, as a fresh mirror would make it now.
    pub(super) fn kept_stamp(
        &self,
        heap: &NativeHeap<B>,
        c: &CachedMirror<B::Descriptor, B::Buffer>,
        memory: u64,
        epoch: u64,
    ) -> MirrorStamp {
        use buffer_epoch::Follows;
        let was = &*c.stamp;
        if matches!(c.depends, Depends::Table) {
            return was.clone();
        }
        let follows = match &was.follows {
            Follows::Image { .. } => Follows::Image { tables: Self::image_tables(heap), proven: Cell::new(memory) },
            Follows::Buffers { start, end, .. } => {
                Follows::Buffers { at: self.buffers_epoch.get(), start: *start, end: *end, proven: Cell::new(memory) }
            }
            other => other.clone(),
        };
        MirrorStamp {
            record: was.record,
            memory,
            fixed_null: was.fixed_null,
            quick_buffer: was.quick_buffer,
            resources: was.resources,
            epoch: Cell::new(epoch),
            follows,
        }
    }

    /// `c` was written into a slot: it is in use this frame, and so is the run that shows it.
    #[inline]
    pub(super) fn note_kept_use(&self, c: &CachedMirror<B::Descriptor, B::Buffer>, memory: u64) {
        let now = frame();
        c.used.set(now);
        if let Depends::Pool(view) = &c.depends
            && self.regions.is_some()
            && view.asked.replace(now) != now
        {
            self.note_held_run(view.pool, view.at, view.len, false);
        }
        #[cfg(target_vendor = "apple")]
        if self.trace_mirrors && !c.current_memory(memory) {
            frame_time::count(Metric::MirrorKept, 1);
        }
        #[cfg(not(target_vendor = "apple"))]
        let _ = memory;
    }

    /// After a successful mirror of a view of texture `key`: its slot follows the texture alone.
    pub(super) fn follow_image(&self, heap: &NativeHeap<B>, stamp: &mut MirrorStamp, key: usize) {
        if stamp.resources.is_some_and(|(named, version)| named == key && version != 0) {
            stamp.follows = buffer_epoch::Follows::Image { tables: Self::image_tables(heap), proven: Cell::new(stamp.memory) };
        }
    }

    /// Whether slot `index` still shows the image its stamp says, at the pool table's generation `memory` and
    /// resources epoch `epoch`. The caller compared the record.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn image_slot_current(
        &self,
        heap: &NativeHeap<B>,
        index: usize,
        stamp: &MirrorStamp,
        memory: u64,
        epoch: u64,
        ticket_live: impl FnOnce() -> bool,
    ) -> bool {
        let buffer_epoch::Follows::Image { tables, proven } = &stamp.follows else { return false };
        let Some((key, version)) = stamp.resources else { return false };
        // Table creation takes raw records, which may have changed since this slot was written.
        if *tables != Self::image_tables(heap) || (stamp.epoch.get() != epoch && self.resource_version(key) != version) {
            return false;
        }
        if self.mirror_keep != PrepMode::On && stamp.memory != memory {
            return false;
        }
        let moved = proven.get() != memory;
        if (moved || self.strict_sampled) && (heap.shown(index) != Some(key) || !ticket_live()) {
            return false;
        }
        #[cfg(target_vendor = "apple")]
        if moved && self.trace_mirrors {
            frame_time::count(Metric::MirrorSlotKept, 1);
        }
        proven.set(memory);
        stamp.epoch.set(epoch);
        true
    }

    /// The pool table is at `generation` now: the snapshots that follow all of it go (without the switch, all do).
    pub(super) fn forget_moved_snapshots(&self, generation: u64) {
        if !self.keeps_mirrors() {
            self.mirror_cache.borrow_mut().retain(|record, c| {
                let keep = c.current_memory(generation);
                self.note_cache_removal(*record, keep);
                keep
            });
            return;
        }
        self.retain_table_snapshots(|c| c.current_memory(generation));
        // The steps of a gone run (`gone_runs`) take its buffer from the snapshots. Without them, here.
        if let Some(regions) = &self.regions
            && !self.gone_runs.borrow().on()
        {
            let runs = regions.borrow().generation();
            if self.mirror_kept.borrow_mut().runs.replace(runs) != Some(runs) {
                self.mirror_cache.borrow_mut().retain(|record, c| {
                    let keep = !matches!(&c.depends, Depends::Pool(view) if !self.run_shows(view));
                    self.note_cache_removal(*record, keep);
                    keep
                });
            }
        }
    }

    /// Of the snapshots that follow the whole pool table, those `keep` says stay.
    fn retain_table_snapshots(&self, keep: impl Fn(&CachedMirror<B::Descriptor, B::Buffer>) -> bool) {
        let mut kept = self.mirror_kept.borrow_mut();
        if kept.table.is_empty() {
            return;
        }
        let mut cache = self.mirror_cache.borrow_mut();
        kept.table.retain(|record| {
            let Some(c) = cache.get(record).filter(|c| matches!(c.depends, Depends::Table)) else { return false };
            if keep(c) {
                return true;
            }
            self.note_cache_removal(*record, false);
            cache.remove(record);
            false
        });
    }

    /// Resource `key` changed or went: the snapshots that name it go.
    pub(super) fn forget_key_snapshots(&self, key: usize) {
        let mut kept = self.mirror_kept.borrow_mut();
        if kept.keys.links.is_empty() {
            return;
        }
        let mut cache = self.mirror_cache.borrow_mut();
        kept.keys.take(key, |record| {
            if cache.get(&record).is_some_and(|c| c.stamp.resources.is_some_and(|(named, _)| named == key)) {
                self.note_cache_removal(record, false);
                cache.remove(&record);
            }
        });
    }

    /// The title released resource `key`: its snapshots go, and those that may name more than one resource (no key of
    /// their own), as at every release before.
    pub(super) fn forget_released_snapshots(&self, key: usize) {
        self.forget_key_snapshots(key);
        self.retain_table_snapshots(|c| c.stamp.fixed_null || c.stamp.resources.is_some_and(|(named, _)| named != key));
    }

    /// The title released `pools`: what shows their memory goes.
    pub(super) fn forget_pool_snapshots(&self, pools: &[usize]) {
        if !self.keeps_mirrors() {
            return;
        }
        self.mirror_cache.borrow_mut().retain(|record, c| {
            let keep = !matches!(&c.depends, Depends::Pool(view) if pools.contains(&view.pool));
            self.note_cache_removal(*record, keep);
            keep
        });
    }

    /// Whether `c` names one of `buffers`, raw or through its typed view; `sorted`: their addresses, in order.
    pub(super) fn names_buffer(&self, c: &CachedMirror<B::Descriptor, B::Buffer>, buffers: &[Rc<B::Buffer>], sorted: &[*const B::Buffer]) -> bool {
        match &c.depends {
            Depends::Record | Depends::Resource => false,
            Depends::Pool(view) => sorted.binary_search(&view.buf.as_ptr()).is_ok(),
            Depends::Table => {
                self.backend.names_any(&c.entry, buffers)
                    || c.typed.as_ref().is_some_and(|(entry, _)| self.backend.names_any(entry, buffers))
            }
        }
    }

    /// Room for a new snapshot in a full cache: the records of earlier frames go, oldest first, as far as it takes to
    /// leave a quarter of the cache free; everything where one frame's records are more than that.
    pub(super) fn evict_unused(&self, cache: &mut Snapshots<B>) {
        let room = self.mirror_cache_limit - self.mirror_cache_limit / 4;
        let (now, before) = (frame(), cache.len());
        for age in [1, 0] {
            if cache.len() > room || age == 1 {
                cache.retain(|record, c| {
                    let keep = now.wrapping_sub(c.used.get()) <= age;
                    self.note_cache_eviction(*record, keep);
                    keep
                });
            }
        }
        if cache.len() > room {
            cache.retain(|record, _| {
                self.note_cache_eviction(*record, false);
                false
            });
        }
        #[cfg(target_vendor = "apple")]
        if self.trace_mirrors {
            frame_time::count(Metric::CacheEvictions, (before - cache.len()) as u64);
        }
        let _ = before;
        self.mirror_kept.borrow_mut().index(cache);
    }

    /// Snapshots at a submission's start of a resource that changed, of a pool not in `pools` or of a buffer let go.
    #[cfg(test)]
    pub(super) fn overdue_snapshots(&self, pools: &[usize]) -> usize {
        let overdue = |c: &&CachedMirror<B::Descriptor, B::Buffer>| {
            // The mirror that makes a depth texture's writable twin moves its version after its own stamp was made.
            c.stamp.resources.is_some_and(|(key, version)| self.resource_version(key) != version && !self.depths.borrow().contains_key(&key))
                || matches!(&c.depends, Depends::Pool(view) if !pools.contains(&view.pool) || view.buf.strong_count() == 0)
        };
        if self.keeps_mirrors() { self.mirror_cache.borrow().values().filter(overdue).count() } else { 0 }
    }

    fn note_cache_eviction(&self, record: [u8; 12], keep: bool) {
        #[cfg(target_vendor = "apple")]
        if !keep && self.trace_mirrors {
            self.mirror_misses.borrow_mut().insert(record, mirror_cache::Miss::Evicted);
        }
        #[cfg(not(target_vendor = "apple"))]
        let _ = (record, keep);
    }

    /// `c` goes into `cache`, which the caller made room in.
    pub(super) fn insert_kept(&self, cache: &mut Snapshots<B>, c: CachedMirror<B::Descriptor, B::Buffer>) {
        let mut kept = self.mirror_kept.borrow_mut();
        // The links of snapshots that went, and of records seen again, are let go together.
        if kept.keys.links.len() + kept.table.len() > 4 * self.mirror_cache_limit.max(1024) {
            kept.index(cache);
        }
        kept.note(&c);
        cache.insert(c.stamp.record, c);
    }

    /// `verify`: slot `index`, which holds `record`, as it is before it is mirrored again, if the kept rule would have
    /// left it alone.
    fn slot_to_compare(&self, heap: &NativeHeap<B>, index: usize, record: [u8; 12], epoch: u64) -> Option<(usize, B::Descriptor)> {
        let mirrored = heap.mirrored.borrow();
        let stamp = mirrored.get(&index).filter(|s| s.record == record)?;
        let buffer_epoch::Follows::Image { tables, .. } = &stamp.follows else { return None };
        let (key, version) = stamp.resources?;
        (*tables == Self::image_tables(heap)
            && (stamp.epoch.get() == epoch || self.resource_version(key) == version)
            && heap.shown(index) == Some(key)
            && crate::descriptor::view_records().get(record).is_ok())
            .then(|| (key, self.backend.capture_descriptor(&heap.heap, index)))
    }

    /// `verify`: what the kept rule would have left in slot `index` or written there, `slot` and the snapshot
    /// `cached_mirror` set aside, against what the mirror `made` of it.
    #[allow(clippy::too_many_arguments)]
    fn compare_kept(&self, heap: &NativeHeap<B>, index: usize, slot: Option<(usize, B::Descriptor)>, record: [u8; 12], memory: u64, made: bool) {
        let snapshot = self.mirror_compare.take();
        if let Some((key, was)) = slot {
            let shown = made && heap.shown(index) == Some(key);
            let now = shown.then(|| self.backend.capture_descriptor(&heap.heap, index));
            self.count_compared(now.map(|now| self.backend.same_descriptor(&was, &now)), "slot", index, || self.retired_since(record));
        }
        if let Some(was) = snapshot {
            let cache = self.mirror_cache.borrow();
            let now = cache.get(&was.stamp.record).filter(|now| made && was.same_metadata(now));
            // The rule answers for the pool table as it was at `memory`, when the table's reading began. The mirror was
            // made of the pages as they are now, and the title maps others all the while.
            let raced = || self.retired_since(record) || matches!(&was.depends, Depends::Pool(view) if self.moved_since(view, memory));
            self.count_compared(now.map(|now| self.backend.same_descriptor(&was.entry, &now.entry)), "snapshot", index, raced);
        }
    }

    /// Whether the title retired the view `record` names, which was there a moment ago.
    fn retired_since(&self, record: [u8; 12]) -> bool {
        crate::descriptor::view_records().get(record).is_err()
    }

    /// Whether the title's pages under `view` were mapped differently after generation `memory`.
    fn moved_since(&self, view: &PoolView<B::Buffer>, memory: u64) -> bool {
        let pages = &mut self.mirror_kept.borrow_mut().pages;
        pages.reach(&self.memory, self.memory.generation());
        !pages.unchanged(view.start, view.end, memory)
    }

    /// `same`: `None` where nothing alike was made, else what the backend says of the two entries. `raced`: whether the
    /// title changed what they show meanwhile, asked where they differ.
    fn count_compared(&self, same: Option<Option<bool>>, what: &'static str, index: usize, raced: impl FnOnce() -> bool) {
        let mut compared = self.mirror_compared.get();
        if !matches!(same, Some(Some(_))) && raced() {
            compared.raced += 1;
            self.mirror_compared.set(compared);
            return;
        }
        match same {
            Some(Some(true)) => compared.same += 1,
            // The same view of the same allocation through another object of the backend's.
            Some(Some(false)) => compared.other_object += 1,
            Some(None) | None => compared.different += 1,
        }
        self.mirror_compared.set(compared);
        #[cfg(target_vendor = "apple")]
        {
            frame_time::count(Metric::MirrorKeepCompared, 1);
            if !matches!(same, Some(Some(true))) {
                frame_time::count(Metric::MirrorKeepDiffer, 1);
            }
        }
        if !matches!(same, Some(Some(_))) {
            let n = compared.different;
            if n <= 64 || n.is_power_of_two() {
                tracing::warn!(different = n, what, index, "BAREMETAL_MIRROR_KEEP: a descriptor kept over an edit of the pool table differs from one made again");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The marks against a plain list of every edit, over random edits and views.
    #[test]
    fn page_marks_never_miss_an_edit() {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = |n: u64| {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) % n
        };
        let page = 1u64 << PAGE_SHIFT;
        let mut marks = PageMarks::default();
        let mut edits: Vec<(u64, u64, u64)> = Vec::new();
        let (mut kept, mut changed) = (0, 0);
        for at in 1..=3000u64 {
            for _ in 0..1 + next(3) {
                let start = next(4 << 30) / 4096 * 4096;
                let len = match next(20) {
                    0 => (64 << 20) * (1 + next(3)),
                    1..4 => page * (1 + next(300)),
                    _ => 4096 * (1 + next(40)),
                };
                PageMarks::mark(&mut marks.chunks, start, start + len, at);
                edits.push((at, start, start + len));
            }
            for _ in 0..8 {
                let start = next(4 << 30);
                let len = if next(30) == 0 { 200 << 20 } else { 1 + next(1 << 20) };
                let proven = at.saturating_sub(next(400));
                let (a, b) = (start / page * page, (start + len).next_multiple_of(page));
                // An edit counts for the whole 64 KiB pages it touches.
                let met = edits.iter().rev().take_while(|e| e.0 > proven).any(|&(_, s, e)| {
                    s / page * page < b && a < e.next_multiple_of(page)
                });
                assert_eq!(marks.unchanged(start, start + len, proven), !met, "view {start:#x}+{len:#x} proven at {proven}, now {at}");
                if met { changed += 1 } else { kept += 1 }
            }
        }
        assert!(kept > 2000 && changed > 2000, "{kept} kept, {changed} changed");
        marks.floor = 2990;
        assert!(!marks.unchanged(5 << 30, (5 << 30) + 1, 2989), "nothing is known before the floor");
        assert!(marks.unchanged(5 << 30, (5 << 30) + 1, 2990));
    }

    #[test]
    fn page_marks_read_the_log_and_give_up_what_it_lost() {
        use super::super::super::memory::{PoolInfo, PoolObserver};
        let table = PoolTable::default();
        let pool = PoolInfo { id: 1, base: 0x10_0000_0000, len: 64 << 20, memory_entry: None };
        table.mapped(0x7000_0000, 1 << 20, &pool, 0);
        let mut marks = PageMarks::default();
        let first = marks.reach(&table, table.generation());
        assert_eq!(first, table.generation());
        assert!(marks.unchanged(0x7000_0000, 0x7001_0000, first));
        assert!(!marks.unchanged(0x7000_0000, 0x7001_0000, first - 1), "edits before the first look are unknown");
        table.mapped(0x7002_0000, 0x1_0000, &pool, 8 << 20);
        let second = marks.reach(&table, table.generation());
        assert!(second > first);
        assert!(marks.unchanged(0x7000_0000, 0x7002_0000, first));
        assert!(!marks.unchanged(0x7000_0000, 0x7002_0001, first));
        assert!(marks.unchanged(0x7002_0000, 0x7003_0000, second));
        // More edits than the log keeps.
        for i in 0..17_000usize {
            table.unmapped(0x9000_0000 + i * 0x2_0000, 0x1_0000);
        }
        let third = marks.reach(&table, table.generation());
        assert!(!marks.unchanged(0x7000_0000, 0x7001_0000, second), "the log no longer says");
        assert!(marks.unchanged(0x7000_0000, 0x7001_0000, third));
    }

    #[test]
    fn the_key_index_finds_every_record_of_a_key() {
        let mut index = KeyIndex::default();
        let records = |index: &mut KeyIndex, key: usize| {
            let mut found = Vec::new();
            index.take(key, |r| found.push(r));
            found
        };
        assert_eq!(records(&mut index, 7).len(), 0);
        let record = |n: usize| {
            let mut r = [0u8; 12];
            r[..8].copy_from_slice(&n.to_le_bytes());
            r
        };
        for n in 0..20_000 {
            index.insert(1 + n % 6000, record(n));
        }
        for key in [1, 17, 5999, 6000] {
            let mut found = records(&mut index, key);
            found.sort_unstable();
            let mut want: Vec<_> = (0..20_000).filter(|n| 1 + n % 6000 == key).map(record).collect();
            want.sort_unstable();
            assert_eq!(found, want);
            assert_eq!(records(&mut index, key).len(), 0, "taken once");
        }
        assert_eq!(records(&mut index, 6001).len(), 0);
        // The others of the same buckets are all there still, and a key may come back.
        index.insert(17, record(3));
        assert_eq!(records(&mut index, 17), [record(3)]);
        let left: usize = (1..=6000).map(|key| records(&mut index, key).len()).sum();
        assert_eq!(left, 20_000 - 4 * 3 - 2, "all but the first four keys' (4, 4, 3 and 3 records)");
        index.insert(17, record(4));
        index.clear();
        assert_eq!(records(&mut index, 17).len(), 0);
    }
}
