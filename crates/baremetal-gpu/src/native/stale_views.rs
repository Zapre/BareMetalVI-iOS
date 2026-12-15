//! A table entry that still shows an earlier view, and the trace of what a pipeline's tables show.
//!
//! The host mirrors each descriptor table a draw or dispatch uses at its submission
//! (`NativeHost::remirror_tables`). An entry whose record cannot be made into a view this time (a
//! record of a resource the title has released, a console descriptor the host did not write, a
//! view of a resource the host has not made) is put off (`pending_mirror`) and keeps the view it
//! showed before: whatever buffer the slot named last. A shader that stores through it writes into
//! that earlier buffer's memory, which the title may have freed and taken for something else since.
//! Run 2023's corruption had the footprint of such a store (dispatch arguments reset to {0, 1, 1}
//! in 32-byte records over a long-lived object, the work of compute shaders like b0dacb40e18deaeb);
//! that it came this way is not shown. Only the entries the shaders declare are looked at
//! ([`declared_entries`]): past them the title keeps other data, which is no view.
//!
//! So for a compute stage that uses only buffers (`Binding::buffer_only`, where any table entry is a
//! buffer), an entry left pending is given the null view for the dispatch: its stores go nowhere
//! and its loads read zero, until a later submission mirrors the record (`BAREMETAL_STALE_VIEWS=0`
//! leaves the earlier view, as before). Each such entry is said, the first ones and then at powers
//! of two.
//!
//! `BAREMETAL_TRACE_UAV_TARGETS=<16-digit hash>,...`: for each draw or dispatch of a pipeline
//! with one of those shaders, after the mirror, a line per table entry it uses each time what the
//! entry holds changes: the heap, the entry, what its record is (a view and of what, released, a
//! console descriptor, empty), whether it is pending, and the frame; 4,096 lines at most.

use super::host::{DescriptorBackend, NativeHost};
use super::list::{Binding, Root};
use std::sync::atomic::{AtomicU64, Ordering};

/// Lines the trace writes at most.
const TRACE_LINES: u64 = 4096;

fn guard_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| baremetal_core::switches::STALE_VIEWS.on())
}

/// The shaders `BAREMETAL_TRACE_UAV_TARGETS` names (16-digit hashes), read once.
fn traced() -> &'static [String] {
    static LIST: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    LIST.get_or_init(|| hashes(baremetal_core::switches::TRACE_UAV_TARGETS.var().ok().as_deref()))
}

