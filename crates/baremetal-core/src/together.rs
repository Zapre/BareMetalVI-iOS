//! Small maps of many owners under one bound.
//!
//! A cache with a limit for each owner has no limit over all of them. The host kept up to 8,192
//! texture views for every buffer it wraps over the title's pools, and the title's rings walk
//! through hundreds of those buffers in a long run: the phone's heap grew with the pictures drawn.
//! Here the owners share the bound. A value that comes when it is reached takes the place of the
//! one that was not asked for the longest, whoever keeps it. So one goes for each that comes, and
//! never many at a stretch.
use crate::fast_hash::HashMap;
use std::cell::OnceCell;
use std::hash::Hash;
use std::sync::{Arc, Mutex, MutexGuard, Weak};

/// An owner's values by their key, each with its place in [`Together`].
struct Table<K, V> {
    values: HashMap<K, (V, u32)>,
    /// How many values the table has room for, some of them or none in it. The map's `capacity`
    /// does not say: a place whose value went can count as taken there until the table is made
    /// anew, so the number sinks with the values while the memory stays.
    room: usize,
}

impl<K, V> Default for Table<K, V> {
    fn default() -> Self {
        Self { values: HashMap::default(), room: 0 }
    }
}

impl<K: Hash + Eq, V> Table<K, V> {
    fn insert(&mut self, key: K, value: (V, u32)) -> Option<(V, u32)> {
        let former = self.values.insert(key, value);
        self.room = self.room.max(self.values.capacity());
        former
    }

    /// Takes one out. The table follows what is left once that is an eighth of its room or less, to
    /// between two and four times as much, and goes with the last value: the title's pools have
    /// thousands of owners, and the values move on from one to the next.
    fn remove(&mut self, key: &K) -> Option<(V, u32)> {
        let gone = self.values.remove(key);
        if self.values.len() * 8 <= self.room {
            self.values.shrink_to(self.values.len() * 2);
            self.room = self.values.capacity();
        }
        gone
    }
}

type Map<K, V> = Mutex<Table<K, V>>;

fn lock<K, V>(map: &Map<K, V>) -> MutexGuard<'_, Table<K, V>> {
    map.lock().unwrap_or_else(|e| e.into_inner())
}

/// What one owner keeps. It goes with the owner, at once and on whichever thread that is.
pub struct Kept<K, V>(OnceCell<Arc<Map<K, V>>>);

impl<K, V> Default for Kept<K, V> {
    fn default() -> Self {
        Self(OnceCell::new())
    }
}

impl<K, V> Kept<K, V> {
    /// Lets go of all of them, and says how many they were.
    pub fn clear(&self) -> usize {
        let all = self.0.get().map(|map| std::mem::take(&mut *lock(map)));
        all.map_or(0, |all| all.values.len())
    }
}

struct Place<K, V> {
    /// Whose value it is. An owner that is gone took its values along.
    owner: Weak<Map<K, V>>,
    key: K,
    /// The places asked for just before this one and just after it.
    older: u32,
    newer: u32,
}

const NONE: u32 = u32::MAX;

/// The bound, and the order in which the values of all owners were asked for.
pub struct Together<K, V> {
    most: usize,
    places: Vec<Place<K, V>>,
    oldest: u32,
    newest: u32,
}

impl<K: Hash + Eq + Clone, V: Clone> Together<K, V> {
    /// At most `most` values over all owners.
    pub fn new(most: usize) -> Self {
        Self { most: most.clamp(1, NONE as usize), places: Vec::new(), oldest: NONE, newest: NONE }
    }

    pub fn get(&mut self, kept: &Kept<K, V>, key: &K) -> Option<V> {
        let (value, at) = lock(kept.0.get()?).values.get(key).cloned()?;
        if self.newest != at {
            self.take_out(at);
            self.put_last(at);
        }
        Some(value)
    }

    /// Returns the value that went for it: the key's own former one, or at the bound the one of
    /// all owners that was not asked for the longest (none if its owner was gone before it).
    pub fn insert(&mut self, kept: &Kept<K, V>, key: K, value: V) -> Option<V> {
        let map = kept.0.get_or_init(Arc::default);
        let known = lock(map).values.get(&key).map(|v| v.1);
        let (at, gone) = match known {
            Some(at) => {
                self.take_out(at);
                (at, None)
            }
            None => self.place(Place { owner: Arc::downgrade(map), key: key.clone(), older: NONE, newer: NONE }),
        };
        self.put_last(at);
        let former = lock(map).insert(key, (value, at));
        gone.or(former.map(|v| v.0))
    }

