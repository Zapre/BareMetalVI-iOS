//! Content-addressed mirrors. Only successful decoding publishes an entry; replay retains the
//! backend allocation and reproduces the host's auxiliary tables and lifetime tracking too.
use super::*;

pub(super) use super::super::command_verify::PrepMode;
pub use baremetal_backend::guest_descriptor::{GuestCompactJob, GuestFeedback, GuestJob};

/// Native descriptor snapshots, kept here so the platform-neutral backend API need not change.
/// A snapshot owns everything needed to replay the entry after its original slot is overwritten.
pub trait DescriptorBackend: GraphicsBackend {
    type Descriptor;
    /// Collects completed feedback before the host stages this submission's slots.
    fn take_guest_feedback(&self, _heap: &Self::Heap) -> GuestFeedback {
        GuestFeedback::default()
    }

    /// Queues translation for the next submission and returns any immediate CPU fallbacks.
    fn translate_guest(&self, _heap: &Self::Heap, job: &GuestJob<'_, Self::Buffer>) -> Vec<u32> {
        job.entries.iter().map(|entry| entry.index).collect()
    }

    /// Queues compact translation for validated GPU-owned slots. Returns `None` when the backend
    /// only supports the full [`GuestJob`] path.
    fn translate_guest_compact(
        &self,
        _heap: &Self::Heap,
        _job: &GuestCompactJob<'_, Self::Buffer>,
    ) -> Option<Vec<u32>> {
        None
    }

    /// Releases backend ownership of overwritten slots without clearing argument words.
    fn release_entries(&self, heap: &Self::Heap, indices: &[usize]) {
        for &index in indices {
            self.clear_entry(heap, index);
        }
    }

    /// Raw argument words, where the backend exposes the descriptor layout used by batch check.
    fn argument_words(&self, _heap: &Self::Heap, _index: usize) -> Option<[u64; 3]> {
        None
    }
    fn capture_descriptor(&self, heap: &Self::Heap, index: usize) -> Self::Descriptor;
    fn write_descriptor(&self, heap: &Self::Heap, index: usize, entry: &Self::Descriptor);

    /// Whether `entry` names the allocation of one of `buffers`, raw or through a typed view
    /// (`ResourceBackend::entries_naming`); `true` where the backend cannot tell.
    fn names_any(&self, _entry: &Self::Descriptor, _buffers: &[Rc<Self::Buffer>]) -> bool {
        true
    }

    /// Whether two entries are the same to the GPU (`mirror_keep`'s verify mode): `Some(false)` where they show the
    /// same part of the same allocation through different backend objects, `None` where they show different things.
    fn same_descriptor(&self, _a: &Self::Descriptor, _b: &Self::Descriptor) -> Option<bool> {
        None
    }

    /// Makes `textures` resident for all work committed from here on (`textures/swap.rs`), for long
    /// enough that the heaps' own sets have them by then: whether each is. `waits`: heap entries show
    /// them only after a yes, so there is room set aside for them.
    fn reside_ahead(&self, textures: &[Rc<Self::Texture>], _waits: bool) -> Vec<bool> {
        vec![false; textures.len()]
    }
}

#[cfg(target_vendor = "apple")]
impl DescriptorBackend for baremetal_metal::metal::Metal {
    type Descriptor = baremetal_metal::gfx::Descriptor;
    fn argument_words(&self, heap: &Self::Heap, index: usize) -> Option<[u64; 3]> {
        Some(heap.argument_words(index))
    }
    fn take_guest_feedback(&self, heap: &Self::Heap) -> GuestFeedback {
        baremetal_metal::metal::Metal::take_guest_feedback(self, heap)
    }
    fn translate_guest(&self, heap: &Self::Heap, job: &GuestJob<'_, Self::Buffer>) -> Vec<u32> {
        baremetal_metal::metal::Metal::translate_guest(self, heap, job)
    }
    fn translate_guest_compact(
        &self,
        heap: &Self::Heap,
        job: &GuestCompactJob<'_, Self::Buffer>,
    ) -> Option<Vec<u32>> {
        Some(baremetal_metal::metal::Metal::translate_guest_compact(self, heap, job))
    }
    fn release_entries(&self, heap: &Self::Heap, indices: &[usize]) {
        baremetal_metal::metal::Metal::release_entries(self, heap, indices);
    }
    fn capture_descriptor(&self, heap: &Self::Heap, index: usize) -> Self::Descriptor {
        heap.capture_descriptor(index)
    }
    fn write_descriptor(&self, heap: &Self::Heap, index: usize, entry: &Self::Descriptor) {
        self.write_descriptor(heap, index, entry);
    }
    fn reside_ahead(&self, textures: &[Rc<Self::Texture>], waits: bool) -> Vec<bool> {
        baremetal_metal::metal::Metal::reside_ahead(self, textures, waits)
    }
    fn names_any(&self, entry: &Self::Descriptor, buffers: &[Rc<Self::Buffer>]) -> bool {
        entry.allocation().is_some_and(|a| buffers.iter().any(|b| b.allocation() == a))
    }
    fn same_descriptor(&self, a: &Self::Descriptor, b: &Self::Descriptor) -> Option<bool> {
        let (x, y) = (a.words(), b.words());
        // A texture view (word 1) made again after its texture's view cache let it go has another id.
        (x == y || a.allocation() == b.allocation() && (x[0], x[2]) == (y[0], y[2])).then_some(x == y)
    }
}