/// The 16-digit hashes in a comma list, lower case; other items are left out.
pub(crate) fn hashes(raw: Option<&str>) -> Vec<String> {
    raw.unwrap_or_default()
        .split(',')
        .map(|h| h.trim().to_ascii_lowercase())
        .filter(|h| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        .collect()
}

/// Whether a pipeline named `name` (its shaders' hashes in it) uses one of `list`.
pub(crate) fn names_one(name: &str, list: &[String]) -> bool {
    list.iter().any(|h| name.contains(h.as_str()))
}

/// How many entries of the table at root slot `slot` the pipeline's shaders declare they read
/// (`Binding::table_entries`, both stages); `None` when none declares that table.
pub(crate) fn declared_entries(binding: &Binding, slot: usize) -> Option<usize> {
    let slot = u8::try_from(slot).ok()?;
    std::iter::once(binding)
        .chain(binding.ps.as_deref())
        .flat_map(|b| b.table_entries.iter())
        .filter(|&&(s, _)| s == slot)
        .map(|&(_, n)| n)
        .max()
}

/// The entries of a table span to give the null view, for a buffer-only stage: those still pending
/// that `may` allows (an entry showing no texture whose record is not a view only read).
pub(crate) fn to_null(
    buffer_only: bool,
    span: std::ops::Range<usize>,
    pending: impl Fn(usize) -> bool,
    may: impl Fn(usize) -> bool,
) -> Vec<usize> {
    if !buffer_only {
        return Vec::new();
    }
    span.filter(|&i| pending(i) && may(i)).collect()
}

/// Whether the title's record at `index` may be replaced by the null buffer view: a view that can
/// be stored through, or a record that names no view the host knows (released, a console
/// descriptor). Views only read (SRVs, CBVs, samplers) are left: a stale read corrupts nothing.
fn storable_or_unknown(start: u64, kind: baremetal_backend::resources::HeapKind, index: usize) -> bool {
    use crate::descriptor::View;
    let Some(record) = record_at(start, kind, index) else { return false };
    match crate::descriptor::view_records().get(record) {
        Ok(View::Unordered(..) | View::Placed(true, ..)) => true,
        Ok(_) => false,
        Err(_) => record != [0; 12],
    }
}

/// The 12-byte record at `index` of the heap at `start`, if it can be read.
fn record_at(start: u64, kind: baremetal_backend::resources::HeapKind, index: usize) -> Option<[u8; 12]> {
    let step = u64::from(crate::descriptor::increment(u32::from(kind == baremetal_backend::resources::HeapKind::Sampler)).unwrap_or(32));
    let mut record = [0u8; 12];
    super::safe_read((start + index as u64 * step) as *const u8, &mut record).then_some(record)
}

/// After the host mirrored the tables of a draw or dispatch of `binding` with root arguments
/// `root`: the guard, then the trace.
pub(super) fn after_mirror<B: DescriptorBackend>(host: &NativeHost<B>, root: &[Option<Root<B>>], binding: Option<&Binding>) {
    let Some(binding) = binding else { return };
    let trace = !traced().is_empty() && names_one(&binding.name, traced());
    let guard = binding.buffer_only && guard_on();
    if !trace && !guard {
        return;
    }
    for (slot, r) in root.iter().enumerate() {
        let Some(Root::Table(h, at)) = r else { continue };
        if matches!(h.records.get(), super::list::Records::Released) {
            continue;
        }
        // Only the entries the shaders declare they read: the host checks at least 16 of every
        // table (`NativeHost::TABLE_CHECK`), and past a shader's own the title keeps other data
        // (floats, indices) that is no view and never read as one. Run 2136's 39 nulls were all
        // such entries; a table no shader declares is left alone.
        let Some(declared) = declared_entries(binding, slot) else { continue };
        let span = NativeHost::table_span(h, slot, *at, Some(binding));
        let span = span.start..span.end.min(at.saturating_add(declared));
        // Nearly always nothing is pending: no walk over the span then.
        if guard && !h.pending_mirror.borrow().is_empty() {
            let nulled = {
                let pending = h.pending_mirror.borrow();
                let may = |i: usize| h.shown(i).is_none() && storable_or_unknown(h.start, h.kind, i);
                to_null(true, span.clone(), |i| pending.contains_key(&i), may)
            };
            for index in nulled {
                let Ok(null) = host.null_view() else { break };
                host.backend.write_buffer(&h.heap, index, &null.buf, null.ptr().cast_const(), 0);
                h.typed_pending.borrow_mut().set(index, false, false);
                said_nulled(&binding.name, h.start, index, &record_text(host, h.start, h.kind, index));
            }
        }
        if trace {
            let pending = h.pending_mirror.borrow();
            for index in span {
                // Once per pipeline, entry, record and pending state: what changes, the whole run.
                let key = (binding.name.to_string(), h.start, index, record_at(h.start, h.kind, index), pending.contains_key(&index));
                if !first_time(key) {
                    continue;
                }
                let line = format!(
                    "{}: table slot {slot}, heap {:#x} entry {index}: {}{}, frame {}",
                    binding.name,
                    h.start,
                    record_text(host, h.start, h.kind, index),
                    if pending.contains_key(&index) { ", PENDING (shows an earlier view unless nulled)" } else { "" },
                    crate::frame::current()
                );
                said_traced(&line);
            }
        }
    }
}

/// What the title's record at `index` of the heap at `start` is, for a line: the view's kind and,
/// for a buffer, the title address and size it shows.
fn record_text<B: DescriptorBackend>(host: &NativeHost<B>, start: u64, kind: baremetal_backend::resources::HeapKind, index: usize) -> String {
    use crate::descriptor::View;
    let step = u64::from(crate::descriptor::increment(u32::from(kind == baremetal_backend::resources::HeapKind::Sampler)).unwrap_or(32));
    let at = start + index as u64 * step;
    let Some(record) = record_at(start, kind, index) else {
        return format!("record at {at:#x} unreadable");
    };
    let view = match crate::descriptor::view_records().get(record) {
        Ok(view) => view.clone(),
        Err(e) => return format!("record at {at:#x}: {e:?} ({record:02x?})"),
    };
    let what = match &view {
        View::Constant(..) => "CBV",
        View::Shader(..) => "SRV",
        View::Unordered(..) => "UAV",
        View::Placed(true, ..) => "placed UAV",
        View::Placed(false, ..) => "placed SRV",
        View::Sampler(..) | View::ConsoleSampler(..) => "sampler",
    };
    match host.decode_view(&view) {
        Some(super::descriptors::Decoded::Buffer { addr, size }) => {
            format!("record at {at:#x}: {what} of {size:#x} bytes at {addr:#x} (to {:#x})", addr + u64::from(size))
        }
        Some(other) => format!("record at {at:#x}: {what}, {other:?}"),
        None => format!("record at {at:#x}: {what} of a resource the host does not know"),
    }
}

fn said_nulled(pipeline: &str, heap: u64, index: usize, record: &str) {
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed) + 1;
    if n <= 32 || n.is_power_of_two() {
        tracing::warn!(
            nulled = n,
            pipeline,
            heap = format_args!("{heap:#x}"),
            index,
            record,
            "a buffer-only compute pipeline's table entry still showed an earlier view (its record could not be mirrored): given the null view for this dispatch (BAREMETAL_STALE_VIEWS)"
        );
    }
}

