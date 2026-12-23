//! Ordered table mirrors with heap state borrowed across consecutive quick entries.
use super::mirror_cache::PrepMode;
use super::*;

type Classified = (usize, [u8; 12], Quick);
pub(super) type Views = Vec<(usize, crate::descriptor::View)>;
type TableWords = ([u32; 8], u32);

/// Keep a classified record, its slot and its ticket within 64 bytes.
/// The first 48 address bits already live in Quick::Buffer and the four
/// high table words are always zero. Expand only when a side table exists.
#[derive(Clone, Copy, Debug)]
pub(super) enum BufferWords {
    Constant { size: u32 },
    /// `typed`: a program may open the view as a typed buffer, so its entry gets a mark
    /// (`BAREMETAL_TYPED_VIEWS=entry,quick`).
    Plain { records: u32, stride: u32, element: u16, raw: bool, typed: bool },
}

impl BufferWords {
    #[inline]
    pub(super) fn plain([_, hi, records, kind]: [u32; 4], stride: u32, typed: bool) -> Self {
        use baremetal_backend::guest_descriptor::buffer_dword3;
        let raw = kind == buffer_dword3(true);
        debug_assert!(raw || kind == buffer_dword3(false));
        Self::Plain { records, stride, element: (hi >> 16) as u16, raw, typed }
    }

    #[inline]
    pub(super) fn may_be_typed(self) -> bool {
        matches!(self, Self::Plain { typed: true, .. })
    }

    #[inline]
    pub(super) fn is_constant(self) -> bool {
        matches!(self, Self::Constant { .. })
    }

    #[inline]
    pub(super) fn expand(self, addr: u64) -> TableWords {
        use baremetal_backend::guest_descriptor::{buffer_dword3, buffer_words};
        let ([a, b, c, d], stride) = match self {
            Self::Constant { size } => (super::super::descriptors::constant_words(addr, size), 4),
            Self::Plain { records, stride, element, raw, .. } => {
                (buffer_words(addr, element.into(), records, buffer_dword3(raw)), stride)
            }
        };
        ([a, b, c, d, 0, 0, 0, 0], stride)
    }
}

const _: () = assert!(size_of::<Classified>() <= 64);

pub(super) struct Switch {
    mode: PrepMode,
    differences: Cell<u64>,
}

/// `BAREMETAL_QUICK_NULL_EMPTY` (read once): an entry whose new record is no view (zeroed, a console
/// descriptor, a released resource's) is cleared on the quick paths as on the general one
/// (`NativeHost::show_nothing_for_now`). Left as it was, it kept the buffer view of the slot's
/// earlier record, and a store through it landed in that buffer's pages, which the title may have
/// freed and handed out for something else since: dispatch arguments in a CPU-written list
/// (launch 1797404838), where on the console a zeroed descriptor drops the store.
pub(super) fn null_empty() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| baremetal_core::switches::QUICK_NULL_EMPTY.on())
}

/// Which records [`null_empty`] clears: those that are no view on the console either (zeroed bytes,
/// bytes that are no view record, a view of a resource the title released). A view of a resource
/// the host has not realized yet, or one it does not decode, is the title's own: cleared, a shader
/// read zeros where the console reads data, and a compute stage that walks a list until an index of
/// -1 can then loop for good (build 202612161817: a GPU hang in such stages during the loading). It
/// keeps its earlier view until it is mirrored, as before.
pub(super) fn clears(kind: Nothing) -> bool {
    matches!(kind, Nothing::Empty | Nothing::Foreign | Nothing::DeadView)
}

impl Switch {
    pub(super) fn new(mode: PrepMode) -> Self {
        Self {
            mode,
            differences: Cell::new(0),
        }
    }

    pub(super) fn mode(&self, descriptor_trace: bool) -> PrepMode {
        // These traces inspect the old slot through the ordered mirror callback.
        if self.mode != PrepMode::Off && (descriptor_trace || super::super::silent::on()) {
            PrepMode::Off
        } else {
            self.mode
        }
    }

    #[cfg(test)]
    #[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
    pub(super) fn differences(&self) -> u64 {
        self.differences.get()
    }
}

struct Buffer<Buf> {
    buf: Rc<Buf>,
    ptr: *const u8,
    sig: Option<u64>,
    words: Option<[u64; 3]>,
    pool_way: Option<usize>,
}

