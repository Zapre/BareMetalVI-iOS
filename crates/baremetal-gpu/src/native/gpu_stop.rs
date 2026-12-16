//! What the stall report says of held queues once the host has stopped the GPU.
//!
//! After a command buffer hangs or faults the GPU the host stops giving it work
//! (`baremetal_metal::revoked`, `BAREMETAL_GPU_FAULT_STOPS`): every later submission is dropped with
//! nothing paid, so the frame-number writes and fence signals that work owed never happen, the
//! title's queues stand on their waits and its frame count stops. That read as a freeze of its own
//! ("pending queue work", every head held on a value for minutes, nothing in flight): 17 of the 20
//! phone launches that ended so followed a stop (builds to 202612170033). The report now says the
//! run is over, since when and why, and lists what stands once.

/// The stall report's line for the held heads and fences `stuck`: `(an error, the text)`.
/// `stopped`: the stop's line (`baremetal_metal::revoked::stopped_line`), once the GPU is stopped;
/// `listed`: the stop's report has listed what stands already.
pub(crate) fn line(stopped: Option<&str>, stuck: &[String], listed: bool) -> (bool, String) {
    match stopped {
        None => (false, format!("pending queue work or incomplete fence: {stuck:?}")),
        Some(stop) if listed => (true, format!("{stop}; {} queue heads and fences stand as it left them", stuck.len())),
        Some(stop) => (
            true,
            format!(
                "{stop}. Nothing it owed was paid and nothing more is given to the GPU, so these {} queue heads and fences stand for good; they are its aftermath, not a finding: {stuck:?}",
                stuck.len()
            ),
        ),
    }
}

/// Logs the stall report's line for `stuck` (`glue::refresh`).
#[cfg(target_vendor = "apple")]
pub(super) fn report(stuck: &[String]) {
    static LISTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let stopped = baremetal_metal::revoked::stopped_line();
    let listed = stopped.is_some() && LISTED.swap(true, std::sync::atomic::Ordering::Relaxed);
    match line(stopped.as_deref(), stuck, listed) {
        (true, text) => tracing::error!("{text}"),
        (false, text) => tracing::warn!("{text}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_running_gpu_reports_pending_work_as_before() {
        let stuck = vec!["queue 0x1: 3 held".to_string()];
        assert_eq!(line(None, &stuck, false), (false, "pending queue work or incomplete fence: [\"queue 0x1: 3 held\"]".to_string()));
    }

    #[test]
    fn a_stopped_gpu_says_the_run_is_over_and_lists_what_stands_once() {
        let stuck = vec!["queue 0x1: 3 held".to_string(), "fence 0x2: signal of 17, GPU at 11".to_string()];
        let stop = "GPU stopped at t=114.3 s (Metal error 2, a hang or a fault): the run is over";
        let (error, first) = line(Some(stop), &stuck, false);
        assert!(error && first.starts_with(stop) && first.contains("these 2 queue heads and fences stand for good") && first.contains("queue 0x1: 3 held"), "{first}");
        assert!(!first.contains("pending queue work"));
        let (error, later) = line(Some(stop), &stuck, true);
        assert!(error);
        assert_eq!(later, format!("{stop}; 2 queue heads and fences stand as it left them"));
    }
}