/// A pipeline, a heap and entry, the record there and whether it is pending.
type Said = (String, u64, usize, Option<[u8; 12]>, bool);

/// Whether the trace has not said this pipeline, entry, record and pending state yet.
fn first_time(key: Said) -> bool {
    static SEEN: std::sync::Mutex<Option<std::collections::HashSet<Said>>> = std::sync::Mutex::new(None);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let seen = seen.get_or_insert_with(Default::default);
    seen.len() < TRACE_LINES as usize && seen.insert(key)
}

fn said_traced(line: &str) {
    static N: AtomicU64 = AtomicU64::new(0);
    if N.fetch_add(1, Ordering::Relaxed) < TRACE_LINES {
        tracing::info!("uav targets: {line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_trace_takes_sixteen_digit_hashes_and_matches_pipeline_names() {
        let list = hashes(Some("b0dacb40e18deaeb, DA2FDFF4709C3189,short,zzzzzzzzzzzzzzzz"));
        assert_eq!(list, ["b0dacb40e18deaeb", "da2fdff4709c3189"]);
        assert!(names_one("compute b0dacb40e18deaeb", &list));
        assert!(!names_one("compute 6a00f3f2f3518924", &list));
        assert!(hashes(None).is_empty());
    }

    /// The span the guard and the trace look at ends at the entries the shaders declare: past
    /// them is the title's other data, not views (run 2136: 39 entries nulled there, none read).
    #[test]
    fn only_the_entries_a_shader_declares_are_its_tables() {
        let cs = Binding { table_entries: vec![(1, 5), (0, 2)], ..Binding::default() };
        assert_eq!(declared_entries(&cs, 1), Some(5));
        assert_eq!(declared_entries(&cs, 0), Some(2));
        assert_eq!(declared_entries(&cs, 3), None);
        let vs = Binding {
            table_entries: vec![(2, 4)],
            ps: Some(std::rc::Rc::new(Binding { table_entries: vec![(2, 9)], ..Binding::default() })),
            ..Binding::default()
        };
        assert_eq!(declared_entries(&vs, 2), Some(9));
        // A pending entry past the declared five is not touched.
        let pending = |i: usize| i == 6 || i == 3;
        assert_eq!(to_null(true, 0..5, pending, |_| true), [3]);
    }

    #[test]
    fn only_a_buffer_only_stage_has_its_pending_store_entries_nulled() {
        let pending = |i: usize| i == 3 || i == 5 || i == 9;
        let any = |_: usize| true;
        assert_eq!(to_null(true, 2..8, pending, any), [3, 5]);
        assert!(to_null(false, 2..8, pending, any).is_empty());
        assert!(to_null(true, 6..9, pending, any).is_empty());
        // An entry the stage only reads (or that shows a texture) keeps what it shows.
        assert_eq!(to_null(true, 2..8, pending, |i| i != 3), [5]);
    }
}
