//! Address-only views follow the buffers, not every resource (`BAREMETAL_REMIRROR=buffers`, `buffers-verify`;
//! VODKA 0.8's buffer sequence, the idea only).
//!
//! **Why.** A mirrored heap entry stays while its stamp is current ([`NativeHost::stamp_current`]). A view of one
//! resource follows that resource's version. Every other view followed the resources epoch, which moves at each
//! texture registration, budget shrink, release and forget, so streaming textures mirrored every buffer and constant
//! view again. In the phone's early gameplay (1797696052) re-mirroring was 43 ms of a 250 ms lock.
//!
//! **What they depend on.**
//! - A constant buffer view (`View::Constant`) and a view of memory as a buffer (`View::Placed` whose resource is a
//!   buffer) decode from their own record: an address, a size, a format (`descriptors::decode` reads no resource for
//!   them). What they show comes from the pool table (the stamp's `memory`).
//! - A sampler (`View::Sampler`, `View::ConsoleSampler`) decodes from its own words alone: not even the pool table.
//!
//! **What `buffers` does.**
//! - A buffer or constant view's stamp keeps the buffers' epoch it was made at: the count of changes to keys that
//!   are or were buffers ([`NativeHost::note_buffer_kind`]). While no buffer changed and the pool table is as it was,
//!   the stamp holds, whatever textures did.
//! - A sampler's stamp holds while its record does.
//! - Every other view (a resource's own, a UAV with a counter) follows the resources as before.
//!
//! **`buffers-verify`** decides as before and counts the stamps `buffers` would have kept. Both say a line every
//! [`SAY_EVERY_S`] seconds.
//!
//! **`ranges`** (`ranges-verify`; M1's PR4, step 2), besides all of `buffers`: a buffer or constant view follows the
//! pool table only over its own title range. Its mirror shows the pool bytes under `[addr, addr + size)` (a window
//! or a span over the pool), so a mapping changed anywhere else leaves it as it was. When the pool table's
//! generation moved, the stamp holds if no change logged since the generation it was last proven at
//! (`PoolTable::changed_since`, merged and sorted) meets its range, and it is then proven at the new one. A log that
//! no longer reaches back mirrors it again, as before. The title maps and unmaps memory all through play, most of it
//! nowhere near the views a table holds.

use super::*;

/// `BAREMETAL_REMIRROR`'s value for address-only views.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    /// As before: they follow every resource.
    Off,
    /// `buffers`.
    On,
    /// `buffers-verify`.
    Verify,
    /// `ranges`: `buffers`, and buffer views follow the pool table over their own range.
    Ranges,
    /// `ranges-verify`.
    RangesVerify,
}

impl Mode {
    /// `buffers` or `buffers-verify`; any other value, `REMIRROR`'s own `0` and on included, leaves them as before.
    pub(super) fn of(value: Option<&str>) -> Mode {
        match value.map(str::trim) {
            Some("buffers") => Mode::On,
            Some("buffers-verify") => Mode::Verify,
            Some("ranges") => Mode::Ranges,
            Some("ranges-verify") => Mode::RangesVerify,
            _ => Mode::Off,
        }
    }

    /// Whether stamps are kept by the rule (not only counted).
    fn keeps(self) -> bool {
        matches!(self, Mode::On | Mode::Ranges)
    }

    /// Whether buffer views follow the pool table over their own range.
    fn ranges(self) -> bool {
        matches!(self, Mode::Ranges | Mode::RangesVerify)
    }

    pub(super) fn now() -> Mode {
        Mode::of(baremetal_core::switches::REMIRROR.var().ok().as_deref())
    }
}

/// What a mirror stamp follows besides its record (and, but for samplers, the pool table).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Follows {
    /// The resource it names, else every resource (the resources epoch): as before.
    Resources,
    /// The buffers, from their epoch when the stamp was made (`at`); under `ranges`, the pool table over the view's
    /// title range `[start, end)`, proven up to generation `proven`.
    Buffers { at: u64, start: u64, end: u64, proven: Cell<u64> },
    /// An already published read-only texture view. Reuse is limited to its own slot.
    Sampled { start: u64, end: u64, proven: Cell<u64>, tables: u8 },
    /// A successful explicit SRV write on a texture trimmed by static policy.
    /// Never copied to the descriptor cache or another slot.
    PolicySlot { tables: u8 },
    /// Only an already published quick buffer in this very slot.
    ObjectSlot { tables: u8 },
    /// `BAREMETAL_MIRROR_KEEP`: a published image. It follows the texture it names (the stamp's `resources`), not the
    /// pool table; last found current at generation `proven` of it (`mirror_keep`).
    Image { tables: u8, proven: Cell<u64> },
    /// Nothing: a sampler.
    Nothing,
}

#[derive(Default)]
struct History {
    from: u64,
    /// None when the change log no longer reached back to this generation.
    ranges: Option<Vec<(usize, usize)>>,
}

/// Interleaved descriptors may have last been checked at different generations. Keep four
/// exact (from, to) histories. Changing the target generation invalidates every slot together.
#[derive(Default)]
pub(super) struct RangeLog {
    to: u64,
    recent: [History; 4],
    used: usize,
    next: usize,
}

impl RangeLog {
    pub(super) fn unchanged(
        &mut self,
        from: u64,
        to: u64,
        view: std::ops::Range<u64>,
        current: impl FnOnce() -> u64,
        read: impl FnOnce() -> Option<Vec<(usize, usize)>>,
    ) -> bool {
        let disjoint = |ranges: &[(usize, usize)]| {
            let first = ranges.partition_point(|&(_, b)| b as u64 <= view.start);
            ranges.get(first).is_none_or(|&(a, _)| a as u64 >= view.end)
        };
        if self.to != to {
            self.to = to;
            self.used = 0;
            self.next = 0;
        }
        let slot = match self.recent[..self.used].iter().position(|h| h.from == from) {
            Some(i) => i,
            None => {
                // On overflow, a complete history from an earlier proof includes every
                // change since this one. Only disjointness proves the answer. An overlap
                // could predate this proof, so still read the exact log in that case.
                // Recheck the published target before extending reuse to a different pair.
                if self.used == self.recent.len() && from < to
                    && let Some(ranges) = self.recent.iter()
                        .filter(|h| h.from < from && h.ranges.is_some())
                        .max_by_key(|h| h.from)
                        .and_then(|h| h.ranges.as_deref())
                    && disjoint(ranges) && current() == to
                {
                    return true;
                }
                let i = self.next;
                self.recent[i] = History { from, ranges: read() };
                self.next = (i + 1) % self.recent.len();
                self.used = (self.used + 1).min(self.recent.len());
                i
            }
        };
        self.recent[slot].ranges.as_deref().is_some_and(disjoint)
    }
}

