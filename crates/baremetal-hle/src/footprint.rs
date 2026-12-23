//! The process's memory footprint in the log: every few seconds, and at each boot milestone.
//!
//! On a phone the system ends an app whose footprint passes its limit, without a message, so the
//! log has to say how close a run was. `BAREMETAL_FOOTPRINT=<seconds>` sets the period (0: off);
//! unset, it is 5 seconds on iOS and off elsewhere. Lines carry megabytes (MiB):
//!
//! ```text
//! footprint: milestone name="D3D12 device" footprint=612 resident=655 compressed=0 available=5980 peak=612 read=180 written=2 pageins=0
//! footprint: memory footprint=1904 resident=1710 compressed=260 available=4688 peak=1911 read=420 written=3 pageins=12
//! ```
//!
//! `read` and `written` are the process's storage traffic so far (MiB) and `pageins` the faults
//! served from storage: what file-backed page pools cost (`BAREMETAL_POOL_BACKING=file`).
//! `footprint` is what the limit counts (dirty and compressed pages, and the GPU memory the
//! process holds); `available` is what is left before the limit (iOS only). A warning is logged
//! each time `available` falls through 1024, 512 and 256.
//!
//! A second line says where the footprint is, as far as this layer can tell (MiB):
//!
//! ```text
//! footprint: parts internal=1180 compressed=2539 gpu_and_other=1537 graphics=0 heap=410 heap_held=520 heap_blocks=1204311 pools=31 pool_mib=7686 pool_resident=600 pool_paged=2100 pool_scan_ms=40 dstorage_running=3 dstorage_staged_kib=180 decommit_dropped=900 decommit_untouched=40 decommit_written=0 zeroing=drop
//! ```
//!
//! `internal` is anonymous memory in physical memory, `compressed` what the compressor holds of
//! it; `gpu_and_other` is the footprint less those two: memory the GPU driver holds for the
//! process, page tables and purgeable memory (`graphics` is the part the kernel tags as
//! graphics). `heap` is the host heap in use and `heap_held` what the allocator holds for it.
//! `pool_resident` and `pool_paged` are the title's page pools (`pool_mib` of address space in
//! `pools` pools) as far as they were written to: pages in memory, and pages the compressor (or
//! a pool's file) holds. Their sum is what the title has touched and not given back.
//! `heap_blocks` counts the blocks in use: what a growth of the heap comes to a block says whether
//! small ones or large ones grew. `buffer_views_kept` of them are textures the title's typed buffer
//! views are shown through, kept for the next time (at most `BAREMETAL_TEXBUF_KEPT`; two blocks,
//! some 1.2 KiB each), of `buffer_views_made` since launch.
//! `rust_large` is the live blocks of 128 KiB and more that Rust code asked for; `xmem_heap` the
//! title's `XMemAllocDefault` blocks on the host heap, part of it; `apu_heap` the title's audio
//! heap (its blocks of 1 MiB and more are mappings of their own, outside the host heap);
//! `pack_cache` the packed-data reader's. `stream_used`, `stream_budget` and `stream_peak` are
//! the title's own count of its pool of streamed textures and geometry, its budget
//! (`BAREMETAL_STREAM_BUDGET_MIB`) and the use's peak; `stream_starved` says it refused a request
//! for the budget since its last frame. `stream_given_back` is the MiB of that pool given back to
//! the system after the title's pager let them go (`BAREMETAL_STREAM_GIVE_BACK`), `stream_let_go`
//! those waiting their turn, `give_back_calls`, `give_back_failed` and `give_back_ms` the calls
//! and their time, `give_back_kept` the MiB of the first 64 calls still in memory right after,
//! `give_back_held` the MiB left alone because a GPU buffer covered them, counted each time they
//! came due (all -1 while nothing is given back). A line that counted the pools' pages is
//! preceded by `footprint: pools of 64 MiB and more`: each pool's MiB in memory of its size. Every sixth line is followed by `footprint: heap`
//! lines: those blocks by size, and the places that hold the most (`heap_watch`). With minutes in
//! `BAREMETAL_HEAP_OWNERS_KIB` all blocks are counted by kind now and then (`heap_kinds`).
//! `decommit_*` is what became of pool pages the title decommitted (`zeroing`: how they are
//! zeroed, `BAREMETAL_DECOMMIT_ZERO`). Counting the pools' pages costs a lookup per page
//! (`pool_scan_ms`); when that passes 200 ms it is done on every fourth line or rarer
//! (`scan_now`), from a thread below the title's.
//!
//! A third line is the phone's memory as a whole, every process and the kernel (MiB):
//!
//! ```text
//! footprint: phone free=310 wired=8950 active=1200 inactive=900 speculative=40 file_backed=1500 anonymous=600 compressor=300 purgeable=20 throttled=0 pageins=120 pageouts=0 swapouts=0
//! ```
//!
//! `wired` is memory nothing can page out or compress: the kernel's, and pages a driver holds for
//! its work (the GPU driver holds the pool pages the GPU's buffers wrap while work uses them).
//! File-backed pools do not count in `footprint`, so a phone can run out of pages it can free
//! with this process far under its limit and no memory warning: then everything that needs a page
//! waits in the kernel. `pageins`, `pageouts` and `swapouts` are the MiB paged since the line
//! before (-1 on the first), all processes.

