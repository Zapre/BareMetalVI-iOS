//! `BAREMETAL_TRACE_MEMORY` lines beside the texture and buffer breakdowns (#670): how much of
//! the title's pools the title shows the host and how much of them is in memory, the texture
//! copies whose last upload was blank, and the descriptor view table. The switch page says what
//! each line means. Called from `Title::trace_memory`.

use super::super::host::{DescriptorBackend, NativeHost};
use super::super::title::Title;
use crate::descriptor::View;
use baremetal_backend::resources::PresentBackend;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

fn mib(b: u64) -> u64 {
    b >> 20
}

pub(super) fn report<B: PresentBackend + DescriptorBackend>(title: &Title<B>) {
    tracing::info!("memory by kind: pools: {}", pools(&title.host));
    if let Some(line) = views_of_title_memory(&title.host) {
        tracing::info!("memory by kind: title memory views: {line}");
    }
    let (spans, bytes) = super::super::host::span_pruning::retired_totals();
    tracing::info!(spans, bytes, "memory by kind: idle spans queued for retirement");
    tracing::info!("memory by kind: blank textures: {}", blank(title));
    tracing::info!("memory by kind: largest textures: {}", largest(title));
    tracing::info!(
        "memory by kind: views: {}",
        crate::descriptor::with_views(census)
    );
    growth(title);
    let [gc, gb, cc, cb] = crate::pipeline::held_by_kind();
    let back = crate::pipeline::read_backs();
    tracing::info!(
        "memory by kind: shader containers held: graphics {gc} ({} MiB), compute {cc} ({} MiB); read back from disk {}, title memory {}, failed {}",
        mib(gb as u64),
        mib(cb as u64),
        back[0],
        back[1],
        back[2],
    );
}

/// The view table (and its sweeps) and the texture budget, with their changes per minute (#53).
fn growth<B: PresentBackend + DescriptorBackend>(title: &Title<B>) {
    use baremetal_core::trace_counters::PerMinute;
    static TABLE: PerMinute = PerMinute::new();
    static BUDGET: PerMinute = PerMinute::new();
    let (entries, free, bytes) = crate::descriptor::reclaim::table();
    let (mode, [sweeps, freed, given_up, last_us, longest_us, outside, would, late, would_decoded, stale, hold_us, read_us, holds]) =
        crate::descriptor::reclaim::stats();
    let rate = TABLE.sample(&[entries as u64, mib(bytes), freed, would]);
    let [entries_rate, mib_rate, freed_rate, would_rate] = &rate[..] else { return };
    let mb = mib(bytes);
    let ms = |us: u64| us as f64 / 1000.0;
    let (last_ms, longest_ms, hold_ms, read_ms) = (ms(last_us), ms(longest_us), ms(hold_us), ms(read_us));
    use crate::descriptor::reclaim::Mode;
    let mode = match mode {
        Mode::Off => "off",
        Mode::Measure => "measure",
        Mode::Free => "on",
    };
    tracing::info!("memory by kind: view table: {entries} entries ({entries_rate}/min), {free} free, about {mb} MiB ({mib_rate} MiB/min); reclaim {mode}: {sweeps} sweeps, {freed} freed ({freed_rate}/min), {given_up} given up, last {last_ms:.1} ms (view heaps read in {read_ms:.1} ms, {holds} holds of the table), longest {longest_ms:.1} ms, longest hold {hold_ms:.1} ms, {outside} written outside view heaps; measured: {would} a sweep would have freed ({would_rate}/min), {late} of them named in a view heap later, {would_decoded} records of them decoded; {stale} stale records decoded");
    let (limit, live) = (mib(title.budget.limit), mib(title.budget.live));
    let rate = &BUDGET.sample(&[live])[0];
    tracing::info!("memory by kind: texture budget: limit {limit} MiB (0: none), copies {live} MiB ({rate} MiB/min)");
}