/// Seconds between the lines.
const SAY_EVERY_S: u64 = 10;
/// Stamps kept (or that `buffers-verify` would have kept) that the resources epoch alone would have mirrored again:
/// buffer and constant views, samplers.
static KEPT: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Bound work on old tickets. On a longer gap just publish the slot again.
/// The range log may otherwise collect and sort thousands of unrelated edits.
const SLOT_HISTORY: u64 = 128;

/// Non-owning proof from when a single pool covered the original image.
/// Even the omitted levels must stay mapped. A remap or lost history ends
/// eligibility until a new allocation, even after a successful fresh write.
pub(super) struct PolicyRange {
    start: u64,
    end: u64,
    proven: Cell<u64>,
}

impl<B: DescriptorBackend> NativeHost<B> {
    pub(in crate::native) fn record_policy_range(&self, key: usize, start: u64, len: u64, at: u64) {
        if self.disjoint_slots && self.buffer_follow == Mode::Ranges && key != 0 && start != 0 && len != 0
            && let Some(end) = start.checked_add(len)
            && self.memory.generation() == at
        {
            self.policy_ranges.borrow_mut().insert(key, PolicyRange { start, end, proven: Cell::new(at) });
        }
    }

    pub(in crate::native) fn forget_policy_range(&self, key: usize) {
        if !self.disjoint_slots { return; }
        let mut ranges = self.policy_ranges.borrow_mut();
        if !ranges.is_empty() { ranges.remove(&key); }
    }

    /// Only a completed, self-described SRV can reuse this slot. A placed
    /// view must name the registered address too. Require an explicit format
    /// and dimension so neither relies on a lookup outside the ticket.
    pub(super) fn follow_policy_image(
        &self, heap: &NativeHeap<B>, stamp: &mut MirrorStamp, view: &crate::descriptor::View, decoded: &Decoded,
    ) {
        use crate::descriptor::View;
        let Decoded::Image { resource, format: Some(_), dim: Some(_), mips: Some((_, n)), .. } = decoded else {
            return;
        };
        if *n == 0 || !matches!(stamp.follows, Follows::Resources) {
            return;
        }
        let ranges = self.policy_ranges.borrow();
        let Some(range) = ranges.get(resource) else { return };
        match view {
            View::Shader(key, Some(_)) if key == resource && !super::super::textures::is_placed_key(*key) => {}
            View::Placed(false, res, d) if res[0] == 3 && d[0] != 0 && d[1] == 4
                && (u64::from(d[10]) | u64::from(d[11]) << 32) == range.start => {}
            _ => return,
        }
        stamp.follows = Follows::PolicySlot { tables: Self::image_tables(heap) };
    }

    pub(in crate::native) fn record_sampled_range(&self, key: usize, start: u64, len: u64) {
        if self.buffer_follow != Mode::Ranges || start == 0 || len == 0 {
            return;
        }
        if let Some(end) = start.checked_add(len) {
            self.sampled_ranges.borrow_mut().insert(key, (start, end));
        }
    }

    /// Only after a successful SRV write. Missing, deferred, cleared or
    /// unregistered views never acquire a range proof.
    pub(super) fn follow_sampled(&self, heap: &NativeHeap<B>, stamp: &mut MirrorStamp, resource: usize) {
        if self.buffer_follow == Mode::Ranges
            && let Some((key, version)) = stamp.resources
            && key == resource && version != 0
            && let Some(&(start, end)) = self.sampled_ranges.borrow().get(&key)
        {
            stamp.follows = Follows::Sampled { start, end, proven: Cell::new(stamp.memory), tables: Self::image_tables(heap) };
        }
    }

    /// Table creation takes raw records, which may have changed independently
    /// of the entries published to Metal. A newer table needs a fresh write.
    pub(super) fn image_tables(heap: &NativeHeap<B>) -> u8 {
        u8::from(heap.addresses.borrow().is_some()) | (u8::from(heap.strides.borrow().is_some()) << 1)
    }

    /// Raw records may have changed when a lazy table was initialized,
    /// including when no pool mapping has changed since the prior write.
    pub(super) fn published_tables_match(heap: &NativeHeap<B>, stamp: &MirrorStamp) -> bool {
        match stamp.follows {
            Follows::ObjectSlot { tables } | Follows::PolicySlot { tables } | Follows::Image { tables, .. } => tables == Self::image_tables(heap),
            _ => true,
        }
    }

    /// Check the existing slot. Cross-slot replay has its own stricter eligibility
    /// check for sampled images when SAMPLED_REPLAY is enabled.
    pub(super) fn slot_current(
        &self, heap: &NativeHeap<B>, index: usize, stamp: &MirrorStamp, memory: u64, epoch: u64,
        ticket_live: impl FnOnce() -> bool,
    ) -> bool {
        if matches!(stamp.follows, Follows::Image { .. }) {
            return self.image_slot_current(heap, index, stamp, memory, epoch, ticket_live);
        }
        if stamp.memory != memory && let Follows::ObjectSlot { tables } = stamp.follows {
            let Some((key, version)) = stamp.resources else { return false };
            let from = stamp.memory;
            if self.buffer_follow != Mode::Ranges || !stamp.quick_buffer
                || version == 0 || self.resource_version(key) != version
                || !matches!(self.resources.borrow().get(&key), Some(Res::Buffer(..)))
                || from > memory || memory - from > SLOT_HISTORY
                || tables != Self::image_tables(heap)
                || heap.pending_mirror.borrow().contains_key(&index)
                || heap.typed_pending.borrow().has_slot_metadata(index)
                || heap.shown(index).is_some() || !ticket_live()
            { return false; }
            let Some(&(addr, len, Some(_))) = heap.title_views.borrow().get(&index) else { return false };
            let Some((start, end)) = Self::alias_range(addr, len) else { return false };
            if !self.range_unchanged(from, memory, start, end) || self.memory.generation() != memory { return false; }
            stamp.epoch.set(epoch);
            return true;
        }
        if stamp.memory != memory && let Follows::PolicySlot { tables } = stamp.follows {
            let Some((key, version)) = stamp.resources else { return false };
            let tracked = self.policy_ranges.borrow();
            let Some(range) = tracked.get(&key) else { return false };
            if self.buffer_follow != Mode::Ranges || version == 0 || self.resource_version(key) != version
                || heap.shown(index) != Some(key) || tables != Self::image_tables(heap)
                || heap.pending_mirror.borrow().contains_key(&index)
                || heap.typed_pending.borrow().has_slot_metadata(index)
                || !matches!(self.resources.borrow().get(&key), Some(Res::Texture(_)))
                || self.depths.borrow().contains_key(&key) || self.twins.borrow().contains_key(&key)
                || self.unordered.borrow().contains(&key) || !ticket_live()
            {
                return false;
            }
            let from = range.proven.get();
            if from > memory { return false; }
            if memory - from > SLOT_HISTORY || from != memory && !self.image_log.borrow_mut().unchanged(
                from, memory, range.start..range.end, || self.memory.generation(),
                || self.memory.image_changes(from, memory),
            ) {
                // Rechecking an overlap or missing history can never prove
                // the original allocation. A race can also give up safely.
                drop(tracked);
                self.forget_policy_range(key);
                return false;
            }
            if self.memory.generation() != memory { return false; }
            range.proven.set(memory);
            stamp.epoch.set(epoch);
            return true;
        }
        if stamp.memory != memory
            && let Follows::Sampled { start, end, proven, tables } = &stamp.follows
        {
            let Some((key, version)) = stamp.resources else { return false };
            if self.buffer_follow != Mode::Ranges || self.resource_version(key) != version
                || heap.shown(index) != Some(key) || *tables != Self::image_tables(heap)
                // A raw record can name a ticket retired by descriptor reclamation.
                || !ticket_live()
            {
                return false;
            }
            let from = proven.get();
            if from != memory && (from > memory || !self.image_log.borrow_mut().unchanged(
                from, memory, *start..*end, || self.memory.generation(),
                || self.memory.image_changes(from, memory),
            )) {
                return false;
            }
            if self.memory.generation() != memory {
                return false;
            }
            proven.set(memory);
            stamp.epoch.set(epoch);
            return true;
        }
        Self::published_tables_match(heap, stamp)
            && self.stamp_current(stamp, memory, epoch)
            && (!self.strict_sampled || !matches!(stamp.follows, Follows::Sampled { .. } | Follows::PolicySlot { .. }) || ticket_live())
    }

