//! `BAREMETAL_GPU_WRITE_GUARD`, and the GPU side of the stripe watch (`baremetal_core::stripe`).
//!
//! Title memory was found written over with `{x, 1, 1}` dispatch arguments where only the title's
//! CPU code writes: a command page's list of fence nodes (launch 1797404838), a job ring's sequence
//! words, a heap object. One way the host lets a GPU store land where the title did not aim it: a
//! root view is a view pair over a run of pool pages and an offset in it ([`super::regions`]). The
//! run goes on in the pool past the title's mapping the view's address is in, as far as the pool's
//! runs go without a break, while the console's view goes on in title addresses. Where the title's
//! next page is not the pool's next, a store past the mapping's end lands in the page of another
//! title address. With the guard such a run is cut at the end of the title-linear part
//! ([`root_run`]): stores past it are dropped, and reads past it read zeros. Without it the reach
//! is only said, and kept for the watch: when it finds a victim it asks [`history`] what reached
//! there.
//!
//! shortcut: command pages and job rings are not kept from the GPU: the title also puts constants
//! in its command pages, which the GPU reads (taking their runs made the screens flash black,
//! build 202612161757), and a Metal buffer view cannot be made read-only.

use super::regions::PAGE;
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::Instant;

/// `BAREMETAL_GPU_WRITE_GUARD` (read once).
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| baremetal_core::switches::GPU_WRITE_GUARD.on())
}

/// Where a root view's run should end: `run` (pool bytes) holds the view's address at `pool_at` of
/// a title mapping whose pool bytes end at `mapping_end` (title address `title_end`); `next(title)`
/// gives the mapping at a title address as `(pool, pool offset, length)`. Returns where the
/// title's pages stop following the pool's (a page multiple), when the run goes on past it.
pub(crate) fn root_run(
    pool: usize,
    run: (u64, u64),
    (pool_at, mapping_end, title_end): (u64, u64, u64),
    next: &dyn Fn(u64) -> Option<(usize, u64, u64)>,
) -> Option<u64> {
    register();
    let run_end = run.0 + run.1;
    let (mut linear, mut title) = (mapping_end, title_end);
    while linear < run_end {
        match next(title) {
            Some((p, offset, len)) if p == pool && offset == linear && len != 0 => {
                linear += len;
                title += len;
            }
            _ => break,
        }
    }
    (run_end > linear).then(|| linear.max(pool_at + 1).next_multiple_of(PAGE))
}

/// What reached where it should not: a pool range (in the pools' own mapping), what it was, when.
struct Event {
    pool_at: usize,
    len: usize,
    what: String,
    frame: u64,
    at: Instant,
}

/// The last [`EVENTS_KEPT`] events, newest last, and the frame each kind of reach was last kept.
type Events = (VecDeque<Event>, HashMap<(usize, u64), u64>);
static EVENTS: Mutex<Option<Events>> = Mutex::new(None);
const EVENTS_KEPT: usize = 512;
/// Frames before the same reach is kept again.
const AGAIN: u64 = 64;

/// Keeps `what` of `[pool_at, pool_at + len)` (`key`: the same reach is kept once in [`AGAIN`]
/// frames), and says it, the first ones and then at powers of two.
fn note(pool_at: usize, len: usize, key: (usize, u64), frame: u64, what: impl FnOnce() -> String) {
    register();
    let mut events = EVENTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (ring, seen) = events.get_or_insert_with(Default::default);
    if seen.get(&key).is_some_and(|&last| frame < last.saturating_add(AGAIN)) {
        return;
    }
    seen.insert(key, frame);
    if seen.len() > 4 * EVENTS_KEPT {
        seen.retain(|_, last| frame < last.saturating_add(AGAIN));
    }
    let what = what();
    static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    if n <= 16 || n.is_power_of_two() {
        tracing::warn!(said = n, frame, pool = format_args!("{pool_at:#x}+{len:#x}"), "{what}");
    }
    if ring.len() == EVENTS_KEPT {
        ring.pop_front();
    }
    ring.push_back(Event { pool_at, len, what, frame, at: Instant::now() });
}

