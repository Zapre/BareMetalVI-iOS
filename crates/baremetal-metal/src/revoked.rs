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

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// `MTLCommandBufferErrorBlacklisted` (now `...AccessRevoked`): what `SubmissionsIgnored` is.
pub(crate) const SUBMISSIONS_IGNORED: isize = 4;

static REVOKED: AtomicBool = AtomicBool::new(false);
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

/// A command buffer failed with `code`.
pub(crate) fn failed(code: isize) {
    if let Some(before) = note(&REVOKED, &FAILED_BEFORE, code) {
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

/// `BAREMETAL_GPU_REVOKED_PAYS=1`: pay on, as before.
fn pays() -> bool {
    static PAYS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *PAYS.get_or_init(|| baremetal_core::switches::GPU_REVOKED_PAYS.on())
}

/// Whether the system ignores the process's GPU work from now on.
pub fn revoked() -> bool {
    REVOKED.load(Ordering::Acquire)
}

/// Whether what command buffers owe is no longer paid from the CPU.
pub(crate) fn holds() -> bool {
    revoked() && !pays()
}

#[cfg(test)]
mod tests {
    use super::*;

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