impl<B: DescriptorBackend> NativeHost<B> {
    pub(super) fn run_quick(
        &self,
        heap: &NativeHeap<B>,
        mut entries: &[Classified],
        views: &Views,
        deps: (u64, u64),
        mode: PrepMode,
        promote: &TypedPromote,
        mut ordered: impl FnMut(Classified),
    ) -> Option<usize> {
        while let Some(&(_, _, kind)) = entries.first() {
            if mode == PrepMode::On && (self.replay_in_run || !matches!(kind, Quick::General)) {
                let n = self.quick_run_prefix(heap, entries, views, deps, promote);
                if n != 0 && self.resources_epoch.get() != deps.1 {
                    return Some(entries[n - 1].0 + 1);
                }
                entries = &entries[n..];
            }
            let Some(&(index, record, kind)) = entries.first() else { break };
            let entry = (index, record, kind.for_program(index, promote));
            let expected = (mode == PrepMode::Verify)
                .then(|| self.predict_quick(heap, entry, views, deps))
                .flatten();
            ordered(entry);
            if let Some((generation, expected)) = expected
                && generation == self.memory.generation()
            {
                self.compare_quick(heap, entry.0, expected);
            }
            if self.resources_epoch.get() != deps.1 {
                return Some(entry.0 + 1);
            }
            entries = &entries[1..];
        }
        None
    }

