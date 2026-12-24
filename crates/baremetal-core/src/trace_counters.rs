//! Counters one crate keeps and another's trace reports.

use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicI64, AtomicU64};

/// `BAREMETAL_TRACE_MEMORY`: the title's live C runtime heap blocks (`malloc` and kin in
/// `baremetal-hle`'s UCRT) and their bytes as `malloc_size` counts them; zero unless the trace
/// is on.
pub static TITLE_CRT_HEAP: [AtomicI64; 2] = [const { AtomicI64::new(0) }; 2];

/// `BAREMETAL_TRACE_MEMORY=<seconds>`: the time between two memory reports, `None` when there are
/// none. Each holds the title lock on the submit thread for about a second on a phone, so every
/// place that asks for the trace asks here and `0` is off for all of them. Read once.
pub fn memory_trace_period() -> Option<std::time::Duration> {
    static PERIOD: std::sync::OnceLock<Option<std::time::Duration>> = std::sync::OnceLock::new();
    *PERIOD.get_or_init(|| memory_period_of(std::env::var("BAREMETAL_TRACE_MEMORY").ok().as_deref()))
}

/// Only a number of seconds above 0 turns it on. (A value that is not a number meant 10 seconds, so `off`, an
/// empty value, or `unset` where the iPhone app has not taken it out turned on what they were to turn off.)
fn memory_period_of(value: Option<&str>) -> Option<std::time::Duration> {
    let seconds = value?.trim().parse::<u64>().ok()?;
    (seconds > 0).then(|| std::time::Duration::from_secs(seconds))
}

#[cfg(test)]
#[test]
fn only_a_number_of_seconds_turns_the_memory_report_on() {
    let seconds = |v| memory_period_of(v).map(|p| p.as_secs());
    assert_eq!(seconds(None), None);
    assert_eq!(seconds(Some("0")), None, "0 used to mean every 10 seconds");
    assert_eq!(seconds(Some(" 0 ")), None);
    assert_eq!(seconds(Some("10")), Some(10));
    assert_eq!(seconds(Some("86400")), Some(86400));
    for off in ["", "off", "unset", "false", "x", "-1"] {
        assert_eq!(seconds(Some(off)), None, "{off:?} used to mean every 10 seconds");
    }
}

/// Calls to unimplemented imports that returned 0 (`--unimplemented zero`, `baremetal-hle`'s
/// unserved-import thunk), for `baremetal-gpu`'s "dropped or zeroed work so far" line (#17).
pub static UNIMPLEMENTED_ZEROS: AtomicU64 = AtomicU64::new(0);

/// Texture views of buffers that `baremetal-metal` keeps now for the next time, and made since
/// launch (its `buffer_views`), for `baremetal-hle`'s footprint line: two blocks of the process
/// heap each, which the GPU's driver asks for.
pub static BUFFER_VIEWS_KEPT: AtomicU64 = AtomicU64::new(0);
pub static BUFFER_VIEWS_MADE: AtomicU64 = AtomicU64::new(0);

/// Whether totals are kept: `BAREMETAL_TRACE_FRAME_TIME` is on (read once).
pub fn totals_on() -> bool {
    crate::switch_on!(crate::switches::TRACE_FRAME_TIME)
}

/// The time now with the totals kept, for [`Totals::add_since`]; `None` (no clock read) without.
pub fn totals_clock() -> Option<std::time::Instant> {
    totals_on().then(std::time::Instant::now)
}

/// Totals of a whole run that the per-frame line cannot carry, logged once as
/// `<what>: name=value ...` with `BAREMETAL_TRACE_FRAME_TIME` on (#2): the loader's phases before
/// the title starts, DirectStorage's work at exit. A name ending in `_ms` holds nanoseconds and
/// prints as milliseconds. With the trace off nothing is added and no clock is read.
pub struct Totals<const N: usize> {
    what: &'static str,
    names: [&'static str; N],
    values: [AtomicU64; N],
}

impl<const N: usize> Totals<N> {
    pub const fn new(what: &'static str, names: [&'static str; N]) -> Self {
        Self {
            what,
            names,
            values: [const { AtomicU64::new(0) }; N],
        }
    }