pub(super) const CACHE_LIMIT: usize = 8192;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
pub(super) enum Miss { Cold, Evicted, Stale, Uncacheable, Disabled }

#[cfg(target_vendor = "apple")]
impl Miss {
    pub(super) fn metric(self) -> Metric {
        match self {
            Miss::Cold => Metric::MissCold, Miss::Evicted => Metric::MissEvicted,
            Miss::Stale => Metric::MissStale, Miss::Uncacheable => Metric::MissUncacheable,
            Miss::Disabled => Metric::MissDisabled,
        }
    }
}

/// Count on every exit, including failed resolution; a successful direct buffer can select
/// bypass after resolution reveals that it needed neither a span nor an alias validation.
pub(super) struct MissCounter {
    pub reason: Cell<Miss>,
    #[cfg(target_vendor = "apple")]
    kind: Option<Metric>,
}
impl Drop for MissCounter {
    fn drop(&mut self) {
        #[cfg(target_vendor = "apple")]
        if let Some(kind) = self.kind {
            frame_time::count(self.reason.get().metric(), 1);
            frame_time::count(kind, 1);
        }
    }
}

pub(super) struct CachedMirror<E, Buf = ()> {
    pub(super) stamp: Rc<MirrorStamp>,
    pub(super) kind: HeapKind,
    pub(super) entry: E,
    pub(super) typed: Option<(E, bool)>,
    pending: (bool, bool),
    pub(super) span: Option<SpanRef>,
    pub(super) title: Option<super::super::list::TitleView>,
    /// The pool trace's buffer for the view (`BAREMETAL_POOL_TRACE`; the descriptor does not say).
    traced_buffer: Option<u64>,
    pub(super) image: Option<usize>,
    twin_uav: Option<usize>,
    twin_srv: Option<usize>,
    depth_srv: Option<usize>,
    stride: u32,
    /// The image metadata word (`descriptors::image_word`).
    image_word: u32,
    /// The view-kind word (`descriptors::kind_word`; 0 without the heap kind guard).
    kind_word: u32,
    address: [u32; 8],
    /// What it follows with `BAREMETAL_MIRROR_KEEP`; the generation of the pool table it was last found current at,
    /// and the frame it was last written into a slot (`mirror_keep`).
    pub(super) depends: mirror_keep::Depends<Buf>,
    pub(super) proven: Cell<u64>,
    pub(super) used: Cell<u32>,
}

/// During a burst of releases without any new snapshots, the first scan discards all
/// non-fixed global dependencies. Further releases need only the records of one key.
/// Keep the keys alone so an unrelated removal can never prolong an allocation.
#[derive(Default)]
pub(super) struct ReleaseIndex {
    scans: u8,
    heads: Vec<usize>,
    links: Vec<(usize, [u8; 12], usize)>,
}

impl ReleaseIndex {
    const SCANS: u8 = 8;
    const BUCKETS: usize = 1024;

    fn insert<E, Buf>(&mut self, cache: &mut CacheMap<[u8; 12], CachedMirror<E, Buf>>, entry: CachedMirror<E, Buf>) {
        // Invalidate before every insertion, including a replacement at the same cache length.
        self.scans = 0;
        cache.insert(entry.stamp.record, entry);
    }