    fn quick_run_prefix(
        &self,
        heap: &NativeHeap<B>,
        entries: &[Classified],
        views: &Views,
        (memory, epoch): (u64, u64),
        promote: &TypedPromote,
    ) -> usize {
        let (mut mirrored, mut pending) =
            (heap.mirrored.borrow_mut(), heap.pending_mirror.borrow_mut());
        let (addresses, strides) = (heap.addresses.borrow(), heap.strides.borrow());
        let mut title = heap.title_views.borrow_mut();
        let planes = u8::from(addresses.is_some()) | (u8::from(strides.is_some()) << 1);
        let (mut typed, mut images) = (heap.typed_pending.borrow_mut(), heap.images.borrow_mut());
        let (mut spanned, mut unmapped) = (heap.spanned.borrow_mut(), heap.unmapped.borrow_mut());
        let (mut own, mut waiting) = (heap.own_buffers.borrow_mut(), heap.waiting.borrow_mut());
        let (mut uavs, mut srvs, mut depth) = (
            heap.twin_uavs.borrow_mut(),
            heap.twin_srvs.borrow_mut(),
            heap.depth_srvs.borrow_mut(),
        );
        let has_views = !(spanned.is_empty()
            && unmapped.is_empty()
            && own.of.is_empty()
            && uavs.is_empty()
            && srvs.is_empty()
            && depth.is_empty());
        let mut forget_views = |index| {
            waiting.forget(index);
            if has_views {
                spanned.remove(&index);
                unmapped.remove(&index);
                own.of.remove(&index);
                uavs.remove(&index);
                srvs.remove(&index);
                depth.remove(&index);
            }
        };
        let tables = |index, kind| {
            if addresses.is_some() || strides.is_some() {
                let (address, stride) = self.quick_table_words(index, kind, views);
                if let Some(pages) = &*addresses {
                    pages.write_at(8 * index, &address);
                }
                if let Some(pages) = &*strides {
                    Self::write_stride_words(pages, index, stride, 0, 0);
                }
            }
        };
        let mut pool = self.last_pool.borrow_mut();
        let cache = (self.entry_mode.get() == EntryMode::On).then(|| self.entry_cache.borrow());
        let snapshots = self.cache_mirrors.then(|| self.mirror_cache.borrow());
        // `BAREMETAL_POOL_TRACE`: these entries' views are the trace's as the ordered path's are.
        let traced = crate::native::pool_trace_sink::on();
        let mut processed = 0;
        for &(index, record, kind) in entries {
            let kind = kind.for_program(index, promote);
            match kind {
                Quick::Buffer {
                    addr,
                    size,
                    key,
                    words,
                } => {
                    let (constant, marked) = (words.is_constant(), words.may_be_typed());
                    let Some(buffer) =
                        self.quick_buffer(record, addr, size, &pool, cache.as_deref())
                            .or_else(|| self.quick_page(addr, size, &mut pool, true))
                    else {
                        // Let the ordered path drain releases or resolve a new pool or span
                        // once these borrows have been dropped.
                        break;
                    };
                    if let Some(way) = buffer.pool_way {
                        if way != 0 {
                            pool.hits.swap(0, way);
                        }
                        if pool.runs.is_some() {
                            let m = &pool.hits[0].as_ref().expect("resolved pool").0;
                            self.note_held_run(m.pool, m.offset + (addr - m.at), u64::from(size.max(1)), false);
                        }
                    }
                    self.count_quick_resolution(buffer.pool_way.is_none());
                    if traced {
                        self.trace_view(heap, index, addr, u64::from(size), mirrored.contains_key(&index), Self::traced_buffer(&buffer.buf));
                    }
                    let clean = !mirrored.get(&index).is_some_and(|s| s.quick_buffer);
                    if clean {
                        forget_views(index);
                    }
                    tables(index, kind);
                    if let Some(sig) = buffer.sig {
                        title.insert(index, (addr, u64::from(size), Some(sig)));
                    } else if !title.is_empty() {
                        title.remove(&index);
                    }
                    // Raw backend writes only touch the backend heap.
                    if let Some(words) = buffer.words {
                        self.backend.write_buffer_words(
                            &heap.heap,
                            index,
                            &buffer.buf,
                            words,
                            size,
                        );
                    } else {
                        self.backend
                            .write_buffer(&heap.heap, index, &buffer.buf, buffer.ptr, size);
                    }
                    if clean {
                        if typed.has_slot_metadata(index) {
                            typed.set(index, false, false);
                        }
                        images.of.remove(&index);
                    }
                    if marked {
                        typed.set(index, true, false);
                    }
                    pending.remove(&index);
                    mirrored.insert(index, self.quick_stamp(planes, record, (memory, epoch), key, addr, size, !marked));
                    self.count_quick(record, None, constant);
                }
                Quick::Nothing { kind: reason, .. }
                    if record[..4] != baremetal_backend::guest_descriptor::VIEW_TAG.to_le_bytes()
                        || !snapshots.as_ref().is_some_and(|c| c.contains_key(&record)) =>
                {
                    // Leave a populated image slot to mirror_quick_with and the general path.
                    if self.strict_sampled && matches!(reason, Nothing::DeadView | Nothing::Unregistered)
                        && images.of.get(&index).is_some()
                    {
                        break;
                    }
                    let previous = mirrored.remove(&index);
                    let prev_pending = pending.insert(index, (record, memory, epoch));
                    if has_views && !previous.as_ref().is_some_and(|s| s.quick_buffer) {
                        forget_views(index);
                    }
                    let zero_nothing = matches!(reason, Nothing::Empty | Nothing::Foreign);
                    let already_zeroed = previous.is_none()
                        && zero_nothing
                        && prev_pending.is_some_and(|(old_record, ..)| {
                            old_record[..4] != baremetal_backend::guest_descriptor::VIEW_TAG.to_le_bytes()
                        });
                    if !already_zeroed {
                        tables(index, kind);
                        // As the general path does (`show_nothing_for_now`): the Metal entry stops
                        // showing the slot's earlier buffer view, unless it shows a texture.
                        if null_empty() && clears(reason) && images.of.get(&index).is_none() {
                            title.remove(&index);
                            typed.set(index, false, false);
                            self.backend.clear_entry(&heap.heap, index);
                        }
                    }
                    self.count_quick(record, Some(reason), false);
                }
                // `BAREMETAL_QUICK_REPLAY`: a view with a kept snapshot ([`Self::cached_mirror`],
                // step for step). One that is stale, spans mappings, or shows a depth texture or
                // its twin is the ordered path's, and so is every view while a trace asks.
                Quick::General if self.replay_in_run && !traced => {
                    let Some(kept) = snapshots.as_ref().and_then(|c| c.get(&record)) else { break };
                    if self.keep_placed_srv && images.of.get(&index).is_some()
                        || !self.replays_in_run(heap, kept, memory, epoch)
                    {
                        break;
                    }
                    if !mirrored.get(&index).is_some_and(|s| s.quick_buffer) {
                        forget_views(index);
                    }
                    let promote_typed = promote.wants(index);
                    self.replay_in_place(heap, index, kept, promote_typed, (addresses.as_deref(), strides.as_deref()));
                    match kept.title {
                        Some(view) => drop(title.insert(index, view)),
                        None if title.is_empty() => {}
                        None => drop(title.remove(&index)),
                    }
                    images.of.set(index, kept.image);
                    let (is_typed, explicit) = kept.pending_after(promote_typed);
                    if is_typed || explicit || typed.has_slot_metadata(index) {
                        typed.set(index, is_typed, explicit);
                    }
                    pending.remove(&index);
                    mirrored.insert(index, kept.stamp_for(planes));
                    self.count_replay(record);
                }
                _ => break,
            }
            #[cfg(target_vendor = "apple")]
            if self.trace_mirrors {
                frame_time::count(Metric::Mirrors, 1);
            }
            processed += 1;
            if self.resources_epoch.get() != epoch {
                break;
            }
        }
        processed
    }

