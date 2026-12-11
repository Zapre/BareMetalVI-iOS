//! The host's half of `BAREMETAL_TRACE_DISPATCH_INPUT` ([`super::dispatch_input`] has the
//! switch's form): finds the named shader's input block for a dispatch and hands it to
//! `baremetal_metal::flight_watch`.

use super::dispatch_input::{Spec, block, parse};

fn spec() -> Option<&'static Spec> {
    static SPEC: std::sync::OnceLock<Option<Spec>> = std::sync::OnceLock::new();
    SPEC.get_or_init(|| {
        let value = baremetal_core::switches::TRACE_DISPATCH_INPUT.var().ok()?;
        let spec = parse(&value);
        match &spec {
            Some(s) => tracing::info!(shader = s.hash, table = ?s.table, offset = ?s.offset, bytes = s.bytes, "BAREMETAL_TRACE_DISPATCH_INPUT: a dispatch's input block is compared when its command buffer ends (needs BAREMETAL_TRACE_GPU_FAILS=1)"),
            None => tracing::warn!(value, "BAREMETAL_TRACE_DISPATCH_INPUT is not <hash>:<table slot>.<entry>:<constants slot>.<dword>:<bytes>"),
        }
        spec
    })
    .as_ref()
}

/// Whether the switch names a shader (read once).
pub(super) fn on() -> bool {
    spec().is_some()
}

/// A direct dispatch of `pipeline` with compute root `root` was recorded: if it is the named
/// shader's, its input block is noted as it is now.
pub(super) fn note<B: super::host::DescriptorBackend>(
    host: &super::host::NativeHost<B>, pipeline: usize, root: &[Option<super::list::Root<B>>],
) {
    use super::list::Root;
    let Some(spec) = spec() else { return };
    let named = crate::pipeline::native_stages(pipeline as crate::object::This)
        .is_some_and(|(stages, _)| stages.iter().any(|(_, shader)| shader.hash == spec.hash));
    if !named {
        return;
    }
    let Some(Some(Root::Table(heap, start))) = root.get(spec.table.0) else { return };
    let index = start + spec.table.1;
    let found = (index < heap.count).then(|| host.entry_buffer(heap, index)).flatten();
    let offset = match spec.offset {
        None => Some(0),
        Some((slot, dword)) => match root.get(slot) {
            Some(Some(Root::Constants(c))) => c.get(dword).copied(),
            _ => None,
        },
    };
    static UNFOUND: std::sync::Once = std::sync::Once::new();
    match (found, offset) {
        (Some((address, size)), Some(offset)) => match block(address, size, offset, spec.bytes) {
            Some((at, len)) => baremetal_metal::flight_watch::note(&spec.hash, at as usize, len),
            None => UNFOUND.call_once(|| tracing::warn!(shader = spec.hash, address = format_args!("{address:#x}"), size, offset, "BAREMETAL_TRACE_DISPATCH_INPUT: the offset is past the buffer's end (first time)")),
        },
        (found, offset) => UNFOUND.call_once(|| tracing::warn!(shader = spec.hash, buffer = found.is_some(), offset = offset.is_some(), "BAREMETAL_TRACE_DISPATCH_INPUT: the table entry is no buffer view, or the constants are not there (first time)")),
    }
}