/// The title's pools: their bytes, the bytes the title shows the host now (each once), and their
/// pages in memory now.
fn pools<B: DescriptorBackend>(host: &NativeHost<B>) -> String {
    let tables = host.memory().mappings().1;
    let mut shown: HashMap<usize, Vec<(usize, usize)>> = HashMap::new();
    let mut bases: HashMap<usize, (usize, usize)> = HashMap::new();
    for (_, len, p, offset) in &tables {
        shown.entry(p.id).or_default().push((*offset, offset + len));
        bases.insert(p.id, (p.base, p.len));
    }
    let pool_bytes: u64 = bases.values().map(|&(_, len)| len as u64).sum();
    let shown_bytes: u64 = shown.into_values().map(|r| union_bytes(r) as u64).sum();
    let resident: u64 = bases
        .values()
        .map(|&(base, len)| resident_bytes(base, len))
        .sum();
    format!(
        "{} mapped ({} MiB), {} MiB shown by the title, {} MiB in memory",
        bases.len(),
        mib(pool_bytes),
        mib(shown_bytes),
        mib(resident),
    )
}

/// Of the title memory the pools show, how much the title mapped for the console's GPU and how
/// much it did not (`cpu_kind::gpu_split`), then by the protection it gave, most bytes first:
/// what `BAREMETAL_POOL_PAIRS=graphics` would leave without a view, and the raw values to check
/// that reading against.
fn mapped_for_the_gpu<B: DescriptorBackend>(host: &NativeHost<B>) -> String {
    let tables = host.memory().mappings().1;
    let items = || tables.iter().map(|(at, len, _, _)| (*at as u64, *len as u64));
    let [gpu, not, unknown] = super::super::cpu_kind::gpu_split(items());
    let by: Vec<_> = super::super::cpu_kind::split(items())
        .into_iter()
        .take(12)
        .map(|(said, n, bytes)| (said.map_or("no range".to_owned(), |s| s.to_string()), n, bytes))
        .collect();
    format!(
        "the title mapped {} MiB of its memory for the GPU, {} MiB for the CPU only, {} MiB with nothing said of that (by what it said: {}); ",
        mib(gpu),
        mib(not),
        mib(unknown),
        super::super::cpu_kind::rows(&by),
    )
}

/// The texture copies (each once) whose last upload was blank.
/// With pool windows: how many chunks of the pools shaders that compute addresses are given
/// views of, and how each got there (`native::live`). `late` is the figure to watch: chunks the
/// scan found data in after a page table had been given out without them.
fn views_of_title_memory<B: DescriptorBackend>(host: &NativeHost<B>) -> Option<String> {
    let (c, chunk, all) = host.live_census()?;
    let mapped = mapped_for_the_gpu(host);
    let by_use = if c.shown != 0 || c.dropped != 0 {
        format!(
            "; views follow commands (BAREMETAL_POOL_PAIRS=commands): {} chunks have one ({} MiB), {} lost theirs as idle, {} had it back",
            c.shown,
            c.shown * mib(chunk),
            c.dropped,
            c.again,
        )
    } else {
        String::new()
    };
    let views = if all {
        format!("every chunk has a view (BAREMETAL_POOL_PAIRS=all): {} chunks of {} MiB", c.chunks, mib(chunk))
    } else {
        format!(
            "{} of {} chunks of {} MiB hold data and have a view ({} MiB); {} given to a command, {} found by the scan, {} of those late (a table was out without them); the last scan asked about {} chunks in {} ms",
            c.live,
            c.chunks,
            mib(chunk),
            c.live * mib(chunk),
            c.by_command,
            c.by_scan,
            c.late,
            c.scanned,
            c.scan_ms,
        )
    };
    Some(mapped + &views + &by_use + &by_page(host))
}

/// The pages of the pools the GPU can reach as the title has them mapped now
/// (`native::regions`), with what views of a fixed length would have to show of them: how
/// finely the title mixes the GPU's pages with the CPU's. With `BAREMETAL_POOL_PAIRS=pages`,
/// the runs of pages that have a view: `beyond` is what they show that the GPU cannot reach
/// now (the pages a run went over, and those the title has since given to the CPU).
fn by_page<B: DescriptorBackend>(host: &NativeHost<B>) -> String {
    let Some((view, runs)) = host.pages_census() else { return String::new() };
    let blocks = |pages: u64| view.reach.values().map(|bits| super::super::regions::in_blocks(bits, pages)).fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
    let reach = blocks(1).0;
    let by_length: Vec<String> = [16, 64, 256, 1024].iter().map(|&pages| format!("{} MiB: {}", pages >> 4, mib(blocks(pages).1))).collect();
    // What the system layer may not give back yet, and whether it said which view is a pager's.
    let (watched, watched_bytes) = super::super::give_back::census();
    let pagers = super::super::give_back::pager_views().1.len();
    let pages = format!(
        "; pages the GPU can reach: {} MiB (MiB that views of a fixed length would show of them, {}); {} of a pager's own (pages only such a view shows count as free); {watched} buffers over pool pages may be in the GPU's hands ({} MiB, not to be given back under)",
        mib(reach),
        by_length.join(", "),
        if pagers == 0 { "no view is known to be".to_owned() } else { format!("{pagers} view is known to be") },
        mib(watched_bytes),
    );
    let Some((c, beyond)) = runs else { return pages };
    format!(
        "{pages}; views are over runs of those pages in chunks that hold data (BAREMETAL_POOL_PAIRS=pages): {} runs ({} MiB), {} of them made for a range a command named, and {} more over those for ranges across them ({} MiB); {} MiB beyond what the GPU can reach now; {} runs made so far, {} dropped",
        c.runs,
        mib(c.bytes),
        c.named_runs,
        c.extra_runs,
        mib(c.extra_bytes),
        mib(beyond),
        c.made,
        c.dropped,
    )
}

