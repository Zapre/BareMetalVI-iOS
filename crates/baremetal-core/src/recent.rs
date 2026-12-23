//! A bounded map that keeps what was asked for of late, and lets the rest go a little at a time.
//!
//! Emptying a full cache at once frees every object in it in one go. The phone's submit thread
//! spent about 30 ms at a stretch in that, twice in seven seconds, over 8,192 texture views of one
//! buffer, and made the ones still in use again.
use crate::fast_hash::HashMap;
use std::hash::Hash;

/// At most `N` values, those that wait to be dropped included.
pub struct Recent<K, V, const N: usize> {
    /// Asked for or put in since the last turn.
    new: HashMap<K, V>,
    /// Asked for before that, and not since: they go at the next turn.
    old: HashMap<K, V>,
    going: Vec<V>,
}

impl<K, V, const N: usize> Default for Recent<K, V, N> {
    fn default() -> Self {
        Self { new: HashMap::default(), old: HashMap::default(), going: Vec::new() }
    }
}

impl<K: Hash + Eq, V: Clone, const N: usize> Recent<K, V, N> {
    const PART: usize = N / 3;
    /// More than one, so that all that wait are gone by the next turn.
    const DROPPED_AT_ONCE: usize = 2;

    pub fn get(&mut self, key: &K) -> Option<V> {
        if let Some(value) = self.new.get(key) {
            return Some(value.clone());
        }
        let (key, value) = self.old.remove_entry(key)?;
        self.insert(key, value.clone());
        Some(value)
    }

    pub fn insert(&mut self, key: K, value: V) {
        if self.new.len() >= Self::PART {
            let unasked = std::mem::replace(&mut self.old, std::mem::take(&mut self.new));
            self.going.extend(unasked.into_values());
        }
        self.old.remove(&key);
        self.new.insert(key, value);
        self.going.truncate(self.going.len().saturating_sub(Self::DROPPED_AT_ONCE));
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// The values held, those that wait to be dropped included.
    pub fn held(&self) -> usize {
        self.new.len() + self.old.len() + self.going.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    #[test]
    fn holds_what_is_asked_for_and_never_frees_much_at_once() {
        const N: usize = 300;
        let mut map: Recent<usize, Rc<usize>, N> = Recent::default();
        let mut all: Vec<std::rc::Weak<usize>> = Vec::new();
        let mut made = 0;
        let alive = |all: &[std::rc::Weak<usize>]| all.iter().filter(|v| v.strong_count() != 0).count();
        for step in 0..5_000 {
            let before = alive(&all);
            // Twenty that come again and again among ones that are seen once.
            for key in [step % 20, 1_000 + step] {
                let value = map.get(&key).unwrap_or_else(|| {
                    made += usize::from(key < 20);
                    let value = Rc::new(key);
                    all.push(Rc::downgrade(&value));
                    map.insert(key, value.clone());
                    value
                });
                assert_eq!(*value, key);
            }
            let now = alive(&all);
            assert!(before <= now + 6, "step {step}: {before} values became {now}");
            assert_eq!(map.held(), now);
            assert!(now <= N, "step {step}: {now} values held");
        }
        assert_eq!(made, 20, "a value asked for all the time is made once");
        assert!(map.held() > N / 3);
        map.clear();
        assert_eq!(alive(&all), 0);
    }

    #[test]
    fn a_key_put_in_again_has_the_later_value() {
        let mut map: Recent<u32, u32, 9> = Recent::default();
        for n in 0..100 {
            map.insert(n % 7, n);
            assert_eq!(map.get(&(n % 7)), Some(n));
            assert!(map.held() <= 9 + 2, "{}", map.held());
        }
        assert_eq!(map.get(&50), None);
    }
}