    #[inline]
    fn quick_buffer(
        &self,
        record: [u8; 12],
        addr: u64,
        size: u32,
        pool: &PoolHits<B::Buffer>,
        cache: Option<&EntryCache<B::Buffer>>,
    ) -> Option<Buffer<B::Buffer>> {
        if self.entry_mode.get() == EntryMode::Verify
            || self.quick_buffer_cleanup == PrepMode::Verify
        {
            return None;
        }
        let generation = self.memory.generation();
        if generation != self.release_generation.get() {
            return None;
        }
        if cache.is_some_and(|c| c.generation != generation || c.map.len() >= ENTRY_CACHE_LIMIT) {
            return None;
        }

        // When counting cache hits and pool searches, keep their original lookup order.
        #[cfg(target_vendor = "apple")]
        let mapping_first = cache.is_none() || !self.trace_mirrors;
        #[cfg(not(target_vendor = "apple"))]
        let mapping_first = true;
        if mapping_first && pool.generation == generation
            && pool.runs == self.regions.as_ref().map(|r| r.borrow().generation())
        {
            let end = addr.checked_add(u64::from(size.max(1)))?;
            for (way, hit) in pool.hits.iter().enumerate() {
                let Some((mapping, buf, sig, held)) = hit else {
                    continue;
                };
                if !(mapping.at <= addr && end <= mapping.at.saturating_add(mapping.len)) {
                    continue;
                }
                // The buffer remembered with the mapping is one of its pool's: with windows or runs
                // of pages it holds only part of the mapping, and the entry's GPU address is the
                // buffer's plus the offset from its first byte. A view it does not hold is another
                // way's, or the ordered resolver's (`pool_hit`).
                let ptr = (mapping.base as u64 + mapping.offset + addr - mapping.at) as *const u8;
                let one_buffer = mapping.pool_len as usize <= self.longest && self.window == 0;
                if !crate::native::pool_hit::holds(*held, one_buffer, ptr as usize, size as usize) {
                    continue;
                }
                // A buffer at an unaligned mapping edge can fit while its followed pages cross
                // the edge. Let the ordered resolver compute that signature.
                let sig = if !self.follow_pool_views || size == 0 {
                    None
                } else {
                    let (base, end) = Self::alias_range(addr, u64::from(size))?;
                    if base < mapping.at || end > mapping.at.saturating_add(mapping.len) {
                        return None;
                    }
                    *sig
                };
                let words = cache.and_then(|_| self.backend.buffer_words(buf, ptr, size));
                return Some(Buffer {
                    buf: buf.clone(),
                    ptr,
                    sig,
                    words,
                    pool_way: Some(way),
                });
            }
        }

        let ticket = u64::from_ne_bytes(record[4..].try_into().expect("8 bytes"));
        let hit = cache?
            .map
            .get(&ticket)
            .filter(|h| h.addr == addr && h.size == size)?;
        Some(Buffer {
            buf: hit.buf.upgrade()?,
            ptr: hit.ptr,
            sig: hit.sig,
            words: Some(hit.words),
            pool_way: None,
        })
    }

