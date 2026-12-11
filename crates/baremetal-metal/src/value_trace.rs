//! `BAREMETAL_TRACE_VALUE_WRITES`: the value writes the title asks of the GPU (fills of title
//! memory that run in queue order, behind the passes submitted before them) and the fence
//! signals the host pays from the CPU, one line each.
//!
//! A value write goes to the place in a pool that the title's address showed when the write
//! was prepared. One done late (paid on the CPU for a command buffer that failed or was never
//! reported on, or after a piece boundary) lands there whatever the title has put there since,
//! and a signal paid on the CPU moves a fence's completed value without the GPU having reached
//! it. A phone's runs ended on a list node in the title's command pages that had been written
//! over; these lines say whether a value write did it and whether a fence ran ahead.
//!
//! `1`: the writes that touch the range the system layer asked to have watched ([`watch`]),
//! and every signal paid on the CPU. `all`: every write. Each line has the seconds since the
//! start, as the command-page watch's has.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Asked {
    Off,
    Watched,
    All,
}

/// The switch's value: unset, empty or `0` is off; `all` is every write; anything else the
/// watched range's.
pub(crate) fn parse(raw: Option<&str>) -> Asked {
    match raw.map(str::trim) {
        None | Some("" | "0") => Asked::Off,
        Some("all") => Asked::All,
        Some(_) => Asked::Watched,
    }
}

fn asked() -> Asked {
    static ASKED: std::sync::OnceLock<Asked> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| parse(baremetal_core::switches::TRACE_VALUE_WRITES.var().ok().as_deref()))
}

/// The memory whose value writes are logged: (address, bytes) in this process, as the pool's
/// own mapping has it.
static WATCHED: Mutex<Option<(usize, usize)>> = Mutex::new(None);

/// Value writes that touch `[address, address + len)` of a pool's own mapping are logged from
/// now on (`BAREMETAL_TRACE_VALUE_WRITES=1`). For the system layer, which knows where the
/// title keeps what it watches.
pub fn watch(address: usize, len: usize) {
    *WATCHED.lock().unwrap_or_else(|e| e.into_inner()) = Some((address, len));
    if asked() != Asked::Off {
        tracing::info!(address = format_args!("{address:#x}"), len, "value writes into this range are logged (BAREMETAL_TRACE_VALUE_WRITES)");
    }
}

/// Whether a write of `len` bytes at `at` is one to log.
pub(crate) fn wanted(asked: Asked, watched: Option<(usize, usize)>, at: usize, len: usize) -> bool {
    match asked {
        Asked::Off => false,
        Asked::All => true,
        Asked::Watched => watched.is_some_and(|(from, n)| at < from.saturating_add(n) && from < at.saturating_add(len.max(1))),
    }
}

/// Lines of `all` printed so far, which stops at [`MOST`]: a frame has hundreds of writes.
static LINES: AtomicU32 = AtomicU32::new(0);
const MOST: u32 = 50_000;

/// A value write of `len` bytes of `value` at `at` (this process's address of the pool's
/// memory). `how`: encoded for the GPU, or paid on the CPU and why.
pub(crate) fn write(how: &str, seconds: f64, at: usize, len: usize, value: u8) {
    let asked = asked();
    if asked == Asked::Off {
        return;
    }
    let watched = *WATCHED.lock().unwrap_or_else(|e| e.into_inner());
    if !wanted(asked, watched, at, len) || (asked == Asked::All && LINES.fetch_add(1, Ordering::Relaxed) >= MOST) {
        return;
    }
    tracing::info!("value write {how}: t={seconds:.3} at={at:#x} len={len} value={value:#x}");
}

/// Something of the GPU's that lies over title memory was set up: a buffer view written into
/// a descriptor heap, or a copy whose destination is a buffer. With the switch on, each one
/// that touches the watched range is a line, once for each place and length: nothing else in
/// a run's log says what a shader or a copy could reach there, and a store past a typed
/// view's last element went on into the bytes after it before the translated shader checked
/// the index. `at` is this process's address, as the pool's own mapping has it; a view of a
/// second mapping of the same memory is not seen.
pub(crate) fn touches(what: &'static str, at: usize, len: usize, detail: &dyn std::fmt::Debug) {
    if asked() == Asked::Off {
        return;
    }
    let watched = *WATCHED.lock().unwrap_or_else(|e| e.into_inner());
    // Only the watched range's, also with `all`: a frame has thousands of views.
    if !wanted(Asked::Watched, watched, at, len) {
        return;
    }
    static SEEN: Mutex<Option<std::collections::HashSet<(usize, usize, usize)>>> = Mutex::new(None);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let seen = seen.get_or_insert_with(Default::default);
    if seen.len() < 4096 && seen.insert((what.as_ptr() as usize, at, len)) {
        let (from, n) = watched.unwrap_or_default();
        tracing::info!(
            "in the watched range: {what} at={at:#x} len={len} end={:#x} ({detail:?}); the range is {from:#x}..{:#x}",
            at + len,
            from + n
        );
    }
}

/// A fence signal paid on the CPU: the event's completed value goes from `from` to `to`
/// without the GPU having reached it. `why` as for [`write`].
pub(crate) fn signal(why: &str, seconds: f64, event: usize, from: u64, to: u64) {
    if asked() != Asked::Off {
        tracing::info!("fence signal {why}: t={seconds:.3} event={event:#x} from={from} to={to}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_says_which_writes_are_logged() {
        assert_eq!(parse(None), Asked::Off);
        assert_eq!(parse(Some(" ")), Asked::Off);
        assert_eq!(parse(Some("0")), Asked::Off);
        assert_eq!(parse(Some("1")), Asked::Watched);
        assert_eq!(parse(Some("all")), Asked::All);
        let range = Some((0x1000, 0x100));
        assert!(!wanted(Asked::Off, range, 0x1000, 1));
        assert!(wanted(Asked::All, None, 0, 1));
        // In the range, across its start, across its end; not beside it, and not without one.
        assert!(wanted(Asked::Watched, range, 0x1080, 1));
        assert!(wanted(Asked::Watched, range, 0xff8, 16) && wanted(Asked::Watched, range, 0x10ff, 8));
        assert!(!wanted(Asked::Watched, range, 0xff0, 16) && !wanted(Asked::Watched, range, 0x1100, 1));
        assert!(!wanted(Asked::Watched, None, 0x1080, 1));
    }
}
