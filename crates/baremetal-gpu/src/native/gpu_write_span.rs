//! `BAREMETAL_TRACE_GPU_WRITES_SPAN` on the native host's side (the switch and the log are
//! `baremetal_metal::value_trace`'s, "The span"). At each draw and dispatch, before the host
//! mirrors its tables, the trace is told:
//!
//! * which pipeline it is, so that the views the host now writes into heaps are put to it;
//! * where the span's pages lie in the pools' own mappings, when the pool table changed over the
//!   span since it was last told: copies and fills are encoded by those addresses;
//! * the pipeline's root views a shader can store through that lie in the span;
//! * whether a stage reaches title memory at addresses it computes (the page table).
//!
//! Pure logging: nothing is protected, and nothing the host does changes. Off, the cost is one
//! read of the switch per draw or dispatch.

use super::host::{DescriptorBackend, NativeHost};
use super::list::{Binding, Root, View};
use baremetal_metal::value_trace::{self, Span};
use std::sync::atomic::{AtomicU64, Ordering};

/// The pool table's generation the trace was last told the span's pieces at (`u64::MAX`: never).
static TOLD: AtomicU64 = AtomicU64::new(u64::MAX);

/// A draw or dispatch of `binding`'s pipeline is being prepared with root arguments `root`.
pub(super) fn note<B: DescriptorBackend>(
    host: &NativeHost<B>,
    root: &[Option<Root<B>>],
    binding: Option<&Binding>,
) {
    let Some(span) = value_trace::span() else {
        return;
    };
    pieces(host, &span);
    let name = binding.map_or("a pipeline the host has no binding for", |b| &*b.name);
    value_trace::span_draw(name, crate::frame::current());
    let Some(binding) = binding else { return };
    for stage in std::iter::once(binding).chain(binding.ps.as_deref()) {
        if stage.memory {
            value_trace::span_page_table(name);
        }
        let root_view = |param: usize| match root.get(param) {
            Some(Some(Root::View(at))) => Some(*at),
            _ => None,
        };
        for at in stored_root_views(stage, root_view) {
            value_trace::span_root_view(at);
        }
    }
}

/// The title addresses of a stage's root views a shader can store through (unordered access):
/// `root_view` gives the address a root parameter holds, if it holds a view.
fn stored_root_views(stage: &Binding, root_view: impl Fn(usize) -> Option<u64>) -> Vec<u64> {
    stage
        .views
        .iter()
        .filter(|&&(_, kind)| kind == View::Uav)
        .filter_map(|&(param, _)| root_view(usize::from(param)))
        .collect()
}

/// Tells the trace where the span's pages lie, if the pool table changed over the span since.
fn pieces<B: DescriptorBackend>(host: &NativeHost<B>, span: &Span) {
    let memory = host.memory();
    let now = memory.generation();
    let then = TOLD.swap(now, Ordering::Relaxed);
    if then == now {
        return;
    }
    let (start, end) = (
        span.start as usize,
        span.start.saturating_add(span.len) as usize,
    );
    let moved = then == u64::MAX
        || memory
            .changed_since(then)
            .is_none_or(|changes| changes.iter().any(|&(a, b)| a < end && start < b));
    if moved {
        let pieces = memory
            .covering(start, end)
            .into_iter()
            .map(|(title, len, _, pool_at)| (title as u64, len, pool_at))
            .collect();
        value_trace::span_pieces(pieces);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_root_unordered_access_views_are_stores() {
        let stage = Binding {
            views: vec![
                (0, View::Cbv),
                (1, View::Uav),
                (2, View::Srv),
                (3, View::Uav),
                (5, View::Uav),
            ],
            ..Binding::default()
        };
        // Parameters 0 to 2 hold views; 3 holds constants and 5 is past the arguments.
        let root_view =
            |param: usize| (param < 3).then_some(0x70_0000_0000 + param as u64 * 0x1000);
        assert_eq!(stored_root_views(&stage, root_view), [0x70_0000_1000]);
    }
}
