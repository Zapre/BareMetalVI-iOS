//! The books of the set in `ahead.rs`: who is a member, and for how long. `baremetal-gpu`'s tests of
//! `textures/swap.rs` go by them too, so nothing here is Metal's.
//!
//! A member leaves [`KEEP`] after it was last asked for if its entries wait for that, and
//! [`KEEP_SHOWN`] after it if they showed it already: the heaps' own sets have it then. It leaves at
//! once when the title gives it up.
//!
//! The set itself changes once a submission, right before its commit ([`Members::settle`]), so no
//! allocation is both removed and added before one: such edits preceded a kernel panic
//! (docs/metal-backend.md).

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// How long one that waits for its entries is a member after it was last asked for: twice the time
/// after which it is asked for again (`swap.rs`), and the longest a heap's set waits for its commit
/// (0.5 s) fits between.
const KEEP: Duration = Duration::from_secs(2);
/// And one that entries show already: the longest a heap's set waits, and half as much again.
const KEEP_SHOWN: Duration = Duration::from_millis(750);
/// Bytes of the members at most. They are textures the title has: those it gives up leave.
const MOST: u64 = 128 << 20;
/// Bytes up to which one that entries show already comes in: the rest is for those that wait, which
/// are shown to running work without it.
const MOST_SHOWN: u64 = 96 << 20;
/// Bytes at most with the phone's wired memory past its ceiling, where the heaps' own sets add nothing
/// either: only those that wait come in, which are shown to running work without it.
const MOST_TIGHT: u64 = 32 << 20;

/// What a texture is made resident ahead for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct For {
    /// Its entries wait for that, or show it already.
    pub(crate) waits: bool,
    /// The phone's wired memory is past its ceiling.
    pub(crate) tight: bool,
}

struct Member<T> {
    member: T,
    bytes: u64,
    until: Instant,
    /// Not in the set yet: the next commit adds it.
    new: bool,
}

/// The members, by allocation.
pub(crate) struct Members<T> {
    held: HashMap<usize, Member<T>>,
    bytes: u64,
    /// How many of them are new.
    new: usize,
}

impl<T> Default for Members<T> {
    fn default() -> Self {
        Self { held: HashMap::new(), bytes: 0, new: 0 }
    }
}

impl<T> Members<T> {
    /// Allocation `key` of `bytes` is wanted at `now` for `what`: `None` when there is no room for it,
    /// else whether it is new, to be in the set from the next commit on. `gone`: the title gave it up.
    pub(crate) fn want(&mut self, key: usize, bytes: u64, what: For, now: Instant, gone: impl Fn(&T) -> bool, member: impl FnOnce() -> T) -> Option<bool> {
        let (keep, most) = match what {
            For { waits: true, tight } => (KEEP, if tight { MOST_TIGHT } else { MOST }),
            For { waits: false, tight } => (KEEP_SHOWN, if tight { 0 } else { MOST_SHOWN }),
        };
        let until = now + keep;
        if let Some(held) = self.held.get_mut(&key) {
            held.until = held.until.max(until);
            return Some(false);
        }
        // Those that leave with the next commit make room for it.
        let leave = || self.held.values().filter(|m| m.is_over(now, &gone)).map(|m| m.bytes).sum::<u64>();
        if self.bytes + bytes > most && self.bytes + bytes - leave() > most {
            return None;
        }
        self.held.insert(key, Member { member: member(), bytes, until, new: true });
        self.bytes += bytes;
        self.new += 1;
        Some(true)
    }

    /// Whether the next commit adds one.
    pub(crate) fn has_new(&self) -> bool {
        self.new > 0
    }

    /// The set is about to be committed, at `now`: `add` is given the members that are new, and those
    /// that are no more come back, their time being over or the title having given them up (`gone`). One
    /// it gave up before it was in the set is in neither.
    pub(crate) fn settle(&mut self, now: Instant, gone: impl Fn(&T) -> bool, mut add: impl FnMut(&T)) -> Vec<T> {
        self.new = 0;
        let (bytes, mut left) = (&mut self.bytes, Vec::new());
        for (_, m) in self.held.extract_if(|_, m| {
            let stays = !m.is_over(now, &gone);
            if stays && std::mem::take(&mut m.new) {
                // However long ago it was asked for: a pipeline may have been made since.
                m.until = m.until.max(now + KEEP_SHOWN);
                add(&m.member);
            }
            !stays
        }) {
            *bytes -= m.bytes;
            if !m.new {
                left.push(m.member);
            }
        }
        left
    }
}

impl<T> Member<T> {
    fn is_over(&self, now: Instant, gone: impl Fn(&T) -> bool) -> bool {
        !self.new && self.until <= now || gone(&self.member)
    }
}

#[cfg(test)]
mod tests {
    use super::{For, KEEP, KEEP_SHOWN, MOST, MOST_SHOWN, MOST_TIGHT, Members};
    use std::time::{Duration, Instant};

    const WAITS: For = For { waits: true, tight: false };
    const SHOWN: For = For { waits: false, tight: false };

    fn want(m: &mut Members<char>, key: char, bytes: u64, what: For, now: Instant) -> Option<bool> {
        m.want(key as usize, bytes, what, now, |_| false, || key)
    }

    /// The set is committed, the title having given up `gone`: those that are added, and those that leave.
    fn settle(m: &mut Members<char>, now: Instant, gone: &str) -> (String, String) {
        let mut added = Vec::new();
        let mut left = m.settle(now, |&t| gone.contains(t), |&t| added.push(t));
        assert!(!m.has_new());
        added.sort_unstable();
        left.sort_unstable();
        (added.into_iter().collect(), left.into_iter().collect())
    }

    fn sets(added: &str, left: &str) -> (String, String) {
        (added.into(), left.into())
    }

