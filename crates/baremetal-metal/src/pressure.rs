//! Memory pressure: raised by whoever learns of it, taken by the host at its next submission.
//!
//! Three sources. The system's memory warning, which the app passes on with [`system_warning`]
//! (any thread; it only sets a flag). A command buffer the GPU failed for want of memory
//! (`MTLCommandBufferErrorOutOfMemory`), raised from its completion handler. And a host
//! allocation the allocator refused, where the host can put its work off ([`allocation_refused`]). The native host
//! takes the flag where it keeps its texture copies to their budget, and gives up what it may.
//! A phone ends an app whose GPU memory the system cannot find room for, well under the app's own
//! memory limit: what is held idle here is what it has to give.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

/// The system warned the app (`didReceiveMemoryWarning`).
const WARNING: u32 = 1;
/// The GPU failed a command buffer for want of memory.
const GPU: u32 = 2;
/// The allocator refused a host allocation.
const ALLOCATION: u32 = 4;
/// The least time between two releases: warnings and failures come in bursts.
const APART_MS: u64 = 1_000;

static RAISED: AtomicU32 = AtomicU32::new(0);
/// When [`take`] last gave a pressure out, in ms since the first call, plus one (0: never).
static TAKEN: AtomicU64 = AtomicU64::new(0);
/// How often each source raised it, for the release's log line.
static COUNTS: [AtomicU32; 3] = [AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0)];

/// What was raised since the last release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pressure {
    /// Memory warnings from the system.
    pub warnings: u32,
    /// Command buffers the GPU failed for want of memory.
    pub gpu_failures: u32,
    /// Host allocations the allocator refused.
    pub refused_allocations: u32,
}

/// The app's entry: call it when the system sends a memory warning. Safe on any thread.
pub fn system_warning() {
    TOTAL.fetch_add(1, Relaxed);
    HARD_TOTAL.fetch_add(1, Relaxed);
    COUNTS[0].fetch_add(1, Relaxed);
    RAISED.fetch_or(WARNING, Relaxed);
}

/// Memory warnings, GPU out-of-memory failures and refused allocations so far, whoever took them:
/// for a reader that must not take the pressure from the host (`render_warm` stops at the first).
/// Never reset, unlike the counts [`take`] gives out: one raised and taken between two looks of
/// such a reader is still seen.
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
pub(crate) fn raised_so_far() -> u32 {
    HARD_TOTAL.load(Relaxed)
}

/// A command buffer failed with `MTLCommandBufferErrorOutOfMemory`.
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
pub(crate) fn gpu_out_of_memory() {
    TOTAL.fetch_add(1, Relaxed);
    GPU_TOTAL.fetch_add(1, Relaxed);
    HARD_TOTAL.fetch_add(1, Relaxed);
    COUNTS[1].fetch_add(1, Relaxed);
    RAISED.fetch_or(GPU, Relaxed);
}

/// The host runs low on memory before the system has warned (`hle`'s relief at its threshold).
/// Pool set relief and unused warm compute states observe it. Texture copies
/// stay until a real warning. Safe on any thread.
pub fn running_low() {
    TOTAL.fetch_add(1, Relaxed);
}

/// Every pressure so far, running low included, and the GPU's out-of-memory failures alone:
/// never reset ([`take`] resets what it gives out), so a reader that compares sees each new one.
static TOTAL: AtomicU32 = AtomicU32::new(0);
static GPU_TOTAL: AtomicU32 = AtomicU32::new(0);
/// Without running low.
static HARD_TOTAL: AtomicU32 = AtomicU32::new(0);

/// Pressures of every kind so far, running low included: what the pool set's relief acts on.
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
pub(crate) fn relief_asked_so_far() -> u32 {
    TOTAL.load(Relaxed)
}

/// Command buffers the GPU failed for want of memory, so far.
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
pub(crate) fn gpu_failures_so_far() -> u32 {
    GPU_TOTAL.load(Relaxed)
}

/// The allocator refused a host allocation that its caller puts off instead of ending the app.
/// Safe on any thread.
pub fn allocation_refused() {
    TOTAL.fetch_add(1, Relaxed);
    HARD_TOTAL.fetch_add(1, Relaxed);
    COUNTS[2].fetch_add(1, Relaxed);
    RAISED.fetch_or(ALLOCATION, Relaxed);
}

/// The pressure raised since the last release, if any and if the last release is a second old.
/// The caller releases what it can.
pub fn take() -> Option<Pressure> {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let now = START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64;
    take_at(&RAISED, &TAKEN, &COUNTS, now)
}

fn take_at(raised: &AtomicU32, taken: &AtomicU64, counts: &[AtomicU32; 3], now_ms: u64) -> Option<Pressure> {
    if raised.load(Relaxed) == 0 {
        return None;
    }
    let last = taken.load(Relaxed);
    if last != 0 && now_ms + 1 < last + APART_MS {
        return None;
    }
    taken.store(now_ms + 1, Relaxed);
    raised.store(0, Relaxed);
    Some(Pressure {
        warnings: counts[0].swap(0, Relaxed),
        gpu_failures: counts[1].swap(0, Relaxed),
        refused_allocations: counts[2].swap(0, Relaxed),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pressure_is_given_out_once_and_not_twice_within_a_second() {
        let (raised, taken, counts) = (AtomicU32::new(0), AtomicU64::new(0), [const { AtomicU32::new(0) }; 3]);
        assert_eq!(take_at(&raised, &taken, &counts, 0), None, "nothing raised");
        raised.fetch_or(WARNING, Relaxed);
        counts[0].fetch_add(1, Relaxed);
        assert_eq!(take_at(&raised, &taken, &counts, 5), Some(Pressure { warnings: 1, gpu_failures: 0, refused_allocations: 0 }));
        assert_eq!(take_at(&raised, &taken, &counts, 6), None, "taken");
        // A burst of failures right after: held until a second has passed, then given as one.
        for _ in 0..20 {
            raised.fetch_or(GPU, Relaxed);
            counts[1].fetch_add(1, Relaxed);
        }
        assert_eq!(take_at(&raised, &taken, &counts, 400), None);
        assert_eq!(take_at(&raised, &taken, &counts, 1_004), None);
        assert_eq!(take_at(&raised, &taken, &counts, 1_005), Some(Pressure { warnings: 0, gpu_failures: 20, refused_allocations: 0 }));
        assert_eq!(take_at(&raised, &taken, &counts, 5_000), None);
        // A refused allocation is pressure too, counted apart.
        raised.fetch_or(ALLOCATION, Relaxed);
        counts[2].fetch_add(1, Relaxed);
        assert_eq!(take_at(&raised, &taken, &counts, 6_100), Some(Pressure { warnings: 0, gpu_failures: 0, refused_allocations: 1 }));
    }

    #[test]
    fn a_warning_the_host_has_taken_is_still_counted_for_the_warm_ups() {
        let before = raised_so_far();
        running_low();
        assert_eq!(raised_so_far(), before, "running low is no warning");
        system_warning();
        // Whether or not the host's second since its last release is over, it takes it at some time.
        COUNTS.iter().for_each(|c| c.store(0, Relaxed));
        assert_eq!(raised_so_far(), before + 1);
    }
}