    pub fn add(&self, i: usize, n: u64) {
        if totals_on() {
            self.values[i].fetch_add(n, Relaxed);
        }
    }

    /// Adds the time since `started` ([`totals_clock`]) to total `i` (an `_ms` one).
    pub fn add_since(&self, i: usize, started: Option<std::time::Instant>) {
        if let Some(started) = started {
            let ns = started.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
            self.values[i].fetch_add(ns, Relaxed);
        }
    }

    /// Runs `f`, adding its wall time to total `i` (an `_ms` one).
    pub fn timed<T>(&self, i: usize, f: impl FnOnce() -> T) -> T {
        let started = totals_clock();
        let out = f();
        self.add_since(i, started);
        out
    }

    /// The line to log, `None` with the trace off.
    pub fn line(&self) -> Option<String> {
        totals_on().then(|| self.format())
    }

    fn format(&self) -> String {
        let mut line = format!("{}:", self.what);
        for (name, value) in self.names.iter().zip(&self.values) {
            let value = value.load(Relaxed);
            if name.ends_with("_ms") {
                line += &format!(" {name}={:.1}", value as f64 / 1e6);
            } else {
                line += &format!(" {name}={value}");
            }
        }
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn totals_print_nanoseconds_as_milliseconds_and_counts_as_they_are() {
        let totals = Totals::new("load time", ["read_ms", "bytes"]);
        totals.values[0].fetch_add(1_200_000, Relaxed);
        totals.values[0].fetch_add(2_000_000, Relaxed);
        totals.values[1].fetch_add(4096, Relaxed);
        assert_eq!(totals.format(), "load time: read_ms=3.2 bytes=4096");
    }

    #[test]
    fn totals_stay_zero_with_the_trace_off() {
        if totals_on() {
            return; // Run with BAREMETAL_TRACE_FRAME_TIME set: nothing to check.
        }
        let totals = Totals::new("t", ["a_ms", "b"]);
        assert_eq!(totals.timed(0, || 7), 7);
        totals.add(1, 5);
        assert_eq!(totals.format(), "t: a_ms=0.0 b=0");
        assert!(totals.line().is_none());
    }
}

/// `BAREMETAL_TRACE_MEMORY`: the change per minute of a few values between two samples of a
/// trace line (#53). The first sample has no change to report.
pub struct PerMinute(std::sync::Mutex<Option<(std::time::Instant, Vec<u64>)>>);

impl PerMinute {
    #[allow(clippy::new_without_default, reason = "only ever a static")]
    pub const fn new() -> Self {
        Self(std::sync::Mutex::new(None))
    }

    /// Each of `values` against the previous sample, per minute, each as `+n` or `-n`; `?` for
    /// the first sample (or one with another number of values).
    pub fn sample(&self, values: &[u64]) -> Vec<String> {
        let now = std::time::Instant::now();
        let mut last = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let before = last.replace((now, values.to_vec()));
        match before {
            Some((then, old)) if old.len() == values.len() => {
                per_minute(&old, values, now.duration_since(then).as_secs_f64())
            }
            _ => vec!["?".to_string(); values.len()],
        }
    }
}

/// The change from `before` to `after` over `seconds`, per minute, signed (`?` without time).
pub fn per_minute(before: &[u64], after: &[u64], seconds: f64) -> Vec<String> {
    let rate = |(&b, &a): (&u64, &u64)| (a as f64 - b as f64) * 60.0 / seconds;
    let signed = |r: f64| format!("{}{}", if r < 0.0 { "-" } else { "+" }, r.abs().round() as u64);
    before.iter().zip(after).map(|p| if seconds > 0.0 { signed(rate(p)) } else { "?".into() }).collect()
}

#[cfg(test)]
#[test]
fn per_minute_is_signed_and_scaled_to_a_minute() {
    assert_eq!(per_minute(&[100, 50, 7], &[400, 20, 7], 30.0), ["+600", "-60", "+0"]);
    assert_eq!(per_minute(&[1], &[2], 0.0), ["?"]);
    let p = PerMinute::new();
    assert_eq!(p.sample(&[1, 2]), ["?", "?"]);
    assert_eq!(p.sample(&[1]), ["?"], "another number of values starts over");
}