    /// What a stamp for `view`, made at the pool table's generation `memory`, follows.
    pub(super) fn follows(&self, view: &crate::descriptor::View, memory: u64) -> Follows {
        use crate::descriptor::View;
        if self.buffer_follow == Mode::Off {
            return Follows::Resources;
        }
        let buffer = |view: &View| {
            // These two decode from their own record: no resource is read.
            match crate::native::descriptors::decode(view, &HashMap::<usize, Res<()>>::new()) {
                Some(crate::native::descriptors::Decoded::Buffer { addr, size }) => self.buffers(addr, u64::from(size), memory),
                _ => Follows::Resources,
            }
        };
        match view {
            View::Constant(..) => buffer(view),
            View::Placed(_, res, _) if res[0] == 1 => buffer(view),
            View::Sampler(..) | View::ConsoleSampler(..) => Follows::Nothing,
            _ => Follows::Resources,
        }
    }

    /// What a quick buffer stamp over `[addr, addr + size)` follows: one naming no buffer object (`key`) is a
    /// constant or memory view.
    pub(super) fn follows_quick(&self, tables: u8, key: Option<usize>, addr: u64, size: u64, memory: u64) -> Follows {
        if self.disjoint_slots && key.is_some() && self.buffer_follow == Mode::Ranges && addr != 0 && size != 0 {
            return Follows::ObjectSlot { tables };
        }
        if self.buffer_follow == Mode::Off || key.is_some() {
            Follows::Resources
        } else {
            self.buffers(addr, size, memory)
        }
    }

    fn buffers(&self, addr: u64, size: u64, memory: u64) -> Follows {
        Follows::Buffers { at: self.buffers_epoch.get(), start: addr, end: addr.saturating_add(size.max(1)), proven: Cell::new(memory) }
    }

    /// Whether no change of the pool table's mappings logged after generation `from` (up to `to`, the generation now)
    /// meets `[start, end)`; false when the log no longer reaches back. The merged changes are kept for the next look
    /// from the same generation.
    fn range_unchanged(&self, from: u64, to: u64, start: u64, end: u64) -> bool {
        self.range_log.borrow_mut().unchanged(
            from, to, start..end, || self.memory.generation(), || self.memory.changed_since(from),
        )
    }

    /// Whether `stamp` is current by what it follows, at the pool table's `memory` and resources `epoch`; `None`: as
    /// before (the resources). Under `buffers-verify` it answers as before and counts what `buffers` would have kept.
    pub(super) fn follows_current(&self, stamp: &MirrorStamp, memory: u64, epoch: u64) -> Option<bool> {
        let mode = self.buffer_follow;
        if mode == Mode::Off || matches!(stamp.follows, Follows::Resources | Follows::Sampled { .. } | Follows::PolicySlot { .. } | Follows::ObjectSlot { .. } | Follows::Image { .. }) {
            return None;
        }
        // These name no single resource: before, the stamp held while the pool table and the resources epoch did.
        let before = stamp.memory == memory && stamp.epoch.get() == epoch;
        let (by_rule, kind) = match &stamp.follows {
            Follows::Buffers { at, start, end, proven } => {
                // A changed buffer already requires a rewrite. Avoid acquiring the pool lock
                // or evicting a useful history when a mapping proof cannot change that.
                let held = (stamp.epoch.get() == epoch || *at == self.buffers_epoch.get())
                    && (stamp.memory == memory || (mode.ranges() && (proven.get() == memory
                        || self.range_unchanged(proven.get(), memory, *start, *end))));
                if held && mode.keeps() {
                    // Proven at this generation: the next look starts from here.
                    proven.set(memory);
                }
                (held, 0)
            }
            _ => (true, 1),
        };
        if by_rule && !before {
            KEPT[kind].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            say(mode);
        }
        Some(if mode.keeps() {
            // Its buffers as they were: the next look takes the quick way while the epoch stays.
            if by_rule {
                stamp.epoch.set(epoch);
            }
            by_rule
        } else {
            before
        })
    }

    /// `key` changed ([`Self::resources_changed`]): if it is or was a buffer, the buffers' epoch moves.
    pub(super) fn note_buffer_kind(&self, key: usize) {
        let buffer = matches!(self.resources.borrow().get(&key), Some(Res::Buffer(..)));
        let mut keys = self.buffer_keys.borrow_mut();
        if buffer {
            keys.insert(key);
        }
        if buffer || keys.remove(&key) {
            self.buffers_epoch.set(self.buffers_epoch.get() + 1);
        }
    }
}