use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(target_vendor = "apple")]
use baremetal_platform::mem;

/// The lowest warning step `available` has fallen through so far (MiB; `u64::MAX`: none).
static WARNED_BELOW: AtomicU64 = AtomicU64::new(u64::MAX);
const WARN_STEPS_MB: [u64; 3] = [1024, 512, 256];

/// The period from the switch's value: `None` is off.
fn period_of(raw: Option<&str>, phone: bool) -> Option<u64> {
    match raw.map(str::trim) {
        None | Some("") => phone.then_some(5),
        Some(v) => match v.parse::<u64>() {
            Ok(0) => None,
            Ok(n) => Some(n),
            // Set, but not a number: the default period.
            Err(_) => Some(5),
        },
    }
}

fn period() -> Option<u64> {
    let raw = baremetal_core::switches::FOOTPRINT.var().ok();
    period_of(raw.as_deref(), cfg!(target_os = "ios"))
}

/// The warning step `available` is under, if it has not been warned about yet.
fn warning_step(available_mb: u64, warned_below: u64) -> Option<u64> {
    WARN_STEPS_MB
        .iter()
        .copied()
        .filter(|&step| available_mb < step && step < warned_below)
        .min()
}

#[cfg(target_vendor = "apple")]
fn log(milestone: Option<&str>) {
    let mb = |bytes: usize| (bytes >> 20) as u64;
    let footprint = mb(mem::footprint());
    if footprint == 0 {
        // The system refused the query.
        return;
    }
    let (resident, compressed) = (mb(mem::resident()), mb(mem::compressed()));
    // The kernel's own lifetime maximum, so a spike between two lines still shows.
    let peak = mb(mem::footprint_peak()).max(footprint);
    let available = mem::available().map(mb);
    // -1: the system gives no such number here (macOS).
    let left = available.map_or(-1, |a| a as i64);
    // Storage traffic so far: with file-backed pools (`BAREMETAL_POOL_BACKING=file`) `written`
    // is dirty pages the system wrote out and `pageins` the faults that read pages back.
    let io = mem::disk_io().unwrap_or_default();
    let (read, written, pageins) = (io.bytes_read >> 20, io.bytes_written >> 20, io.pageins);
    match milestone {
        Some(name) => tracing::info!(
            name,
            footprint,
            resident,
            compressed,
            available = left,
            peak,
            read,
            written,
            pageins,
            "footprint: milestone"
        ),
        None => tracing::info!(
            footprint,
            resident,
            compressed,
            available = left,
            peak,
            read,
            written,
            pageins,
            "footprint: memory"
        ),
    }
    let scan = scan_now(
        LAST_SCAN_MS.load(Ordering::Relaxed),
        LINES_SINCE_SCAN.load(Ordering::Relaxed),
    );
    LINES_SINCE_SCAN.store(
        if scan {
            0
        } else {
            LINES_SINCE_SCAN.load(Ordering::Relaxed) + 1
        },
        Ordering::Relaxed,
    );
    log_parts(footprint, compressed, scan);
    log_phone();
    if milestone.is_none()
        && PARTS_LINES
            .fetch_add(1, Ordering::Relaxed)
            .is_multiple_of(6)
    {
        log_heap();
    }
    if let Some(available) = available
        && let Some(step) = warning_step(available, WARNED_BELOW.load(Ordering::Relaxed))
    {
        WARNED_BELOW.store(step, Ordering::Relaxed);
        tracing::warn!(
            available,
            footprint,
            below = step,
            "footprint: close to the system's memory limit"
        );
    }
}

