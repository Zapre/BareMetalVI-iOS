//! The compute worker finishes real device pipeline states. Pass an early
//! window of them to their first consumer, independently of the disk archive.
//! No pending work, driver calls or destruction under this lock.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

type Key = [u8; 32];
const LIMIT: usize = 256;
// 633/665 compute identifiers at the 1542 entry burst appeared in the
// first 768 known compute binds. Only extend admission while well above
// the 2 GiB low-room guard used during shader preparation.
const EXPANDED: usize = 768;
const LOW: usize = 2 << 30;
const AMPLE: usize = 3 << 30;
// Stop keeping unclaimed early states after the first wave of compute binds.
const DEMAND_LIMIT: usize = 768;

/// How many states wait at most, and when they are let go of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Limits {
    /// With `ample` room, `most` may wait; with less or an unknown room, [`LIMIT`].
    most: usize,
    ample: usize,
    /// Below this room everything waiting is let go of.
    low: usize,
    /// After this many different programs were asked for, too.
    demands: usize,
    /// The host's early relief (wired memory past the texture ceiling, room under the relief's
    /// own line) lets go of what waits as well, not only a system warning.
    early: bool,
}

impl Limits {
    pub const DEFAULT: Limits = Limits { most: EXPANDED, ample: AMPLE, low: LOW, demands: DEMAND_LIMIT, early: true };

    /// `BAREMETAL_COMPUTE_READY_MOST=<n>`: up to `n` wait, for as long as the app has 1 GiB of
    /// room. A run in the world asks for some 1,000 programs, the last 250 one by one as the
    /// player moves, and earlier runs asked for nearly all of them: with the default those were
    /// made at boot, let go of, and waited for again in the frame that needed them. The world's
    /// wired memory passes the texture ceiling as a matter of course, which is no reason here: a
    /// pipeline state is some tens of KB. 0, unset or no number: the default.
    pub fn from(value: Option<&str>) -> Limits {
        match value.and_then(|v| v.trim().parse::<usize>().ok()) {
            Some(n) if n > 0 => Limits { most: n.min(8192), ample: LOW, low: LOW / 2, demands: usize::MAX, early: false },
            _ => Limits::DEFAULT,
        }
    }
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Counts {
    pub admitted: usize,
    pub taken: usize,
    pub full: usize,
    pub late: usize,
    pub waiting: usize,
    pub requested: usize,
    pub released: usize,
    pub stopped: bool,
}

struct Inner<T> {
    pending: HashMap<Key, T>,
    demanded: HashSet<Key>,
    counts: Counts,
}

pub(crate) struct Ready<T> {
    limits: Limits,
    stopped: AtomicBool,
    inner: Mutex<Inner<T>>,
}

impl<T> Ready<T> {
    #[cfg(test)]
    pub fn new() -> Self {
        Self::with(Limits::DEFAULT)
    }

    pub fn with(limits: Limits) -> Self {
        Self {
            limits,
            stopped: AtomicBool::new(false),
            inner: Mutex::new(Inner {
                pending: HashMap::new(),
                demanded: HashSet::new(),
                counts: Counts::default(),
            }),
        }
    }

    pub fn stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    pub fn counts(&self) -> Counts {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Counts { waiting: g.pending.len(), requested: g.demanded.len(), stopped: self.stopped(), ..g.counts }
    }

    // The caller may be a submission, the background producer or a bind.
    // Once pressure was observed, a late producer cannot refill the cache.
    pub fn stop(&self) {
        if self.stopped.swap(true, Ordering::AcqRel) {
            return;
        }
        let retired = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.counts.released += g.pending.len();
            std::mem::take(&mut g.pending)
        };
        drop(retired);
    }

    /// Whether memory is short enough to let go of what waits: `wired_over` and `relief_asked`
    /// are the host's early relief, `warned` a memory warning or a refused allocation.
    pub fn short(&self, wired_over: bool, relief_asked: bool, warned: bool) -> bool {
        warned || self.limits.early && (wired_over || relief_asked)
    }

    pub fn check_room(&self, room: Option<usize>) {
        if room.is_some_and(|bytes| bytes < self.limits.low) {
            self.stop();
        }
    }

    pub fn offer(&self, key: Key, state: T, room: Option<usize>) {
        self.check_room(room);
        let limit = if room.is_some_and(|bytes| bytes >= self.limits.ample) { self.limits.most } else { LIMIT };
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if self.stopped() {
            return;
        }
        if g.demanded.contains(&key) || g.pending.contains_key(&key) {
            g.counts.late += 1;
        } else if g.pending.len() >= limit {
            g.counts.full += 1;
        } else {
            g.pending.insert(key, state);
            g.counts.admitted += 1;
        }
    }

