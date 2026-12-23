//! What the host can give back when the system says memory is short.
//!
//! A phone warns an app before it ends it. [`memory_warning`] is what an application calls from that warning: it
//! returns at once, and a thread of its own then gives back what this layer holds that it can do without, and logs
//! the amounts:
//!
//! - the packed-data reader's cache of decoded data (it fills again as the title reads);
//! - the free memory the allocator keeps for reuse;
//! - the pages of file-backed page pools that are in physical memory: the system is asked to write the dirty ones
//!   to their files and drop them. They do not count in the app's footprint, but they are the phone's memory all the
//!   same, and a phone that runs short ends the app whatever its footprint. Pages come back, slowly, when the title
//!   touches them again. Anonymous pools are left alone: the system compresses them itself.
//!
//! ```text
//! memory warning: gave back pack cache 31 MiB, allocator 12 MiB, file pools 2210 of 2400 MiB in memory; footprint 3523 -> 3470 MiB, available 3132 -> 3185 MiB, 180 ms
//! ```
//!
//! Warnings come in bursts; one that arrives within ten seconds of the last one that was acted on is counted and
//! not acted on again.
//!
//! **Before the warning, and when an allocation is refused.** A standby thread ([`start`]) also gives back:
//! - when the system refuses one of our allocations (the allocator wakes it, [`allocation_refused`]): everything
//!   above, at once, while the allocator waits and tries again (`heap_watch`);
//! - when available memory falls under [`LOW`], before any warning: the cheap steps (pack cache, the allocator's
//!   free pages), at most every [`PROACTIVE_APART`] seconds; under [`CRITICAL`] the file pools' pages too.
//!
//! Launch 1797653570 got four warnings and was still ended at 6,612 MB. At the warnings the phone dropped our wired
//! GPU memory, and Metal's own allocations then counted in our footprint (gpu-gal). Acting earlier keeps the phone
//! above the point where that happens. File-pool pageout adds I/O, which world entry is short of, so the early pass
//! leaves it to the critical level. Each pass also tells the GPU side, at most every ten seconds
//! (`pressure::running_low`): the pool set's relief then lets idle pool buffers leave the queues' set.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use baremetal_platform::mem;

use crate::modules::{gpk, xmem_physical};

/// Seconds between two warnings that are acted on.
const APART: u64 = 10;

static RUNNING: AtomicBool = AtomicBool::new(false);
/// Warnings since the process started, and those not acted on since the last line.
static WARNINGS: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);

fn started() -> Instant {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    *START.get_or_init(Instant::now)
}

/// Seconds since the process first asked, plus one, of the last warning acted on (0: none yet).
static LAST: AtomicU64 = AtomicU64::new(0);

/// Whether a warning at `now` is acted on, given the last one that was (both in seconds, 0 for none).
fn due(now: u64, last: u64) -> bool {
    last == 0 || now >= last + APART
}

/// What one round gave back, in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Released {
    pub pack_cache: usize,
    pub allocator: usize,
    /// File-backed pool pages in physical memory before and after the system was asked to move them out.
    pub pools_before: usize,
    pub pools_after: usize,
}

/// Gives back what can be given back, now, on the calling thread.
pub fn release() -> Released {
    let mut r = release_cheap();
    for pool in xmem_physical::pools()
        .iter()
        .filter(|p| p.file_backed && p.base != 0)
    {
        let Some(before) = mem::touched(pool.base, pool.len) else {
            continue;
        };
        r.pools_before += before.resident;
        // SAFETY: the pool's own mapping, which lives until the pool is released; a pool released meanwhile is
        // refused by the system, which changes nothing.
        unsafe { mem::page_out(pool.base, pool.len) };
        r.pools_after += mem::touched(pool.base, pool.len).map_or(before.resident, |t| t.resident);
    }
    r
}

