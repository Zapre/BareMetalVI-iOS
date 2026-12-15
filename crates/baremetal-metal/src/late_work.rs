//! Work the title was told was done before the GPU ran it.
//!
//! A command buffer Metal has not reported on for [`lost_after`] is paid on the CPU
//! (`gfx::recover_lost`): its fence signals are raised and its value writes made, so the title goes
//! on. If the GPU had only been slow, it still runs the command buffer later, and every store in it
//! lands after the title saw the work finished, when it may have freed and reused that memory. That
//! cannot be undone (Metal does not cancel committed work), so it is said, loudly, each time Metal
//! reports such a command buffer completed ([`ran_after_payment`]); and the age rule can be turned off
//! (`BAREMETAL_RECOVER_LOST_S=0`), leaving only command buffers behind a failure to be paid.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Command buffers paid on the CPU as lost that the GPU ran after all.
static RAN: AtomicU64 = AtomicU64::new(0);

/// A command buffer paid on the CPU `paid_ago` ago has just completed on the GPU.
pub(crate) fn ran_after_payment(paid_ago: Duration) {
    let n = RAN.fetch_add(1, Ordering::Relaxed) + 1;
    if n <= 16 || n.is_power_of_two() {
        tracing::error!(
            late_runs = n,
            secs_after_payment = paid_ago.as_secs_f64(),
            "a command buffer paid on the CPU as lost ran on the GPU after all: its stores reached title memory after the title was told the work was done (BAREMETAL_RECOVER_LOST_S=0 stops paying on age)"
        );
    }
}

/// How many command buffers paid as lost the GPU ran after all, so far.
pub fn late_runs() -> u64 {
    RAN.load(Ordering::Relaxed)
}

/// `BAREMETAL_RECOVER_LOST_S`: how long a command buffer may go unreported before it is paid on
/// the CPU; `None` for 0 (never on age alone). Unset or not a number: 30 s.
pub(crate) fn lost_after(raw: Option<&str>) -> Option<Duration> {
    match raw.map(str::trim).and_then(|v| v.parse::<u64>().ok()) {
        Some(0) => None,
        Some(s) => Some(Duration::from_secs(s)),
        None => Some(Duration::from_secs(30)),
    }
}

/// [`lost_after`] from the environment, read once.
pub(crate) fn lost_after_switch() -> Option<Duration> {
    static AFTER: std::sync::OnceLock<Option<Duration>> = std::sync::OnceLock::new();
    *AFTER.get_or_init(|| lost_after(baremetal_core::switches::RECOVER_LOST_S.var().ok().as_deref()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_age_rule_is_thirty_seconds_unless_set_and_zero_turns_it_off() {
        assert_eq!(lost_after(None), Some(Duration::from_secs(30)));
        assert_eq!(lost_after(Some("soon")), Some(Duration::from_secs(30)));
        assert_eq!(lost_after(Some(" 120 ")), Some(Duration::from_secs(120)));
        assert_eq!(lost_after(Some("0")), None);
    }
}