    fn bucket(key: usize) -> usize {
        // Include high bits of aligned addresses. Compare the complete key on a hit.
        ((key as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (64 - Self::BUCKETS.ilog2())) as usize
    }

    #[inline(never)]
    fn build<E, Buf>(&mut self, cache: &CacheMap<[u8; 12], CachedMirror<E, Buf>>) {
        self.heads.clear();
        self.heads.resize(Self::BUCKETS, 0);
        self.links.clear();
        self.links.reserve(cache.len());
        for (&record, c) in cache {
            if c.stamp.fixed_null { continue; }
            let (key, _) = c.stamp.resources.expect("global snapshot survived a release");
            let head = &mut self.heads[Self::bucket(key)];
            self.links.push((key, record, *head));
            *head = self.links.len();
        }
    }

    #[inline]
    fn release<E, Buf>(
        &mut self,
        cache: &mut CacheMap<[u8; 12], CachedMirror<E, Buf>>,
        key: usize,
        mut removed: impl FnMut([u8; 12]),
    ) {
        if cache.is_empty() { return; }
        if self.scans < Self::SCANS {
            self.scans += 1;
            cache.retain(|record, c| {
                let keep = c.stamp.fixed_null || c.stamp.resources.is_some_and(|(r, _)| r != key);
                if !keep { removed(*record); }
                keep
            });
            return;
        }
        if self.scans == Self::SCANS {
            self.build(cache);
            self.scans += 1;
        }
        let mut pos = self.heads[Self::bucket(key)];
        while pos != 0 {
            let (resource, record, next) = self.links[pos - 1];
            if resource == key && cache.remove(&record).is_some() {
                removed(record);
            }
            pos = next;
        }
    }
}

impl<E, Buf> CachedMirror<E, Buf> {
    pub(super) fn current_memory(&self, memory: u64) -> bool {
        self.stamp.fixed_null || self.stamp.memory == memory
    }

    /// Whether `now` is all this is besides the backend's entry (`mirror_keep`'s verify mode). A title view's
    /// signature is that of the mappings its pages are in, which an edit beside them can cut: the pages count.
    pub(super) fn same_metadata(&self, now: &Self) -> bool {
        let title = |t: Option<super::super::list::TitleView>| t.map(|(addr, len, sig)| (addr, len, sig.is_some()));
        self.kind == now.kind
            && self.pending == now.pending
            && self.span == now.span
            && title(self.title) == title(now.title)
            && (self.image, self.twin_uav, self.twin_srv, self.depth_srv) == (now.image, now.twin_uav, now.twin_srv, now.depth_srv)
            && (self.stride, self.image_word, self.kind_word, self.address) == (now.stride, now.image_word, now.kind_word, now.address)
    }

    /// Whether the entry still waits for a typed view after a replay (`TypedPending::set`).
    pub(super) fn pending_after(&self, promote_typed: bool) -> (bool, bool) {
        if promote_typed && self.typed.is_some() { (false, false) } else { self.pending }
    }

    /// The stamp of a slot this snapshot is replayed into, in a heap with the side `tables`.
    pub(super) fn stamp_for(&self, tables: u8) -> MirrorStamp {
        let mut stamp = (*self.stamp).clone();
        if let buffer_epoch::Follows::Sampled { tables: of, .. } = &mut stamp.follows {
            *of = tables;
        }
        stamp
    }
}

impl<B: DescriptorBackend> NativeHost<B> {
    /// A successful quick write clears this state and publishes its stamp last. General mirrors
    /// remove or replace the stamp before installing any of it. Promotion needs a pending bit,
    /// which a quick buffer never sets. The stamp stays valid for cleanup across record changes.
    #[inline]
    pub(super) fn skip_quick_buffer_cleanup(&self, heap: &NativeHeap<B>, index: usize) -> bool {
        if self.quick_buffer_cleanup == PrepMode::Off
            || !heap.mirrored.borrow().get(&index).is_some_and(|s| s.quick_buffer)
        {
            return false;
        }
        if self.quick_buffer_cleanup == PrepMode::On {
            return true;
        }
        #[cfg(target_vendor = "apple")]
        {
            frame_time::count(Metric::QuickBufferCleanupCompared, 1);
            if !Self::quick_buffer_metadata_empty(heap, index) {
                frame_time::count(Metric::QuickBufferCleanupMismatch, 1);
            }
        }
        false
    }

    #[cfg(any(target_vendor = "apple", test))]
    #[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
    pub(super) fn quick_buffer_metadata_empty(heap: &NativeHeap<B>, index: usize) -> bool {
        !heap.spanned.borrow().contains_key(&index)
            && !heap.unmapped.borrow().contains_key(&index)
            && !heap.shows_own_at(index)
            && !heap.twin_uavs.borrow().contains_key(&index)
            && !heap.twin_srvs.borrow().contains_key(&index)
            && !heap.depth_srvs.borrow().contains_key(&index)
            && !heap.typed_pending.borrow().has_slot_metadata(index)
            && heap.shown(index).is_none()
    }

