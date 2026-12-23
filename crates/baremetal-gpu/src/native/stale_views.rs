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
//! A compute stage that also reads textures was left out, and five of the fourteen shaders that
//! store dispatch arguments in 32-byte records per lane are such stages (eab96ed5d1684967 among
//! them). `BAREMETAL_STALE_VIEWS_MIXED=1` gives their entries the null view as well, under the same
//! test: only entries that show no texture now (so a buffer goes where a buffer was) and whose
//! record can be stored through or is unknown. Without it, each such entry that keeps its earlier
//! view is said, so a run shows whether this is where a store over reused title memory comes from.
//! A draw's entries (vertex, mesh and pixel stages) are the same with `BAREMETAL_STALE_VIEWS_DRAWS=1`,
//! and said without it.
//!
//! `BAREMETAL_TRACE_UAV_TARGETS=<16-digit hash>,...`: for each draw or dispatch of a pipeline
//! with one of those shaders, after the mirror, a line per table entry it uses each time what the
//! entry holds changes: the heap, the entry, what its record is (a view and of what, released, a
//! console descriptor, empty), whether it is pending, and the frame; 4,096 lines at most. And for
//! each buffer it reaches (a table entry's buffer view or a root view), what the title's memory
//! holds there as the work is prepared, that is what earlier work left: the first dwords (8 of a
//! table entry's buffer, 32 of a root view, constants mostly) as floats and in hex, and for a
//! buffer of 4 KiB or less the sum of its dwords and how many are not 0 (a histogram); again when
//! that changes, at most once a second an entry; 4,096 such lines at most.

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
pub(super) fn to_null<T>(
    buffer_only: bool,
    span: std::ops::Range<usize>,
    pending: &super::entries::Entries<T>,
    may: impl Fn(usize) -> bool,
) -> Vec<usize> {
    let mut nulled = Vec::new();
    if buffer_only {
        // By page: every draw asks this of tables that seldom have a pending entry.
        pending.for_each_in(span, |i, _| if may(i) { nulled.push(i) });
    }
    nulled
}