    /// A place for one more value, and the value that was there.
    fn place(&mut self, new: Place<K, V>) -> (u32, Option<V>) {
        if self.places.len() < self.most {
            self.places.push(new);
            return (self.places.len() as u32 - 1, None);
        }
        let at = self.oldest;
        self.take_out(at);
        let old = std::mem::replace(&mut self.places[at as usize], new);
        let Some(map) = old.owner.upgrade() else { return (at, None) };
        let mut map = lock(&map);
        // An owner that let go of everything may have the key again, at another place.
        if map.values.get(&old.key).is_none_or(|v| v.1 != at) {
            return (at, None);
        }
        (at, map.remove(&old.key).map(|v| v.0))
    }

    fn take_out(&mut self, at: u32) {
        let Place { older, newer, .. } = self.places[at as usize];
        match older {
            NONE => self.oldest = newer,
            older => self.places[older as usize].newer = newer,
        }
        match newer {
            NONE => self.newest = older,
            newer => self.places[newer as usize].older = older,
        }
    }

    fn put_last(&mut self, at: u32) {
        let last = std::mem::replace(&mut self.newest, at);
        let place = &mut self.places[at as usize];
        (place.older, place.newer) = (last, NONE);
        match last {
            NONE => self.oldest = at,
            last => self.places[last as usize].newer = at,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Weak as Seen;

    fn alive(all: &[Seen<usize>]) -> usize {
        all.iter().filter(|v| v.strong_count() != 0).count()
    }

    /// How many values an owner's table has room for, whatever is in it: an emptied map says it.
    fn room<K: Hash + Eq, V>(kept: &Kept<K, V>) -> usize {
        let mut all = std::mem::take(&mut *lock(kept.0.get().unwrap()));
        all.values.clear();
        assert_eq!(all.values.capacity(), all.room, "the room the rule goes by");
        all.room
    }

    /// What the phone's long runs do: every buffer gets views that are never asked for again, and
    /// no buffer ever gets as many as a limit of its own would allow.
    #[test]
    fn many_owners_with_few_values_each_stay_under_one_bound() {
        const MOST: usize = 1_000;
        let owners: Vec<Kept<usize, Arc<usize>>> = (0..200).map(|_| Kept::default()).collect();
        let mut together = Together::new(MOST);
        let (mut all, mut before, mut made) = (Vec::new(), 0, 0);
        for step in 0..20_000 {
            // One that is asked for all the time among ones that are seen once.
            for (owner, key) in [(&owners[7], usize::MAX), (&owners[step % 200], step)] {
                if together.get(owner, &key).is_none() {
                    made += usize::from(key == usize::MAX);
                    let value = Arc::new(key);
                    all.push(Arc::downgrade(&value));
                    let gone = together.insert(owner, key, value);
                    assert_eq!(gone.is_some(), all.len() > MOST, "step {step}: one goes for each that comes, and none before");
                }
            }
            if step % 97 == 0 || step > 19_900 {
                let now = alive(&all);
                assert!(now <= MOST, "step {step}: {now} values over all owners");
                assert!(now >= before, "step {step}: {before} values became {now}");
                before = now;
            }
        }
        assert_eq!(made, 1, "a value asked for all the time is made once");
        assert_eq!(alive(&all), MOST);
        assert!(all[all.len() - MOST + 1..].iter().all(|v| v.strong_count() == 1), "the latest are the ones kept");
    }

    #[test]
    fn an_owner_takes_its_values_along_and_its_places_serve_the_others() {
        let mut together = Together::new(10);
        let (one, other) = (Kept::default(), Kept::default());
        let ones: Vec<_> = (0..5)
            .map(|key| {
                let value = Arc::new(key);
                let seen = Arc::downgrade(&value);
                assert_eq!(together.insert(&other, key, Arc::new(key)), None);
                assert_eq!(together.insert(&one, key, value), None);
                seen
            })
            .collect();
        assert_eq!(alive(&ones), 5);
        drop(one);
        assert_eq!(alive(&ones), 0, "at once, not when a place is needed");
        for key in 0..5 {
            assert!(together.get(&other, &key).is_some());
        }
        for key in 10..15 {
            assert_eq!(together.insert(&other, key, Arc::new(key)), None, "a place of the owner that is gone");
        }
        assert_eq!(together.insert(&other, 15, Arc::new(15)), Some(Arc::new(0)));
        assert_eq!(other.clear(), 10);
        assert_eq!(together.get(&other, &15), None);
    }

    /// Against a plain list in the order of asking, over owners that come, go and let go of all.
    #[test]
    fn keeps_exactly_the_values_asked_for_last() {
        const MOST: usize = 40;
        let mut owners: Vec<Kept<usize, usize>> = (0..5).map(|_| Kept::default()).collect();
        let mut together = Together::new(MOST);
        // (owner, key, value), the one asked for the longest ago first. A value that went with its
        // owner keeps its place until it is the oldest: `None`.
        let mut order: Vec<Option<(usize, usize, usize)>> = Vec::new();
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = |n: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 20) as usize % n
        };
        for step in 0..60_000 {
            let (owner, key) = (next(5), next(30));
            let at = order.iter().position(|p| p.is_some_and(|p| (p.0, p.1) == (owner, key)));
            match next(100) {
                0 => {
                    let kept = order.iter().flatten().filter(|p| p.0 == owner).count();
                    if next(2) == 0 { owners[owner] = Kept::default() } else { assert_eq!(owners[owner].clear(), kept) }
                    order.iter_mut().filter(|p| p.is_some_and(|p| p.0 == owner)).for_each(|p| *p = None);
                }
                1..50 => {
                    assert_eq!(together.get(&owners[owner], &key), at.map(|i| order[i].unwrap().2), "step {step}");
                    if let Some(i) = at {
                        let asked = order.remove(i);
                        order.push(asked);
                    }
                }
                _ => {
                    let gone = match at {
                        Some(i) => order.remove(i),
                        None if order.len() == MOST => order.remove(0),
                        None => None,
                    };
                    assert_eq!(together.insert(&owners[owner], key, step), gone.map(|p| p.2), "step {step}");
                    order.push(Some((owner, key, step)));
                }
            }
        }
        assert_eq!(together.places.len(), MOST);
    }