/// The anonymous stream pool's MiB in memory (high half) and compressed (low half) at the last scan.
#[cfg(target_vendor = "apple")]
static STREAM_ANON: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The second line: where the footprint is ([module docs](self)). `scan`: count the pools' pages.
#[cfg(target_vendor = "apple")]
fn log_parts(footprint: u64, compressed: u64, scan: bool) {
    use crate::modules::{dstorage, xmem_physical};
    use baremetal_core::trace_counters::{BUFFER_VIEWS_KEPT, BUFFER_VIEWS_MADE};
    let mb = |bytes: usize| (bytes >> 20) as u64;
    let counts = mem::vm_counts();
    let internal = mb(counts.internal);
    let (heap_blocks, heap, heap_held) = mem::heap().map_or((0, 0, 0), |(blocks, used, held)| (blocks, mb(used), mb(held)));
    let pools = xmem_physical::pools();
    let pool_mib: u64 = pools.iter().map(|p| mb(p.len)).sum();
    // -1: not counted on this line.
    let (mut resident, mut paged, mut scan_ms) = (-1i64, -1i64, -1i64);
    if scan {
        use std::fmt::Write as _;
        let began = std::time::Instant::now();
        let (mut r, mut p) = (0usize, 0usize);
        let mut each = String::new();
        // The title pager's pool, if it is anonymous (`BAREMETAL_POOL_BACKING=file-below:<MiB>`).
        let pager = xmem_physical::pager_view().map(|(info, _, _)| info.id);
        for pool in pools.iter().filter(|p| p.base != 0) {
            // A pool released since the list was taken is refused by the system: left out.
            if let Some(t) = mem::touched(pool.base, pool.len) {
                r += t.resident;
                p += t.paged_out;
                if pool.len >= 64 << 20 {
                    let _ = write!(each, " {}/{}", mb(t.resident), mb(pool.len));
                }
                if Some(pool.id) == pager && !pool.file_backed {
                    STREAM_ANON.store((mb(t.resident) << 32) | mb(t.paged_out), Ordering::Relaxed);
                }
            }
        }
        tracing::info!(
            "footprint: pools of 64 MiB and more, MiB in memory of MiB, in the order the title made them:{each}"
        );
        scan_ms = began.elapsed().as_millis() as i64;
        (resident, paged) = (mb(r) as i64, mb(p) as i64);
        LAST_SCAN_MS.store(scan_ms as u64, Ordering::Relaxed);
    }
    let (running, staged) = dstorage::in_flight();
    let rust_large: u64 = crate::heap_watch::classes()
        .iter()
        .map(|&(_, bytes)| bytes)
        .sum();
    let (xmem_blocks, xmem_heap, xmem_pooled) = crate::modules::xmem::host_heap();
    let file_pools = pools.iter().filter(|p| p.file_backed).count();
    // The title's pool of streamed memory as it counts it (`BAREMETAL_STREAM_BUDGET_MIB`); -1: not known.
    let stream = crate::modules::stream_budget::figures();
    let [stream_used, stream_budget, stream_peak] =
        stream.map_or([-1i64; 3], |(f, _)| f.map(|bytes| (bytes >> 20) as i64));
    let stream_starved = stream.is_some_and(|(_, starved)| starved);
    // The anonymous stream pool's pages against the title's use of it: what it holds past its use
    // stays in the footprint (give-back is for file pools only), counted at the last scan.
    if scan
        && let Some(id) = xmem_physical::pager_view().map(|(info, _, _)| info.id)
        && pools.iter().any(|p| p.id == id && !p.file_backed)
    {
        let packed = STREAM_ANON.load(Ordering::Relaxed);
        let (in_memory, compressed) = (packed >> 32, packed & 0xFFFF_FFFF);
        tracing::info!(
            in_memory,
            compressed,
            touched = in_memory + compressed,
            stream_used,
            stream_budget,
            "footprint: the stream pool is anonymous memory (BAREMETAL_POOL_BACKING=file-below): MiB in memory and compressed against the title's use of it; what is past the use stays in the footprint until its pager hands the pages out again"
        );
    }
    if let Some(([used, budget, _], starved)) = stream {
        crate::modules::stream_budget::note_starved(starved, used, budget);
    }
    // Pages the title's pager let go, given back (`BAREMETAL_STREAM_GIVE_BACK`); -1: none in this run.
    let back = crate::modules::stream_give_back::figures();
    let back = |f: fn(&crate::modules::stream_give_back::Figures) -> u64| back.as_ref().map_or(-1, |b| f(b) as i64);
    let (dropped, untouched, written) = xmem_physical::decommit_zeroed();
    let zeroing = if mem::zero_drop_failed() {
        "write (the host's drop did not zero)"
    } else {
        mem::ZeroMethod::configured().name()
    };
    tracing::info!(
        internal,
        compressed,
        gpu_and_other = footprint.saturating_sub(internal + compressed),
        graphics = mb(counts.graphics),
        heap,
        heap_held,
        heap_blocks,
        buffer_views_kept = BUFFER_VIEWS_KEPT.load(Ordering::Relaxed),
        buffer_views_made = BUFFER_VIEWS_MADE.load(Ordering::Relaxed),
        rust_large = rust_large >> 20,
        alloc_refused = crate::heap_watch::refused().0,
        alloc_retried = crate::heap_watch::refused().1,
        xmem_heap = xmem_heap >> 20,
        xmem_heap_blocks = xmem_blocks,
        xmem_pooled = xmem_pooled >> 20,
        apu_heap = crate::modules::audio::apu_heap_bytes() >> 20,
        pack_cache = crate::modules::gpk::cache_use().bytes >> 20,
        pools = pools.len(),
        file_pools,
        pool_mib,
        pool_resident = resident,
        pool_paged = paged,
        pool_scan_ms = scan_ms,
        stream_used,
        stream_budget,
        stream_peak,
        stream_starved,
        stream_given_back = back(|b| b.given_mib),
        stream_let_go = back(|b| b.waiting_mib),
        give_back_calls = back(|b| b.calls),
        give_back_failed = back(|b| b.failed),
        give_back_ms = back(|b| b.ms),
        give_back_kept = back(|b| b.kept_mib),
        give_back_held = back(|b| b.held_mib),
        dstorage_running = running,
        dstorage_staged_kib = staged >> 10,
        decommit_dropped = dropped >> 20,
        decommit_untouched = untouched >> 20,
        decommit_written = written >> 20,
        zeroing,
        "footprint: parts"
    );
}

