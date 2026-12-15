//! `BAREMETAL_WATCH_BAD_JOB`: when the title's job runner (image +0x63cd0) calls a job whose function reads
//! 0x100000000, the run goes on without that job, after the usual report of the bad dispatch.
//!
//! Why. Phone runs ended in the job runner calling 0x100000000. The job (0x70062eba80 in build 202612120206)
//! lay in the title's own heap, in pool-backed memory, and the memory around it held 32-byte records of
//! another kind written by the title's CPU code: the job's memory had another owner. Going on shows what the
//! run does next and keeps the words around the job readable for `BAREMETAL_WATCH_WORDS`.
//!
//! How. The job is skipped as an import that returns 0 would be: `rax` 0 and the return address popped. The
//! job's memory is not made read-only (it was until build 202612151500): it is pool-backed, Metal buffers wrap
//! that memory, and a read-only page there loses the GPU's writes ([`crate::write_watch`]).
//!
//! Limits. At most `MOST_SKIPS` jobs are skipped; the next bad dispatch ends the run as before. Off by
//! default. The switch's value is still a number of seconds (1 to 600) so that settings written for the
//! earlier watch keep working; any of them turns the skip on.

use std::time::Duration;

/// The value a pointer into the image reads with its low half zeroed: the function the runner was given.
pub const ZEROED: u64 = 0x1_0000_0000;
/// Jobs skipped at most.
pub const MOST_SKIPS: u32 = 16;

/// The switch's value: seconds, 1 to 600 (any of them turns the skip on; module docs); unset, empty, `0` or
/// `off` is off (the run ends at the bad dispatch).
pub fn parse(raw: Option<&str>) -> Result<Option<Duration>, String> {
    match raw.map(str::trim) {
        None | Some("" | "0" | "off") => Ok(None),
        Some(v) => match v.parse::<u64>() {
            Ok(s) if (1..=600).contains(&s) => Ok(Some(Duration::from_secs(s))),
            _ => Err(format!(
                "BAREMETAL_WATCH_BAD_JOB={v}: seconds from 1 to 600, or 0"
            )),
        },
    }
}

/// Whether a dispatch to `target` from the lifted function `from` is the job runner calling a job whose
/// function reads [`ZEROED`]: the one bad dispatch that is skipped.
pub fn the_bad_job(target: u64, from: &str) -> bool {
    target == ZEROED && from.ends_with("+0x63cd0")
}

mod sys {
    use super::*;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU32, Ordering};

    static SKIPS: AtomicU32 = AtomicU32::new(0);

    fn asked() -> bool {
        static ASKED: OnceLock<bool> = OnceLock::new();
        *ASKED.get_or_init(|| {
            match parse(
                baremetal_core::switches::WATCH_BAD_JOB
                    .var()
                    .ok()
                    .as_deref(),
            ) {
                Ok(asked) => asked.is_some(),
                Err(e) => {
                    tracing::warn!("{e}");
                    false
                }
            }
        })
    }

    /// At an unresolved dispatch: if the switch is on and this is the job runner calling a job whose function
    /// reads 0x100000000, skips the job as a call that returns 0 and returns `true`; the run goes on. `false`
    /// otherwise: the run ends at the dispatch as before.
    pub fn skip(cpu: &mut baremetal_rt::Cpu, target: u64, from: &str) -> bool {
        if !asked() || !the_bad_job(target, from) {
            return false;
        }
        let n = SKIPS.fetch_add(1, Ordering::Relaxed) + 1;
        if n > MOST_SKIPS {
            return false;
        }
        let job = cpu.r[3];
        tracing::error!(
            "bad job: the job at {job:#x} is skipped and the run goes on (BAREMETAL_WATCH_BAD_JOB, skip {n} of at most {MOST_SKIPS}); its memory is not watched"
        );
        // The callee's `ret`: rax 0, the return address the call pushed popped.
        cpu.r[0] = 0;
        cpu.r[4] = cpu.r[4].wrapping_add(8);
        true
    }
}

pub use sys::skip;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch() {
        assert_eq!(parse(None), Ok(None));
        assert_eq!(parse(Some(" off ")), Ok(None));
        assert_eq!(parse(Some("0")), Ok(None));
        assert_eq!(parse(Some("30")), Ok(Some(Duration::from_secs(30))));
        assert!(parse(Some("601")).is_err());
        assert!(parse(Some("on")).is_err());
    }

    #[test]
    fn only_the_runner_calling_a_zeroed_pointer_is_skipped() {
        assert!(the_bad_job(0x1_0000_0000, "game_scarlett_master+0x63cd0"));
        assert!(!the_bad_job(0x1_0000_0008, "game_scarlett_master+0x63cd0"));
        assert!(!the_bad_job(
            0x1_0000_0000,
            "game_scarlett_master+0x25e5000"
        ));
        assert!(!the_bad_job(
            0x00ff_ff01_1d57_a040,
            "game_scarlett_master+0x221c1f0"
        ));
    }
}
