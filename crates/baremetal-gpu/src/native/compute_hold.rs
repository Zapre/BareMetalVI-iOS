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

/// How often a held pipeline is made again while no library arrives.
pub(crate) const RETRY: Duration = Duration::from_secs(1);

/// Makes a compute pipeline, holding for up to `wait` while `make` says its library is on its
/// way from the PC (`(made, fetching)`). `make` is given the time left, and `true` when the
/// pipeline is made again without a library having arrived.
///
/// The count of `arrivals` is read before each make, so a library that arrives while one runs
/// ends the wait at once. And the pipeline is made again at least every [`RETRY`]: an answer of
/// "pending" given before its library came is never waited on for longer (build 0214 held the
/// title's lock for 84 s or more on one, its library already stored, launch 1797549914).
pub(crate) fn hold<R>(wait: Duration, arrivals: impl Fn() -> u64, mut make: impl FnMut(Duration, bool) -> (R, bool)) -> R {
    let started = std::time::Instant::now();
    let mut again = false;
    loop {
        let seen = arrivals();
        let (made, fetching) = make(wait.saturating_sub(started.elapsed()), again);
        let left = wait.saturating_sub(started.elapsed());
        if !fetching || left.is_zero() {
            return made;
        }
        again = !wait_for(left.min(RETRY), |()| arrivals() != seen);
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

    /// Build 0214's freeze (launch 1797549914): an off-lock compile answered "library pending",
    /// the library arrived, and only then was the answer collected. The arrival came during the
    /// make, so a hold that reads the count after the make waits for one that has come.
    #[test]
    fn a_library_that_arrives_while_the_pipeline_is_made_ends_the_hold_at_once() {
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
        let arrivals = AtomicU64::new(0);
        let started = std::time::Instant::now();
        let made = hold(Duration::from_secs(3), || arrivals.load(Relaxed), |_, _| {
            if arrivals.fetch_add(1, Relaxed) == 0 { ("pending", true) } else { ("made", false) }
        });
        assert_eq!(made, "made");
        assert!(started.elapsed() < Duration::from_millis(500), "held {:?}", started.elapsed());
    }

    /// A "pending" answer kept from before the library was stored (its arrival counted before
    /// the hold began) is not waited on to the end: the pipeline is made again within a second,
    /// told that nothing arrived, so that it does not take the kept answer.
    #[test]
    fn a_pending_answer_with_no_arrival_to_come_is_made_again_within_a_second() {
        let started = std::time::Instant::now();
        let made = hold(Duration::from_secs(5), || 7, |_, again| if again { ("made", false) } else { ("pending", true) });
        assert_eq!(made, "made");
        let took = started.elapsed();
        assert!(took >= RETRY && took < RETRY * 2, "held {took:?}");
    }

    /// A library that arrives during the hold ends it at once, without waiting for the retry.
    #[test]
    fn a_library_that_arrives_during_the_hold_ends_it() {
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
        let arrivals = std::sync::Arc::new(AtomicU64::new(0));
        let sender = arrivals.clone();
        let arriving = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            sender.fetch_add(1, Relaxed);
        });
        let started = std::time::Instant::now();
        let made = hold(Duration::from_secs(5), || arrivals.load(Relaxed), |_, again| {
            assert!(!again, "made again for an arrival, not for the retry");
            if arrivals.load(Relaxed) == 0 { ("pending", true) } else { ("made", false) }
        });
        arriving.join().unwrap();
        assert_eq!(made, "made");
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(200) && took < RETRY, "held {took:?}");
    }

    /// With no library, the hold ends when its time is up, having made the pipeline again once a
    /// second and once more at the end, each time with the time left.
    #[test]
    fn a_hold_with_no_library_ends_when_its_time_is_up() {
        let wait = Duration::from_millis(1500);
        let mut makes = Vec::new();
        let started = std::time::Instant::now();
        let made = hold(wait, || 0, |left, again| {
            makes.push((left, again));
            ("pending", true)
        });
        let took = started.elapsed();
        assert_eq!(made, "pending");
        assert!(took >= wait && took < wait + RETRY, "held {took:?}");
        let agains: Vec<bool> = makes.iter().map(|m| m.1).collect();
        assert_eq!(agains, [false, true, true]);
        assert!(makes[0].0 > Duration::from_millis(1400) && makes[1].0 <= Duration::from_millis(500) && makes[2].0.is_zero());
    }
}