/// The third line: the phone's memory as a whole ([module docs](self)).
#[cfg(target_vendor = "apple")]
fn log_phone() {
    static BEFORE: std::sync::Mutex<Option<mem::HostMemory>> = std::sync::Mutex::new(None);
    let Some(now) = mem::host_memory() else {
        return;
    };
    let mut before = BEFORE.lock().unwrap_or_else(|e| e.into_inner());
    let page = mem::page_size() as u64;
    // MiB paged since the last line; -1 on the first.
    let since = |f: fn(&mem::HostMemory) -> u64| {
        before
            .as_ref()
            .map_or(-1, |b| ((f(&now).saturating_sub(f(b)) * page) >> 20) as i64)
    };
    tracing::info!(
        free = now.free >> 20,
        wired = now.wired >> 20,
        active = now.active >> 20,
        inactive = now.inactive >> 20,
        speculative = now.speculative >> 20,
        file_backed = now.file_backed >> 20,
        anonymous = now.anonymous >> 20,
        compressor = now.compressor >> 20,
        purgeable = now.purgeable >> 20,
        throttled = now.throttled >> 20,
        pageins = since(|m| m.pageins),
        pageouts = since(|m| m.pageouts),
        swapouts = since(|m| m.swapouts),
        "footprint: phone"
    );
    *before = Some(now);
}