    #[inline]
    pub(super) fn pool_mapping_signature(&self, mapping: &Mapping, generation: u64) -> Option<u64> {
        if !self.follow_pool_views {
            return None;
        }
        if self.pool_map_signature == PrepMode::On {
            return Some(PoolTable::single_mapping_signature(mapping));
        }
        let old = self.memory.signature(mapping.at, mapping.len);
        if self.pool_map_signature == PrepMode::Verify && generation == self.memory.generation() {
            #[cfg(target_vendor = "apple")]
            {
                frame_time::count(Metric::PoolMapSignatureCompared, 1);
                if old != Some(PoolTable::single_mapping_signature(mapping)) {
                    frame_time::count(Metric::PoolMapSignatureMismatch, 1);
                }
            }
        }
        old
    }

    /// Eviction/release must let cached allocations go too, even if the record is never read
    /// again. Multi-resource stamps use the global epoch and cannot outlive any release.
    pub(super) fn forget_cached_resource(&self, key: usize) {
        if self.keeps_mirrors() {
            return self.forget_released_snapshots(key);
        }
        self.mirror_releases.borrow_mut().release(&mut self.mirror_cache.borrow_mut(), key, |record| {
            self.note_cache_removal(record, false);
        });
    }

    /// Snapshots that name one of `buffers` (gone runs', `gone_runs`) go: replayed, they would
    /// write a buffer the host is letting go back into an entry.
    pub(super) fn forget_cached_buffers(&self, buffers: &[Rc<B::Buffer>]) {
        // A round asks for up to a thousand buffers, against snapshots kept from many frames.
        let mut sorted: Vec<*const B::Buffer> = if self.keeps_mirrors() { buffers.iter().map(Rc::as_ptr).collect() } else { Vec::new() };
        sorted.sort_unstable();
        self.mirror_cache.borrow_mut().retain(|record, c| {
            let names = |e: &B::Descriptor| self.backend.names_any(e, buffers);
            let keep = if self.keeps_mirrors() {
                !self.names_buffer(c, buffers, &sorted)
            } else {
                !names(&c.entry) && !c.typed.as_ref().is_some_and(|(e, _)| names(e))
            };
            self.note_cache_removal(*record, keep);
            keep
        });
    }

    pub(super) fn forget_stale_spans(&self) {
        let spans = self.spans.borrow();
        self.mirror_cache.borrow_mut().retain(|record, c| {
            let keep = !c.span.is_some_and(|(key, version)| {
                spans.get(&key).is_none_or(|s| s.version != version)
            });
            self.note_cache_removal(*record, keep);
            keep
        });
    }

    /// A read-only image snapshot may serve another slot between cache sweeps.
    /// The stamp keeps the original generation for removal in refresh_spans.
    /// Neither a successful replay nor a failed check extends that lifetime.
    fn reusable_sampled_image(
        &self,
        heap: &NativeHeap<B>,
        cached: &CachedMirror<B::Descriptor, B::Buffer>,
        memory: u64,
        epoch: u64,
    ) -> bool {
        let stamp = &cached.stamp;
        let buffer_epoch::Follows::Sampled { start, end, proven, tables } = &stamp.follows else {
            return false;
        };
        let Some((key, version)) = stamp.resources else { return false };
        // An independently backed, full-mip read-only image is the only type
        // registered for sampled ranges. Exclude placed views even there.
        if self.buffer_follow != buffer_epoch::Mode::Ranges
            || stamp.memory >= memory || version == 0 || key == 0
            || cached.image != Some(key) || cached.span.is_some() || cached.title.is_some()
            || cached.typed.is_some() || cached.pending != (false, false)
            || cached.twin_uav.is_some() || cached.twin_srv.is_some() || cached.depth_srv.is_some()
            || *tables != Self::image_tables(heap) || self.resource_version(key) != version
            || self.sampled_ranges.borrow().get(&key) != Some(&(*start, *end))
            || self.unordered.borrow().contains(&key)
            || !matches!(self.resources.borrow().get(&key), Some(Res::Texture(_)))
            || !matches!(crate::descriptor::view_records().get(stamp.record),
                        Ok(crate::descriptor::View::Shader(r, _)) if *r == key)
        {
            return false;
        }
        let from = proven.get();
        if from > memory || (from != memory && !self.image_log.borrow_mut().unchanged(
            from, memory, *start..*end, || self.memory.generation(),
            || self.memory.image_changes(from, memory),
        )) || self.memory.generation() != memory {
            return false;
        }
        proven.set(memory);
        stamp.epoch.set(epoch);
        true
    }

