//! What a submission owes the host once the backend has answered ([`NativeHost::execute`]).
//!
//! `execute` prepares a submission under the title lock, hands its passes to the backend and then
//! settles what only the answer decides: twin copies that never ran go back, the value writes of a
//! submission that never committed are paid on the CPU in order, and the texture ranges the GPU
//! writes are noted for the copy back. Those follow-ups are taken here as an owned record before the
//! backend is asked ([`AfterSubmit`]) and applied with its answer ([`NativeHost::after_submit`]).
//!
//! Today both happen at once, on the same thread, under the lock. The record is the host's half of
//! moving encoding off the title lock (shared side-session notes, `execute-off-lock-design.md`,
//! stage 1): an encode thread answers later, and the record waits for that answer on the host's
//! side, where its `Rc`s are made and dropped under the lock.

use super::*;

/// The twins one copy pass brings up to date, each with the side it was newer at before.
type Copied<B> = Vec<(Rc<Twin<B>>, u8)>;

/// The follow-ups of one submission, decided by the backend's answer.
pub(super) struct AfterSubmit<B: GraphicsBackend> {
    /// Each twin copy pass: its index among the passes, and the twins it brings up to date with
    /// the side each was newer at before (`twin_copies_before`).
    twin_copies: Vec<(usize, Copied<B>)>,
    /// The submission's fence waits: the fills of a submission that never committed are paid only
    /// once they are reached (#484).
    waits: Vec<(Rc<B::Fence>, u64)>,
    /// The value writes (title address, length, byte) of its blit passes, in queue order.
    fills: Vec<(u64, usize, u8)>,
    /// Title ranges the GPU writes (`write_watch::GpuWrites::capture`).
    #[cfg(target_vendor = "apple")]
    texture_writes: Vec<(usize, u64, u64)>,
}

impl<B: GraphicsBackend> AfterSubmit<B> {
    /// The record of a submission whose kept commands are `cmds`, grouped into `groups`, with twin
    /// copies `pre` (by command) placed as passes `copy_passes` (pass, command).
    pub(super) fn new(
        cmds: &[&Cmd<B>],
        groups: &[Group],
        pre: &[Vec<TwinCopy<B>>],
        copy_passes: &[(usize, usize)],
        waits: &[(&Rc<B::Fence>, u64)],
        #[cfg(target_vendor = "apple")] texture_writes: Vec<(usize, u64, u64)>,
    ) -> AfterSubmit<B> {
        let twin_copies = copy_passes
            .iter()
            .map(|&(n, k)| (n, pre[k].iter().map(|(t, _, was)| (Rc::clone(t), *was)).collect()))
            .collect();
        let mut fills = Vec::new();
        for group in groups {
            let Group::Blit(a, b) = group else { continue };
            for cmd in &cmds[*a..*b] {
                if let Cmd::Fill { dst, len, value } = cmd {
                    fills.push((*dst, *len, *value));
                }
            }
        }
        AfterSubmit {
            twin_copies,
            waits: waits.iter().map(|(f, v)| (Rc::clone(f), *v)).collect(),
            fills,
            #[cfg(target_vendor = "apple")]
            texture_writes,
        }
    }
}

