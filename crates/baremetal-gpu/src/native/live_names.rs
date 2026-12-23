//! What this crate enters in the table of live numbers (`baremetal_core::live_table`).

use std::sync::atomic::AtomicU64;

use baremetal_core::live_table::{self, TABLE};

/// `frames`: frames presented; `draws`, `dispatches`: what the title recorded, from 0 again after
/// each line "frame presented"; `mesh`: mesh dispatches encoded; `skip_groups`: which groups of
/// `BAREMETAL_SKIP_GROUPS` are left out and their turns (`super::skips::LIVE`), which may be written.
pub(crate) fn enter(frames: &'static AtomicU64) {
    let numbers = [
        ("frames", frames),
        ("draws", &crate::list::DRAWS),
        ("dispatches", &crate::list::DISPATCHES),
        ("mesh", &super::glue::MESH_COUNTS[0]),
    ];
    let mut all = live_table::enter("skip_groups", &super::skips::LIVE);
    for (name, number) in numbers {
        all &= live_table::enter(name, number);
    }
    tracing::info!(all, "live table at {:p}, {} names", &TABLE, TABLE.read().len());
}