/// How many places that hold large blocks are named at most, and from how many bytes of them on. A run
/// that follows blocks under 1 MiB (`BAREMETAL_HEAP_OWNERS_KIB`) looks for owners of little each.
#[cfg(any(target_vendor = "apple", test))]
fn named_owners(followed_from: usize) -> (usize, u64) {
    if followed_from < 1 << 20 { (40, 1 << 20) } else { (12, 8 << 20) }
}

/// `BAREMETAL_HEAP_OWNERS_KIB`: the size from which heap blocks are followed (KiB), and after a comma the
/// minutes between two counts of all blocks by kind (`heap_kinds`; none without).
#[cfg(any(target_vendor = "apple", test))]
fn heap_owners(raw: &str) -> (Option<usize>, Option<u64>) {
    let (kib, minutes) = raw.split_once(',').unwrap_or((raw, ""));
    (kib.trim().parse().ok(), minutes.trim().parse().ok().filter(|&m| m != 0))
}

/// Follows heap blocks from the size [`heap_owners`] gives; returns its minutes.
#[cfg(target_vendor = "apple")]
fn follow_heap_owners() -> Option<u64> {
    let (kib, minutes) = heap_owners(&baremetal_core::switches::HEAP_OWNERS_KIB.var().ok()?);
    if let Some(kib) = kib {
        let from = crate::heap_watch::follow_from(kib.saturating_mul(1024));
        tracing::info!(from_kib = from >> 10, "footprint: heap blocks are followed by the place that asked for them from this size");
    }
    minutes
}

/// Every sixth line: the host heap's large blocks by size, and the places that hold the most.
#[cfg(target_vendor = "apple")]
fn log_heap() {
    use std::fmt::Write as _;
    let names = ["128K", "1M", "4M", "16M", "64M"];
    let mut classes = String::new();
    for (name, (blocks, bytes)) in names.iter().zip(crate::heap_watch::classes()) {
        let _ = write!(
            classes,
            " from {name}: {blocks} blocks {} MiB;",
            bytes >> 20
        );
    }
    tracing::info!("footprint: heap large blocks made by Rust code, live, by size:{classes}");
    let (most, from_bytes) = named_owners(crate::heap_watch::followed_from());
    let (places, unplaced) = crate::heap_watch::places(most);
    for place in places.iter().filter(|p| p.live_bytes >= from_bytes) {
        let mut at = String::new();
        #[cfg(target_arch = "aarch64")]
        for (i, &frame) in place
            .frames
            .iter()
            .take_while(|&&f| f != 0)
            .take(7)
            .enumerate()
        {
            if i > 0 {
                at.push_str(" < ");
            }
            crate::stall::host_frame(&mut at, frame);
        }
        tracing::info!(
            live_mib = place.live_bytes >> 20,
            made = place.made,
            made_mib = place.made_bytes >> 20,
            "footprint: heap owner (blocks of {} KiB and more asked for at): {at}",
            crate::heap_watch::followed_from() >> 10
        );
    }
    if unplaced != 0 {
        tracing::info!(
            unplaced,
            "footprint: heap blocks that could not be followed (their owners' live figures are too high)"
        );
    }
}

#[cfg(target_vendor = "apple")]
static PARTS_LINES: AtomicU64 = AtomicU64::new(0);

/// How long the last count of the pools' pages took, and how many lines since one was made.
#[cfg(target_vendor = "apple")]
static LAST_SCAN_MS: AtomicU64 = AtomicU64::new(0);
#[cfg(target_vendor = "apple")]
static LINES_SINCE_SCAN: AtomicU64 = AtomicU64::new(0);