    #[test]
    fn the_table_of_an_owner_that_had_many_does_not_stay() {
        let (ring, others) = (Kept::default(), Kept::default());
        let mut together = Together::new(10_000);
        for key in 0..10_000 {
            together.insert(&ring, key, ());
        }
        for key in 0..10_000 {
            together.insert(&others, key, ());
        }
        assert_eq!(room(&ring), 0, "a table with none in it");
    }

    /// The new views of a picture that nothing asks for again, as on the phone.
    const NEW: usize = 900;

    /// The bound the phone has (`BAREMETAL_TEXBUF_KEPT`).
    fn phone() -> usize {
        crate::switches::TEXBUF_KEPT.default.parse().unwrap()
    }

    /// Pictures that each ask for the same `set` values and for [`NEW`] ones of their own, with
    /// `quiet` pictures between two of them that ask only for their own: how many of the set are
    /// made in each picture after the first.
    fn made_again(most: usize, set: usize, quiet: usize) -> Vec<usize> {
        let (owner, ring) = (Kept::default(), Kept::default());
        let mut together = Together::new(most);
        let mut fresh = 0;
        let mut ask = |together: &mut Together<usize, ()>, kept: &Kept<usize, ()>, key| {
            let missed = together.get(kept, &key).is_none();
            if missed {
                together.insert(kept, key, ());
            }
            usize::from(missed)
        };
        let mut made = Vec::new();
        for _ in 0..6 {
            made.push((0..set).map(|key| ask(&mut together, &owner, key)).sum());
            for _ in 0..(1 + quiet) * NEW {
                fresh += 1;
                ask(&mut together, &ring, fresh);
            }
        }
        made.remove(0);
        made
    }

