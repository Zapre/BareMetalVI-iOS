//! What the host does once the system has revoked the process's use of the GPU.
//!
//! iOS fails a command buffer that hangs the GPU with a hang error. After the second, every
//! later command buffer of the process fails at once with "Ignored (for causing
//! prior/excessive GPU errors)" (`kIOGPUCommandBufferCallbackErrorSubmissionsIgnored`, code 4
//! of `MTLCommandBufferError`: access to the device revoked for too many timeouts or hangs).
//! Nothing the title draws runs from then on, and nothing found says the access comes back
//! within the process.
//!
//! The host pays what a failed command buffer owes from the CPU (its fence signals and value
//! writes, `Owed::recover`), so that a single lost command buffer costs the title a frame's
//! draws and not a wait for ever. After the revocation that turned every submission into a
//! fence that completes at once over work that never ran: the title ran on at the CPU's pace
//! with nothing drawn and nothing written by the GPU, and within two seconds a phone's run had
//! links of the title's command pages written over and the title faulting in its own list
//! walk. Those are consequences, and they read like new defects.
//!
//! So from the first ignored submission on nothing more is paid: the title stops at its next
//! wait for the GPU, with its memory as it was, and one line says the run is over.
//! `BAREMETAL_GPU_REVOKED_PAYS=1` keeps paying, as before.
//!
//! The same from the first command buffer that hangs or faults the GPU, with
//! `BAREMETAL_GPU_FAULT_STOPS` (on on iOS). Three phone runs in a row corrupted the title within
//! 0.1 s of such a command buffer being paid on the CPU: its fences said work had run that had
//! not, and the title used what that work was to write (lists, job records). Holding the payment
//! alone does not hold the title: fences only go up, and the next command buffer of the queue
//! signals a higher value on the GPU. So the host also stops committing: from then on a
//! submission is dropped with nothing paid, and the title stops at its next wait. The run ends
//! as a stand the log names, not as a corruption that reads like a new defect. What the failed
//! command buffer owed is still logged (`value_trace::paid`), marked as not paid.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// `MTLCommandBufferErrorBlacklisted` (now `...AccessRevoked`): what `SubmissionsIgnored` is.
pub(crate) const SUBMISSIONS_IGNORED: isize = 4;

static REVOKED: AtomicBool = AtomicBool::new(false);
/// When the host stopped the GPU (seconds on the failure trace's clock) and why, for the stall
/// report and the screen ([`stopped_line`]).
static STOPPED: std::sync::OnceLock<(f64, String)> = std::sync::OnceLock::new();

/// What the stall report and the screen say once the GPU is stopped: the run is over, since when
/// and why. A run that stands after a stop is the stop's aftermath (its queues wait for writes and
/// signals of work that was dropped), not a defect of its own.
pub(crate) fn stop_line(at: f64, why: &str) -> String {
    format!("GPU stopped at t={at:.1} s ({why}): the run is over")
}

/// [`stop_line`] for this run, once the host has stopped the GPU or the system ignores its work.
pub fn stopped_line() -> Option<String> {
    STOPPED.get().map(|(at, why)| stop_line(*at, why))
}
/// Command buffers that failed for another reason before the revocation.
static FAILED_BEFORE: AtomicU32 = AtomicU32::new(0);

