//! `BAREMETAL_TEXTURE_SWAP_WAIT=1`: textures made resident ahead of the heap entries that will show
//! them.
//!
//! A heap's own residency set takes a texture with the entry that shows it, and is committed at most
//! every half second on iOS (`gfx`'s `COMMIT_GAP`); until then only a pass that names the entry's
//! range has the texture resident, and one that reaches it at an index the host does not see samples
//! nothing. This set holds what `reside_ahead` is given from that moment, and is committed at once:
//! it is on every queue from the queue's first submission, so all command buffers committed from then
//! on have it. A member leaves after [`KEEP`]: its entries were written within a second of its coming
//! (`baremetal-gpu`'s `textures/swap.rs`), and the heaps' own sets were committed since.
//!
//! The set retains nothing, so the members are retained here, and after they left until the work
//! made before that is done.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

/// The longest a texture waits for its entries (1 s), the longest a heap's set waits for its commit
/// (0.5 s), and as much again.
const KEEP: Duration = Duration::from_secs(2);
/// Bytes of the members at most. They are textures the title has anyway: this bounds what one it gave
/// up meanwhile holds on to.
const MOST: u64 = 128 << 20;

/// The members, by allocation.
pub(crate) struct Members<T> {
    held: HashMap<usize, (T, u64, Instant)>,
    /// As they came or were asked for again, the longest ago first.
    order: VecDeque<(usize, Instant)>,
    bytes: u64,
}

impl<T> Default for Members<T> {
    fn default() -> Self {
        Self { held: HashMap::new(), order: VecDeque::new(), bytes: 0 }
    }
}

impl<T> Members<T> {
    /// Allocation `key` of `bytes` is wanted at `now`: `None` when there is no room for it, else
    /// whether it is new.
    pub(crate) fn want(&mut self, key: usize, bytes: u64, now: Instant, member: impl FnOnce() -> T) -> Option<bool> {
        if let Some(held) = self.held.get_mut(&key) {
            held.2 = now;
            self.order.push_back((key, now));
            return Some(false);
        }
        if self.bytes + bytes > MOST {
            return None;
        }
        self.held.insert(key, (member(), bytes, now));
        self.order.push_back((key, now));
        self.bytes += bytes;
        Some(true)
    }

    /// Those nobody asked for in the last [`KEEP`]: members no more.
    pub(crate) fn over(&mut self, now: Instant) -> Vec<T> {
        let mut over = Vec::new();
        while let Some(&(key, at)) = self.order.front() {
            if now.saturating_duration_since(at) < KEEP {
                break;
            }
            self.order.pop_front();
            // Asked for again later otherwise.
            if self.held.get(&key).is_some_and(|h| h.2 == at)
                && let Some((member, bytes, _)) = self.held.remove(&key)
            {
                self.bytes -= bytes;
                over.push(member);
            }
        }
        over
    }
}

#[cfg(target_vendor = "apple")]
mod set {
    use super::Members;
    use crate::gfx::{RESIDENCY, Res, Texture};
    use crate::metal::Metal;
    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2_metal::{MTLDevice, MTLResidencySet, MTLResidencySetDescriptor, MTLResource};
    use std::cell::{OnceCell, RefCell};
    use std::rc::Rc;
    use std::time::Instant;

    type Set = Retained<ProtocolObject<dyn MTLResidencySet>>;

    /// The set and its members, made at the first submission.
    #[derive(Default)]
    pub(crate) struct Ahead {
        set: OnceCell<Option<Set>>,
        members: RefCell<Members<Res>>,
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

        /// Lets go of the members that were in the set for their time. Whether the set changed.
        fn ahead_over(&self, set: &Set, now: Instant) -> bool {
            let over = self.ahead.members.borrow_mut().over(now);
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
                && let Some(_changes) = RESIDENCY.changes()
                && self.ahead_over(set, Instant::now())
            {
                set.commit();
            }
        }

        /// Makes `textures` resident for every command buffer committed from here on, for two
        /// seconds. `false` when that is not so for all of them.
        pub fn reside_ahead(&self, textures: &[Rc<Texture>]) -> bool {
            // Not before the queues have it.
            let Some(Some(set)) = self.ahead.set.get() else { return false };
            let Some(_changes) = RESIDENCY.changes() else { return false };
            let now = Instant::now();
            let mut changed = self.ahead_over(set, now);
            let (mut all, mut added) = (true, false);
            let mut members = self.ahead.members.borrow_mut();
            for texture in textures {
                let resource = texture.resource();
                let key = Retained::as_ptr(&resource).cast::<()>() as usize;
                let bytes = MTLResource::allocatedSize(&*resource) as u64;
                match members.want(key, bytes, now, || resource.clone()) {
                    Some(true) => {
                        set.addAllocation(ProtocolObject::from_ref(&*resource));
                        (changed, added) = (true, true);
                    }
                    Some(false) => {}
                    None => all = false,
                }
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
            all
        }
    }
}
#[cfg(target_vendor = "apple")]
pub(crate) use set::Ahead;

#[cfg(test)]
mod tests {
    use super::{KEEP, MOST, Members};
    use std::time::{Duration, Instant};

    /// A member stays for its time from when it was last asked for, and is retained as long.
    #[test]
    fn a_member_leaves_after_its_time() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut m = Members::default();
        assert_eq!(m.want(1, 10, at(0), || 'a'), Some(true));
        assert_eq!(m.want(2, 10, at(500), || 'b'), Some(true));
        assert_eq!(m.want(1, 10, at(1000), || unreachable!()), Some(false));
        let keep = KEEP.as_millis() as u64;
        assert!(m.over(at(keep)).is_empty(), "asked for again since");
        assert_eq!(m.over(at(500 + keep)), ['b']);
        assert_eq!(m.over(at(999 + keep)), []);
        assert_eq!(m.over(at(1000 + keep)), ['a']);
        assert_eq!((m.bytes, m.held.len(), m.order.len()), (0, 0, 0));
    }

    /// What the title gave up meanwhile is held on to within a bound, and room comes back.
    #[test]
    fn the_members_are_bounded() {
        let start = Instant::now();
        let mut m = Members::default();
        assert_eq!(m.want(1, MOST - 5, start, || ()), Some(true));
        assert_eq!(m.want(2, 6, start, || ()), None);
        assert_eq!(m.want(3, 5, start, || ()), Some(true));
        assert_eq!(m.over(start + KEEP).len(), 2);
        assert_eq!(m.want(2, 6, start + KEEP, || ()), Some(true));
    }
}