/// The cheap steps of [`release`]: the pack cache and the allocators' free pages; no I/O.
fn release_cheap() -> Released {
    let cache = gpk::cache_use();
    gpk::set_cache_budget(0);
    gpk::set_cache_budget(cache.budget);
    Released { pack_cache: cache.bytes, allocator: mem::heap_relief(), ..Released::default() }
}

/// Available memory under which the standby thread gives back the cheap steps before any warning.
pub(crate) const LOW: usize = 600 << 20;
/// Available memory under which it gives back the file pools' pages too.
pub(crate) const CRITICAL: usize = 300 << 20;
/// Seconds between two passes the standby thread makes of its own accord.
pub(crate) const PROACTIVE_APART: u64 = 10;

/// What the standby thread gives back at one look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pass {
    /// The pack cache and the allocators' free pages.
    Cheap,
    /// [`release`]: the file pools' pages too.
    Full,
}

/// The pass at a look: `available` memory now (unknown: none of its own accord), seconds since its last pass of
/// its own accord, and whether an allocation was refused since the last look (always a full pass).
pub(crate) fn pass_for(available: Option<usize>, since_last: Option<u64>, refused: bool) -> Option<Pass> {
    if refused {
        return Some(Pass::Full);
    }
    let available = available?;
    if available >= LOW || since_last.is_some_and(|s| s < PROACTIVE_APART) {
        return None;
    }
    Some(if available < CRITICAL { Pass::Full } else { Pass::Cheap })
}

/// Whether a pass at `now` tells the GPU side the host runs low, given when it last did (both as in [`due`]: seconds
/// since the process first asked, plus one; 0 for never); `told` becomes `now` when it does.
fn tell_gpu(now: u64, told: &mut u64) -> bool {
    let due = due(now, *told);
    if due {
        *told = now;
    }
    due
}

/// The standby thread, once started.
static STANDBY: std::sync::OnceLock<std::thread::Thread> = std::sync::OnceLock::new();
/// An allocation was refused since the standby thread last looked.
static REFUSED: AtomicBool = AtomicBool::new(false);

/// For the allocator, when the system refused one of its requests: the standby thread gives back at once.
/// Allocates nothing and takes no lock (an atomic store and an unpark).
pub(crate) fn allocation_refused() {
    REFUSED.store(true, Ordering::Release);
    if let Some(standby) = STANDBY.get() {
        standby.unpark();
    }
}

/// Starts the standby thread (module docs), once. Call it when the title starts.
pub(crate) fn start() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new().name("memory-standby".into()).spawn(|| {
            let _ = STANDBY.set(std::thread::current());
            let mut last: Option<Instant> = None;
            let mut told = 0;
            loop {
                std::thread::park_timeout(std::time::Duration::from_secs(1));
                let refused = REFUSED.swap(false, Ordering::AcqRel);
                let since = last.map(|t| t.elapsed().as_secs());
                let Some(pass) = pass_for(mem::available(), since, refused) else {
                    continue;
                };
                // A warning's pass is giving back now: this look has nothing to add.
                if RUNNING.swap(true, Ordering::SeqCst) {
                    continue;
                }
                let (footprint, available, began) = (mem::footprint(), mem::available(), Instant::now());
                let r = if pass == Pass::Full { release() } else { release_cheap() };
                RUNNING.store(false, Ordering::SeqCst);
                if !refused {
                    last = Some(Instant::now());
                }
                let gpu_told = tell_gpu(started().elapsed().as_secs() + 1, &mut told);
                #[cfg(target_vendor = "apple")]
                if gpu_told {
                    baremetal_gpu::running_low();
                }
                let mb = |bytes: usize| bytes >> 20;
                let left = |a: Option<usize>| a.map_or(-1, |a| mb(a) as i64);
                tracing::warn!(
                    "memory {}: gave back pack cache {} MiB, allocator {} MiB, file pools {} of {} MiB in memory; footprint {} -> {} MiB, available {} -> {} MiB, {} ms{}",
                    if refused { "refused an allocation" } else if pass == Pass::Full { "critical (before any warning)" } else { "low (before any warning)" },
                    mb(r.pack_cache),
                    mb(r.allocator),
                    mb(r.pools_before.saturating_sub(r.pools_after)),
                    mb(r.pools_before),
                    mb(footprint),
                    mb(mem::footprint()),
                    left(available),
                    left(mem::available()),
                    began.elapsed().as_millis(),
                    if gpu_told { "; the GPU's pool relief asked" } else { "" },
                );
            }
        });
        if let Err(e) = spawned {
            tracing::warn!("memory: the standby relief thread did not start: {e}");
        }
    });
}