/// A root view at title address `title` (pool `pool` at `base`) got run `run`, whose pool bytes go
/// on past the title-linear part's end `linear`: kept and said; `capped`: the guard cut it there.
pub(crate) fn said_root(base: usize, pool: usize, run: (u64, u64), linear: u64, title: u64, capped: bool, frame: u64) {
    let (from, to) = (base + linear as usize, base + (run.0 + run.1) as usize);
    note(from, to - from, (pool, linear), frame, || {
        format!(
            "a root view at title {title:#x} reaches pool {:#x}..{to:#x}, past where the title's pages stop following the pool's ({from:#x}): {}",
            base + run.0 as usize,
            if capped { "cut there (BAREMETAL_GPU_WRITE_GUARD)" } else { "a store past there lands in another title address's page (BAREMETAL_GPU_WRITE_GUARD=1 cuts it)" }
        )
    });
}

/// The watch's question ([`baremetal_core::stripe::set_gpu_history`]): what of the GPU side reached
/// `[pool_at, pool_at + len)` lately, newest first.
pub(crate) fn history(pool_at: usize, len: usize) -> Option<String> {
    let events = EVENTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (ring, _) = events.as_ref()?;
    let end = pool_at.saturating_add(len.max(1));
    let lines: Vec<String> = ring
        .iter()
        .rev()
        .filter(|e| e.pool_at < end && pool_at < e.pool_at.saturating_add(e.len))
        .take(6)
        .map(|e| format!("{} s ago, frame {}: {}", e.at.elapsed().as_secs(), e.frame, e.what))
        .collect();
    (!lines.is_empty()).then(|| format!("GPU side: {}", lines.join("; ")))
}

/// Says to the watch how to ask (once).
pub(crate) fn register() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| baremetal_core::stripe::set_gpu_history(history));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_root_run_ends_where_the_title_pages_stop_following_the_pool() {
        // A mapping of pool 3 bytes 0x10000..0x30000 at title 0x7000_0000; the run goes to 0x80000.
        let run = (0x10000, 0x70000);
        // The title's next page is the pool's next: then not; the run is cut at 0x40000.
        let next = |title: u64| (title == 0x7002_0000).then_some((3usize, 0x30000u64, 0x10000u64));
        assert_eq!(root_run(3, run, (0x18000, 0x30000, 0x7002_0000), &next), Some(0x40000));
        // All of it follows: nothing to cut.
        let all = |title: u64| (title == 0x7002_0000).then_some((3usize, 0x30000u64, 0x50000u64));
        assert_eq!(root_run(3, run, (0x18000, 0x30000, 0x7002_0000), &all), None);
        // Another pool's mapping next: cut at the mapping's end.
        let other = |_: u64| Some((4usize, 0x30000u64, 0x10000u64));
        assert_eq!(root_run(3, run, (0x18000, 0x30000, 0x7002_0000), &other), Some(0x30000));
        // A run that ends inside the mapping: nothing to cut.
        assert_eq!(root_run(3, (0x10000, 0x10000), (0x18000, 0x30000, 0x7002_0000), &other), None);
    }

    #[test]
    fn the_watch_hears_what_reached_its_range_newest_first() {
        said_root(0x1000_0000, 1, (0, 0x40000), 0x20000, 0x7000_0000, false, 5);
        said_root(0x1000_0000, 1, (0, 0x40000), 0x20000, 0x7000_0000, false, 6);
        let said = history(0x1002_0010, 24).unwrap();
        assert!(said.contains("root view at title 0x70000000"), "{said}");
        assert_eq!(said.matches("root view").count(), 1, "the same reach is kept once: {said}");
        assert_eq!(history(0x1004_0000, 24), None, "past the reach");
    }
}
