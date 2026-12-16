//! A GPU that stopped without an error from Metal.
//!
//! iOS fails a command buffer that runs too long with a timeout or hang error, and the host stops
//! the GPU there (`BAREMETAL_GPU_FAULT_STOPS`, `revoked`). A group of threads that waits at a
//! barrier for a thread that left gets no such error: build 0210 stood at frame 2905 for minutes
//! with six command buffers in flight and nothing from Metal, while the host paid each one's
//! signals on the CPU after 30 s (`recover_lost`) and the title went on submitting work that
//! queued behind them: a frozen picture, and a log that read like slow work.
//!
//! So when the oldest command buffer in flight is [`stall_after`] old and no command buffer at
//! all has finished for as long, the GPU has stopped: one ERROR names the command buffer (its
//! passes with `BAREMETAL_TRACE_GPU_FAILS=1`), and the host stops the GPU as it does for a hang
//! error. A pass that is only slow (the slowest seen ran 13.7 s) lets other command buffers
//! finish around it, or finishes itself, well before then.

use std::sync::atomic::{AtomicU64, Ordering};

/// When Metal last reported on any command buffer: milliseconds since the host started.
static LANDED_MS: AtomicU64 = AtomicU64::new(0);

/// Metal reported on a command buffer (it completed or failed).
pub(crate) fn landed() {
    LANDED_MS.store((crate::metal::since_start() * 1000.0) as u64, Ordering::Relaxed);
}

/// `BAREMETAL_GPU_STALL_S`: seconds with nothing finished before the GPU counts as stopped
/// (45 unless set; 0 or not a number: never).
pub(crate) fn stall_after() -> Option<std::time::Duration> {
    static AFTER: std::sync::OnceLock<Option<std::time::Duration>> = std::sync::OnceLock::new();
    *AFTER.get_or_init(|| after_from(baremetal_core::switches::GPU_STALL_S.var().ok().as_deref()))
}

pub(crate) fn after_from(raw: Option<&str>) -> Option<std::time::Duration> {
    match raw.map(str::trim) {
        None | Some("") => Some(std::time::Duration::from_secs(45)),
        Some(v) => v.parse::<u64>().ok().filter(|&s| s > 0).map(std::time::Duration::from_secs),
    }
}

/// Whether the GPU has stopped: the oldest command buffer in flight is `oldest` old and nothing
/// finished for `quiet`, both at least `after`.
pub(crate) fn stopped(oldest: std::time::Duration, quiet: std::time::Duration, after: std::time::Duration) -> bool {
    oldest >= after && quiet >= after
}

/// Checks the command buffers in flight (`oldest`: the oldest's serial and age): `true` once the
/// GPU counts as stopped, which [`crate::revoked::stalled`] then says and acts on.
pub(crate) fn check(oldest: Option<(u64, std::time::Duration)>, label: impl FnOnce(u64) -> Option<String>) -> bool {
    let (Some(after), Some((serial, age))) = (stall_after(), oldest) else { return false };
    let now = (crate::metal::since_start() * 1000.0) as u64;
    let quiet = std::time::Duration::from_millis(now.saturating_sub(LANDED_MS.load(Ordering::Relaxed)));
    if !stopped(age, quiet, after) {
        return false;
    }
    crate::revoked::stalled(serial, age, quiet, label(serial), crate::metal::since_start());
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn the_gpu_counts_as_stopped_only_when_nothing_finished_for_as_long_as_the_oldest_waited() {
        let s = Duration::from_secs;
        assert!(stopped(s(60), s(50), s(45)));
        assert!(!stopped(s(60), s(10), s(45)), "something else finished lately: only slow");
        assert!(!stopped(s(20), s(50), s(45)), "the oldest is not old enough");
        assert_eq!(after_from(None), Some(s(45)));
        assert_eq!(after_from(Some("90")), Some(s(90)));
        assert_eq!(after_from(Some("0")), None, "0: never");
        assert_eq!(after_from(Some("soon")), None);
    }
}