/// Whether the title's record at `index` may be replaced by the null buffer view: a view that can
/// be stored through, or a record that names no view the host knows (released, a console
/// descriptor). Views only read (SRVs, CBVs, samplers) are left: a stale read corrupts nothing.
pub(crate) fn storable_or_unknown(start: u64, kind: baremetal_backend::resources::HeapKind, index: usize) -> bool {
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
    // `BAREMETAL_GPU_WRITE_CHECK=1`: a writable entry over title pages that changed since the look.
    check_writes(host, root, binding);
    let trace = !traced().is_empty() && names_one(&binding.name, traced());
    // A compute stage that also reads textures, and a draw: their entries are nulled with their
    // switch, said without.
    let (guard, watch) = stage_mode(binding.buffer_only, binding.compute, guard_on(), mixed_on(), draws_on());
    if !trace && !guard && !watch {
        return;
    }
    if trace {
        for (slot, r) in root.iter().enumerate() {
            if let Some(Root::View(addr)) = r {
                said_bytes(&binding.name, &format!("root slot {slot}"), *addr, 128, 32);
            }
        }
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
        if (guard || watch) && !h.pending_mirror.borrow().is_empty() {
            let nulled = {
                let pending = h.pending_mirror.borrow();
                let may = |i: usize| h.shown(i).is_none() && storable_or_unknown(h.start, h.kind, i);
                to_null(true, span.clone(), &pending, may)
            };
            if watch {
                for index in nulled {
                    said_kept(binding.compute, &binding.name, h.start, index, &record_text(host, h.start, h.kind, index));
                }
            } else {
                for index in nulled {
                    let Ok(null) = host.null_view() else { break };
                    host.backend.write_buffer(&h.heap, index, &null.buf, null.ptr().cast_const(), 0);
                    h.typed_pending.borrow_mut().set(index, false, false);
                    said_nulled(&binding.name, h.start, index, &record_text(host, h.start, h.kind, index));
                }
            }
        }
        if trace {
            let pending = h.pending_mirror.borrow();
            for index in span.clone() {
                if let Some((addr, size)) = buffer_of(host, h.start, h.kind, index) {
                    said_bytes(&binding.name, &format!("table slot {slot} entry {index}"), addr, size, 8);
                }
            }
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

/// The title address and size of the buffer the record at `index` of the heap at `start` views.
fn buffer_of<B: DescriptorBackend>(host: &NativeHost<B>, start: u64, kind: baremetal_backend::resources::HeapKind, index: usize) -> Option<(u64, u32)> {
    let record = record_at(start, kind, index)?;
    let view = crate::descriptor::view_records().get(record).ok()?.clone();
    match host.decode_view(&view) {
        Some(super::descriptors::Decoded::Buffer { addr, size }) => Some((addr, size)),
        _ => None,
    }
}

/// What `bytes` holds, for a line: up to `dwords` dwords as floats and in hex, and for 4 KiB or
/// less, the sum of every dword and how many are not 0.
pub(crate) fn bytes_text(bytes: &[u8], dwords: usize) -> String {
    let words: Vec<u32> = bytes.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect();
    let shown: Vec<String> = words.iter().take(dwords).map(|&w| format!("{}={w:#x}", f32::from_bits(w))).collect();
    let mut text = shown.join(" ");
    if words.len() > dwords && bytes.len() <= 4096 {
        let sum: u64 = words.iter().map(|&w| u64::from(w)).sum();
        let nonzero = words.iter().filter(|&&w| w != 0).count();
        text.push_str(&format!(" | {} dwords: sum {sum}, {nonzero} not 0", words.len()));
        if words.len() >= 32 {
            let parts: Vec<String> = profile(&words).iter().map(u64::to_string).collect();
            text.push_str(&format!(", in 16 parts [{}]", parts.join(" ")));
        }
    }
    text
}

/// The sums of 16 equal runs of `words` (the last takes what is left): where a histogram's
/// counts lie.
fn profile(words: &[u32]) -> [u64; 16] {
    let mut parts = [0u64; 16];
    let run = words.len().div_ceil(16).max(1);
    for (i, &w) in words.iter().enumerate() {
        parts[(i / run).min(15)] += u64::from(w);
    }
    parts
}

/// Whether a buffer's bytes are said again: changed and a second since its last line, or ten
/// seconds since it at all (a value that stays put is still seen to).
fn due(last: Option<(u64, std::time::Duration)>, hash: u64) -> bool {
    last.is_none_or(|(h, since)| (h != hash && since >= std::time::Duration::from_secs(1)) || since >= std::time::Duration::from_secs(10))
}

/// Per pipeline and buffer address, the hash of the bytes last said and when.
type LastBytes = std::collections::HashMap<(String, u64), (u64, std::time::Instant)>;

/// A line of what the buffer at `addr` (`size` bytes) holds now, for `pipeline`'s `what`, when it
/// is [`due`]. By address, not by entry: a title that writes its descriptors anew each frame names
/// the same buffer under another entry every frame, and lines by entry spent the trace's lines in
/// a few frames.
fn said_bytes(pipeline: &str, what: &str, addr: u64, size: u32, dwords: usize) {
    static N: AtomicU64 = AtomicU64::new(0);
    static LAST: std::sync::Mutex<Option<LastBytes>> = std::sync::Mutex::new(None);
    if N.load(Ordering::Relaxed) >= TRACE_LINES {
        return;
    }
    let len = (size as usize).min(4096);
    let mut bytes = vec![0u8; len - len % 4];
    if bytes.is_empty() || !super::safe_read(addr as *const u8, &mut bytes) {
        return;
    }
    let hash = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        bytes.hash(&mut h);
        h.finish()
    };
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let last = last.get_or_insert_with(Default::default);
    let key = (pipeline.to_string(), addr);
    if !due(last.get(&key).map(|&(h, at)| (h, at.elapsed())), hash) {
        return;
    }
    last.insert(key, (hash, std::time::Instant::now()));
    N.fetch_add(1, Ordering::Relaxed);
    tracing::info!(
        "uav targets: {pipeline}: {what}: {size:#x} bytes at {addr:#x} hold {}, frame {}",
        bytes_text(&bytes, dwords),
        crate::frame::current()
    );
}

/// What the guard does with a stage's put-off entries, as `(null them, say them)`: a buffer-only
/// compute stage's are nulled (`on`: `BAREMETAL_STALE_VIEWS`); a compute stage that also reads
/// textures has them nulled with `mixed` (`BAREMETAL_STALE_VIEWS_MIXED`), else said; a draw has
/// them nulled with `draws` (`BAREMETAL_STALE_VIEWS_DRAWS`), else said.
pub(crate) fn stage_mode(buffer_only: bool, compute: bool, on: bool, mixed: bool, draws: bool) -> (bool, bool) {
    let other = compute && !buffer_only;
    let draw = !compute;
    (
        on && ((compute && buffer_only) || (other && mixed) || (draw && draws)),
        on && ((other && !mixed) || (draw && !draws)),
    )
}

/// `BAREMETAL_STALE_VIEWS_DRAWS` (read once).
fn draws_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| baremetal_core::switches::STALE_VIEWS_DRAWS.on())
}

/// `BAREMETAL_STALE_VIEWS_MIXED` (read once).
fn mixed_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| baremetal_core::switches::STALE_VIEWS_MIXED.on())
}