/// The system's memory warnings since the process started.
pub(crate) fn warnings() -> u64 {
    WARNINGS.load(Ordering::Relaxed)
}

/// The system says memory is short (module docs). Callable from any thread, the main one included: returns at once.
pub fn memory_warning() {
    let n = WARNINGS.fetch_add(1, Ordering::Relaxed) + 1;
    let now = started().elapsed().as_secs() + 1;
    if !due(now, LAST.load(Ordering::Relaxed)) || RUNNING.swap(true, Ordering::SeqCst) {
        SKIPPED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    LAST.store(now, Ordering::Relaxed);
    let spawned = std::thread::Builder::new().name("memory-relief".into()).spawn(move || {
        let mb = |bytes: usize| bytes >> 20;
        let began = Instant::now();
        let (footprint, available) = (mem::footprint(), mem::available());
        let r = release();
        let left = |a: Option<usize>| a.map_or(-1, |a| mb(a) as i64);
        tracing::warn!(
            "memory warning: gave back pack cache {} MiB, allocator {} MiB, file pools {} of {} MiB in memory; footprint {} -> {} MiB, available {} -> {} MiB, {} ms (warning {n}, {} not acted on since the last line)",
            mb(r.pack_cache),
            mb(r.allocator),
            mb(r.pools_before.saturating_sub(r.pools_after)),
            mb(r.pools_before),
            mb(footprint),
            mb(mem::footprint()),
            left(available),
            left(mem::available()),
            began.elapsed().as_millis(),
            SKIPPED.swap(0, Ordering::Relaxed),
        );
        RUNNING.store(false, Ordering::SeqCst);
    });
    if spawned.is_err() {
        RUNNING.store(false, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_standby_gives_back_cheaply_when_low_fully_when_critical_or_refused() {
        const MB: usize = 1 << 20;
        assert_eq!(pass_for(Some(2000 * MB), None, false), None, "enough memory");
        assert_eq!(pass_for(Some(599 * MB), None, false), Some(Pass::Cheap));
        assert_eq!(pass_for(Some(299 * MB), None, false), Some(Pass::Full));
        assert_eq!(pass_for(Some(599 * MB), Some(4), false), None, "not again within 10 s");
        assert_eq!(pass_for(Some(599 * MB), Some(10), false), Some(Pass::Cheap));
        assert_eq!(pass_for(None, None, false), None, "unknown: nothing of its own accord");
        assert_eq!(pass_for(Some(2000 * MB), Some(1), true), Some(Pass::Full), "a refused allocation: at once, all");
        assert_eq!(pass_for(None, Some(1), true), Some(Pass::Full));
    }

    #[test]
    fn the_gpu_side_is_told_at_most_every_ten_seconds() {
        let mut told = 0;
        assert!(tell_gpu(3, &mut told), "the first pass tells it");
        assert_eq!(told, 3);
        assert!(!tell_gpu(12, &mut told), "not again within ten seconds");
        assert_eq!(told, 3, "a pass that does not tell it keeps the time");
        assert!(tell_gpu(13, &mut told));
        assert_eq!(told, 13);
    }

    #[test]
    fn warnings_in_a_burst_are_acted_on_once() {
        assert!(due(1, 0));
        assert!(!due(5, 1));
        assert!(!due(10, 1));
        assert!(due(11, 1));
    }
}
