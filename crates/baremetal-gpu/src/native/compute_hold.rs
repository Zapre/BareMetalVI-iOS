//! `BAREMETAL_COMPUTE_WAIT_S`: a compute dispatch is not dropped because its pipeline is not
//! ready.
//!
//! A frame has a budget for new pipelines (`draw_wait::FIRST_BIND_BUDGET`); past it, a pipeline
//! whose shaders are not translated, whose library the PC is still converting or which Metal is
//! still compiling is put off, and the work that uses it is dropped for that frame. For a draw
//! that is pixels missing from one frame. A dispatch writes what later work reads: lists, counts,
//! indirect arguments. A phone's first world frames dropped dispatches that way, and mesh draws
//! that read what those would have written faulted the GPU within a tenth of a second; after
//! two such faults iOS ignores every later command buffer of the process.
//!
//! With the switch (seconds; 120 on iOS, off elsewhere; 0 = off) a compute pipeline holds its
//! frame until it is made, up to that long, whatever the frame's budget says, as the ray-tracing
//! structure builder's pipelines always have. Draws are put off as before. A first run of new
//! frames is slower for it; Metal's own cache holds the pipelines for the runs after.

use std::time::Duration;

/// The switch's value: seconds a compute pipeline may hold its frame; `None` (off) for 0 or
/// what is not a number. Unset: `default`.
pub(crate) fn seconds(raw: Option<&str>, default: Option<u64>) -> Option<Duration> {
    let seconds = match raw.map(str::trim) {
        None | Some("") => default,
        Some(text) => text.parse::<u64>().ok(),
    };
    seconds.filter(|&s| s > 0).map(|s| Duration::from_secs(s.min(600)))
}

/// Waits up to `most` for `done`, looking every 5 ms; whether it came.
pub(crate) fn wait_for(most: Duration, done: impl Fn(()) -> bool) -> bool {
    let started = std::time::Instant::now();
    loop {
        if done(()) {
            return true;
        }
        if started.elapsed() >= most {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5).min(most));
    }
}

/// The wait the switch gives (read once).
#[cfg(target_vendor = "apple")]
pub(super) fn wait() -> Option<Duration> {
    static WAIT: std::sync::OnceLock<Option<Duration>> = std::sync::OnceLock::new();
    *WAIT.get_or_init(|| {
        let default = cfg!(target_os = "ios").then_some(120);
        let wait = seconds(baremetal_core::switches::COMPUTE_WAIT_S.var().ok().as_deref(), default);
        if let Some(wait) = wait {
            tracing::info!(seconds = wait.as_secs(), "compute dispatches are not dropped for a pipeline that is not ready: it is waited for (BAREMETAL_COMPUTE_WAIT_S)");
        }
        wait
    })
}

/// A compute pipeline was waited for: counted, and said when it held its frame for over a
/// second or was still not made (its dispatch is then dropped after all).
#[cfg(target_vendor = "apple")]
pub(super) fn held(took: Duration, put_off: bool, frame: u64) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static LONG: AtomicU64 = AtomicU64::new(0);
    static LOST: AtomicU64 = AtomicU64::new(0);
    if put_off {
        let n = LOST.fetch_add(1, Ordering::Relaxed) + 1;
        if n.is_power_of_two() {
            tracing::warn!(frame, ms = took.as_millis() as u64, lost = n, "a compute pipeline was not made within BAREMETAL_COMPUTE_WAIT_S: its dispatch is dropped this time");
        }
    } else if took >= Duration::from_secs(1) {
        let n = LONG.fetch_add(1, Ordering::Relaxed) + 1;
        if n <= 64 || n.is_power_of_two() {
            tracing::info!(frame, ms = took.as_millis() as u64, long_waits = n, "a compute pipeline held its frame while it was made (its dispatch is not dropped)");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_gives_seconds_or_nothing() {
        // Unset: the platform's default.
        assert_eq!(seconds(None, Some(120)), Some(Duration::from_secs(120)));
        assert_eq!(seconds(Some(" "), None), None);
        // 0 and what is not a number are off, also where the default is on.
        assert_eq!(seconds(Some("0"), Some(120)), None);
        assert_eq!(seconds(Some("soon"), Some(120)), None);
        assert_eq!(seconds(Some(" 30 "), None), Some(Duration::from_secs(30)));
        // No more than ten minutes.
        assert_eq!(seconds(Some("100000"), None), Some(Duration::from_secs(600)));
    }

    #[test]
    fn a_wait_ends_when_what_it_waits_for_comes_or_its_time_is_up() {
        let calls = std::cell::Cell::new(0);
        assert!(wait_for(Duration::from_secs(5), |()| {
            calls.set(calls.get() + 1);
            calls.get() == 3
        }));
        assert_eq!(calls.get(), 3);
        let started = std::time::Instant::now();
        assert!(!wait_for(Duration::from_millis(20), |()| false));
        assert!(started.elapsed() >= Duration::from_millis(20));
        // No time at all still looks once.
        assert!(wait_for(Duration::ZERO, |()| true));
    }
}
