//! The first half of a submission ([`Metal::prepare_submission`]): what it takes from state the
//! host's descriptor mirrors share with it, done before any pass is encoded.
//!
//! The host writes heap entries, their ownership (`Dense`) and the guest descriptor jobs under the
//! title lock, and so does `submit_passes` while it encodes. Moving encoding off that lock
//! (shared side-session notes, `execute-off-lock-design.md`) needs that work taken out of the
//! encoding first. This is that step, still called at the top of `submit_passes` on the same
//! thread, under the same lock:
//!
//! - the guest descriptor jobs queued since the last submission are taken;
//! - kept objects whose work finished are let go, the gate's statistics read, and with
//!   `BAREMETAL_TRACE_GPU_FAILS` what is in flight reported;
//! - every heap set the passes reach is committed once (`Metal::commit_heap`, which also reads
//!   the device's free memory for the set's floor).
//!
//! Entries do not change while a submission is encoded, so a set committed here is the one its
//! first naming pass committed before, with the same free-memory floor. The passes still commit
//! through `use_heap_cb` and `use_heaps_encoder` as before: they find nothing to do unless a set's
//! `STEP_GAP` (100 ms) falls due during the encode, and then commit its next step as before.
//! Stage 2 must remove those pass-level commits, which write `Dense` and the set off the lock;
//! from then on a step falling due mid-encode waits for the next submission's prepare.
//!
//! Left in the encoding, to move with the encode thread: residency by encoder without sets
//! (`use_heaps_encoder` reads `Dense` for the ranges each encoder reaches), and the per-command-
//! buffer lists (`cb_pipes`, `cb_fills`, `fill_notes`), the pass samples and the trace buffers,
//! which belong to the submission being encoded.

use super::*;

/// What [`Metal::prepare_submission`] hands the encoding.
pub(super) struct Prepared {
    /// The guest descriptor jobs to run before the first pass (`guest::HeapState`).
    pub(super) guest: Vec<guest::Pending>,
}

impl Metal {
    /// The shared-state half of `submit_passes`, before any pass of `work` is encoded.
    pub(super) fn prepare_submission(&self, work: &PassSubmission<'_, Self>) -> Prepared {
        let guest = self.guest.pending.take();
        self.let_go_of_done();
        self.log_gate_stats();
        if self.trace_fails {
            report_in_flight();
        }
        let mut seen: Vec<*const Heap> = Vec::new();
        let mut commit = |heaps: &Heaps<'_, Self>| {
            for h in [heaps.resource, heaps.sampler].into_iter().flatten() {
                if h.set.is_some() && !seen.contains(&std::ptr::from_ref(h)) {
                    seen.push(h);
                    let _heap_sets = Timer::new(Metric::HeapSets);
                    crate::wire_ready::heap_used(&h.used);
                    self.commit_heap(h);
                }
            }
        };
        for pass in work.passes {
            match pass {
                Pass::Compute(dispatches) => dispatches.iter().for_each(|d| commit(&d.heaps)),
                Pass::Render(rp) => rp.draws.iter().for_each(|d| commit(&d.heaps)),
                Pass::Ambient(_) | Pass::Upscale(_) | Pass::Planes(_) | Pass::Own(_) | Pass::Blit(_) | Pass::ClearColorRects { .. } => {}
            }
        }
        Prepared { guest }
    }
}
