//! The books of the set in `ahead.rs`: who is a member, and for how long. `baremetal-gpu`'s tests of
//! `textures/swap.rs` go by them too, so nothing here is Metal's.
//!
//! A member leaves [`KEEP`] after it came if its entries waited for that, within a second, and
//! [`KEEP_SHOWN`] after it if they showed it already: the heaps' own sets have it then. It leaves at
//! once when the title gives it up.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// How long one that waits for its entries is a member: the longest wait (1 s), the longest a heap's
/// set waits for its commit (0.5 s), and as much again.
const KEEP: Duration = Duration::from_secs(2);
/// And one that entries show already: the longest a heap's set waits, and half as much again.
const KEEP_SHOWN: Duration = Duration::from_millis(750);
/// Bytes of the members at most. They are textures the title has: those it gives up leave.
const MOST: u64 = 128 << 20;
/// Bytes up to which one that entries show already comes in: the rest is for those that wait, which
/// are shown to running work without it.
const MOST_SHOWN: u64 = 96 << 20;

struct Member<T> {
    member: T,
    bytes: u64,
    until: Instant,
}

/// The members, by allocation.
pub(crate) struct Members<T> {
    held: HashMap<usize, Member<T>>,
    bytes: u64,
}

impl<T> Default for Members<T> {
    fn default() -> Self {
        Self { held: HashMap::new(), bytes: 0 }
    }
}

impl<T> Members<T> {
    /// Allocation `key` of `bytes` is wanted at `now`, for entries that wait for it or (not `waits`)
    /// show it already: `None` when there is no room for it, else whether it is new.
    pub(crate) fn want(&mut self, key: usize, bytes: u64, waits: bool, now: Instant, member: impl FnOnce() -> T) -> Option<bool> {
        let (keep, most) = if waits { (KEEP, MOST) } else { (KEEP_SHOWN, MOST_SHOWN) };
        let until = now + keep;
        if let Some(held) = self.held.get_mut(&key) {
            held.until = held.until.max(until);
            return Some(false);
        }
        if self.bytes + bytes > most {
            return None;
        }
        self.held.insert(key, Member { member: member(), bytes, until });
        self.bytes += bytes;
        Some(true)
    }

    /// Members no more at `now`: those whose time is over and those the title gave up (`gone`).
    pub(crate) fn over(&mut self, now: Instant, gone: impl Fn(&T) -> bool) -> Vec<T> {
        let bytes = &mut self.bytes;
        let over = self.held.extract_if(|_, m| m.until <= now || gone(&m.member));
        over.map(|(_, m)| {
            *bytes -= m.bytes;
            m.member
        })
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::{KEEP, KEEP_SHOWN, MOST, MOST_SHOWN, Members};
    use std::time::{Duration, Instant};

    /// A member stays for its time from when it was last asked for, and is retained as long. One that
    /// waited and is shown later keeps the longer time.
    #[test]
    fn a_member_leaves_after_its_time() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let stays = |_: &char| false;
        let mut m = Members::default();
        assert_eq!(m.want(1, 10, true, at(0), || 'a'), Some(true));
        assert_eq!(m.want(2, 10, false, at(500), || 'b'), Some(true));
        assert_eq!(m.want(1, 10, true, at(1000), || unreachable!()), Some(false));
        assert_eq!(m.want(1, 10, false, at(1100), || unreachable!()), Some(false));
        let (keep, shown) = (KEEP.as_millis() as u64, KEEP_SHOWN.as_millis() as u64);
        assert!(m.over(at(499 + shown), stays).is_empty());
        assert_eq!(m.over(at(500 + shown), stays), ['b']);
        assert_eq!(m.over(at(999 + keep), stays), []);
        assert_eq!(m.over(at(1000 + keep), stays), ['a']);
        assert_eq!((m.bytes, m.held.len()), (0, 0));
    }

    /// What the members take is bounded, and room comes back.
    #[test]
    fn the_members_are_bounded() {
        let start = Instant::now();
        let mut m = Members::default();
        assert_eq!(m.want(1, MOST - 5, true, start, || ()), Some(true));
        assert_eq!(m.want(2, 6, true, start, || ()), None);
        assert_eq!(m.want(3, 5, true, start, || ()), Some(true));
        assert_eq!(m.over(start + KEEP, |_| false).len(), 2);
        assert_eq!(m.want(2, 6, true, start + KEEP, || ()), Some(true));
    }

    /// Textures that entries show already leave room for those that wait.
    #[test]
    fn those_that_wait_have_room_of_their_own() {
        let start = Instant::now();
        let mut m = Members::default();
        assert_eq!(m.want(1, MOST_SHOWN, false, start, || ()), Some(true));
        assert_eq!(m.want(2, 1, false, start, || ()), None);
        assert_eq!(m.want(2, MOST - MOST_SHOWN, true, start, || ()), Some(true));
        assert_eq!(m.want(3, 1, true, start, || ()), None);
    }

    /// A texture the title gave up is not held on to.
    #[test]
    fn a_member_the_title_gave_up_leaves_at_once() {
        let start = Instant::now();
        let mut m = Members::default();
        for key in 0..4 {
            assert_eq!(m.want(key, MOST / 4, true, start, || key), Some(true));
        }
        assert_eq!(m.want(4, 1, true, start, || 4), None);
        let mut gone = m.over(start, |&key| key < 2);
        gone.sort_unstable();
        assert_eq!((gone, m.bytes), (vec![0, 1], MOST / 2));
        assert_eq!(m.want(4, 1, true, start, || 4), Some(true));
    }
}