    /// Reuse a mapping and, while the run list is unchanged, the extent of
    /// the main run holding the entire request. Resolve the window afresh.
    /// An unallocated window, a spanning view or a signature at a mapping
    /// edge still takes the ordered path.
    fn quick_page(
        &self,
        addr: u64,
        size: u32,
        pool: &mut PoolHits<B::Buffer>,
        apply: bool,
    ) -> Option<Buffer<B::Buffer>> {
        let regions = self.regions.as_ref()?;
        if !self.dense_entries || self.entry_mode.get() != EntryMode::Off
            || self.quick_buffer_cleanup == PrepMode::Verify
            || self.pool_map_signature != PrepMode::On || size == 0
        {
            return None;
        }
        let generation = self.memory.generation();
        if generation != self.release_generation.get() || pool.generation != generation {
            return None;
        }
        let size = u64::from(size);
        let after = addr.checked_add(size)?;
        if self.carry_pages {
            pool.pages.carry(generation, addr, after, |since, from, to| self.memory.unchanged_since(since, from, to));
        }
        let cached = pool.pages.get(generation, addr, after)?;
        #[cfg(test)]
        self.page_hits.set(self.page_hits.get() + 1);
        let m = cached.mapping;
        let sig = if self.follow_pool_views {
            let (base, end) = Self::alias_range(addr, size)?;
            if m.at > base || end > m.at.saturating_add(m.len) {
                return None;
            }
            Some(cached.signature.unwrap_or_else(|| PoolTable::single_mapping_signature(&m)))
        } else {
            None
        };
        let off = m.offset.checked_add(addr - m.at)?;
        let end = off.checked_add(size)?;
        if end > m.pool_len {
            return None;
        }
        let regions = regions.borrow();
        let current = regions.generation();
        let run = cached.run.filter(|&(stamp, from, bytes)| {
            stamp == current && from <= off && end <= from.saturating_add(bytes)
        });
        let (from, bytes) = match run {
            Some((_, from, bytes)) => (from, bytes),
            None => regions.held(m.pool, off, size)?,
        };
        if bytes > self.longest as u64 {
            return None;
        }
        let buf = self.windows.borrow().get(&(m.pool, from as usize, bytes as usize))?.clone();
        let ptr = m.base.checked_add(off as usize)?;
        let held = self.backend.buffer_range(&buf);
        if held != Some((m.base.checked_add(from as usize)?, bytes as usize))
            || !crate::native::pool_hit::holds(held, false, ptr, size as usize)
        {
            return None;
        }
        if apply {
            if run.is_none() {
                pool.pages.put(generation, addr, m, sig, Some((current, from, bytes)));
            }
            // The batch marks both recent and indexed hits, never a prediction.
            pool.remember(POOL_WAYS, Some(current), (m, buf.clone(), sig, held));
        }
        Some(Buffer { buf, ptr: ptr as *const u8, sig, words: None, pool_way: Some(0) })
    }

    fn count_quick_resolution(&self, ticket_hit: bool) {
        if ticket_hit {
            self.entry_hits.set(self.entry_hits.get() + 1);
        }
        #[cfg(target_vendor = "apple")]
        if self.trace_mirrors {
            frame_time::count(
                if ticket_hit {
                    Metric::EntryCacheHits
                } else {
                    Metric::PoolLast
                },
                1,
            );
        }
    }

