//! `BAREMETAL_TEXTURE_SWAP_WAIT=1`: textures made resident ahead of the heap entries that will show
//! them.
//!
//! A heap's own residency set takes a texture with the entry that shows it, and is committed at most
//! every half second on iOS (`gfx`'s `COMMIT_GAP`); until then only a pass that names the entry's
//! range has the texture resident, and one that reaches it at an index the host does not see samples
//! nothing. This set holds what `reside_ahead` is given from that moment, and is committed at once:
//! it is on every queue from the queue's first submission, so all command buffers committed from then
//! on have it. A member leaves when the heaps' own sets have it, or the title gives it up (`members.rs`).
//!
//! The set retains nothing, so the members are retained here, and after they left until the work
//! made before that is done.

mod members;

#[cfg(target_vendor = "apple")]
mod set {
    use super::members::Members;
    use crate::gfx::{RESIDENCY, Res, Texture};
    use crate::metal::Metal;
    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2_metal::{MTLDevice, MTLResidencySet, MTLResidencySetDescriptor, MTLResource};
    use std::cell::{Cell, OnceCell, RefCell};
    use std::rc::{Rc, Weak};
    use std::time::{Duration, Instant};

    type Set = Retained<ProtocolObject<dyn MTLResidencySet>>;

    /// The time between two looks for members to let go when none comes: each is a commit of its own.
    const LOOK: Duration = Duration::from_millis(250);

    /// The set and its members, made at the first submission. A member's texture is gone once neither
    /// the title nor an entry has it.
    #[derive(Default)]
    pub(crate) struct Ahead {
        set: OnceCell<Option<Set>>,
        members: RefCell<Members<(Res, Weak<Texture>)>>,
        looked: Cell<Option<Instant>>,
    }

    impl Metal {
        /// The set of what is resident ahead, for a queue's first submission. `None` without the
        /// switch, or where the queues have no pool set.
        pub(crate) fn ahead_set(&self) -> Option<&Set> {
            let make = || {
                if !baremetal_core::switches::TEXTURE_SWAP_WAIT.on() || !self.residency_sets || !self.pool_sets {
                    return None;
                }
                let made = self.dev.newResidencySetWithDescriptor_error(&MTLResidencySetDescriptor::new());
                made.inspect_err(|e| tracing::warn!(error = %e.localizedDescription(), "no residency set for textures made ahead of their entries"))
                    .ok()
                    .map(crate::gfx::track_residency_set)
            };
            self.ahead.set.get_or_init(make).as_ref()
        }

        /// Lets go of the members that were in the set for their time and of those that are gone; work
        /// committed before has what it has, as with the heaps' own sets. Whether the set changed.
        fn ahead_over(&self, set: &Set, now: Instant) -> bool {
            self.ahead.looked.set(Some(now));
            let over = self.ahead.members.borrow_mut().over(now, |(_, texture)| texture.strong_count() == 0);
            let over: Vec<Res> = over.into_iter().map(|(resource, _)| resource).collect();
            for texture in &over {
                set.removeAllocation(ProtocolObject::from_ref(&**texture));
            }
            let changed = !over.is_empty();
            self.keep_until_done(over, Vec::new());
            changed
        }

        /// At each submission: what is over leaves without a new texture coming.
        pub(crate) fn ahead_round(&self) {
            if let Some(Some(set)) = self.ahead.set.get()
                && self.ahead.looked.get().is_some_and(|at| at.elapsed() >= LOOK)
                && let Some(_changes) = RESIDENCY.changes()
                && self.ahead_over(set, Instant::now())
            {
                set.commit();
            }
        }

        /// Makes `textures` resident for every command buffer committed from here on, for as long as
        /// [`Members::want`] says: whether each is.
        pub fn reside_ahead(&self, textures: &[Rc<Texture>], waits: bool) -> Vec<bool> {
            let none = || vec![false; textures.len()];
            // Not before the queues have it.
            let Some(Some(set)) = self.ahead.set.get() else { return none() };
            let Some(_changes) = RESIDENCY.changes() else { return none() };
            let now = Instant::now();
            let mut changed = self.ahead_over(set, now);
            let mut added = false;
            let mut members = self.ahead.members.borrow_mut();
            let mut resident = Vec::with_capacity(textures.len());
            for texture in textures {
                let resource = texture.resource();
                let key = Retained::as_ptr(&resource).cast::<()>() as usize;
                let bytes = MTLResource::allocatedSize(&*resource) as u64;
                let new = members.want(key, bytes, waits, now, || (resource.clone(), Rc::downgrade(texture)));
                if new == Some(true) {
                    set.addAllocation(ProtocolObject::from_ref(&*resource));
                    (changed, added) = (true, true);
                }
                resident.push(new.is_some());
            }
            drop(members);
            if changed {
                set.commit();
            }
            // As the heaps' sets: resident between the command buffers too, unless the phone's wired
            // memory is past its ceiling.
            if added && self.request_residency && crate::pool_relief::wired_excess().is_none() {
                set.requestResidency();
            }
            resident
        }
    }
}
#[cfg(target_vendor = "apple")]
pub(crate) use set::Ahead;
