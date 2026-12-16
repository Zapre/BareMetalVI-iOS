//! `BAREMETAL_POOL_TRACE`: what the host's mirrors and its own writes into title memory give the
//! pool trace (`pool_trace_sink`): a heap entry's view over pool memory (`View`) and a write the host
//! makes on the title's behalf (`Write`), each with the pool range under its title address now. A
//! replay follows the title's mappings (`Map`, `Unmap`) and finds a write or a writable view whose
//! title address no longer maps to the pages it goes to: a store into memory the title reused.

use super::*;
use crate::native::pool_trace::WriteSource;
use crate::native::pool_trace_rec::ViewBuffer;

impl<B: DescriptorBackend> NativeHost<B> {
    /// Entry `index` of `heap` now shows a view of title memory `[addr, +len)` over `buffer`; `again`:
    /// it showed one before.
    pub(super) fn trace_view(&self, heap: &NativeHeap<B>, index: usize, addr: u64, len: u64, again: bool, buffer: ViewBuffer) {
        if !crate::native::pool_trace_sink::on() {
            return;
        }
        let Some(at) = self.title_pool_at(addr) else { return };
        let writable = crate::native::stale_views::storable_or_unknown(heap.start, heap.kind, index);
        let entry = heap.start + index as u64 * Self::step(heap.kind);
        crate::native::pool_trace_sink::view(entry, addr, at, len, writable, again, buffer);
    }

    /// The buffer key a view over `buffer` goes by in the trace.
    pub(super) fn traced_buffer(buffer: &B::Buffer) -> ViewBuffer {
        ViewBuffer::Key(crate::native::pool_trace_sink::key_of(buffer))
    }

    /// The trace's buffer for entry `index` of `heap` as its last view written, for a mirror kept to
    /// be used again (its descriptor does not say).
    pub(super) fn traced_entry_buffer(&self, heap: &NativeHeap<B>, index: usize) -> Option<u64> {
        crate::native::pool_trace_sink::entry_buffer(heap.start + index as u64 * Self::step(heap.kind))
    }

    /// Entry `index` of `heap` now shows title memory `[addr, +len)` through a span buffer of its own
    /// (a range across mappings): a `View` with no pool (`u64::MAX`, the format's mark for a span;
    /// `refresh_spans` follows such views).
    pub(super) fn trace_span_view(&self, heap: &NativeHeap<B>, index: usize, addr: u64, len: u64, again: bool) {
        if !crate::native::pool_trace_sink::on() {
            return;
        }
        let writable = crate::native::stale_views::storable_or_unknown(heap.start, heap.kind, index);
        let entry = heap.start + index as u64 * Self::step(heap.kind);
        crate::native::pool_trace_sink::view(entry, addr, (usize::MAX, 0), len, writable, again, ViewBuffer::Id(None));
    }

    /// The host wrote `[addr, +len)` of title memory itself (`source`). With
    /// `BAREMETAL_GPU_WRITE_CHECK=1`, said where the title made that memory for the CPU only.
    pub(crate) fn trace_write(&self, addr: u64, len: u64, source: WriteSource) {
        if crate::native::stale_views::write_check_on() {
            let made = baremetal_core::title_memory::title_protection(addr, len);
            if crate::native::write_check::cpu_only(made.and_then(|p| p.gpu)) {
                static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                let n = SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                if n <= 64 || n.is_power_of_two() {
                    tracing::warn!(?source, title = format!("{addr:#x}+{len:#x}"), made = ?made.map(|p| p.said), times = n, frame = crate::frame::current(), "gpu write check: the host wrote into title memory the title made for the CPU only (BAREMETAL_GPU_WRITE_CHECK)");
                }
            }
        }
        if !crate::native::pool_trace_sink::on() {
            return;
        }
        if let Some(at) = self.title_pool_at(addr) {
            crate::native::pool_trace_sink::write(addr, len, at, source);
        }
    }
}