impl<B: DescriptorBackend> NativeHost<B> {
    /// Settles `after` with the backend's answer `submitted` for that submission.
    pub(super) fn after_submit(&self, after: AfterSubmit<B>, submitted: &Result<(), SubmitFailure>) {
        #[cfg(target_vendor = "apple")]
        if submitted.is_ok() && !after.texture_writes.is_empty() && let Some(mark) = self.backend.work_mark() {
            self.texture_gpu_writes.borrow_mut().submitted(mark, after.texture_writes);
        }
        let Err(f) = submitted else { return };
        // A twin copy that never ran (nothing committed, a refused pass, a piece that never
        // started): its twin goes back to the side newer before its first such copy, so a later
        // use copies again (#20). A lost write with no copy before it costs at most a needless copy.
        let mut back: Vec<&Rc<Twin<B>>> = vec![];
        for (n, twins) in &after.twin_copies {
            if f.committed && !f.refused.contains(n) {
                continue;
            }
            for (t, was) in twins {
                if !back.iter().any(|b| Rc::ptr_eq(b, t)) {
                    t.newer.set(*was);
                    back.push(t);
                }
            }
        }
        // A refused submission must not lose its bottom-of-pipe value writes: another queue waits
        // on one of them with no other way to go on, and a lost write is the title's
        // `Unsignaled CrossQueueBarrier`, which kills it (#80).
        //
        // A command buffer that committed carries the refused passes' fills itself: the backend
        // re-encodes them as a blit pass of the same command buffer, in the GPU's order (after
        // the passes that ran, before the fence signals), so a queue the fence releases or a
        // value wait the CPU polls sees the writes only once this submission's earlier GPU passes
        // have run. Paying them here instead would let a waiting queue go on before those passes
        // ran, and a GPU fill that did run would then overwrite a newer value the title wrote.
        //
        // A submission that never committed lost every pass, and no GPU work of its is in
        // flight: its fills are paid on the CPU. They still come after the fence values the
        // submission waited for (#484): while one is not reached, the fills are held and paid by
        // [`Self::pay_held_fills`] once it is. A later lost submission behind held fills is held
        // too, so the fills keep their order.
        if f.committed || after.fills.is_empty() {
            return;
        }
        let paid = after.fills.len();
        self.held_fills.borrow_mut().push_back(HeldFills { waits: after.waits, fills: after.fills });
        let (_, left) = self.pay_held_fills();
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!("native host pays a lost submission's value writes on the CPU (first time; each after at debug level)");
        });
        if left == 0 {
            tracing::debug!("native host paid {paid} value writes of a submission that never committed on the CPU: {f}");
        } else {
            tracing::debug!(
                "native host holds {paid} value writes of a submission that never committed until its waits are reached ({left} submissions held): {f}"
            );
        }
    }
}

/// The twin half of the record, on every host (`refusal_tests` holds the rest of the refusal
/// points, through `Title`, on Apple targets).
#[cfg(test)]
mod tests {
    /// A twin written by unordered access, then a depth clear whose submission `refuse` makes lose
    /// the copy of the twin into the depth texture before it. Resubmitted, the clear must plan that
    /// copy again (#20).
    fn twin_copy_is_planned_again_after(refuse: impl Fn(&super::mirror_tests::Recording, bool)) {
        use super::NativeHost;
        use crate::descriptor::View;
        use baremetal_backend::backend::ComputeBackend;
        use baremetal_backend::resources::{Format, HeapKind, TextureDesc};

        let h = NativeHost::new(super::mirror_tests::Recording::default());
        h.backend.create_queue().unwrap();
        let records = [0u32; 64];
        let start = records.as_ptr() as u64;
        h.heap(HeapKind::Resource, start, 8).unwrap();
        let key = start as usize ^ 0x77ce;
        let desc = TextureDesc::d2(Format::D32Float, 8, 8);
        let depth = h.texture(&desc).unwrap();
        h.register_texture(key, &depth);
        h.register_depth(key, &depth, &desc);
        crate::descriptor::record(
            start,
            View::Unordered(key, 0, Some([41, 4, 0, 0, 0, 0, 0, 0, 0, 0])),
        );
        assert!(h.mirror(start).unwrap());

        // An unordered access clear writes the twin: its side is newer.
        let mut write = super::NativeList::default();
        write.clear_render_target(&h.twin_plane_of(key, 0).unwrap(), [1.0; 4]);
        h.execute(&(), &[&write], &[], &[]).unwrap();

        let mut test = super::NativeList::default();
        test.clear_depth(&depth, 0.5);
        refuse(&h.backend, true);
        assert!(h.execute(&(), &[&test], &[], &[]).is_err());
        refuse(&h.backend, false);
        let copies = h.twin_copies();
        h.execute(&(), &[&test], &[], &[]).unwrap();
        assert_eq!(
            h.twin_copies(),
            copies + 1,
            "the lost copy left the depth side marked newer"
        );
        crate::descriptor::forget(key);
    }

    /// A command buffer that never committed ran none of its twin copies.
    #[test]
    fn a_lost_submission_leaves_the_newer_side_of_a_depth_twin_as_it_was() {
        twin_copy_is_planned_again_after(|b, on| b.refuse_submits.set(on));
    }

    /// A committed command buffer without the blit pass of a twin copy (a pass the backend could
    /// not encode, or one of a piece that never started) did not run that copy.
    #[test]
    fn a_refused_twin_copy_pass_leaves_the_newer_side_of_its_twin_as_it_was() {
        twin_copy_is_planned_again_after(|b, on| b.refuse_blits.set(on));
    }
}
