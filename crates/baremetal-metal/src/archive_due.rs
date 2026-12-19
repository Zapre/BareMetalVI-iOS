//! When the pipeline archive's writer writes the pipelines it added (`archive.rs`): a pure rule,
//! apart from the Metal code so that it is tested on any machine.
//!
//! A pipeline added and not yet written is lost when the run ends with no exit path: iOS ending
//! the app at its memory limit, or the app closed from the switcher. Every later run then compiles
//! it again on its first bind. Launch 1797690541 bound about 730 cold pipelines in its first
//! gameplay frame (2.85 s of it) and ended a few seconds later, inside the writer's usual wait.

use std::time::Duration;

/// Pipelines added after which their write comes at [`BURST_SHARE`] of the wait: a new scene
/// binds hundreds in its first frames.
pub(crate) const BURST: usize = 64;
/// The share of the wait after which a burst is written (60 s: 10 s).
const BURST_SHARE: u32 = 6;
/// The share of the wait after which pipelines are written once memory pressure came since the
/// first was added: a system warning, a GPU failure for want of memory, the host running low
/// (60 s: 5 s). iOS ends an app at its limit seconds after the warnings, with no exit path.
const PRESSED_SHARE: u32 = 12;

/// Whether the pipelines added are due for their write: the first was added `waited` ago, there
/// are `added` of them, `pressed` says memory pressure came since the first, and `wait` is the
/// writer's wait (doubled in a long run, which the shorter waits follow; zero at an exit, when all
/// is due).
pub(crate) fn write_due(waited: Duration, added: usize, pressed: bool, wait: Duration) -> bool {
    waited >= wait || (added >= BURST && waited >= wait / BURST_SHARE) || (pressed && waited >= wait / PRESSED_SHARE)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: Duration = Duration::from_secs(60);
    fn s(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn a_few_pipelines_wait_the_usual_time() {
        assert!(!write_due(s(59), 3, false, MIN));
        assert!(write_due(s(60), 3, false, MIN));
    }

    #[test]
    fn a_burst_is_written_after_a_sixth_of_the_wait() {
        assert!(!write_due(s(9), BURST, false, MIN));
        assert!(write_due(s(10), BURST, false, MIN));
        assert!(!write_due(s(30), BURST - 1, false, MIN), "one short of a burst waits as usual");
    }

    #[test]
    fn memory_pressure_writes_after_a_twelfth_of_the_wait() {
        assert!(!write_due(s(4), 1, true, MIN));
        assert!(write_due(s(5), 1, true, MIN));
    }

    #[test]
    fn the_shorter_waits_double_with_the_wait() {
        let doubled = 2 * MIN;
        assert!(!write_due(s(10), BURST, false, doubled));
        assert!(write_due(s(20), BURST, false, doubled));
        assert!(!write_due(s(5), 1, true, doubled));
        assert!(write_due(s(10), 1, true, doubled));
    }

    #[test]
    fn at_an_exit_everything_is_due() {
        assert!(write_due(Duration::ZERO, 1, false, Duration::ZERO));
    }
}
