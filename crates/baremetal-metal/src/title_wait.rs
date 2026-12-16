//! `BAREMETAL_PREWARM_YIELD=1`: the host's background shader work gives way while a title thread
//! waits on a translation or a pipeline compile.
//!
//! The shader prewarm pool, the compute and render warm-ups and the `pipeline-compile` threads all
//! run at the lowest priority of the default class. A title thread that waits on a compile (one of
//! the `pipeline-compile` threads, then Metal's compiler service, at the sender's class) or
//! translates a shader itself shares the cores with all of them: on a phone's first world frame
//! after a translator change, two prewarm workers and the compute warm-up took ~2.4 cores, and the
//! frame waited minutes on 71 compiles. With the switch, every place a title thread waits marks it
//! ([`waiting`]); the warm-ups look between items ([`give_way`]) and sleep while anything is marked,
//! for [`MOST`] at a time, so a stretch of waits pauses them without stopping them for good. An item
//! already started finishes first.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// Title threads waiting now.
static WAITING: AtomicUsize = AtomicUsize::new(0);

/// The longest a warm-up worker sleeps in one [`give_way`] before it takes another item.
pub const MOST: Duration = Duration::from_secs(2);
/// How often a sleeping worker looks again.
const STEP: Duration = Duration::from_millis(10);

/// Whether the switch is on.
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| baremetal_core::switches::PREWARM_YIELD.on())
}

/// A title thread's wait, counted while it lives (nothing with the switch off).
pub struct Waiting(bool);

/// Marks the calling (title) thread as waiting until the returned value is dropped.
pub fn waiting() -> Waiting {
    Waiting(on() && {
        WAITING.fetch_add(1, Relaxed);
        true
    })
}

impl Drop for Waiting {
    fn drop(&mut self) {
        if self.0 {
            WAITING.fetch_sub(1, Relaxed);
        }
    }
}

/// Title threads waiting now.
pub fn now() -> usize {
    WAITING.load(Relaxed)
}

/// For a warm-up worker between items: while a title thread waits, sleeps, for at most [`MOST`].
/// Returns how long it slept.
pub fn give_way() -> Duration {
    if !on() {
        return Duration::ZERO;
    }
    give_way_while(|| now() > 0, MOST)
}

/// [`give_way`]'s loop: sleeps while `busy` says so, for at most `most`.
fn give_way_while(busy: impl Fn() -> bool, most: Duration) -> Duration {
    let started = Instant::now();
    while busy() && started.elapsed() < most {
        std::thread::sleep(STEP);
    }
    started.elapsed()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_worker_gives_way_while_the_title_waits_and_no_longer_than_most() {
        // Nothing waiting: no sleep at all.
        assert!(give_way_while(|| false, MOST) < STEP);
        // Waiting for good: at most `most`.
        let most = Duration::from_millis(60);
        let slept = give_way_while(|| true, most);
        assert!(slept >= most && slept < most + Duration::from_millis(200), "{slept:?}");
        // Waiting a while: until it ends.
        let until = Instant::now() + Duration::from_millis(30);
        let slept = give_way_while(|| Instant::now() < until, Duration::from_secs(5));
        assert!(slept >= Duration::from_millis(30) && slept < Duration::from_secs(1), "{slept:?}");
    }

    #[test]
    fn a_wait_counts_only_while_it_lives_and_only_with_the_switch() {
        let before = now();
        {
            let _w = Waiting(true);
            WAITING.fetch_add(1, Relaxed);
            assert_eq!(now(), before + 1);
        }
        assert_eq!(now(), before);
        // Off: nothing is counted, and dropping it takes nothing away.
        drop(Waiting(false));
        assert_eq!(now(), before);
    }
}