/// Says the counts once every [`SAY_EVERY_S`] seconds.
fn say(mode: Mode) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static LAST: AtomicU64 = AtomicU64::new(0);
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let secs = START.get_or_init(std::time::Instant::now).elapsed().as_secs();
    let last = LAST.load(Relaxed);
    if secs >= last + SAY_EVERY_S && LAST.compare_exchange(last, secs, Relaxed, Relaxed).is_ok() {
        let [buffers, samplers] = KEPT.each_ref().map(|c| c.swap(0, Relaxed));
        tracing::info!(
            buffers,
            samplers,
            "address-only heap entries {} mirrored again by the resources epoch or the pool table alone ({}): buffer and constant views {buffers}, samplers {samplers}",
            if mode.keeps() { "not" } else { "that would not have been" },
            match mode {
                Mode::On => "BAREMETAL_REMIRROR=buffers",
                Mode::Ranges => "BAREMETAL_REMIRROR=ranges",
                Mode::RangesVerify => "BAREMETAL_REMIRROR=ranges-verify; they were",
                _ => "BAREMETAL_REMIRROR=buffers-verify; they were",
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::memory::{PoolInfo, PoolObserver};
    use super::*;
    use crate::descriptor::View;
    use crate::native::host::mirror_tests::Recording;
    use crate::native::host::PrepMode;
    use baremetal_backend::resources::HeapKind;

    const N: usize = 8;
    const POOL_AT: u64 = 0x7000_0000;

    /// A host in `mode` with a resource heap of constant and memory views, a sampler heap, and a pool mapped under the views;
    /// `quick`: buffer views by the quick path, else the general one. The records live in the returned vectors.
    #[allow(clippy::type_complexity)]
    fn host_as(mode: Mode, quick: bool) -> (NativeHost<Recording>, Rc<NativeHeap<Recording>>, Rc<NativeHeap<Recording>>, Vec<u32>, Vec<u32>) {
        let mut h = NativeHost::new(Recording::default());
        h.mirror_keep = PrepMode::Off;
        h.buffer_follow = mode;
        h.fast_buffers = quick;
        let (views, samplers) = (vec![0u32; 8 * N], vec![0u32; 8 * N]);
        let heap = h.heap(HeapKind::Resource, views.as_ptr() as u64, N).unwrap();
        let sampler_heap = h.heap(HeapKind::Sampler, samplers.as_ptr() as u64, N).unwrap();
        h.memory.mapped(POOL_AT as usize, 1 << 16, &PoolInfo { id: 1, base: 0x3000_0000, len: 1 << 16, memory_entry: None }, 0);
        // Constant views, and in every other entry a view of memory as a raw buffer (as mirror_tests' `placed`).
        let placed = |address: u64| {
            let mut res = [0; 14];
            res[0] = 1;
            let mut d = [0; 16];
            (d[1], d[6], d[8], d[10], d[11]) = (1, 8, 1, address as u32, (address >> 32) as u32);
            View::Placed(false, res, d)
        };
        for i in 0..N {
            let at = POOL_AT + (i * 256) as u64;
            let view = if i % 2 == 0 { View::Constant(at, 256) } else { placed(at) };
            crate::descriptor::record(heap.start + (i * 32) as u64, view);
            crate::descriptor::record(sampler_heap.start + (i * 32) as u64, View::Sampler([i as u32; 13]));
        }
        (h, heap, sampler_heap, views, samplers)
    }

    #[allow(clippy::type_complexity)]
    fn host(mode: Mode) -> (NativeHost<Recording>, Rc<NativeHeap<Recording>>, Rc<NativeHeap<Recording>>, Vec<u32>, Vec<u32>) {
        host_as(mode, true)
    }

    /// Mirrors every entry of both heaps: the backend writes it took.
    fn mirror_all(h: &NativeHost<Recording>, heap: &NativeHeap<Recording>, samplers: &NativeHeap<Recording>) -> u64 {
        let before = h.backend.writes.get();
        for i in 0..N {
            h.mirror(heap.start + (i * 32) as u64).unwrap();
            h.mirror(samplers.start + (i * 32) as u64).unwrap();
        }
        h.backend.writes.get() - before
    }

    #[test]
    fn range_history_reuses_exact_pairs_and_preserves_missing_history() {
        let mut log = RangeLog::default();
        let mut reads = 0;
        for _ in 0..16 {
            for from in 0..4 {
                let expected = (from != 0).then(|| vec![(from as usize, 8)]);
                let clean = log.unchanged(from, 9, 8..9, || 9, || { reads += 1; expected.clone() });
                assert_eq!(clean, from != 0);
                assert_eq!(log.recent[from as usize].ranges, expected);
            }
        }
        assert_eq!(reads, 4);
        // Evict the oldest entry, then require a fresh read for that pair.
        assert!(log.unchanged(4, 9, 4..5, || 9, || Some(vec![])));
        assert!(!log.unchanged(0, 9, 4..5, || 9, || { reads += 1; None }));
        assert_eq!(reads, 5);
        // A later target may have lost even the history available at the previous look.
        assert!(!log.unchanged(3, 10, 8..9, || 10, || None));
        assert!(!log.unchanged(2, 10, 8..9, || 10, || Some(vec![(2, 10)])));
    }

    #[test]
    fn earlier_history_proves_disjoint_views_without_evicting_exact_pairs() {
        let mut log = RangeLog::default();
        let mut reads = 0;
        let mut checks = 0;
        for i in 0..4096 {
            let from = i % 8;
            let view = if i % 2 == 0 { 8..12 } else { 16..20 };
            assert!(log.unchanged(from, 9, view, || { checks += 1; 9 }, || {
                reads += 1;
                Some(vec![(12, 16)])
            }));
        }
        assert_eq!(reads, 4);
        assert_eq!(checks, 2048);
        assert_eq!(log.recent.each_ref().map(|h| h.from), [0, 1, 2, 3]);
    }

    #[test]
    fn earlier_history_requires_complete_coverage_and_a_current_target() {
        let mut log = RangeLog::default();
        // The older history is missing. Three complete, newer histories cannot
        // rule out the change at generation 3.
        for from in [0, 3, 4, 5] {
            let _ = log.unchanged(from, 9, 8..12, || 9, || (from != 0).then(Vec::new));
        }
        assert!(!log.unchanged(2, 9, 8..12, || 9, || Some(vec![(10, 12)])));
        // An earlier overlap need not be in the requested interval.
        assert!(log.unchanged(1, 10, 10..12, || 10, || Some(vec![(12, 14)])));
        for from in 2..5 {
            assert!(!log.unchanged(from, 10, 12..13, || 10, || Some(vec![(12, 14)])));
        }
        assert!(log.unchanged(6, 10, 12..13, || 10, || Some(vec![])));
        // A new publication since the caller sampled the target requires an exact read.
        assert!(!log.unchanged(7, 10, 8..12, || 11, || Some(vec![(9, 10)])));
        // The target changes and the log no longer reaches the old proof.
        assert!(!log.unchanged(8, 11, 8..12, || 11, || None));
    }

    #[test]
    fn interleaved_generations_rewrite_only_views_over_a_remap() {
        for quick in [false, true] {
            let (h, heap, samplers, _views, _samplers) = host_as(Mode::Ranges, quick);
            mirror_all(&h, &heap, &samplers);
            let before = h.backend.writes.get();
            // Each neighboring slot has its last proof at a different generation.
            for j in 0..4 {
                h.memory.unmapped(0x7800_0000 + j * 4096, 4096);
                for i in (j..N).step_by(4) {
                    h.mirror(heap.start + (i * 32) as u64).unwrap();
                }
            }
            assert_eq!(h.backend.writes.get(), before);
            let replacement = PoolInfo { id: 2, base: 0x3100_0000, len: 1 << 16, memory_entry: None };
            // Exactly slots 2 and 3. Slots 1 and 4 only touch the changed range.
            h.memory.mapped(POOL_AT as usize + 512, 512, &replacement, 0);
            assert_eq!(mirror_all(&h, &heap, &samplers), 2);
            for i in 0..N {
                let expected = if (2..4).contains(&i) { replacement.base + (i - 2) * 256 } else { 0x3000_0000 + i * 256 };
                assert_eq!(heap.heap.borrow()[&i].0, expected, "slot {i}, quick {quick}");
            }
            assert_eq!(mirror_all(&h, &heap, &samplers), 0);
        }
    }

    /// Real table scans over unchanged views previously proven at one or several generations.
    /// Restore those proofs before each sample. Only disjoint addresses change in this workload.
    #[test]
    #[ignore = "CPU benchmark: run --release --ignored --nocapture"]
    fn mixed_generation_remirror_benchmark() {
        const COUNT: usize = 4096;
        let mut h = NativeHost::new(Recording::default());
        h.mirror_keep = PrepMode::Off;
        h.buffer_follow = Mode::Ranges;
        let mut records = vec![0u32; 8 * COUNT];
        let heap = h.heap(HeapKind::Resource, records.as_mut_ptr() as u64, COUNT).unwrap();
        let pool = PoolInfo { id: 1, base: 0x3000_0000, len: 256 * COUNT, memory_entry: None };
        h.memory.mapped(POOL_AT as usize, pool.len, &pool, 0);
        for i in 0..COUNT {
            let at = POOL_AT + (i * 256) as u64;
            crate::descriptor::record(heap.start + (i * 32) as u64, View::Constant(at, 256));
        }
        let scan = || {
            let _scope = h.clean_tables.begin(true);
            for at in (0..COUNT).step_by(16) {
                h.remirror_tables(&[Some(Root::Table(heap.clone(), at))], None);
            }
        };
        scan();
        let writes = h.backend.writes.get();
        assert_eq!(writes, COUNT as u64);
        for changes in [8usize, 128] {
            let first = h.memory.generation();
            for i in 0..changes {
                h.memory.unmapped(0x7800_0000 + (i * 37 % changes) * 8192, 4096);
            }
            for generations in [1, 2, 4, 8] {
                let mut times = [0u128; 15];
                for elapsed in &mut times {
                    let stamps = heap.mirrored.borrow();
                    for i in 0..COUNT {
                        let Follows::Buffers { proven, .. } = &stamps[&i].follows else { panic!("expected a buffer") };
                        proven.set(first + (i % generations) as u64);
                    }
                    drop(stamps);
                    let before = std::time::Instant::now();
                    scan();
                    *elapsed = before.elapsed().as_nanos();
                    assert_eq!(h.backend.writes.get(), writes);
                }
                times.sort_unstable();
                println!("{COUNT} views, {changes} changes, {generations} generations: median {} us", times[7] / 1000);
            }
        }
    }

    /// Under `buffers`, a texture made, shrunk or let go mirrors no buffer or constant view and no sampler again, and a
    /// mapping change no sampler; a buffer made or let go mirrors the views again, as before. The heaps end the same
    /// as a host that follows every resource. By the quick buffer path and the general one.
    #[test]
    fn buffer_views_follow_the_buffers_and_samplers_their_record() {
        for quick in [true, false] {
            follow_the_buffers(quick);
        }
    }

    fn follow_the_buffers(quick: bool) {
        let hosts: Vec<_> = [Mode::Off, Mode::On].into_iter().map(|mode| host_as(mode, quick)).collect();
        let writes = |step: &dyn Fn(&NativeHost<Recording>)| -> Vec<u64> {
            hosts.iter().map(|(h, heap, samplers, ..)| {
                step(h);
                mirror_all(h, heap, samplers)
            }).collect()
        };
        assert!(writes(&|_| {}).iter().all(|&w| w > 0), "mirrored first");
        // a texture made, shrunk, let go
        let texture = |h: &NativeHost<Recording>| {
            let t = h.texture(&TextureDesc::d2(Format::Rgba8Unorm, 8, 8)).unwrap();
            h.register_texture(0xbeef, &t);
        };
        let w = writes(&texture);
        assert!(w[0] > 0 && w[1] == 0, "a texture made: {w:?}");
        let w = writes(&|h| h.set_dropped_levels(0xbeef, 1, 4));
        assert!(w[0] > 0 && w[1] == 0, "a texture shrunk: {w:?}");
        let w = writes(&|h| h.forget_resource(0xbeef));
        assert!(w[0] > 0 && w[1] == 0, "a texture let go: {w:?}");
        // a mapping change: the views follow it, the samplers don't
        let pool = PoolInfo { id: 2, base: 0x3100_0000, len: 1 << 16, memory_entry: None };
        let w = writes(&|h| h.memory.mapped(0x7800_0000, 1 << 16, &pool, 0));
        assert!(w[1] > 0 && w[1] < w[0], "a mapping change: the samplers stay: {w:?}");
        // a buffer made, then let go: both mirror the views again
        let w = writes(&|h| h.register_buffer(0xb0f, POOL_AT, 4096));
        assert!(w[0] > 0 && w[1] > 0, "a buffer made: {w:?}");
        let w = writes(&|h| h.forget_resource(0xb0f));
        assert!(w[0] > 0 && w[1] > 0, "a buffer let go: {w:?}");
        // the heaps end as one another
        let entries = |heap: &NativeHeap<Recording>| (0..N).map(|i| heap.heap.borrow().get(&i).copied()).collect::<Vec<_>>();
        assert_eq!(entries(&hosts[0].1), entries(&hosts[1].1), "the views (quick {quick})");
        assert_eq!(entries(&hosts[0].2), entries(&hosts[1].2), "the samplers (quick {quick})");
    }

    /// Under `ranges`, a mapping changed outside every view's title range mirrors none again, one changed inside a
    /// view's range mirrors that view (and no sampler), and a texture none; the heaps end as a host's that follows
    /// every resource and the whole pool table. By the quick buffer path and the general one.
    #[test]
    fn under_ranges_views_follow_their_own_range() {
        for quick in [true, false] {
            let hosts: Vec<_> = [Mode::Off, Mode::Ranges].into_iter().map(|mode| host_as(mode, quick)).collect();
            let writes = |step: &dyn Fn(&NativeHost<Recording>)| -> Vec<u64> {
                hosts.iter().map(|(h, heap, samplers, ..)| {
                    step(h);
                    mirror_all(h, heap, samplers)
                }).collect()
            };
            writes(&|_| {});
            let other = PoolInfo { id: 2, base: 0x3100_0000, len: 1 << 16, memory_entry: None };
            let w = writes(&|h| h.memory.mapped(0x7800_0000, 1 << 16, &other, 0));
            assert!(w[0] > 0 && w[1] == 0, "outside every view (quick {quick}): {w:?}");
            let w = writes(&|h| h.memory.unmapped(0x7800_0000, 1 << 16));
            assert!(w[0] > 0 && w[1] == 0, "taken away outside (quick {quick}): {w:?}");
            // kept stamps are proven at the generation now
            let (h, heap, ..) = &hosts[1];
            let proven = |i: usize| match &heap.mirrored.borrow()[&i].follows {
                Follows::Buffers { proven, .. } => proven.get(),
                other => panic!("{other:?}"),
            };
            assert!((0..N).all(|i| proven(i) == h.memory.generation()), "proven now (quick {quick})");
            // inside entry 1's range (it ends where entry 2's starts): that view only
            let w = writes(&|h| h.memory.mapped(POOL_AT as usize + 256, 256, &other, 0));
            assert!(w[1] > 0 && w[1] < w[0], "inside one view (quick {quick}): {w:?}");
            let anew: Vec<usize> = (0..N).filter(|i| heap.mirrored.borrow()[i].memory == h.memory.generation()).collect();
            assert_eq!(anew, vec![1], "only entry 1 mirrored again (quick {quick})");
            let w = writes(&|h| {
                let t = h.texture(&TextureDesc::d2(Format::Rgba8Unorm, 8, 8)).unwrap();
                h.register_texture(0xbeef, &t);
            });
            assert!(w[0] > 0 && w[1] == 0, "a texture (quick {quick}): {w:?}");
            let entries = |heap: &NativeHeap<Recording>| (0..N).map(|i| heap.heap.borrow().get(&i).copied()).collect::<Vec<_>>();
            assert_eq!(entries(&hosts[0].1), entries(&hosts[1].1), "the views (quick {quick})");
            assert_eq!(entries(&hosts[0].2), entries(&hosts[1].2), "the samplers (quick {quick})");
        }
    }

    /// `ranges-verify` mirrors again as before after a mapping changed elsewhere, and counts what `ranges` would
    /// have kept.
    #[test]
    fn ranges_verify_mirrors_as_before_and_counts() {
        use std::sync::atomic::Ordering::Relaxed;
        let (off, verify) = (host(Mode::Off), host(Mode::RangesVerify));
        let kept = || KEPT[0].load(Relaxed) + KEPT[1].load(Relaxed);
        for (h, heap, samplers, ..) in [&off, &verify] {
            mirror_all(h, heap, samplers);
        }
        let before = kept();
        let other = PoolInfo { id: 2, base: 0x3100_0000, len: 1 << 16, memory_entry: None };
        let w: Vec<u64> = [&off, &verify].into_iter().map(|(h, heap, samplers, ..)| {
            h.memory.mapped(0x7800_0000, 1 << 16, &other, 0);
            mirror_all(h, heap, samplers)
        }).collect();
        assert_eq!(w[0], w[1], "as before");
        assert!(kept() >= before + 2 * N as u64, "counted: {}", kept() - before);
    }

    /// `buffers-verify` mirrors again as before, and counts what `buffers` would have kept.
    #[test]
    fn verify_mirrors_as_before_and_counts() {
        use std::sync::atomic::Ordering::Relaxed;
        let (off, verify) = (host(Mode::Off), host(Mode::Verify));
        let kept = || KEPT[0].load(Relaxed) + KEPT[1].load(Relaxed);
        for (h, heap, samplers, ..) in [&off, &verify] {
            mirror_all(h, heap, samplers);
        }
        let before = kept();
        let w: Vec<u64> = [&off, &verify].into_iter().map(|(h, heap, samplers, ..)| {
            let t = h.texture(&TextureDesc::d2(Format::Rgba8Unorm, 8, 8)).unwrap();
            h.register_texture(0xbeef, &t);
            mirror_all(h, heap, samplers)
        }).collect();
        assert_eq!(w[0], w[1], "as before");
        assert!(kept() >= before + 2 * N as u64, "counted: {}", kept() - before);
    }

    /// A key that is or was a buffer moves the buffers' epoch; a texture's doesn't.
    #[test]
    fn the_buffers_epoch_moves_with_buffers_only() {
        let (h, ..) = host(Mode::On);
        let at = |h: &NativeHost<Recording>| h.buffers_epoch.get();
        let start = at(&h);
        h.register_buffer(1, POOL_AT, 64);
        assert_eq!(at(&h), start + 1, "made");
        h.register_buffer(1, POOL_AT, 128);
        assert_eq!(at(&h), start + 2, "made again");
        let t = h.texture(&TextureDesc::d2(Format::Rgba8Unorm, 8, 8)).unwrap();
        h.register_texture(2, &t);
        h.forget_resource(2);
        assert_eq!(at(&h), start + 2, "a texture's");
        h.register_texture(1, &t);
        assert_eq!(at(&h), start + 3, "a buffer's key made a texture");
        h.forget_resource(1);
        assert_eq!(at(&h), start + 3, "now a texture's");
    }

    #[test]
    fn the_switch_names_buffers_and_buffers_verify_only() {
        assert_eq!(Mode::of(Some("buffers")), Mode::On);
        assert_eq!(Mode::of(Some(" buffers-verify ")), Mode::Verify);
        assert_eq!(Mode::of(Some("ranges")), Mode::Ranges);
        assert_eq!(Mode::of(Some("ranges-verify")), Mode::RangesVerify);
        for other in [None, Some(""), Some("0"), Some("1"), Some("on"), Some("buffer")] {
            assert_eq!(Mode::of(other), Mode::Off, "{other:?}");
        }
    }

    fn write_images(h: &NativeHost<Recording>, heap: &NativeHeap<Recording>, ordered: bool) -> u64 {
        let before = h.backend.writes.get();
        for i in 0..heap.count {
            let at = heap.start + i as u64 * 32;
            let wanted = record_at(at);
            assert!(h.mirror_expected(at, ordered.then_some(wanted)).unwrap());
        }
        h.backend.writes.get() - before
    }

    #[test]
    fn ordered_writes_reuse_only_live_unchanged_sampled_images() {
        let (h, heap, mut records, pool) = sampled(Mode::Ranges, 4, true);
        assert_eq!(write_images(&h, &heap, true), 4);
        h.memory.unmapped(POOL_AT as usize + pool.len, 1);
        assert_eq!(write_images(&h, &heap, true), 0);
        h.memory.unmapped(POOL_AT as usize + 65535, 2);
        assert_eq!(write_images(&h, &heap, true), 2);
        h.memory.unmapped(1, 1);
        assert_eq!(write_images(&h, &heap, false), 4, "ordinary mirrors remain conservative");
        let before = record_at(heap.start);
        records.copy_within(8..16, 0);
        assert!(!h.mirror_expected(heap.start, Some(before)).unwrap(), "superseded write");
        h.memory.unmapped(1, 1);
        assert_eq!(write_images(&h, &heap, true), 1);
        assert_eq!(heap.heap.borrow()[&0], (201, u32::MAX));
        let _addresses = h.view_addresses(&heap).unwrap();
        h.memory.unmapped(1, 1);
        assert_eq!(write_images(&h, &heap, true), 4, "new side table");
        h.register_texture(0x41000 + 128, &Rc::new(701));
        h.memory.unmapped(1, 1);
        assert_eq!(write_images(&h, &heap, true), 2, "replacement in two slots");
        assert_eq!(heap.heap.borrow()[&0], (701, u32::MAX));
        assert_eq!(heap.heap.borrow()[&1], (701, u32::MAX));
        for _ in 0..17_000 { h.memory.unmapped(1, 1); }
        assert_eq!(write_images(&h, &heap, true), 4, "expired change history");
    }

    #[test]
    #[ignore = "isolated ordered write CPU comparison"]
    fn ordered_image_write_benchmark() {
        const N: usize = 4096;
        for edits in [0, 1, 128, N] {
            let cases = [false, true].map(|_| {
                let setup = sampled(Mode::Ranges, N, true);
                assert_eq!(write_images(&setup.0, &setup.1, true), N as u64);
                setup
            });
            let mut ns = [Vec::new(), Vec::new()];
            for round in 0..22 {
                for c in [round % 2, 1 - round % 2] {
                    let (h, heap, _, pool) = &cases[c];
                    for i in 0..edits {
                        let off = ((i * 193 + 17 * round) % N) << 16;
                        h.memory.mapped(POOL_AT as usize + off, 65536, pool, off);
                    }
                    let start = std::time::Instant::now();
                    let count = write_images(h, heap, c != 0);
                    let elapsed = start.elapsed().as_nanos();
                    if round > 0 { ns[c].push(elapsed); }
                    assert_eq!(count, if edits == 0 { 0 } else if c == 0 { N as u64 } else { edits as u64 });
                    let actual = heap.heap.borrow();
                    for i in 0..N { assert_eq!(actual[&i], (200 + i, u32::MAX)); }
                }
            }
            for v in &mut ns { v.sort_unstable(); }
            println!("writes={N} edits={edits} conservative_ns={} ordered_ns={}", ns[0][10], ns[1][10]);
        }
    }

    fn sampled(mode: Mode, n: usize, tracked: bool) -> (NativeHost<Recording>, Rc<NativeHeap<Recording>>, Vec<u32>, PoolInfo) {
        let mut h = NativeHost::new(Recording::default());
        h.mirror_keep = PrepMode::Off;
        h.buffer_follow = mode;
        h.dense_entries = true;
        h.fast_buffers = true;
        let mut records = vec![0u32; 8 * n];
        let heap = h.heap(HeapKind::Resource, records.as_mut_ptr() as u64, n).unwrap();
        let pool = PoolInfo { id: 1, base: 0x3000_0000, len: n << 16, memory_entry: None };
        h.memory.mapped(POOL_AT as usize, pool.len, &pool, 0);
        for i in 0..n {
            let key = 0x41000 + 128 * i;
            h.register_texture(key, &Rc::new(200 + i));
            if tracked {
                h.record_sampled_range(key, POOL_AT + ((i as u64) << 16), 65536);
            }
            crate::descriptor::create_srv(std::ptr::null_mut(), key as _, std::ptr::null(), heap.start + 32 * i as u64);
        }
        (h, heap, records, pool)
    }

    fn scan_images(h: &NativeHost<Recording>, heap: &Rc<NativeHeap<Recording>>) -> u64 {
        let writes = h.backend.writes.get();
        for i in (0..heap.count).step_by(16) {
            h.remirror_tables(&[Some(Root::Table(heap.clone(), i))], None);
        }
        h.backend.writes.get() - writes
    }

    #[test]
    fn image_stamp_requires_unchanged_mapping_and_resource() {
        let (h, heap, _records, pool) = sampled(Mode::Ranges, 4, true);
        assert_eq!(scan_images(&h, &heap), 4);
        h.memory.unmapped(POOL_AT as usize - 16, 16);
        h.memory.unmapped(POOL_AT as usize + pool.len, 1);
        h.register_texture(99, &Rc::new(999));
        assert_eq!(scan_images(&h, &heap), 0, "adjacent edits and unrelated resource");
        h.memory.unmapped(POOL_AT as usize + 65535, 2);
        assert_eq!(scan_images(&h, &heap), 2, "one byte in each image");
        h.memory.mapped(POOL_AT as usize, pool.len, &pool, 0);
        assert_eq!(scan_images(&h, &heap), 4, "mapping replacement");
        let key = 0x41000;
        h.register_texture(key, &Rc::new(302));
        h.memory.unmapped(1, 1);
        assert_eq!(scan_images(&h, &heap), 1);
        assert_eq!(heap.heap.borrow()[&0], (302, u32::MAX));
        h.memory.unmapped(1, 1);
        assert_eq!(scan_images(&h, &heap), 1, "replacement did not inherit the range");
        h.release_resource(key);
        h.memory.unmapped(1, 1);
        scan_images(&h, &heap);
        assert_eq!(heap.heap.borrow()[&0], (0, 0));
    }

    #[test]
    fn image_stamp_rejects_unknown_history_and_reused_pool() {
        let (h, heap, _records, pool) = sampled(Mode::Ranges, 2, true);
        assert_eq!(scan_images(&h, &heap), 2);
        let before = h.memory.generation();
        for _ in 0..17_000 { h.memory.unmapped(1, 1); }
        assert!(h.memory.changed_since(before).is_none());
        assert_eq!(scan_images(&h, &heap), 2);
        h.memory.pool_created(&PoolInfo { base: 0x6000_0000, ..pool });
        assert_eq!(scan_images(&h, &heap), 2);
        h.memory.unmapped(1, 0);
        assert_eq!(scan_images(&h, &heap), 2);
        h.set_dropped_levels(0x41000, 1, 1);
        h.memory.unmapped(1, 1);
        assert_eq!(scan_images(&h, &heap), 1);
    }

    #[test]
    fn a_new_side_table_may_have_seen_different_record_bytes() {
        let (h, heap, mut records, _) = sampled(Mode::Ranges, 1, true);
        assert_eq!(scan_images(&h, &heap), 1);
        let original = records.clone();
        crate::descriptor::record(heap.start, View::Constant(POOL_AT, 64));
        let addresses = h.view_addresses(&heap).unwrap();
        let zero = [0u32; 8];
        assert!(!addresses.words_equal(&zero));
        records.copy_from_slice(&original);
        h.memory.unmapped(1, 1);
        assert_eq!(scan_images(&h, &heap), 1);
        assert!(addresses.words_equal(&zero));
        h.memory.unmapped(1, 1);
        assert_eq!(scan_images(&h, &heap), 0);
        let _ = h.view_strides(&heap).unwrap();
        h.memory.unmapped(1, 1);
        assert_eq!(scan_images(&h, &heap), 1);
        h.memory.unmapped(1, 1);
        let stamps = heap.mirrored.borrow();
        let s = stamps.get(&0).unwrap();
        assert!(!h.slot_current(&heap, 0, s, h.memory.generation(), h.resources_epoch.get(), || false));
        assert!(h.slot_current(&heap, 0, s, h.memory.generation(), h.resources_epoch.get(), || true));
    }

    #[test]
    fn replay_in_another_heap_tracks_that_heaps_side_tables() {
        let (h, heap, records, _) = sampled(Mode::Ranges, 1, true);
        let _ = h.view_addresses(&heap).unwrap();
        assert_eq!(scan_images(&h, &heap), 1);
        let mut copy = records.clone();
        let target = h.heap(HeapKind::Resource, copy.as_mut_ptr() as u64, 1).unwrap();
        scan_images(&h, &target);
        assert_eq!(target.heap.borrow()[&0], (200, u32::MAX));
        assert!(matches!(
            target.mirrored.borrow().get(&0).unwrap().follows,
            Follows::Sampled { tables: 0, .. }
        ));
        crate::descriptor::record(target.start, View::Constant(POOL_AT, 64));
        let addr = h.view_addresses(&target).unwrap();
        assert!(!addr.words_equal(&[0; 8]));
        copy.copy_from_slice(&records);
        h.memory.unmapped(1, 1);
        assert_eq!(scan_images(&h, &target), 1);
        assert!(addr.words_equal(&[0; 8]));
        assert_eq!(scan_images(&h, &heap), 0);
    }

    #[test]
    fn sampled_placed_view_cannot_survive_cover_or_eviction() {
        for covered in [true, false] {
            let (h, heap, _records, _) = sampled(Mode::Ranges, 1, false);
            let mut res = [0u32; 14];
            res[0] = 3;
            let mut view = [0u32; 16];
            (view[0], view[1], view[5], view[10]) = (28, 4, 1, POOL_AT as u32);
            let key = crate::native::textures::placed_key(POOL_AT, &res);
            h.register_texture(key, &Rc::new(250));
            h.record_sampled_range(key, POOL_AT, 65536);
            crate::descriptor::create_placed_srv(std::ptr::null_mut(), &res, &view, heap.start);
            assert_eq!(scan_images(&h, &heap), 1);
            h.memory.unmapped(1, 1);
            assert_eq!(scan_images(&h, &heap), 0);
            if covered { h.cover_texture(key); } else { h.evict_texture(key); }
            h.memory.unmapped(1, 1);
            scan_images(&h, &heap);
            assert!(!h.sampled_ranges.borrow().contains_key(&key));
            assert_eq!(heap.heap.borrow()[&0], (0, 0));
        }
    }

    #[test]
    fn inactive_or_unknown_images_keep_the_full_check() {
        for (mode, tracked) in [(Mode::Off, true), (Mode::RangesVerify, true), (Mode::Ranges, false)] {
            let (h, heap, _records, _) = sampled(mode, 3, tracked);
            h.record_sampled_range(0x41000, 0, 50);
            h.record_sampled_range(0x41080, 4, 0);
            h.record_sampled_range(0x41100, u64::MAX, 1);
            assert_eq!(scan_images(&h, &heap), 3);
            h.memory.unmapped(1, 1);
            assert_eq!(scan_images(&h, &heap), 3);
        }
    }

    #[test]
    #[ignore = "CPU benchmark: run alone in release mode"]
    fn sampled_image_benchmark() {
        use std::time::Instant;
        const COUNT: usize = 4096;
        for edits in [0, 1, 128, COUNT] {
            let prepare = |tracked| {
                let fixture = sampled(Mode::Ranges, COUNT, tracked);
                assert_eq!(scan_images(&fixture.0, &fixture.1), COUNT as u64);
                fixture
            };
            let cases = [prepare(false), prepare(true)];
            let mut times = [Vec::new(), Vec::new()];
            for round in 0..22 {
                for c in [round % 2, 1 - round % 2] {
                    let (h, heap, _, pool) = &cases[c];
                    for i in 0..edits {
                        let off = ((i * 193 + 17 * round) % COUNT) << 16;
                        h.memory.mapped(POOL_AT as usize + off, 65536, pool, off);
                    }
                    let start = Instant::now();
                    let writes = scan_images(h, heap);
                    let elapsed = start.elapsed();
                    assert_eq!(writes, if edits == 0 { 0 } else if c == 0 { COUNT as u64 } else { edits as u64 });
                    if round > 0 { times[c].push(elapsed.as_nanos()); }
                    let values = heap.heap.borrow();
                    for i in 0..COUNT { assert_eq!(values[&i], (200 + i, u32::MAX)); }
                }
            }
            for values in &mut times { values.sort_unstable(); }
            println!("images={COUNT} edits={edits} full_ns={} ranges_ns={}", times[0][10], times[1][10]);
        }
    }
}
