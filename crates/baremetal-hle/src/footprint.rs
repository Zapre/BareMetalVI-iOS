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
        let spawned = std::thread::Builder::new()
            .name("footprint".into())
            .spawn(move || {
                loop {
                    log(None);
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
        let mut seen = SEEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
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