/// The texture copies by size, format and what they are, those of one kind together, the 24
/// kinds with the most bytes first: `3840x2160 Rgba8Unorm target 10 (316 MiB)`. The sizes are
/// the title's own (the host makes each copy as its description says), so this names what the
/// title asked for; the layers or depth follow the size where there are more than one. A plane
/// the title presented last is a kind of its own: `plane 0` is the bottom one.
fn largest<B: PresentBackend + DescriptorBackend>(title: &Title<B>) -> String {
    const PLANES: [&str; 4] = ["plane 0", "plane 1", "plane 2", "plane 3"];
    let mut seen = HashSet::new();
    let mut kinds: HashMap<(u32, u32, u32, u32, &'static str), (u64, u64)> = HashMap::new();
    for (&key, t) in &title.textures {
        if !seen.insert(Rc::as_ptr(&t.texture)) {
            continue;
        }
        let i = &t.info;
        let plane = title.presented.iter().position(|&k| k == key).and_then(|n| PLANES.get(n));
        let what = if let Some(plane) = plane {
            *plane
        } else if i.flags & super::DEPTH_STENCIL != 0 {
            "depth"
        } else if i.flags & super::RENDER_TARGET != 0 {
            "target"
        } else if t.gpu_written {
            "GPU-written"
        } else if title.host.ever_unordered(key) {
            "unordered"
        } else {
            "sampled"
        };
        let e = kinds.entry((i.width, i.height, i.depth_or_layers, i.format, what)).or_default();
        e.0 += 1;
        e.1 += title.host.backend.texture_bytes(&t.texture);
    }
    let mut kinds: Vec<_> = kinds.into_iter().collect();
    kinds.sort_by_key(|&(key, (_, bytes))| (std::cmp::Reverse(bytes), key));
    let lines: Vec<String> = kinds
        .iter()
        .take(24)
        .map(|&((w, h, layers, format, what), (count, bytes))| {
            let name = super::format(format).map_or_else(|| format!("dxgi{format}"), |f| format!("{f:?}"));
            let layers = if layers > 1 { format!("x{layers}") } else { String::new() };
            format!("{w}x{h}{layers} {name} {what} {count} ({} MiB)", mib(bytes))
        })
        .collect();
    lines.join(", ")
}

fn blank<B: PresentBackend + DescriptorBackend>(title: &Title<B>) -> String {
    let mut seen = HashSet::new();
    let (mut count, mut host, mut bytes) = (0u64, 0u64, 0u64);
    for t in title.textures.values() {
        if t.blank && t.last.is_some() && seen.insert(Rc::as_ptr(&t.texture)) {
            count += 1;
            host += title.host.backend.texture_bytes(&t.texture);
            bytes += t.info.size as u64;
        }
    }
    format!(
        "blank at their last upload {count} ({} MiB host, {} MiB title)",
        mib(host),
        mib(bytes)
    )
}

/// The view table's entries by kind, the free ones, and of the views of memory (`Placed`, kept
/// for the run) how many distinct addresses and descriptions without the address they hold, and
/// per word of the resource and view descriptions how many distinct values (what makes them
/// distinct).
fn census(list: &mut dyn ExactSizeIterator<Item = &View>, free: usize) -> String {
    let entries = list.len();
    let mut kinds = [0usize; 6];
    let (mut addresses, mut shapes) = (HashSet::new(), HashSet::new());
    let mut words: Vec<HashSet<u32>> = vec![HashSet::new(); 30];
    for view in list {
        let k = match view {
            View::Constant(..) => 0,
            View::Shader(..) => 1,
            View::Unordered(..) => 2,
            View::Sampler(_) => 3,
            View::ConsoleSampler(_) => 4,
            View::Placed(uav, res, d) => {
                addresses.insert((d[10], d[11]));
                let mut shape = *d;
                (shape[10], shape[11]) = (0, 0);
                shapes.insert((*uav, *res, shape));
                for (n, w) in res.iter().chain(d.iter()).enumerate() {
                    words[n].insert(*w);
                }
                5
            }
        };
        kinds[k] += 1;
    }
    let spread: Vec<String> = words
        .iter()
        .enumerate()
        .filter(|(_, w)| w.len() > 1)
        .map(|(n, w)| {
            format!(
                "{}{}={}",
                if n < 14 { "r" } else { "v" },
                if n < 14 { n } else { n - 14 },
                w.len()
            )
        })
        .collect();
    format!(
        "entries {} (constant {}, shader {}, unordered {}, sampler {}, console sampler {}, placed {}), free {free}; placed: {} addresses, {} without the address; distinct values per word: {}",
        entries,
        kinds[0],
        kinds[1],
        kinds[2],
        kinds[3],
        kinds[4],
        kinds[5],
        addresses.len(),
        shapes.len(),
        spread.join(" "),
    )
}

/// Bytes covered by ranges `[start, end)`, each byte once.
fn union_bytes(mut ranges: Vec<(usize, usize)>) -> usize {
    ranges.sort_unstable();
    let (mut total, mut reached) = (0, 0);
    for (start, end) in ranges {
        let start = start.max(reached);
        if end > start {
            total += end - start;
            reached = end;
        }
    }
    total
}

/// Bytes of `[base, base + len)` in memory now (`mincore`, a byte per page of the host's size:
/// counted as 4 KiB pages it said a quarter of the truth on arm64); 0 where it cannot tell.
fn resident_bytes(base: usize, len: usize) -> u64 {
    unsafe extern "C" {
        fn mincore(addr: *const std::ffi::c_void, len: usize, vec: *mut std::ffi::c_char) -> i32;
        fn getpagesize() -> i32;
    }
    if base == 0 || len == 0 {
        return 0;
    }
    // SAFETY: takes nothing and returns the page size.
    let page = (unsafe { getpagesize() }).max(4096) as usize;
    let mut vec = vec![0 as std::ffi::c_char; len.div_ceil(page)];
    // SAFETY: the pool's own mapping, which stays while the host holds the pool; vec has one byte
    // per page.
    if unsafe { mincore(base as *const _, len, vec.as_mut_ptr()) } != 0 {
        return 0;
    }
    vec.iter().filter(|&&v| v & 1 != 0).count() as u64 * page as u64
}

#[cfg(test)]
#[test]
fn union_bytes_counts_overlapping_and_repeated_ranges_once() {
    assert_eq!(
        union_bytes(vec![(0, 10), (5, 15), (20, 30), (20, 30), (22, 25)]),
        25
    );
    assert_eq!(union_bytes(Vec::new()), 0);
}

/// Prefix reads that completed staging. Count logical bytes, including
/// unmapped pages that a full read would have filled with zeros. The totals
/// are sampled while other staging workers may still be adding to them.
pub(super) fn retained_read(full: usize, retained: usize, fresh: bool) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ENABLED.get_or_init(|| baremetal_core::trace_counters::memory_trace_period().is_some()) {
        return;
    }
    static JOBS: AtomicU64 = AtomicU64::new(0);
    static FIRST: AtomicU64 = AtomicU64::new(0);
    static KEPT: AtomicU64 = AtomicU64::new(0);
    static SKIPPED: AtomicU64 = AtomicU64::new(0);
    KEPT.fetch_add(retained as u64, Relaxed);
    SKIPPED.fetch_add((full - retained) as u64, Relaxed);
    if fresh {
        FIRST.fetch_add(1, Relaxed);
    }
    let jobs = JOBS.fetch_add(1, Relaxed) + 1;
    if jobs.is_power_of_two() || jobs.is_multiple_of(1024) {
        tracing::info!(
            jobs,
            first = FIRST.load(Relaxed),
            logical_kept = KEPT.load(Relaxed),
            logical_skipped = SKIPPED.load(Relaxed),
            "retained mip reads so far"
        );
    }
}
