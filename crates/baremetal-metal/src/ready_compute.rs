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
    stopped: AtomicBool,
    inner: Mutex<Inner<T>>,
}

impl<T> Ready<T> {
    pub fn new() -> Self {
        Self {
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

    pub fn check_room(&self, room: Option<usize>) {
        if room.is_some_and(|bytes| bytes < LOW) {
            self.stop();
        }
    }

    pub fn offer(&self, key: Key, state: T, room: Option<usize>) {
        self.check_room(room);
        let limit = if room.is_some_and(|bytes| bytes >= AMPLE) { EXPANDED } else { LIMIT };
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
        let done = g.demanded.len() >= DEMAND_LIMIT;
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
}