    /// A bound by the time of the last asking has a cliff: a set that fits with the picture's new
    /// values costs nothing, one a little larger is made anew in every picture.
    #[test]
    fn a_set_a_little_over_the_bound_is_all_made_again_in_every_picture() {
        assert_eq!(made_again(32_768, 32_768 - NEW, 0), [0; 5]);
        assert_eq!(made_again(32_768, 32_768 - NEW + 1, 0), [32_768 - NEW + 1; 5]);
    }

    /// So the bound has to hold what one picture asks for, with room to spare. 36,227 is the most
    /// of the phone's runs of 23 December; the pictures of the next build draw more.
    #[test]
    fn the_bound_holds_the_most_a_picture_of_the_phone_asked_for() {
        const LARGEST: usize = 36_227;
        assert_eq!(made_again(phone(), LARGEST, 0), [0; 5]);
        assert_eq!(made_again(phone(), LARGEST * 3 / 2, 0), [0; 5]);
    }

    /// The rings' views, never asked for again, push out what is asked for again after some pictures.
    #[test]
    fn a_set_not_asked_for_during_some_pictures_is_made_again() {
        assert_eq!(made_again(32_768, 20_000, 13), [0; 5]);
        assert_eq!(made_again(32_768, 20_000, 14), [20_000; 5]);
        assert_eq!(made_again(65_536, 20_000, 49), [0; 5]);
        assert_eq!(made_again(65_536, 20_000, 50), [20_000; 5]);
    }

    /// What someone else holds too (a heap entry) does not go with its place: the bound says how
    /// many are kept here, not how many there are, and the same key is then there twice.
    #[test]
    fn the_bound_does_not_count_what_others_hold() {
        let owner = Kept::default();
        let mut together = Together::new(1_000);
        let shown: Vec<_> = (0..5_000).map(|key| { let value = Arc::new(key); together.insert(&owner, key, value.clone()); value }).collect();
        assert_eq!(together.places.len(), 1_000);
        assert!(together.get(&owner, &0).is_none());
        let again = Arc::new(0);
        drop(together.insert(&owner, 0, again.clone()));
        assert!(!Arc::ptr_eq(&shown[0], &again) && *shown[0] == *again);
        let seen: Vec<_> = shown.iter().chain([&again]).map(Arc::downgrade).collect();
        assert_eq!(alive(&seen), 5_001);
    }

    /// The phone has some 6,000 to 13,000 buffers over the title's pools, and the views move on
    /// from one to the next: the table of one whose last view went must go too. Those under 256
    /// places stayed: 6 KiB for each buffer that had 100 views, whether it has one now or not.
    #[test]
    fn an_owner_whose_values_all_went_keeps_no_table() {
        let owners: Vec<Kept<usize, ()>> = (0..100).map(|_| Kept::default()).collect();
        let mut together = Together::new(100);
        for key in 0..100 * 100 {
            together.insert(&owners[key / 100], key, ());
        }
        let places: Vec<usize> = owners.iter().map(room).collect();
        assert_eq!(places[..99], [0; 99], "places in the tables of owners with no value left");
        assert!(places[99] >= 100);
    }

    /// A buffer the title still draws from keeps the few views that are asked for in every picture
    /// after all others went. Its table must not stay at what it once held.
    #[test]
    fn an_owner_with_a_few_values_left_keeps_a_small_table() {
        const LEFT: usize = 3;
        for had in [20, 100, 1_000] {
            let owners: Vec<Kept<usize, ()>> = (0..50).map(|_| Kept::default()).collect();
            let mut together = Together::new(50 * LEFT + had);
            for (o, owner) in owners.iter().enumerate() {
                for step in 0..had {
                    // Every owner so far is asked for its few again and again; the rest are asked for once.
                    if step % 10 == 0 {
                        for (owner, key) in owners[..=o].iter().flat_map(|o| (0..LEFT).map(move |k| (o, k))) {
                            if together.get(owner, &key).is_none() {
                                together.insert(owner, key, ());
                            }
                        }
                    }
                    together.insert(owner, LEFT + step, ());
                }
            }
            for owner in &owners[..48] {
                let values = lock(owner.0.get().unwrap()).values.len();
                let room = room(owner);
                assert!(values >= LEFT && room < 8 * values.max(1) + 8, "{values} of {had} values left, room for {room}");
            }
        }
    }
}
