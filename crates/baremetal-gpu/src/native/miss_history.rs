//! Why the decode cache let a record's snapshot go, kept for the miss counters of the frame-time
//! trace (`MissEvicted`, `MissStale`), and only while they count.
//!
//! A record is a ticket the title's views get anew and that never comes back
//! ([`crate::descriptor::record`]), so a map of every record let go only grows: 600 to 1,300 a
//! picture on the phone, 56 MiB after 15 to 20 minutes, twice as much with the next doubling, and
//! both tables at once while one is copied into the other. A record is asked about within a few
//! frames or never again, so two generations are enough: when the newer is full, the older goes.
use super::mirror_cache::Miss;
use std::collections::HashMap;

/// Records of one generation: what a table of 32,768 buckets holds, 25 to 50 pictures' worth.
#[cfg(any(target_vendor = "apple", test))]
const GENERATION: usize = 28_672;

#[derive(Default)]
pub(super) struct MissHistory {
    newer: HashMap<[u8; 12], Miss>,
    older: HashMap<[u8; 12], Miss>,
}

impl MissHistory {
    pub(super) fn get(&self, record: &[u8; 12]) -> Option<Miss> {
        self.newer.get(record).or_else(|| self.older.get(record)).copied()
    }

    /// The record is in the cache again.
    pub(super) fn remove(&mut self, record: &[u8; 12]) {
        self.newer.remove(record);
        self.older.remove(record);
    }

    pub(super) fn is_empty(&self) -> bool {
        self.newer.is_empty() && self.older.is_empty()
    }

    #[cfg(any(target_vendor = "apple", test))]
    pub(super) fn insert(&mut self, record: [u8; 12], reason: Miss) {
        if self.newer.len() >= GENERATION {
            // Both keep their tables: nothing is asked of the allocator from here on.
            std::mem::swap(&mut self.newer, &mut self.older);
            self.newer.clear();
        }
        self.newer.insert(record, reason);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(i: usize) -> [u8; 12] {
        let mut record = [0; 12];
        record[..8].copy_from_slice(&(i as u64).to_le_bytes());
        record
    }

    /// Every picture lets records go that never come back. What is kept of them must end
    /// somewhere, and the reason of one let go lately must still be there.
    #[test]
    fn records_that_never_come_back_take_no_more_room_with_time() {
        let reason = |i: usize| if i.is_multiple_of(3) { Miss::Stale } else { Miss::Evicted };
        let mut h = MissHistory::default();
        assert!(h.is_empty() && h.newer.capacity() == 0);
        let mut settled = 0;
        for i in 0..1_000_000 {
            h.insert(record(i), reason(i));
            let back = i.saturating_sub(GENERATION - 1);
            assert_eq!(h.get(&record(back)), Some(reason(back)));
            if i == 3 * GENERATION { settled = h.newer.capacity() + h.older.capacity(); }
        }
        assert_eq!(h.newer.capacity() + h.older.capacity(), settled, "the room still grows");
        // Two tables of 32,768 buckets of 13 bytes and a control byte.
        assert!(settled <= 2 * GENERATION, "{settled}");
        assert_eq!(h.get(&record(0)), None);
    }

    /// Cached again, a record has no reason left, whichever generation knew it; let go once more,
    /// the later reason counts.
    #[test]
    fn a_record_cached_again_has_no_reason_left_in_either_generation() {
        let mut h = MissHistory::default();
        h.insert(record(0), Miss::Stale);
        for i in 1..=GENERATION { h.insert(record(i), Miss::Evicted); }
        assert!(h.newer.len() < GENERATION && h.older.contains_key(&record(0)));
        h.insert(record(0), Miss::Evicted);
        assert_eq!(h.get(&record(0)), Some(Miss::Evicted));
        h.remove(&record(0));
        assert_eq!(h.get(&record(0)), None);
        for i in 1..=GENERATION { h.remove(&record(i)); }
        assert!(h.is_empty());
    }
}