    /// Whether the snapshot is current and its replay touches nothing but the state a quick run
    /// holds: what [`Self::cached_mirror`] asks, less the spans, depth textures and twins.
    pub(super) fn replays_in_run(
        &self,
        heap: &NativeHeap<B>,
        cached: &CachedMirror<B::Descriptor, B::Buffer>,
        memory: u64,
        epoch: u64,
    ) -> bool {
        // `BAREMETAL_MIRROR_KEEP` judges, notes and stamps by its own rule: the ordered path's.
        !self.keeps_mirrors()
            && cached.kind == heap.kind
            && cached.span.is_none()
            && cached.twin_uav.is_none()
            && cached.twin_srv.is_none()
            && cached.depth_srv.is_none()
            && self.sampled_ticket_live(&cached.stamp)
            && (self.stamp_current(&cached.stamp, memory, epoch)
                || self.sampled_replay && self.reusable_sampled_image(heap, cached, memory, epoch))
    }

    /// The backend entry and the heap's address and stride words of a replayed snapshot.
    pub(super) fn replay_in_place(
        &self,
        heap: &NativeHeap<B>,
        index: usize,
        cached: &CachedMirror<B::Descriptor, B::Buffer>,
        promote_typed: bool,
        (addresses, strides): (Option<&Pages<B>>, Option<&Pages<B>>),
    ) {
        if promote_typed && let Some((entry, typed)) = &cached.typed {
            self.backend.write_descriptor(&heap.heap, index, entry);
            self.typed_views.set(self.typed_views.get() + u64::from(*typed));
        } else {
            self.backend.write_descriptor(&heap.heap, index, &cached.entry);
        }
        if let Some(pages) = addresses {
            pages.write_at(8 * index, &cached.address);
        }
        if let Some(pages) = strides {
            Self::write_stride_words(pages, index, cached.stride, cached.image_word, cached.kind_word);
        }
    }

    pub(super) fn count_replay(&self, record: [u8; 12]) {
        #[cfg(test)]
        self.replayed_in_run.set(self.replayed_in_run.get() + 1);
        self.observe_cache_record(record);
        #[cfg(target_vendor = "apple")]
        if self.trace_mirrors { frame_time::count(Metric::MirrorCached, 1); }
    }

    pub(super) fn cached_mirror(
        &self,
        heap: &NativeHeap<B>,
        index: usize,
        record: [u8; 12],
        memory: u64,
        epoch: u64,
        promote_typed: bool,
    ) -> Result<(), Miss> {
        if !self.cache_mirrors { return Err(Miss::Disabled); }
        let mut cache = self.mirror_cache.borrow_mut();
        let Some(c) = cache.get_mut(&record) else {
            return Err(self.mirror_misses.borrow().get(&record).unwrap_or(Miss::Cold));
        };
        let current = if self.keeps_mirrors() {
            self.kept_current(heap, c, memory, epoch)
        } else {
            c.kind == heap.kind
                && self.sampled_ticket_live(&c.stamp)
                && (self.stamp_current(&c.stamp, memory, epoch) || self.sampled_replay && self.reusable_sampled_image(heap, c, memory, epoch))
                && self.span_current(c)
        };
        // `verify`: what only the new rule keeps is made again, and compared.
        let compare = current
            && self.mirror_keep == PrepMode::Verify
            && !matches!(c.depends, mirror_keep::Depends::Table)
            && !c.current_memory(memory);
        if !current || compare {
            self.note_cache_removal(record, false);
            let was = cache.remove(&record);
            if compare {
                *self.mirror_compare.borrow_mut() = was;
            }
            return Err(Miss::Stale);
        }
        self.observe_cache_record(record);
        let direct_typed = if promote_typed && let Some((entry, typed)) = &c.typed {
            self.backend.write_descriptor(&heap.heap, index, entry);
            self.typed_views.set(self.typed_views.get() + u64::from(*typed));
            true
        } else {
            self.backend.write_descriptor(&heap.heap, index, &c.entry);
            false
        };
        if let Some(pages) = &*heap.addresses.borrow() {
            pages.write_at(8 * index, &c.address);
        }
        if let Some(pages) = &*heap.strides.borrow() {
            Self::write_stride_words(pages, index, c.stride, c.image_word, c.kind_word);
        }
        if let Some(span) = c.span {
            // The span's range: the view lies inside it.
            let again = heap.spanned.borrow_mut().insert(index, span).is_some();
            self.span_view_written(span.0.0 as u64, span.0.1 as u64);
            self.trace_span_view(heap, index, span.0.0 as u64, span.0.1 as u64, again);
        }
        if let Some(title) = c.title {
            let again = heap.title_views.borrow_mut().insert(index, title).is_some();
            self.trace_view(heap, index, title.0, title.1, again, crate::native::pool_trace_rec::ViewBuffer::Id(c.traced_buffer));
        } else {
            let mut title = heap.title_views.borrow_mut();
            if !title.is_empty() { title.remove(&index); }
        }
        if let Some(key) = c.twin_uav { heap.twin_uavs.borrow_mut().insert(index, key); }
        if let Some(key) = c.twin_srv { heap.twin_srvs.borrow_mut().insert(index, key); }
        if let Some(key) = c.depth_srv { heap.depth_srvs.borrow_mut().insert(index, key); }
        heap.shows(index, c.image);
        {
            let mut tp = heap.typed_pending.borrow_mut();
            if !direct_typed && (c.pending.0 || c.pending.1) {
                tp.set(index, c.pending.0, c.pending.1);
            } else if tp.has_slot_metadata(index) {
                tp.set(index, false, false);
            }
        }
        let stamp = if self.keeps_mirrors() {
            self.note_kept_use(c, memory);
            self.kept_stamp(heap, c, memory, epoch)
        } else {
            let mut stamp = (*c.stamp).clone();
            if let buffer_epoch::Follows::Sampled { tables, .. } = &mut stamp.follows {
                *tables = Self::image_tables(heap);
            }
            stamp
        };
        heap.mark_mirrored(index, stamp);
        #[cfg(target_vendor = "apple")]
        if self.trace_mirrors { frame_time::count(Metric::MirrorCached, 1); }
        Ok(())
    }

