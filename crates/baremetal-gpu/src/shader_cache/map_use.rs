//! Previous local use of an entry that stays in the translation map.
//! This is a prewarm hint only. It never supplies a translation or
//! establishes that a file or the map itself is still present.
use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const MAX_BYTES: usize = 16 << 20;
const FILE: &str = "map-used-v1";

pub(super) struct MapUse {
    path: PathBuf,
    state: OnceLock<Mutex<State>>,
}

#[derive(Default)]
struct State {
    keys: HashSet<blake3::Hash>,
    append: Option<File>,
    room: usize,
}

impl MapUse {
    pub(super) fn new(build_dir: &Path) -> Self {
        Self {
            path: build_dir.join(FILE),
            state: OnceLock::new(),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .get_or_init(|| Mutex::new(State::load(&self.path)))
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn contains(&self, key: &str) -> bool {
        blake3::Hash::from_hex(key).is_ok_and(|k| self.state().keys.contains(&k))
    }

    /// One short append per new key. If the file is unavailable, full, or
    /// damaged, at worst the next launch warms some entries again.
    pub(super) fn record(&self, key: &str) {
        let Ok(hash) = blake3::Hash::from_hex(key) else {
            return;
        };
        let mut state = self.state();
        if state.keys.len() >= MAX_BYTES / 65 || !state.keys.insert(hash) || state.room < 65 {
            return;
        }
        let mut record = [b'\n'; 65];
        record[..64].copy_from_slice(key.as_bytes());
        if let Some(file) = &mut state.append {
            if file.write_all(&record).is_err() {
                state.append = None;
            } else {
                state.room -= record.len();
            }
        }
    }
}

impl State {
    fn load(path: &Path) -> Self {
        let mut bytes = Vec::new();
        match File::open(path) {
            Ok(file) => {
                if file
                    .take(MAX_BYTES as u64 + 1)
                    .read_to_end(&mut bytes)
                    .is_err()
                    || bytes.len() > MAX_BYTES
                {
                    return Self::default();
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Self::default(),
        }
        // Ignore an unterminated last record. Start future entries on
        // a new line, and invalidate even a 64-byte interrupted tail.
        let mut lines = bytes.split(|&b| b == b'\n');
        let torn = lines.next_back().is_some_and(|tail| !tail.is_empty());
        let keys = lines
            .filter(|line| line.len() == 64)
            .filter_map(|line| blake3::Hash::from_hex(line).ok())
            .collect();
        let mut room = MAX_BYTES - bytes.len();
        let append = if room >= 67 {
            File::options()
                .append(true)
                .create(true)
                .open(path)
                .ok()
                .and_then(|mut file| {
                    if torn {
                        file.write_all(b"!\n").ok()?;
                        room -= 2;
                    }
                    Some(file)
                })
        } else {
            None
        };
        Self { keys, append, room }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_complete_keys_survive_and_a_torn_tail_does_not_swallow_the_next_entry() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b, c) = ("a".repeat(64), "b".repeat(64), "c".repeat(64));
        std::fs::write(tmp.path().join(FILE), format!("{a}\ninvalid\n{b}")).unwrap();
        {
            let used = MapUse::new(tmp.path());
            assert!(used.contains(&a));
            assert!(!used.contains(&b));
            assert!(!used.contains(&c));
            std::thread::scope(|threads| {
                for _ in 0..8 {
                    threads.spawn(|| used.record(&c));
                }
            });
        }
        let used = MapUse::new(tmp.path());
        assert!(used.contains(&a));
        assert!(!used.contains(&b));
        assert!(used.contains(&c));
        assert_eq!(
            std::fs::read_to_string(tmp.path().join(FILE))
                .unwrap()
                .matches(&c)
                .count(),
            1
        );
    }

    #[test]
    fn unavailable_or_oversized_usage_files_are_optional() {
        let tmp = tempfile::tempdir().unwrap();
        let key = "5".repeat(64);
        let path = tmp.path().join(FILE);
        let absent = MapUse::new(&tmp.path().join("absent"));
        absent.record(&key);
        assert!(absent.contains(&key));
        assert!(!MapUse::new(&tmp.path().join("absent")).contains(&key));
        let mut f = File::create(&path).unwrap();
        writeln!(f, "{key}").unwrap();
        f.set_len(MAX_BYTES as u64 + 1).unwrap();
        drop(f);
        let used = MapUse::new(tmp.path());
        assert!(!used.contains(&key));
        used.record(&key);
        assert_eq!(std::fs::metadata(path).unwrap().len(), MAX_BYTES as u64 + 1);
    }
}