/// Whether this line counts the pools' pages: always while a count is quick; once one took
/// longer than 200 ms, every fourth line, or rarer for a slower count, so that counting costs
/// about one in fifty of the five-second lines' time (a count of 810 ms, as world entry's in the
/// 2314 build, every ninth line).
fn scan_now(last_ms: u64, lines_since: u64) -> bool {
    last_ms <= 200 || lines_since + 1 >= last_ms.div_ceil(100).max(4)
}

#[cfg(not(target_vendor = "apple"))]
fn log(_milestone: Option<&str>) {}

/// Starts the periodic line, once (later calls do nothing). Called by the first milestone, so a
/// host that never calls it still gets the lines from the first title call on.
pub fn start() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let Some(seconds) = period() else {
            return;
        };
        // 1 MiB unless set; a lower size names more owners and walks more stacks.
        #[cfg(target_vendor = "apple")]
        let minutes = follow_heap_owners();
        let spawned = std::thread::Builder::new()
            .name("footprint".into())
            .spawn(move || {
                // Below the title's threads: a count of the pools' pages can take most of a second.
                #[cfg(target_vendor = "apple")]
                crate::thread_class::bookkeeping();
                #[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
                let mut kinds = minutes.map(crate::heap_kinds::Counts::every);
                loop {
                    log(None);
                    #[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
                    if let Some(kinds) = &mut kinds {
                        kinds.if_due();
                    }
                    std::thread::sleep(std::time::Duration::from_secs(seconds));
                }
            });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "footprint: no thread for the periodic line");
        }
    });
}

/// Logs the footprint at a named point of the boot, the first time that name is given.
/// Nothing when the switch is off.
pub fn milestone(name: &'static str) {
    static SEEN: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    {
        let mut seen = SEEN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if seen.contains(&name) {
            return;
        }
        seen.push(name);
    }
    if period().is_none() {
        return;
    }
    start();
    log(Some(name));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pools_are_counted_on_every_line_until_a_count_is_slow() {
        assert!(scan_now(0, 0));
        assert!(scan_now(200, 0));
        assert!(!scan_now(201, 0));
        assert!(!scan_now(300, 2));
        assert!(scan_now(300, 3));
        assert!(!scan_now(900, 7));
        assert!(scan_now(900, 8));
    }

    #[test]
    fn a_run_that_follows_small_owners_names_them_and_counts_all_blocks_when_told_to() {
        assert_eq!(heap_owners("128"), (Some(128), None));
        assert_eq!(heap_owners(" 128 , 5 "), (Some(128), Some(5)));
        assert_eq!(heap_owners(",5"), (None, Some(5)));
        assert_eq!(heap_owners("128,0"), (Some(128), None));
        assert_eq!(heap_owners("on"), (None, None));
        // 26 MiB of one run came in blocks of some hundred KiB that no line named.
        assert_eq!(named_owners(1 << 20), (12, 8 << 20));
        assert_eq!(named_owners(128 << 10), (40, 1 << 20));
    }

    #[test]
    fn the_period_is_five_seconds_on_a_phone_and_off_elsewhere_unless_set() {
        assert_eq!(period_of(None, true), Some(5));
        assert_eq!(period_of(None, false), None);
        assert_eq!(period_of(Some(""), false), None);
        assert_eq!(period_of(Some("0"), true), None);
        assert_eq!(period_of(Some(" 30 "), false), Some(30));
        assert_eq!(period_of(Some("on"), false), Some(5));
    }

    #[test]
    fn each_warning_step_is_reported_once_on_the_way_down() {
        assert_eq!(warning_step(2000, u64::MAX), None);
        assert_eq!(warning_step(900, u64::MAX), Some(1024));
        assert_eq!(warning_step(900, 1024), None);
        assert_eq!(warning_step(400, 1024), Some(512));
        // Straight to the bottom: the lowest step it is under.
        assert_eq!(warning_step(100, u64::MAX), Some(256));
        assert_eq!(warning_step(100, 256), None);
    }
}