    /// `shown`: the pool's buffer a buffer view was written over, and the view's address in it (`mirror_keep`).
    pub(super) fn cache_mirror(
        &self, heap: &NativeHeap<B>, index: usize, stamp: &Rc<MirrorStamp>, view: &crate::descriptor::View, decoded: &Decoded,
        shown: Option<&(Rc<B::Buffer>, *const u8)>,
    ) {
        if !self.cache_mirrors { return; }
        self.observe_cache_record(stamp.record);
        let pending = heap.typed_pending.borrow();
        let c = CachedMirror {
            stamp: stamp.clone(),
            kind: heap.kind,
            entry: self.backend.capture_descriptor(&heap.heap, index),
            typed: None,
            pending: (pending.contains(index), pending.is_explicit(index)),
            span: heap.spanned.borrow().get(&index).copied(),
            title: heap.title_views.borrow().get(&index).copied(),
            traced_buffer: self.traced_entry_buffer(heap, index),
            image: heap.shown(index),
            twin_uav: heap.twin_uavs.borrow().get(&index).copied(),
            twin_srv: heap.twin_srvs.borrow().get(&index).copied(),
            depth_srv: heap.depth_srvs.borrow().get(&index).copied(),
            stride: self.stride_word(Some(view)),
            image_word: self.decoded_image_word(view, Some(decoded)),
            kind_word: self.decoded_kind_word(Some(decoded)),
            address: self.address_words(Some(view)),
            depends: self.depends_on(view, decoded, stamp, shown),
            proven: Cell::new(stamp.memory),
            used: Cell::new(mirror_keep::frame()),
        };
        let mut cache = self.mirror_cache.borrow_mut();
        if self.keeps_mirrors() && cache.len() >= self.mirror_cache_limit {
            self.evict_unused(&mut cache);
        }
        // A fixed bound on retained allocations as well as CPU metadata. Resetting on overflow
        // avoids a second hash lookup / LRU mutation on every hit.
        if cache.len() >= self.mirror_cache_limit {
            #[cfg(target_vendor = "apple")]
            if self.trace_mirrors {
                frame_time::count(Metric::CacheEvictions, cache.len() as u64);
                let mut misses = self.mirror_misses.borrow_mut();
                for r in cache.keys() { misses.insert(*r, Miss::Evicted); }
            }
            cache.clear();
        }
        // Filled only for the trace's counters: nothing to hash the record for otherwise.
        let mut misses = self.mirror_misses.borrow_mut();
        if !misses.is_empty() {
            misses.remove(&stamp.record);
        }
        drop(misses);
        if self.keeps_mirrors() {
            self.insert_kept(&mut cache, c);
        } else {
            self.mirror_releases.borrow_mut().insert(&mut cache, c);
        }
        #[cfg(target_vendor = "apple")]
        if self.trace_mirrors { frame_time::maximum(Metric::CacheEntriesMax, cache.len() as u64); }
    }

    fn observe_cache_record(&self, record: [u8; 12]) {
        #[cfg(target_vendor = "apple")]
        if self.trace_mirrors {
            let frame = crate::frame::current();
            let mut working = self.cache_working.borrow_mut();
            if working.0 != frame { working.0 = frame; working.1.clear(); }
            if working.1.insert(record) { frame_time::count(Metric::CacheWorking, 1); }
        }
        #[cfg(not(target_vendor = "apple"))]
        let _ = record;
    }