/// A put-off entry of a compute stage that also reads textures (`compute`), or of a draw, kept its
/// earlier view (its switch is off): the first ones, then at powers of two, each kind on its own.
fn said_kept(compute: bool, pipeline: &str, heap: u64, index: usize, record: &str) {
    static N: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
    let n = N[usize::from(compute)].fetch_add(1, Ordering::Relaxed) + 1;
    if n <= 16 || n.is_power_of_two() {
        let what = if compute {
            "a put-off table entry of a compute stage that also reads textures keeps its earlier view (BAREMETAL_STALE_VIEWS_MIXED=1 nulls it)"
        } else {
            "a put-off table entry of a draw keeps its earlier view (BAREMETAL_STALE_VIEWS_DRAWS=1 nulls it)"
        };
        tracing::warn!(pipeline, heap = format_args!("{heap:#x}"), entry = index, record, kept = n, frame = crate::frame::current(), "{what}");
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

pub(crate) fn write_check_on() -> bool {
    baremetal_core::switch_on!(baremetal_core::switches::GPU_WRITE_CHECK)
}

static WRITES_FOUND: AtomicU64 = AtomicU64::new(0);

fn first_write(key: (u64, usize, u64)) -> bool {
    static SEEN: std::sync::Mutex<Option<std::collections::HashSet<(u64, usize, u64)>>> = std::sync::Mutex::new(None);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    seen.get_or_insert_with(Default::default).insert(key)
}

/// `BAREMETAL_GPU_WRITE_CHECK` (`write_check`), after the host mirrored the tables of a draw or
/// dispatch of `binding` with root arguments `root`.
fn check_writes<B: DescriptorBackend>(host: &NativeHost<B>, root: &[Option<Root<B>>], binding: &Binding) {
    if !write_check_on() {
        return;
    }
    // Pages under views moved since the look at them; the title made or freed memory since the
    // bound entries were last checked against what it made it for.
    let moved = host.pages_moved_since_follow();
    let generation = baremetal_core::title_memory::generation();
    for (slot, r) in root.iter().enumerate() {
        let Some(Root::Table(h, at)) = r else { continue };
        if matches!(h.records.get(), super::list::Records::Released) {
            continue;
        }
        let Some(declared) = declared_entries(binding, slot) else { continue };
        let span = NativeHost::table_span(h, slot, *at, Some(binding));
        let span = span.start..span.end.min(at.saturating_add(declared));
        let views = h.title_views.borrow();
        for index in span {
            let Some(&(addr, len, was)) = views.get(&index) else { continue };
            let key = (h.start, index, addr);
            let recheck = super::write_check::recheck(checked_at(key), generation);
            if !(moved && was.is_some()) && !recheck {
                continue;
            }
            if !storable_or_unknown(h.start, h.kind, index) {
                continue;
            }
            if recheck {
                set_checked(key, generation);
                let made = baremetal_core::title_memory::title_protection(addr, len);
                if super::write_check::cpu_only(made.and_then(|p| p.gpu)) {
                    let count = WRITES_FOUND.fetch_add(1, Ordering::Relaxed) + 1;
                    if super::write_check::say(first_write((h.start, index, addr ^ 1)), count) {
                        tracing::warn!(
                            pipeline = %binding.name,
                            slot,
                            heap = format!("{:#x}", h.start),
                            entry = index,
                            title = format!("{addr:#x}+{len:#x}"),
                            made = ?made.map(|p| p.said),
                            found = count,
                            frame = crate::frame::current(),
                            "gpu write check: a writable view is bound over title memory the title made for the CPU only: its stores land in the CPU's data (BAREMETAL_GPU_WRITE_CHECK)"
                        );
                    }
                }
            }
            let Some(was) = was.filter(|_| moved) else { continue };
            let pages = super::write_check::compare(was, host.title_signature_now(addr, len));
            if pages == super::write_check::Pages::Same {
                continue;
            }
            let count = WRITES_FOUND.fetch_add(1, Ordering::Relaxed) + 1;
            if !super::write_check::say(first_write(key), count) {
                continue;
            }
            let now = host.title_pool_at(addr).map_or("nothing".to_string(), |(pool, off)| format!("pool {pool} at {off:#x}"));
            tracing::warn!(
                pipeline = %binding.name,
                slot,
                heap = format!("{:#x}", h.start),
                entry = index,
                title = format!("{addr:#x}+{len:#x}"),
                ?pages,
                maps_now = %now,
                found = count,
                frame = crate::frame::current(),
                "gpu write check: a writable view is bound over title pages that changed since this submission's look at them: its stores go to the pages it was made over (BAREMETAL_GPU_WRITE_CHECK)"
            );
        }
    }
}

/// The title-memory generation each bound writable entry (heap, index, address) was last checked
/// at against what the title made its memory for.
fn checked_at(key: (u64, usize, u64)) -> Option<u64> {
    CHECKED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&key).copied())
}

