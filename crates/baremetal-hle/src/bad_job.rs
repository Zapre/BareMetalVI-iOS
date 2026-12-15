//! `BAREMETAL_WATCH_BAD_JOB`: when the title's job runner (image +0x63cd0) calls a job whose function reads
//! 0x100000000, the run goes on without that job, and for the seconds the switch gives every store into the
//! job's memory is logged with the code that made it.
//!
//! Why. Phone runs ended in the job runner calling 0x100000000. The job (0x70062eba80 in build 202612120206)
//! lay in the title's first committed `XMemVirtualAlloc` block (1162 MiB, one pool), inside the title's own
//! heap: no host allocator hands out blocks there, and the host released or decommitted none of that block in
//! the whole run. The memory around the job held 32-byte records of another kind, with pointers into the same
//! block and into the image: the title's CPU code had written it, so the job's memory has another owner. Who
//! that owner is says which title allocator handed the job's block out again. The memory there is still
//! written after the failure (the new owner keeps using it), so the stores that follow name the owner.
//!
//! How. The job is skipped as an import that returns 0 would be: `rax` 0 and the return address popped. The
//! stores into `[job - LEAD, job + SPAN)` are logged by a write watch ([`crate::write_watch`], which has the
//! method and its limits), up to `MOST_LINES`, as "write watch: store ... (bad job <job>+<offset>)".
//!
//! Limits. At most `MOST_JOBS` jobs are watched and `MOST_SKIPS` skipped; the next bad dispatch ends the run
//! as before. Off by default.

use std::time::Duration;

/// The value a pointer into the image reads with its low half zeroed: the function the runner was given.
pub const ZEROED: u64 = 0x1_0000_0000;
/// Watched bytes before the job and from the job on.
pub const LEAD: u64 = 0x40;
pub const SPAN: u64 = 0x140;
/// Jobs watched at most, and jobs skipped at most.
pub const MOST_JOBS: usize = 4;
pub const MOST_SKIPS: u32 = 16;
/// Stores logged per job at most.
pub const MOST_LINES: u32 = 256;

/// The switch's value: seconds to watch, 1 to 600; unset, empty, `0` or `off` is off (the run ends at the
/// bad dispatch).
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
/// function reads [`ZEROED`]: the one bad dispatch the watch skips.
pub fn the_bad_job(target: u64, from: &str) -> bool {
    target == ZEROED && from.ends_with("+0x63cd0")
}

mod sys {
    use super::*;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

    static SKIPS: AtomicU32 = AtomicU32::new(0);
    /// The jobs watched (0: none).
    static JOBS: [AtomicU64; MOST_JOBS] = [const { AtomicU64::new(0) }; MOST_JOBS];

    fn asked() -> Option<Duration> {
        static ASKED: OnceLock<Option<Duration>> = OnceLock::new();
        *ASKED.get_or_init(|| {
            match parse(
                baremetal_core::switches::WATCH_BAD_JOB
                    .var()
                    .ok()
                    .as_deref(),
            ) {
                Ok(asked) => asked,
                Err(e) => {
                    tracing::warn!("{e}");
                    None
                }
            }
        })
    }

    /// Watches the memory of `job` ([`crate::write_watch`]). Returns the watched range, or why it is not
    /// watched.
    fn arm(job: u64, asked: Duration) -> Result<(u64, u64), String> {
        let slot = JOBS
            .iter()
            .position(|j| {
                j.compare_exchange(0, job, Ordering::AcqRel, Ordering::Relaxed)
                    .is_ok()
            })
            .ok_or_else(|| format!("{MOST_JOBS} jobs are watched already"))?;
        let from = job.saturating_sub(LEAD);
        let until = std::time::Instant::now() + asked;
        let place = crate::write_watch::Place::At(from);
        crate::write_watch::watch(
            format!("bad job {job:#x}"),
            place,
            LEAD + SPAN,
            Some(job),
            MOST_LINES,
            Some(until),
        )
        .inspect_err(|_| JOBS[slot].store(0, Ordering::Release))?;
        Ok((from, job.saturating_add(SPAN)))
    }

    /// At an unresolved dispatch: if the switch is on and this is the job runner calling a job whose function
    /// reads 0x100000000, skips the job as a call that returns 0, watches the job's memory, and returns
    /// `true`; the run goes on. `false` otherwise: the run ends at the dispatch as before.
    pub fn skip(cpu: &mut baremetal_rt::Cpu, target: u64, from: &str) -> bool {
        let Some(asked) = asked() else {
            return false;
        };
        if !the_bad_job(target, from) || SKIPS.fetch_add(1, Ordering::Relaxed) >= MOST_SKIPS {
            return false;
        }
        let job = cpu.r[3];
        let watched = if JOBS.iter().any(|j| j.load(Ordering::Relaxed) == job) {
            Err("it is watched already".to_string())
        } else {
            arm(job, asked)
        };
        match watched {
            Ok((from_at, to)) => tracing::error!(
                "bad job: the job at {job:#x} is skipped and the run goes on (BAREMETAL_WATCH_BAD_JOB); stores into [{from_at:#x}, {to:#x}) are logged for {} s",
                asked.as_secs()
            ),
            Err(why) => tracing::error!(
                "bad job: the job at {job:#x} is skipped and the run goes on; its memory is not watched: {why}"
            ),
        }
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