    pub(super) fn note_cache_removal(&self, record: [u8; 12], keep: bool) {
        #[cfg(target_vendor = "apple")]
        if !keep && self.trace_mirrors { self.mirror_misses.borrow_mut().insert(record, Miss::Stale); }
        #[cfg(not(target_vendor = "apple"))]
        let _ = (record, keep);
    }

    pub(super) fn miss_counter(&self, reason: Miss, decoded: Option<&Decoded>, view: Option<&crate::descriptor::View>, nothing: Nothing) -> MissCounter {
        #[cfg(target_vendor = "apple")]
        let kind = self.trace_mirrors.then(|| match decoded {
            Some(Decoded::Buffer { addr: 0, .. }) => Metric::MissNull,
            Some(Decoded::Buffer { .. }) if matches!(view, Some(crate::descriptor::View::Constant(..))) => Metric::MissConstant,
            Some(Decoded::Buffer { .. }) if view.is_some_and(|v| typed_buffer(v, &self.resources.borrow()).is_some()) => Metric::MissTyped,
            Some(Decoded::Buffer { .. }) => Metric::MissBuffer,
            Some(Decoded::Image { .. }) => Metric::MissImage,
            Some(Decoded::Sampler { .. }) => Metric::MissSampler,
            None => nothing.metric(),
        });
        #[cfg(not(target_vendor = "apple"))]
        let _ = (view, nothing);
        MissCounter {
            reason: Cell::new(if reason == Miss::Cold && decoded.is_none() { Miss::Uncacheable } else { reason }),
            #[cfg(target_vendor = "apple")]
            kind,
        }
    }

    pub(super) fn cached_typed(&self, heap: &NativeHeap<B>, index: usize, record: [u8; 12], memory: u64, epoch: u64) -> bool {
        if !self.cache_mirrors { return false; }
        let mut cache = self.mirror_cache.borrow_mut();
        let Some(c) = cache.get_mut(&record) else { return false };
        if self.keeps_mirrors() {
            if !self.kept_current(heap, c, memory, epoch) { return false; }
        } else if !self.stamp_current(&c.stamp, memory, epoch) {
            return false;
        }
        let Some((entry, typed)) = &c.typed else { return false };
        self.backend.write_descriptor(&heap.heap, index, entry);
        self.typed_views.set(self.typed_views.get() + u64::from(*typed));
        #[cfg(target_vendor = "apple")]
        if self.trace_mirrors { frame_time::count(Metric::MirrorCached, 1); }
        true
    }

    pub(super) fn cache_typed(&self, heap: &NativeHeap<B>, index: usize, record: [u8; 12], typed: bool) {
        if self.cache_mirrors && let Some(c) = self.mirror_cache.borrow_mut().get_mut(&record) {
            // A snapshot that lives on must not take a view of pages mapped since it was made.
            if self.keeps_mirrors() && !self.kept_current(heap, c, self.memory.generation(), self.resources_epoch.get()) {
                return;
            }
            c.typed = Some((self.backend.capture_descriptor(&heap.heap, index), typed));
        }
    }
}

#[cfg(test)]
mod release_tests {
    use super::*;

    type Cache = CacheMap<[u8; 12], CachedMirror<Rc<usize>>>;

    fn record(i: usize) -> [u8; 12] {
        let mut value = [0u8; 12];
        value[..8].copy_from_slice(&(i as u64).to_le_bytes());
        value
    }

    fn entry(i: usize, key: Option<usize>, fixed_null: bool) -> CachedMirror<Rc<usize>> {
        CachedMirror {
            stamp: Rc::new(MirrorStamp {
                record: record(i), memory: 0, fixed_null, quick_buffer: false,
                resources: key.map(|k| (k, 1)), epoch: Cell::new(0),
                follows: buffer_epoch::Follows::Resources,
            }),
            kind: HeapKind::Resource, entry: Rc::new(i), typed: None, pending: (false, false),
            span: None, title: None, traced_buffer: None, image: None, twin_uav: None,
            twin_srv: None, depth_srv: None, stride: 0, image_word: 0, kind_word: 0, address: [0; 8],
            depends: mirror_keep::Depends::Table, proven: Cell::new(0), used: Cell::new(0),
        }
    }

    fn populate(n: usize) -> Cache {
        (0..n).map(|i| (record(i), entry(i, (i % 23 != 0).then_some(i / 2), i % 97 == 0))).collect()
    }

