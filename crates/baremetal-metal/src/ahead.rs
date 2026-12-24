//! `BAREMETAL_TEXTURE_SWAP_WAIT=1`: textures made resident ahead of the heap entries that will show
//! them.
//!
//! A heap's own residency set takes a texture with the entry that shows it, and is committed at most
//! every half second on iOS (`gfx`'s `COMMIT_GAP`); until then only a pass that names the entry's
//! range has the texture resident, and one that reaches it at an index the host does not see samples
//! nothing. This set holds what `reside_ahead` is given, and is committed once at the next submission,
//! before its command buffer is made (`Metal::make_resident`): it is on every queue from the queue's
//! first submission, so all command buffers made from then on have it. A member leaves when the heaps'
//! own sets have it, or the title gives it up (`members.rs`).
//!
//! The set retains nothing, so the members are retained here, and after they left until the work
//! made before that is done.

mod members;

#[cfg(target_vendor = "apple")]
mod set {
    use super::members::{For, Members};
    use crate::gfx::{RESIDENCY, Res, Texture};
    use crate::metal::{Metal, residency_timed};
    use crate::pool_relief::wired_excess;
    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2_metal::{MTLDevice, MTLResidencySet, MTLResidencySetDescriptor, MTLResource};
    use std::cell::{Cell, OnceCell, RefCell};
    use std::rc::{Rc, Weak};
    use std::time::{Duration, Instant};

    type Set = Retained<ProtocolObject<dyn MTLResidencySet>>;

    /// The time between two looks for members to let go when none came: each is a commit of its own.
    const LOOK: Duration = Duration::from_millis(250);

    /// The set and its members, made at the first submission. A member's texture is gone once neither
    /// the title nor an entry has it.
    #[derive(Default)]
    pub(crate) struct Ahead {
        set: OnceCell<Option<Set>>,
        members: RefCell<Members<(Res, Weak<Texture>)>>,
        looked: Cell<Option<Instant>>,
        /// The set was asked to be resident: what a commit adds from then on is so at once.
        requested: Cell<bool>,
    }

    fn gone((_, texture): &(Res, Weak<Texture>)) -> bool {
        texture.strong_count() == 0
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

        /// At each submission, before its command buffer is made: the set takes what was asked for since
        /// the last one, and lets go of the members that were in it for their time and those that are
        /// gone (now and then, when none comes). Work committed before has what it has, as with the
        /// heaps' own sets.
        pub(crate) fn ahead_round(&self) {
            let Some(Some(set)) = self.ahead.set.get() else { return };
            let mut members = self.ahead.members.borrow_mut();
            let new = members.has_new();
            if !new && self.ahead.looked.get().is_none_or(|at| at.elapsed() < LOOK) {
                return;
            }
            let Some(_changes) = RESIDENCY.changes() else { return };
            let now = Instant::now();
            self.ahead.looked.set(Some(now));
            let left = members.settle(now, gone, |(resource, _)| set.addAllocation(ProtocolObject::from_ref(&**resource)));
            let left: Vec<Res> = left.into_iter().map(|(resource, _)| resource).collect();
            for resource in &left {
                set.removeAllocation(ProtocolObject::from_ref(&**resource));
            }
            if new || !left.is_empty() {
                residency_timed("ahead_commit", Some(set), || set.commit());
            }
            self.keep_until_done(left, Vec::new());
            // As the heaps' sets: resident between the command buffers too, unless the phone's wired
            // memory is past its ceiling.
            if new && !self.ahead.requested.get() && self.request_residency && wired_excess().is_none() {
                residency_timed("ahead_request", Some(set), || set.requestResidency());
                self.ahead.requested.set(true);
            }
        }

        /// Makes `textures` resident for every command buffer made from the next submission on, for as
        /// long as [`Members::want`] says: whether each is.
        pub fn reside_ahead(&self, textures: &[Rc<Texture>], waits: bool) -> Vec<bool> {
            // Not before the queues have it, nor once the GPU is stopped.
            if !matches!(self.ahead.set.get(), Some(Some(_))) || RESIDENCY.changes().is_none() {
                return vec![false; textures.len()];
            }
            let (now, what) = (Instant::now(), For { waits, tight: wired_excess().is_some() });
            let mut members = self.ahead.members.borrow_mut();
            let mut one = |texture: &Rc<Texture>| {
                let resource = texture.resource();
                let key = Retained::as_ptr(&resource).cast::<()>() as usize;
                let bytes = MTLResource::allocatedSize(&*resource) as u64;
                members.want(key, bytes, what, now, gone, || (resource.clone(), Rc::downgrade(texture))).is_some()
            };
            textures.iter().map(&mut one).collect()
        }
    }
}
#[cfg(target_vendor = "apple")]
pub(crate) use set::Ahead;