/// What a failed command buffer's error code means for the state: `Some(failures before)` the
/// first time the system ignores a submission.
pub(crate) fn note(revoked: &AtomicBool, before: &AtomicU32, code: isize) -> Option<u32> {
    if code != SUBMISSIONS_IGNORED {
        before.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    (!revoked.swap(true, Ordering::AcqRel)).then(|| before.load(Ordering::Relaxed))
}

/// `MTLCommandBufferErrorTimeout` and `...PageFault`: what iOS's "Caused GPU Hang Error" and a
/// GPU address fault come as.
pub(crate) const HANG: isize = 2;
pub(crate) const PAGE_FAULT: isize = 3;

/// Whether a command buffer that failed with `code` stops the GPU: a hang or a fault, where
/// `stops` (the switch) says so.
pub(crate) fn stops_on(code: isize, stops: bool) -> bool {
    stops && (code == HANG || code == PAGE_FAULT)
}

/// `BAREMETAL_GPU_FAULT_STOPS`: `0` off, anything else on; unset: on on iOS.
pub(crate) fn fault_stops(raw: Option<&str>, ios: bool) -> bool {
    match raw.map(str::trim) {
        None | Some("") => ios,
        Some(v) => v != "0",
    }
}

fn stops() -> bool {
    static STOPS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *STOPS.get_or_init(|| fault_stops(baremetal_core::switches::GPU_FAULT_STOPS.var().ok().as_deref(), cfg!(target_os = "ios")))
}

/// A command buffer failed with `code`, at `at` seconds on the failure trace's clock; `label`: its
/// label, where it has one (`BAREMETAL_TRACE_GPU_FAILS`).
pub(crate) fn failed(code: isize, at: f64, label: Option<String>) {
    let buffer = || label.as_deref().map_or(String::new(), |l| format!(", command buffer {l}"));
    if stops_on(code, stops()) && !REVOKED.swap(true, Ordering::AcqRel) {
        let _ = STOPPED.set((at, format!("Metal error {code}, a hang or a fault{}", buffer())));
        let before = FAILED_BEFORE.fetch_add(1, Ordering::Relaxed);
        tracing::error!(
            "metal: a command buffer hung or faulted the GPU (Metal error {code}): the host stops the GPU here (BAREMETAL_GPU_FAULT_STOPS), after {before} failed before it. \
             Nothing it owed is paid on the CPU and nothing more is committed: the title stops at its next wait for the GPU, and the run is over. \
             What the title does after this line is not a finding."
        );
        return;
    }
    if let Some(before) = note(&REVOKED, &FAILED_BEFORE, code) {
        let _ = STOPPED.set((at, format!("the system ignores this process's GPU work{}", buffer())));
        tracing::error!(
            "metal: the system has revoked this process's use of the GPU after {before} failed command buffers \
             (kIOGPUCommandBufferCallbackErrorSubmissionsIgnored): nothing the title draws from here on runs, and the run is over. \
             {}",
            if pays() {
                "Fence signals and value writes are still paid on the CPU (BAREMETAL_GPU_REVOKED_PAYS=1): what the title does from here on is not to be trusted."
            } else {
                "Fence signals and value writes of work that did not run are no longer paid: the title stops at its next wait for the GPU. What it does after this line is not a finding."
            }
        );
    }
}

/// The GPU finished nothing for `quiet` with command buffer `serial` in flight for `age`, and
/// Metal said nothing (`crate::stalled`): said once, and with `BAREMETAL_GPU_FAULT_STOPS` the GPU
/// is stopped as for a hang error.
pub(crate) fn stalled(serial: u64, age: std::time::Duration, quiet: std::time::Duration, label: Option<String>, at: f64) {
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if SAID.swap(true, Ordering::AcqRel) {
        return;
    }
    let what = label.unwrap_or_else(|| "its passes are named with BAREMETAL_TRACE_GPU_FAILS=1".to_string());
    let stop = stops() && !REVOKED.swap(true, Ordering::AcqRel);
    if stop {
        let _ = STOPPED.set((at, format!("command buffer #{serial} never finished, no error from Metal")));
    }
    tracing::error!(
        "metal: the GPU has stopped without an error from Metal: command buffer #{serial} has been in flight {:.0} s and no command buffer has finished for {:.0} s          (a group waiting at a barrier for a thread that left, or a pass that never ends): {what}. {}",
        age.as_secs_f64(),
        quiet.as_secs_f64(),
        if stop {
            "The host stops the GPU here, as for a hang error (BAREMETAL_GPU_FAULT_STOPS): nothing more is paid or committed, the title stops at its next wait, and the run is over."
        } else {
            "Nothing behind it will run."
        }
    );
}

/// `BAREMETAL_GPU_REVOKED_PAYS=1`: pay on, as before.
fn pays() -> bool {
    static PAYS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *PAYS.get_or_init(|| baremetal_core::switches::GPU_REVOKED_PAYS.on())
}

/// Whether the system ignores the process's GPU work from now on.
pub fn revoked() -> bool {
    REVOKED.load(Ordering::Acquire)
}

/// Whether what command buffers owe is no longer paid from the CPU, and no new command buffer
/// is committed.
pub(crate) fn holds() -> bool {
    revoked() && !pays()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stop_line_says_when_why_and_that_the_run_is_over() {
        assert_eq!(
            stop_line(114.277, "Metal error 2, a hang or a fault, command buffer q7026bf8800 #8303"),
            "GPU stopped at t=114.3 s (Metal error 2, a hang or a fault, command buffer q7026bf8800 #8303): the run is over"
        );
    }

    #[test]
    fn a_hang_or_a_fault_stops_the_gpu_where_the_switch_says_so() {
        assert!(stops_on(HANG, true) && stops_on(PAGE_FAULT, true));
        assert!(!stops_on(HANG, false) && !stops_on(PAGE_FAULT, false));
        // Out of memory (8) and an ignored submission (4) are not a hang or a fault.
        assert!(!stops_on(8, true) && !stops_on(SUBMISSIONS_IGNORED, true));
        // Unset: on on iOS only; 0: off; anything else: on.
        assert!(fault_stops(None, true) && !fault_stops(None, false));
        assert!(!fault_stops(Some(" 0 "), true) && fault_stops(Some("1"), false));
    }

    #[test]
    fn the_first_ignored_submission_revokes_and_says_how_many_failed_before() {
        let (revoked, before) = (AtomicBool::new(false), AtomicU32::new(0));
        // Two hang errors (code 2), then the system ignores the rest.
        assert_eq!(note(&revoked, &before, 2), None);
        assert_eq!(note(&revoked, &before, 2), None);
        assert!(!revoked.load(Ordering::Relaxed));
        assert_eq!(note(&revoked, &before, SUBMISSIONS_IGNORED), Some(2));
        assert!(revoked.load(Ordering::Relaxed));
        // Said once; later failures change nothing.
        assert_eq!(note(&revoked, &before, SUBMISSIONS_IGNORED), None);
        assert_eq!(note(&revoked, &before, 8), None);
        assert!(revoked.load(Ordering::Relaxed));
    }
}