    /// Never supersede a job that another caller must join. A lookup
    /// preceding a warm result also closes that slot to the producer.
    pub fn take(&self, key: Key, in_flight: bool) -> Option<T> {
        if self.stopped() {
            return None;
        }
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if self.stopped() {
            return None;
        }
        g.demanded.insert(key);
        let state = g.pending.remove(&key);
        if state.is_some() {
            if in_flight {
                g.counts.released += 1;
            } else {
                g.counts.taken += 1;
            }
        }
        let done = g.demanded.len() >= self.limits.demands;
        drop(g);
        if done {
            self.stop();
        }
        if in_flight { None } else { state }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn key(i: usize) -> Key {
        let mut k = [0; 32];
        k[..8].copy_from_slice(&(i as u64).to_le_bytes());
        k
    }

    #[test]
    fn exact_key_first_value_once_per_device() {
        let (a, b) = (Ready::new(), Ready::new());
        a.offer(key(1), 11, None);
        a.offer(key(1), 12, None);
        b.offer(key(1), 13, None);
        assert_eq!(a.take(key(2), false), None);
        assert_eq!(a.take(key(1), false), Some(11));
        assert_eq!(a.take(key(1), false), None);
        assert_eq!(b.take(key(1), false), Some(13));
        a.offer(key(2), 42, None);
        assert_eq!(a.take(key(2), false), None);
        assert_eq!(a.counts().late, 2);
    }

    #[test]
    fn no_pending_job_is_displaced() {
        let a = Ready::new();
        a.offer(key(0), 123, None);
        assert_eq!(a.take(key(0), true), None);
        assert_eq!(a.counts().released, 1);
        assert_eq!(a.take(key(0), false), None);
        assert_eq!(a.counts().taken, 0);
    }

    #[test]
    fn earliest_entries_kept_until_demand_window_closes() {
        let a = Ready::new();
        for i in 0..LIMIT + 30 {
            a.offer(key(i), i, None);
        }
        assert_eq!(a.counts().waiting, LIMIT);
        assert_eq!(a.counts().full, 30);
        for i in 0..DEMAND_LIMIT {
            let k = if i == 1 { DEMAND_LIMIT } else { i };
            assert_eq!(a.take(key(k), false), (k < LIMIT).then_some(k));
        }
        assert!(a.stopped());
        assert_eq!(a.counts().waiting, 0);
        assert_eq!(a.counts().released, 1);
        assert_eq!(a.counts().taken, LIMIT - 1);
    }

    #[test]
    fn additional_admission_needs_headroom_and_pressure_retires_everything() {
        let a = Ready::new();
        for i in 0..LIMIT + 1 {
            a.offer(key(i), i, Some(AMPLE - 1));
        }
        assert_eq!(a.counts().waiting, LIMIT);
        for i in LIMIT..EXPANDED + 1 {
            a.offer(key(i), i, Some(AMPLE));
        }
        assert_eq!(a.counts().waiting, EXPANDED);
        assert_eq!(a.take(key(0), false), Some(0));
        // Falling back to the smaller admission limit cannot add entries
        // while the earlier high-water mark exceeds that limit.
        a.offer(key(EXPANDED), EXPANDED, None);
        a.offer(key(EXPANDED + 1), EXPANDED + 1, Some(LOW));
        assert_eq!(a.counts().waiting, EXPANDED - 1);
        a.offer(key(EXPANDED + 2), EXPANDED + 2, Some(LOW - 1));
        a.offer(key(EXPANDED + 3), EXPANDED + 3, Some(AMPLE));
        assert!(a.stopped());
        assert_eq!(a.counts().waiting, 0);
        assert_eq!(a.counts().released, EXPANDED - 1);
        assert_eq!(a.counts().taken, 1);
    }

    #[test]
    fn stop_drops_outside_lock_and_rejects_late_work() {
        struct Spy(std::sync::Weak<Ready<Spy>>, Arc<std::sync::atomic::AtomicUsize>);
        impl Drop for Spy {
            fn drop(&mut self) {
                assert!(self.0.upgrade().unwrap().inner.try_lock().is_ok());
                self.1.fetch_add(1, Ordering::Relaxed);
            }
        }
        let a = Arc::new(Ready::new());
        let drops = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let spy = || Spy(Arc::downgrade(&a), drops.clone());
        a.offer(key(1), spy(), None);
        a.offer(key(1), spy(), None);
        a.offer(key(2), spy(), None);
        let already_made = spy();
        let worker = a.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let t = std::thread::spawn(move || {
            rx.recv().unwrap();
            worker.offer(key(3), already_made, None);
        });
        a.stop();
        a.stop();
        tx.send(()).unwrap();
        t.join().unwrap();
        assert_eq!(drops.load(Ordering::Relaxed), 4);
        assert!(a.take(key(3), false).is_none());
        assert_eq!(a.counts().released, 2);
    }

    #[test]
    fn the_switch_keeps_every_state_until_room_is_really_short() {
        assert_eq!(Limits::from(None), Limits::DEFAULT);
        assert_eq!(Limits::from(Some("0")), Limits::DEFAULT);
        assert_eq!(Limits::from(Some("x")), Limits::DEFAULT);
        let programs = 1147;
        let run = |limits: Limits| {
            let ready = Ready::with(limits);
            (0..programs).for_each(|i| ready.offer(key(i), i, Some(4 << 30)));
            // The world's room, between the two lines: what waits is kept with the switch.
            ready.check_room(Some(LOW + LOW / 4));
            let taken = (0..1000).filter(|&i| ready.take(key(i), false).is_some()).count();
            (taken, ready)
        };
        let (by_default, _) = run(Limits::DEFAULT);
        assert_eq!(by_default, DEMAND_LIMIT, "the rest was let go of, and is waited for");
        let (with, ready) = run(Limits::from(Some("2048")));
        assert_eq!(with, 1000);
        assert!(Ready::<()>::new().short(true, false, false) && Ready::<()>::new().short(false, true, false));
        assert!(!ready.short(true, true, false), "the host's early relief is not for these");
        assert!(ready.short(false, false, true), "a warning is");
        ready.check_room(Some(LOW - 1));
        assert!(ready.take(key(1001), false).is_some(), "1.9 GiB is room enough");
        ready.check_room(Some(LOW / 2 - 1));
        assert!(ready.stopped());
        assert_eq!(ready.counts().waiting, 0);
    }
}
