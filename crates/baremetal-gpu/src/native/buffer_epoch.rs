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
}

impl Mode {
    /// `buffers` or `buffers-verify`; any other value, `REMIRROR`'s own `0` and on included, leaves them as before.
    pub(super) fn of(value: Option<&str>) -> Mode {
        match value.map(str::trim) {
            Some("buffers") => Mode::On,
            Some("buffers-verify") => Mode::Verify,
            _ => Mode::Off,
        }
    }

    pub(super) fn now() -> Mode {
        Mode::of(baremetal_core::switches::REMIRROR.var().ok().as_deref())
    }
}

/// What a mirror stamp follows besides its record (and, but for samplers, the pool table).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Follows {
    /// The resource it names, else every resource (the resources epoch): as before.
    Resources,
    /// The buffers, from their epoch when the stamp was made.
    Buffers(u64),
    /// Nothing: a sampler.
    Nothing,
}

/// Seconds between the lines.
const SAY_EVERY_S: u64 = 10;
/// Stamps kept (or that `buffers-verify` would have kept) that the resources epoch alone would have mirrored again:
/// buffer and constant views, samplers.
static KEPT: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

impl<B: DescriptorBackend> NativeHost<B> {
    /// What a stamp for `view` follows.
    pub(super) fn follows(&self, view: &crate::descriptor::View) -> Follows {
        use crate::descriptor::View;
        if self.buffer_follow == Mode::Off {
            return Follows::Resources;
        }
        match view {
            View::Constant(..) => Follows::Buffers(self.buffers_epoch.get()),
            View::Placed(_, res, _) if res[0] == 1 => Follows::Buffers(self.buffers_epoch.get()),
            View::Sampler(..) | View::ConsoleSampler(..) => Follows::Nothing,
            _ => Follows::Resources,
        }
    }

    /// What a quick buffer stamp follows: one naming no buffer object (`key`) is a constant or memory view.
    pub(super) fn follows_quick(&self, key: Option<usize>) -> Follows {
        if self.buffer_follow == Mode::Off || key.is_some() {
            Follows::Resources
        } else {
            Follows::Buffers(self.buffers_epoch.get())
        }
    }

    /// Whether `stamp` is current by what it follows, at the pool table's `memory` and resources `epoch`; `None`: as
    /// before (the resources). Under `buffers-verify` it answers as before and counts what `buffers` would have kept.
    pub(super) fn follows_current(&self, stamp: &MirrorStamp, memory: u64, epoch: u64) -> Option<bool> {
        let (mode, follows) = (self.buffer_follow, stamp.follows);
        if mode == Mode::Off || follows == Follows::Resources {
            return None;
        }
        // These name no single resource: before, the stamp held while the pool table and the resources epoch did.
        let before = stamp.memory == memory && stamp.epoch.get() == epoch;
        let (by_rule, kind) = match follows {
            Follows::Buffers(at) => (stamp.memory == memory && (stamp.epoch.get() == epoch || at == self.buffers_epoch.get()), 0),
            _ => (true, 1),
        };
        if by_rule && !before {
            KEPT[kind].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            say(mode);
        }
        Some(if mode == Mode::On {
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
            "address-only heap entries {} mirrored again by the resources epoch alone ({}): buffer and constant views {buffers}, samplers {samplers}",
            if mode == Mode::On { "not" } else { "that would not have been" },
            if mode == Mode::On { "BAREMETAL_REMIRROR=buffers" } else { "BAREMETAL_REMIRROR=buffers-verify; they were" },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::memory::{PoolInfo, PoolObserver};
    use super::*;
    use crate::descriptor::View;
    use crate::native::host::mirror_tests::Recording;
    use baremetal_backend::resources::HeapKind;

    const N: usize = 8;
    const POOL_AT: u64 = 0x7000_0000;

    /// A host in `mode` with a resource heap of constant and memory views, a sampler heap, and a pool mapped under the views;
    /// `quick`: buffer views by the quick path, else the general one. The records live in the returned vectors.
    #[allow(clippy::type_complexity)]
    fn host_as(mode: Mode, quick: bool) -> (NativeHost<Recording>, Rc<NativeHeap<Recording>>, Rc<NativeHeap<Recording>>, Vec<u32>, Vec<u32>) {
        let mut h = NativeHost::new(Recording::default());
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
        for other in [None, Some(""), Some("0"), Some("1"), Some("on"), Some("buffer")] {
            assert_eq!(Mode::of(other), Mode::Off, "{other:?}");
        }
    }
}
