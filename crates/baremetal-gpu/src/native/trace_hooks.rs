//! `BAREMETAL_POOL_TRACE`: what the host's mirrors and its own writes into title memory give the
//! pool trace (`pool_trace_sink`): a heap entry's view over pool memory (`View`) and a write the host
//! makes on the title's behalf (`Write`), each with the pool range under its title address now. A
//! replay follows the title's mappings (`Map`, `Unmap`) and finds a write or a writable view whose
//! title address no longer maps to the pages it goes to: a store into memory the title reused.

use super::*;
use crate::native::pool_trace::WriteSource;

impl<B: DescriptorBackend> NativeHost<B> {
    /// Entry `index` of `heap` now shows a view of title memory `[addr, +len)`; `again`: it showed
    /// one before.
    pub(super) fn trace_view(&self, heap: &NativeHeap<B>, index: usize, addr: u64, len: u64, again: bool) {
        if !crate::native::pool_trace_sink::on() {
            return;
        }
        let Some(at) = self.title_pool_at(addr) else { return };
        let writable = crate::native::stale_views::storable_or_unknown(heap.start, heap.kind, index);
        let entry = heap.start + index as u64 * Self::step(heap.kind);
        crate::native::pool_trace_sink::view(entry, addr, at, len, writable, again);
    }

    /// The host wrote `[addr, +len)` of title memory itself (`source`).
    pub(crate) fn trace_write(&self, addr: u64, len: u64, source: WriteSource) {
        if !crate::native::pool_trace_sink::on() {
            return;
        }
        if let Some(at) = self.title_pool_at(addr) {
            crate::native::pool_trace_sink::write(addr, len, at, source);
        }
    }
}