    /// A member stays for its time from when it was last asked for, and is retained as long. One that
    /// waited and is shown later keeps the longer time.
    #[test]
    fn a_member_leaves_after_its_time() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut m = Members::default();
        assert_eq!(want(&mut m, 'a', 10, WAITS, at(0)), Some(true));
        assert_eq!(want(&mut m, 'b', 10, SHOWN, at(500)), Some(true));
        assert!(m.has_new());
        assert_eq!(settle(&mut m, at(500), ""), sets("ab", ""));
        assert_eq!(want(&mut m, 'a', 10, WAITS, at(1000)), Some(false));
        assert_eq!(want(&mut m, 'a', 10, SHOWN, at(1100)), Some(false));
        let (keep, shown) = (KEEP.as_millis() as u64, KEEP_SHOWN.as_millis() as u64);
        assert_eq!(settle(&mut m, at(499 + shown), ""), sets("", ""));
        assert_eq!(settle(&mut m, at(500 + shown), ""), sets("", "b"));
        assert_eq!(settle(&mut m, at(999 + keep), ""), sets("", ""));
        assert_eq!(settle(&mut m, at(1000 + keep), ""), sets("", "a"));
        assert_eq!((m.bytes, m.held.len()), (0, 0));
    }

    /// One whose time is over when it is asked for again, as after the app was in the background, stays.
    /// One the title gave up before the commit that would have added it never was in the set.
    #[test]
    fn none_is_removed_and_added_before_one_commit() {
        let start = Instant::now();
        let mut m = Members::default();
        assert_eq!(want(&mut m, 'a', 10, WAITS, start), Some(true));
        assert_eq!(settle(&mut m, start, ""), sets("a", ""));
        let later = start + 2 * KEEP;
        assert_eq!(want(&mut m, 'a', 10, WAITS, later), Some(false));
        assert_eq!(want(&mut m, 'b', 10, SHOWN, later), Some(true));
        assert_eq!(settle(&mut m, later, "b"), sets("", ""));
        assert_eq!((m.bytes, m.held.len()), (10, 1));
        assert_eq!(want(&mut m, 'b', 10, SHOWN, later), Some(true));
        assert_eq!(settle(&mut m, later, "a"), sets("b", "a"));
    }

    /// A long time goes by between the question and the commit, as when a pipeline is made: it is in the
    /// set all the same, for the time a heap's set needs.
    #[test]
    fn a_slow_submission_does_not_lose_one() {
        let start = Instant::now();
        let mut m = Members::default();
        assert_eq!(want(&mut m, 'a', 10, WAITS, start), Some(true));
        let late = start + 3 * KEEP;
        assert_eq!(settle(&mut m, late, ""), sets("a", ""));
        assert_eq!(settle(&mut m, late + KEEP_SHOWN / 2, ""), sets("", ""));
        assert_eq!(settle(&mut m, late + KEEP_SHOWN, ""), sets("", "a"));
    }

    /// What the members take is bounded, and room comes back: those that leave with the next commit have
    /// made theirs already.
    #[test]
    fn the_members_are_bounded() {
        let start = Instant::now();
        let mut m = Members::default();
        assert_eq!(want(&mut m, 'a', MOST - 5, WAITS, start), Some(true));
        assert_eq!(want(&mut m, 'b', 6, WAITS, start), None);
        assert_eq!(want(&mut m, 'c', 5, WAITS, start), Some(true));
        assert_eq!(settle(&mut m, start, ""), sets("ac", ""));
        assert_eq!(want(&mut m, 'b', 6, WAITS, start + KEEP), Some(true));
        assert_eq!(settle(&mut m, start + KEEP, ""), sets("b", "ac"));
        assert_eq!(m.bytes, 6);
    }

    /// Textures that entries show already leave room for those that wait.
    #[test]
    fn those_that_wait_have_room_of_their_own() {
        let start = Instant::now();
        let mut m = Members::default();
        assert_eq!(want(&mut m, 'a', MOST_SHOWN, SHOWN, start), Some(true));
        assert_eq!(want(&mut m, 'b', 1, SHOWN, start), None);
        assert_eq!(want(&mut m, 'b', MOST - MOST_SHOWN, WAITS, start), Some(true));
        assert_eq!(want(&mut m, 'c', 1, WAITS, start), None);
    }

    /// With the phone's wired memory past its ceiling only a few come in, all of which wait.
    #[test]
    fn little_comes_in_under_wired_pressure() {
        let start = Instant::now();
        let mut m = Members::default();
        let tight = |waits| For { waits, tight: true };
        assert_eq!(want(&mut m, 'a', 1, tight(false), start), None);
        assert_eq!(want(&mut m, 'b', MOST_TIGHT, tight(true), start), Some(true));
        assert_eq!(want(&mut m, 'c', 1, tight(true), start), None);
        assert_eq!(want(&mut m, 'c', 1, WAITS, start), Some(true));
    }

    /// A texture the title gave up is not held on to.
    #[test]
    fn a_member_the_title_gave_up_leaves_at_once() {
        let start = Instant::now();
        let mut m = Members::default();
        for key in "abcd".chars() {
            assert_eq!(want(&mut m, key, MOST / 4, WAITS, start), Some(true));
        }
        assert_eq!(want(&mut m, 'e', 1, WAITS, start), None);
        assert_eq!(settle(&mut m, start, ""), sets("abcd", ""));
        assert_eq!(m.want('e' as usize, 1, WAITS, start, |&t| "ab".contains(t), || 'e'), Some(true));
        assert_eq!(settle(&mut m, start, "ab"), sets("e", "ab"));
        assert_eq!(m.bytes, MOST / 2 + 1);
    }
}