fn set_checked(key: (u64, usize, u64), generation: u64) {
    CHECKED.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert(key, generation);
}

/// Bound writable entries (heap, index, address) and the title-memory generation each was checked at.
type Checked = std::collections::HashMap<(u64, usize, u64), u64>;

static CHECKED: std::sync::Mutex<Option<Checked>> = std::sync::Mutex::new(None);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_buffers_bytes_are_said_as_floats_and_hex_with_a_sum_past_those() {
        let mut bytes: Vec<u8> = [1.0f32, 0.5].iter().flat_map(|f| f.to_bits().to_le_bytes()).collect();
        assert_eq!(bytes_text(&bytes, 8), "1=0x3f800000 0.5=0x3f000000");
        bytes.extend([7u8, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(
            bytes_text(&bytes, 2),
            "1=0x3f800000 0.5=0x3f000000 | 4 dwords: sum 2122317831, 3 not 0",
            "a histogram's total and how many bins hold anything"
        );
        let histogram: Vec<u8> = (0..256u32).flat_map(|i| u32::from(i >= 240).to_le_bytes()).collect();
        assert!(bytes_text(&histogram, 2).ends_with("| 256 dwords: sum 16, 16 not 0, in 16 parts [0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 16]"));
    }

    #[test]
    fn a_buffer_is_said_again_when_it_changed_a_second_on_or_ten_seconds_on() {
        let s = std::time::Duration::from_secs;
        assert!(due(None, 1));
        assert!(!due(Some((1, s(5))), 1), "unchanged");
        assert!(due(Some((1, s(10))), 1), "unchanged, but ten seconds on");
        assert!(!due(Some((1, std::time::Duration::from_millis(500))), 2), "changed within a second");
        assert!(due(Some((1, s(1))), 2));
        assert_eq!(profile(&[1; 17])[..2], [2, 2], "runs of two");
        assert_eq!(profile(&[1; 17])[8], 1, "the last takes what is left");
    }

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
    fn pending(at: &[usize]) -> super::super::entries::Entries<()> {
        let mut entries = super::super::entries::Entries::new(600, true);
        for &i in at { entries.insert(i, ()); }
        entries
    }

    /// The walk by page finds what asking for each entry does, over page edges and past the end.
    #[test]
    fn the_pending_entries_of_any_span_are_found_in_order() {
        let at = [0, 3, 255, 256, 257, 300, 511, 512, 599];
        let entries = pending(&at);
        for start in [0, 3, 4, 200, 255, 256, 258, 511, 599, 600, 700] {
            for end in [start, start + 1, start + 64, start + 300, 800] {
                let each: Vec<usize> = (start..end).filter(|i| entries.contains_key(i)).collect();
                assert_eq!(to_null(true, start..end, &entries, |_| true), each, "{start}..{end}");
            }
        }
    }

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
        assert_eq!(to_null(true, 0..5, &pending(&[6, 3]), |_| true), [3]);
    }

    #[test]
    fn a_compute_stage_that_reads_textures_has_its_entries_nulled_with_the_switch_and_said_without() {
        // (buffer_only, compute, STALE_VIEWS, STALE_VIEWS_MIXED, STALE_VIEWS_DRAWS) -> (null, say)
        assert_eq!(stage_mode(true, true, true, false, false), (true, false));
        assert_eq!(stage_mode(false, true, true, false, false), (false, true));
        assert_eq!(stage_mode(false, true, true, true, false), (true, false));
        // A draw: said without its switch, nulled with it; the compute switch does not reach it.
        assert_eq!(stage_mode(false, false, true, true, false), (false, true));
        assert_eq!(stage_mode(true, false, true, false, false), (false, true));
        assert_eq!(stage_mode(false, false, true, false, true), (true, false));
        // STALE_VIEWS=0: nothing, as before.
        assert_eq!(stage_mode(true, true, false, true, true), (false, false));
        assert_eq!(stage_mode(false, true, false, false, false), (false, false));
        assert_eq!(stage_mode(false, false, false, false, true), (false, false));
    }

    #[test]
    fn only_a_buffer_only_stage_has_its_pending_store_entries_nulled() {
        let pending = &pending(&[3, 5, 9]);
        let any = |_: usize| true;
        assert_eq!(to_null(true, 2..8, pending, any), [3, 5]);
        assert!(to_null(false, 2..8, pending, any).is_empty());
        assert!(to_null(true, 6..9, pending, any).is_empty());
        // An entry the stage only reads (or that shows a texture) keeps what it shows.
        assert_eq!(to_null(true, 2..8, pending, |i| i != 3), [5]);
    }
}