    #[test]
    fn indexed_releases_match_scans_across_overwrites_removals_and_collisions() {
        let mut releases = ReleaseIndex::default();
        let mut actual = populate(4096);
        let mut expected = populate(4096);
        let mut state = 8801u64;
        let mut indexed = 0;
        for i in 0..2048 {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            let n = (state >> 32) as usize;
            if i % 31 == 0 || i % 103 == 0 {
                let make = || entry(n % 4096, (i % 13 != 0).then_some(n % 2400), i % 157 == 0);
                releases.insert(&mut actual, make());
                expected.insert(record(n % 4096), make());
            }
            if i % 7 == 0 {
                actual.remove(&record(n % 4096));
                expected.remove(&record(n % 4096));
            }
            let key = n % 2400;
            let mut wanted = Vec::new();
            expected.retain(|r, c| {
                let keep = c.stamp.fixed_null || c.stamp.resources.is_some_and(|(k, _)| k != key);
                if !keep { wanted.push(*r); }
                keep
            });
            let mut removed = Vec::new();
            releases.release(&mut actual, key, |r| removed.push(r));
            indexed += usize::from(releases.scans > ReleaseIndex::SCANS);
            wanted.sort_unstable();
            removed.sort_unstable();
            assert_eq!(wanted, removed);
            assert_eq!(expected.len(), actual.len());
        }
        assert!(indexed > 1024, "exercise the index on a majority of releases");
        assert_eq!(releases.scans, 2, "the last insertion at 2046 must reset it");
        assert!(expected.keys().all(|k| actual.contains_key(k)));
    }

    #[test]
    fn release_index_never_retains_old_or_replaced_allocations() {
        let mut releases = ReleaseIndex::default();
        let mut cache = populate(1024);
        let old = Rc::downgrade(&cache[&record(100)].entry);
        for _ in 0..12 { releases.release(&mut cache, 9001, |_| ()); }
        assert!(releases.scans > ReleaseIndex::SCANS);
        releases.release(&mut cache, 50, |_| ());
        assert!(old.upgrade().is_none());
        let next = entry(200, None, false);
        let other = Rc::downgrade(&next.entry);
        let len = cache.len();
        releases.insert(&mut cache, next);
        assert_eq!(len, cache.len());
        releases.release(&mut cache, 9001, |_| ());
        assert!(other.upgrade().is_none());
        assert!(cache.contains_key(&record(0)), "fixed null survives");
    }

    /// CPU cost of the retain loop on identical synthetic cache contents.
    #[test]
    #[ignore]
    fn burst_release_timings() {
        use std::{hint::black_box, time::Instant};
        fn trial<const INDEXED: bool>(size: usize, n: usize, insert_every: usize) -> (u128, usize) {
            let mut index = ReleaseIndex::default();
            let mut times = Vec::new();
            let mut total = 0;
            for _ in 0..if n <= 16 { 15 } else { 3 } {
                let mut c = populate(size);
                index.scans = 0;
                let mut count = 0;
                let start = Instant::now();
                for i in 0..n {
                    if insert_every != 0 && i % insert_every == 0 {
                        let item = entry(i, Some(i + 1), false);
                        if INDEXED { index.insert(&mut c, item); } else { c.insert(record(i), item); }
                    }
                    let key = black_box(if i % 2 == 0 { i / 2 } else { 100_000 + i });
                    let mut note = |record: [u8; 12]| count += black_box(1 + record[0] as usize);
                    if INDEXED {
                        index.release(&mut c, key, note);
                    } else {
                        c.retain(|record, entry| {
                            let keep = entry.stamp.fixed_null || entry.stamp.resources.is_some_and(|(r, _)| r != key);
                            if !keep { note(*record); }
                            keep
                        });
                    }
                }
                times.push(start.elapsed().as_nanos());
                total += black_box(c.len() + count);
            }
            times.sort_unstable();
            (times[times.len() / 2], total)
        }
        for (size, n, step) in [
            (0, 1425, 0), (2400, 1, 0), (2400, 4, 0), (2400, 8, 0), (2400, 9, 0),
            (2400, 16, 0), (2400, 32, 0), (2400, 128, 0), (4000, 1425, 0), (4000, 1425, 16),
            (4000, 256, 4), (4000, 256, 1), (256, 256, 0),
        ] {
            for i in 0..10 {
                let a = || trial::<false>(size, n, step);
                let b = || trial::<true>(size, n, step);
                let (before, after) = if i % 2 == 0 { (a(), b()) } else { let y = b(); (a(), y) };
                assert_eq!(before.1, after.1);
                println!("BURST {size},{n},{step},{},{}", before.0, after.0);
            }
        }
    }
}
