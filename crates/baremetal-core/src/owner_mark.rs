//! The owner's mark: whoever plays holds both sticks of the controller in for a second to say "now". The app
//! writes the line with the time (`BAREMETAL_TRACE_PLACE`, `BAREMETAL_TRACE_BLACK`) and counts the mark here,
//! where a trace in another crate finds that there is a new one and writes what it knows of that moment.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

static MARKS: AtomicU64 = AtomicU64::new(0);

/// The owner marked this moment.
pub fn set() {
    MARKS.fetch_add(1, Relaxed);
}

/// The marks of this run so far.
pub fn count() -> u64 {
    MARKS.load(Relaxed)
}
