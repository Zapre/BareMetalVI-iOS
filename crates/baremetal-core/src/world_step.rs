//! The longest step the title's world takes in one frame, as it is really in force.
//!
//! `BAREMETAL_WORLD_STEP_MS` only asks for one. The part of the host that answers the title's clock cuts
//! it to what the game library in use takes, and leaves the title's own where it cannot answer at all. What
//! judges the title's pictures by how far its world goes in a frame (a cut or a fast turn?) lives in
//! crates that know nothing of that clock, so the clock says it here.

use std::sync::atomic::{AtomicU32, Ordering};

/// In milliseconds; 0 for the title's own.
static LONGEST_MS: AtomicU32 = AtomicU32::new(0);

/// From now on the longest step is `ms` milliseconds; 0: the title's own.
pub fn say(ms: u32) {
    LONGEST_MS.store(ms, Ordering::Relaxed);
}

/// The longest step in seconds; `None`: the title's own (1/15 s).
pub fn longest() -> Option<f64> {
    seconds(LONGEST_MS.load(Ordering::Relaxed))
}

fn seconds(ms: u32) -> Option<f64> {
    (ms > 0).then(|| f64::from(ms) / 1.0e3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_said_is_the_titles_own_step() {
        assert_eq!(longest(), None);
        say(200);
        assert_eq!(longest(), Some(0.2));
        say(0);
        assert_eq!(longest(), None);
    }
}