    #[inline]
    fn quick_table_words(&self, index: usize, kind: Quick, views: &Views) -> TableWords {
        match kind {
            Quick::Buffer { addr, words, .. } => words.expand(addr),
            Quick::Nothing { zero_words: true, .. } => ([0; 8], 0),
            _ => {
                // Only undecoded views need the saved description. Read object metadata after
                // releasing the view-record lock, as in mirror_quick_with.
                let view = views
                    .binary_search_by_key(&index, |(i, _)| *i)
                    .ok()
                    .map(|i| &views[i].1);
                (self.address_words(view), self.stride_word(view))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn quick_stamp(
        &self,
        tables: u8,
        record: [u8; 12],
        (memory, epoch): (u64, u64),
        key: Option<usize>,
        addr: u64,
        size: u32,
        plain: bool,
    ) -> MirrorStamp {
        MirrorStamp {
            record,
            memory,
            fixed_null: false,
            // A slot with a mark has something to clean up.
            quick_buffer: plain,
            resources: key.map(|key| (key, self.resource_version(key))),
            epoch: Cell::new(epoch),
            follows: self.follows_quick(tables, key, addr, u64::from(size), memory),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Slot {
    backend: Option<[u64; 3]>,
    address: Option<[u32; 8]>,
    stride: Option<[u32; 2]>,
    stamp: Option<MirrorStamp>,
}

impl<B: DescriptorBackend> NativeHost<B> {
    fn predict_quick(
        &self,
        heap: &NativeHeap<B>,
        (index, record, kind): Classified,
        views: &Views,
        (memory, epoch): (u64, u64),
    ) -> Option<(u64, Slot)> {
        let generation = self.memory.generation();
        let (backend, stamp) = match kind {
            Quick::Buffer {
                addr, size, key, words,
            } => {
                let plain = !words.may_be_typed();
                let cache =
                    (self.entry_mode.get() == EntryMode::On).then(|| self.entry_cache.borrow());
                let mut pool = self.last_pool.borrow_mut();
                let b = self.quick_buffer(record, addr, size, &pool, cache.as_deref())
                    .or_else(|| self.quick_page(addr, size, &mut pool, false))?;
                let words = b
                    .words
                    .or_else(|| self.backend.buffer_words(&b.buf, b.ptr, size));
                (words, Some(self.quick_stamp(Self::image_tables(heap), record, (memory, epoch), key, addr, size, plain)))
            }
            Quick::Nothing { kind, .. }
                if !self.cache_mirrors || !self.mirror_cache.borrow().contains_key(&record) =>
            {
                if self.strict_sampled && matches!(kind, Nothing::DeadView | Nothing::Unregistered)
                    && heap.shown(index).is_some()
                {
                    return None;
                }
                // Cleared, unless it shows a texture (`null_empty`, `clears`).
                let words = if null_empty() && clears(kind) && heap.shown(index).is_none() {
                    Some([0; 3])
                } else {
                    self.backend.argument_words(&heap.heap, index)
                };
                (words, None)
            }
            _ => return None,
        };
        let address = heap.addresses.borrow().is_some();
        let stride =
            heap.strides.borrow().is_some() && index < baremetal_shader::emit::HEAP_VIEWS as usize;
        let words = (address || stride).then(|| self.quick_table_words(index, kind, views));
        Some((
            generation,
            Slot {
                backend,
                address: words.filter(|_| address).map(|w| w.0),
                stride: words.filter(|_| stride).map(|w| [w.1, 0]),
                stamp,
            },
        ))
    }

    fn compare_quick(&self, heap: &NativeHeap<B>, index: usize, expected: Slot) {
        let views = baremetal_shader::emit::HEAP_VIEWS as usize;
        let read = |pages: &Pages<B>, at: usize| {
            // SAFETY: the table allocates these slots, and the CPU stores them as aligned dwords.
            unsafe { pages.ptr().cast::<u32>().add(at).read_volatile() }
        };
        let actual = Slot {
            backend: expected
                .backend
                .and_then(|_| self.backend.argument_words(&heap.heap, index)),
            address: heap
                .addresses
                .borrow()
                .as_ref()
                .map(|p| std::array::from_fn(|i| read(p, 8 * index + i))),
            stride: heap
                .strides
                .borrow()
                .as_ref()
                .filter(|_| index < views)
                .map(|p| [read(p, index), read(p, views + index)]),
            stamp: heap.mirrored.borrow().get(&index).cloned(),
        };
        if expected != actual {
            let differences = self.quick_run.differences.get() + 1;
            self.quick_run.differences.set(differences);
            if differences <= 64 {
                tracing::warn!(
                    differences,
                    heap = heap.start,
                    index,
                    ?expected,
                    ?actual,
                    "BAREMETAL_QUICK_RUN: descriptor mirror differs"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::native::memory::{PoolInfo, PoolObserver};
    use super::mirror_tests::Recording;
    use super::*;
    use baremetal_backend::backend::ComputeBackend;

    /// A pool shown through several buffers (windows here; runs of pages on the phone): the buffer
    /// remembered with a mapping holds only the views near the one that was resolved. The quick
    /// reader gave it to every view of the mapping, with a GPU address outside it for the others
    /// (builds up to 202612170033); it takes it only for a view the buffer holds, and leaves the rest
    /// to the ordered resolver, whose buffer it then finds as another way of the list.
    #[test]
    fn the_page_index_rechecks_live_runs_without_pinning_a_buffer() {
        const BASE: usize = 0x7000_0000;
        const PAGE: usize = 65536;
        let mut h = NativeHost::new(Recording::default());
        h.window = PAGE;
        h.entry_mode.set(EntryMode::Off);
        h.dense_entries = true;
        h.quick_buffer_cleanup = PrepMode::On;
        h.pool_map_signature = PrepMode::On;
        h.follow_pool_views = true;
        let pool = PoolInfo { id: 1, base: 0x3000_0000, len: 16 * PAGE, memory_entry: None };
        let mut regions = crate::native::regions::Regions::new(0, RUN_IDLE);
        regions.cover(pool.id, pool.len as u64, PAGE as u64, &|_| true);
        h.regions = Some(RefCell::new(regions));
        for i in 0..8 {
            h.memory.mapped(BASE + 2 * i * PAGE, PAGE, &pool, i * PAGE);
        }
        h.forget_released();
        let at = BASE as u64 + 32;
        let (first, ptr, sig) = h.resolve_pool_followed(at, 32).unwrap().unwrap();
        for i in 1..8 {
            h.resolve_pool_cached(at + (2 * i * PAGE) as u64, 32).unwrap().unwrap();
        }
        // The first mapping is out of the recent list. Prediction is read-only.
        let recent = || h.quick_buffer([0; 12], at, 32, &h.last_pool.borrow(), None);
        let page = |addr, size, apply| h.quick_page(addr, size, &mut h.last_pool.borrow_mut(), apply);
        assert!(recent().is_none());
        let predicted = page(at, 32, false).expect("the index finds the live window");
        assert_eq!((predicted.ptr, predicted.sig), (ptr, sig));
        assert!(Rc::ptr_eq(&predicted.buf, &first));
        drop(predicted);
        assert!(recent().is_none());
        assert!(page(at, PAGE as u32, false).is_none(), "crosses the gap");
        assert!(page(at, 0, false).is_none());
        assert!(page(u64::MAX - 8, 32, false).is_none());
        // Neither a missing window nor a retired run may be reused. The mapping did not change.
        let key = (pool.id, 0, PAGE);
        let old = h.windows.borrow_mut().remove(&key).unwrap();
        assert!(page(at, 32, true).is_none());
        let weak = Rc::downgrade(&old);
        drop((old, first));
        assert!(weak.upgrade().is_none(), "the index has no buffer owners");
        let (replacement, _) = h.resolve_pool_cached(at, 32).unwrap().unwrap();
        for i in 1..8 {
            h.resolve_pool_cached(at + (2 * i * PAGE) as u64, 32).unwrap().unwrap();
        }
        let found = page(at, 32, true).unwrap();
        assert!(Rc::ptr_eq(&found.buf, &replacement));
        assert!(Rc::ptr_eq(&recent().unwrap().buf, &replacement));
        h.regions.as_ref().unwrap().borrow_mut().collect(pool.id, &|_| false, RUN_IDLE + 1);
        assert!(recent().or_else(|| page(at, 32, true)).is_none(), "no current run");
        h.regions.as_ref().unwrap().borrow_mut().cover(pool.id, pool.len as u64, PAGE as u64, &|_| true);
        assert!(recent().is_none(), "the same run shape was recreated");
        assert!(page(at, 32, false).is_some());
        h.memory.mapped(BASE, PAGE, &pool, 8 * PAGE);
        assert!(page(at, 32, false).is_none(), "new generation");
        h.forget_released();
        h.resolve_pool_cached(at + (2 * PAGE) as u64, 32).unwrap().unwrap();
        assert!(page(at, 32, false).is_none(), "old page in a new generation");
        let (_, moved) = h.resolve_pool_cached(at, 32).unwrap().unwrap();
        assert_eq!(moved as usize, pool.base + 8 * PAGE + 32);
        h.memory.pool_released(&pool);
        h.forget_released();
        assert!(page(at, 32, false).is_none());
    }

    #[test]
    fn one_indexed_page_can_span_two_live_runs_and_a_later_recut() {
        const BASE: usize = 0x7000_0000;
        const PAGE: usize = 65536;
        let mut h = NativeHost::new(Recording::default());
        h.window = PAGE;
        h.entry_mode.set(EntryMode::Off);
        h.dense_entries = true;
        h.quick_buffer_cleanup = PrepMode::On;
        h.pool_map_signature = PrepMode::On;
        h.follow_pool_views = true;
        let pool = PoolInfo { id: 1, base: 0x3000_0000, len: 2 * PAGE, memory_entry: None };
        let mut regions = crate::native::regions::Regions::new(0, RUN_IDLE);
        regions.cover(pool.id, pool.len as u64, PAGE as u64, &|_| true);
        h.regions = Some(RefCell::new(regions));
        h.memory.mapped(BASE, PAGE, &pool, PAGE / 2);
        h.forget_released();
        let left = BASE as u64 + 32;
        let right = left + PAGE as u64 / 2;
        let (b, p, s) = h.resolve_pool_followed(right, 64).unwrap().unwrap();
        let (a, q, _) = h.resolve_pool_followed(left, 64).unwrap().unwrap();
        assert!(!Rc::ptr_eq(&a, &b));
        let page = |at, apply| h.quick_page(at, 64, &mut h.last_pool.borrow_mut(), apply);
        let cached = || h.last_pool.borrow().pages.get(h.memory.generation(), left, left + 64).unwrap().run.unwrap();
        assert_eq!(cached().1, 0);
        let pred = page(right, false).unwrap();
        assert!(Rc::ptr_eq(&pred.buf, &b));
        assert_eq!((pred.ptr, pred.sig), (p, s));
        assert_eq!(cached().1, 0, "prediction must leave the previous extent alone");
        assert!(page(right - 64, true).is_none(), "spans both runs");
        assert_eq!(page(right, true).unwrap().ptr, p);
        assert_eq!(cached().1, PAGE as u64);
        assert_eq!(page(left, false).unwrap().ptr, q);
        // Both old windows are still live but the main run now spans both pages.
        let mut r = h.regions.as_ref().unwrap().borrow_mut();
        r.collect(pool.id, &|_| false, RUN_IDLE + 1);
        r.cover(pool.id, pool.len as u64, pool.len as u64, &|_| true);
        drop(r);
        assert!(page(right, true).is_none(), "the current run has no window");
        let (c, _) = h.resolve_pool_cached(right, 64).unwrap().unwrap();
        assert!(Rc::ptr_eq(&page(right, true).unwrap().buf, &c));
        // The request itself fits, but its signature needs a whole 16 KiB page.
        h.memory.mapped(BASE + 8, PAGE - 8, &pool, PAGE / 2 + 8);
        h.forget_released();
        h.resolve_pool_cached(left, 64).unwrap().unwrap();
        assert!(page(left, true).is_none(), "unaligned mapping must use ordered signature");
    }

    #[test]
    fn the_quick_reader_takes_a_remembered_buffer_only_for_a_view_it_holds() {
        const MIB: usize = 1 << 20;
        let mut h = NativeHost::new(Recording::default());
        h.dense_entries = true;
        h.window = 4 * MIB;
        h.entry_mode.set(EntryMode::Off);
        h.quick_buffer_cleanup = PrepMode::Off;
        let pool = PoolInfo { id: 1, base: 0x3000_0000, len: 16 * MIB, memory_entry: None };
        h.memory.mapped(0x7000_0000, 16 * MIB, &pool, 0);
        // As a submission does: the releases are drained for this pool-table generation.
        h.forget_released();
        let inside = |b: &Rc<<Recording as ComputeBackend>::Buffer>, ptr: *const u8| {
            let (at, len) = h.backend.buffer_range(b).expect("the test backend says what a wrap shows");
            at <= ptr as usize && ptr as usize + 0x60 <= at + len
        };
        let quick = |addr: u64| h.quick_buffer([0; 12], addr, 0x60, &h.last_pool.borrow(), None);

        // An ordered resolution remembers the mapping with the buffer that holds this view.
        let (first, ptr) = h.resolve_pool_cached(0x7000_0100, 0x60).unwrap().unwrap();
        assert!(inside(&first, ptr));
        // A view the same buffer holds takes it.
        let near = quick(0x7000_0200).expect("the remembered buffer holds it");
        assert!(Rc::ptr_eq(&near.buf, &first) && inside(&near.buf, near.ptr));
        // A view 8 MiB on is in the same mapping and another buffer: not the remembered one.
        assert!(quick(0x7080_0100).is_none(), "left to the ordered resolver");
        let (far, far_ptr) = h.resolve_pool_cached(0x7080_0100, 0x60).unwrap().unwrap();
        assert!(!Rc::ptr_eq(&far, &first) && inside(&far, far_ptr));
        // Both buffers are ways of the list now, and each view finds the one that holds it.
        for (addr, buffer) in [(0x7080_0200, &far), (0x7000_0300, &first), (0x7080_0300, &far)] {
            let found = quick(addr).expect("one way holds it");
            assert!(Rc::ptr_eq(&found.buf, buffer) && inside(&found.buf, found.ptr), "{addr:#x}");
        }
    }
}
