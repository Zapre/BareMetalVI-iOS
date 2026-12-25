//! What was finished, written down while it happens, so that nothing has to be done twice after a stop.
//!
//! A line for each finished file and for each finished part of a large one, in the form of
//! `tools/ios/make_set.py`: a set begun with one of the two goes on with the other. Beside the set the notes are
//! called `set.json.work`. The same form keeps the hashes of the files a set is made from, in the program's own
//! folder: they are needed again when the set goes to the iPhone after a stop.
//!
//! All of it is only notes. Without them files are read once more, and nothing wrong is taken for right: the list
//! is made of what was read, and the iPhone compares every byte with it.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use baremetal_json::Json;
use baremetal_setup::{SetFile, hex};

use crate::sha::{Digest, from_hex};
use crate::{files, list, lock};

/// A file as it was when it was noted. Another size or time: somebody wrote to it since, and the note is void.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    /// Its place in the app.
    pub key: String,
    pub bytes: u64,
    /// In nanoseconds since 1970.
    pub changed: u64,
}

/// A finished part of a large file.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Part {
    pub sha256: Digest,
    /// What the hash of the whole file had come to at its end. `make_set.py` does not write it down.
    pub state: Option<Digest>,
}

#[derive(Default)]
struct Known {
    rows: HashMap<Key, SetFile>,
    parts: HashMap<Key, BTreeMap<usize, Part>>,
    /// The number of the set these notes lie beside: it tells its drive from another one with the same letter.
    number: Option<String>,
    /// Files this program has begun on an iPhone. Only of these it may remove what is not finished.
    begun: HashSet<String>,
}

pub struct Notes {
    path: PathBuf,
    known: Mutex<Known>,
    out: Mutex<File>,
}

impl Notes {
    /// Reads what is there and goes on writing behind it. While this one has the file, nobody else can write to it:
    /// two programs at the same set would each undo what the other does.
    pub fn open(path: &Path) -> io::Result<Notes> {
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder)?;
        }
        let mut how = OpenOptions::new();
        how.append(true).create(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ};
            how.share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE);
        }
        let mut out = how.open(path)?;
        let mut text = Vec::new();
        let read = File::open(path)?.take(files::LONGEST_TEXT);
        std::io::BufReader::new(read).read_to_end(&mut text)?;
        let text = String::from_utf8_lossy(&text);
        let mut known = Known::default();
        for line in text.lines() {
            known.take(line);
        }
        if !text.is_empty() && !text.ends_with('\n') {
            // The program was ended in the middle of a line.
            out.write_all(b"\n")?;
        }
        Ok(Notes {
            path: path.to_owned(),
            known: Mutex::new(known),
            out: Mutex::new(out),
        })
    }

    /// The number of the set.
    pub fn number(&self) -> Option<String> {
        lock(&self.known).number.clone()
    }

    pub fn put_number(&self, number: &str) -> io::Result<()> {
        // `make_set.py` passes over a line that is about no file.
        lock(&self.out).write_all(format!("{{\"set\": \"{number}\"}}\n").as_bytes())?;
        lock(&self.known).number = Some(number.to_owned());
        Ok(())
    }

    /// Whether this program has begun to write this file on the iPhone.
    pub fn has_begun(&self, name: &str) -> bool {
        lock(&self.known).begun.contains(name)
    }

    pub fn put_begun(&self, name: &str) -> io::Result<()> {
        if self.has_begun(name) {
            return Ok(());
        }
        let line = format!("{{\"begun\": {}}}\n", Json::from(name));
        lock(&self.out).write_all(line.as_bytes())?;
        lock(&self.known).begun.insert(name.to_owned());
        Ok(())
    }

    /// What the list says of this file, if it is finished.
    pub fn row(&self, key: &Key) -> Option<SetFile> {
        lock(&self.known).rows.get(key).cloned()
    }

    /// Its finished parts.
    pub fn parts(&self, key: &Key) -> BTreeMap<usize, Part> {
        lock(&self.known)
            .parts
            .get(key)
            .cloned()
            .unwrap_or_default()
    }

    pub fn put_part(&self, key: &Key, index: usize, part: Part) -> io::Result<()> {
        let state = part
            .state
            .map_or(String::new(), |s| format!(", \"state\": \"{}\"", hex(&s)));
        self.write(
            key,
            &format!(
                "\"part\": {index}, \"sha256\": \"{}\"{state}",
                hex(&part.sha256)
            ),
        )?;
        let mut known = lock(&self.known);
        known
            .parts
            .entry(key.clone())
            .or_default()
            .insert(index, part);
        Ok(())
    }

    pub fn put_row(&self, key: &Key, file: &SetFile) -> io::Result<()> {
        self.write(key, &format!("\"row\": {}", list::row(file)))?;
        lock(&self.known).rows.insert(key.clone(), file.clone());
        Ok(())
    }

    fn write(&self, key: &Key, more: &str) -> io::Result<()> {
        let name = Json::from(key.key.as_str());
        let line = format!(
            "{{\"key\": {name}, \"bytes\": {}, \"changed\": {}, {more}}}\n",
            key.bytes, key.changed
        );
        lock(&self.out).write_all(line.as_bytes())
    }

    /// Everything is finished: the notes are not needed any more.
    pub fn remove(self) {
        drop(self.out);
        _ = std::fs::remove_file(&self.path);
    }

    /// Forgets old lines once they are most of the file.
    pub fn renew(self) -> io::Result<Notes> {
        let lines = files::size(&self.path).unwrap_or(0) / 400;
        let known = lock(&self.known);
        let needed = known.rows.len() as u64;
        if lines < 4 * needed + 2000 {
            drop(known);
            return Ok(self);
        }
        let rows: Vec<(Key, SetFile)> = known
            .rows
            .iter()
            .map(|(k, f)| (k.clone(), f.clone()))
            .collect();
        drop(known);
        let path = self.path.clone();
        drop(self);
        std::fs::remove_file(&path)?;
        let new = Notes::open(&path)?;
        for (key, file) in rows {
            new.put_row(&key, &file)?;
        }
        Ok(new)
    }
}

impl Known {
    /// Takes in one line; one that makes no sense counts as not there.
    fn take(&mut self, line: &str) -> Option<()> {
        let note = Json::parse(line).ok()?;
        if let Some(number) = note.get("set").and_then(Json::as_str) {
            self.number = Some(number.to_owned());
            return Some(());
        }
        if let Some(name) = note.get("begun").and_then(Json::as_str) {
            self.begun.insert(name.to_owned());
            return Some(());
        }
        let key = Key {
            key: note.get("key")?.as_str()?.to_owned(),
            bytes: note.get("bytes")?.as_u64()?,
            changed: exact(line, "changed")?,
        };
        let digest = |name: &str| note.get(name).and_then(Json::as_str).and_then(from_hex);
        match note.get("part").and_then(Json::as_u64) {
            Some(index) => {
                let part = Part {
                    sha256: digest("sha256")?,
                    state: digest("state"),
                };
                let parts = self.parts.entry(key).or_default();
                parts.insert(index as usize, part);
            }
            None => {
                let file = list::read_row(note.get("row")?)?;
                self.rows.insert(key, file);
            }
        }
        Some(())
    }
}

/// What a file says that lies where the notes of a set would.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Beside {
    /// There is no such file, or it is not one of ours.
    Nothing,
    /// The notes of a set, with its number if it has one: `make_set.py` gives none.
    Set(Option<String>),
}

pub fn beside(path: &Path) -> Beside {
    let Ok(text) = files::read_text(path) else {
        return Beside::Nothing;
    };
    let mut known = Known::default();
    let ours = text.lines().filter(|l| known.take(l).is_some()).count();
    match ours {
        0 => Beside::Nothing,
        _ => Beside::Set(known.number),
    }
}

/// The whole number under `name` to its last digit: a time in nanoseconds has more of them than our JSON keeps.
/// No name or path can hold these letters, a quotation mark in one is written in another way.
fn exact(line: &str, name: &str) -> Option<u64> {
    let name = format!("\"{name}\":");
    let rest = line[line.find(&name)? + name.len()..].trim_start();
    let digits = rest.find(|c: char| !c.is_ascii_digit());
    rest[..digits.unwrap_or(rest.len())].parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sha::sha256;
    use baremetal_setup::Home;

    fn key(name: &str) -> Key {
        Key {
            key: format!("bootpack/{name}"),
            bytes: 3,
            changed: 1_798_038_300_123_456_700,
        }
    }

    fn row(name: &str) -> SetFile {
        SetFile {
            home: Home::Bootpack,
            path: name.to_owned(),
            bytes: 3,
            what: "Basic game data".to_owned(),
            sha256: sha256(b"abc"),
            part: 3,
            parts: vec![sha256(b"abc")],
            ends: Some(sha256(b"abcabc")),
        }
    }

    #[test]
    fn what_was_noted_is_known_again() {
        let at = tempfile::tempdir().unwrap();
        let path = at.path().join("set.json.work");
        let part = Part {
            sha256: sha256(b"1"),
            state: Some(sha256(b"2")),
        };
        let notes = Notes::open(&path).unwrap();
        notes.put_part(&key("a.gpk"), 4, part).unwrap();
        notes.put_row(&key("é.gpk"), &row("é.gpk")).unwrap();
        assert_eq!(notes.row(&key("é.gpk")), Some(row("é.gpk")));
        drop(notes);
        let again = Notes::open(&path).unwrap();
        assert_eq!(again.parts(&key("a.gpk")).get(&4), Some(&part));
        assert_eq!(again.row(&key("é.gpk")), Some(row("é.gpk")));
        // The file was changed since, by the smallest step of its clock.
        let mut later = key("é.gpk");
        later.changed += 100;
        assert_eq!(again.row(&later), None);
        again.remove();
        assert!(!path.exists());
    }

    #[test]
    fn a_set_keeps_its_number_and_what_is_no_note_is_none() {
        let at = tempfile::tempdir().unwrap();
        let path = at.path().join("set.json.work");
        assert_eq!(beside(&path), Beside::Nothing);
        std::fs::write(&path, "the notes of somebody else\n{}\n").unwrap();
        assert_eq!(beside(&path), Beside::Nothing);
        let notes = Notes::open(&path).unwrap();
        notes.put_row(&key("a.gpk"), &row("a.gpk")).unwrap();
        assert_eq!(beside(&path), Beside::Set(None));
        notes.put_number("12ab").unwrap();
        notes.put_begun("levels.rpf.gpk").unwrap();
        drop(notes);
        assert_eq!(beside(&path), Beside::Set(Some("12ab".to_owned())));
        let notes = Notes::open(&path).unwrap();
        assert_eq!(notes.number().as_deref(), Some("12ab"));
        assert!(notes.has_begun("levels.rpf.gpk") && !notes.has_begun("a.gpk"));
    }

    #[test]
    fn a_torn_line_costs_only_itself() {
        let at = tempfile::tempdir().unwrap();
        let path = at.path().join("set.json.work");
        let notes = Notes::open(&path).unwrap();
        notes.put_row(&key("a.gpk"), &row("a.gpk")).unwrap();
        drop(notes);
        let mut text = std::fs::read_to_string(&path).unwrap();
        text += "{\"key\": \"bootpack/b.gpk\", \"byt";
        std::fs::write(&path, text).unwrap();
        let notes = Notes::open(&path).unwrap();
        notes.put_row(&key("c.gpk"), &row("c.gpk")).unwrap();
        drop(notes);
        let notes = Notes::open(&path).unwrap();
        assert!(notes.row(&key("a.gpk")).is_some());
        assert!(notes.row(&key("b.gpk")).is_none());
        assert!(notes.row(&key("c.gpk")).is_some());
    }

    #[cfg(windows)]
    #[test]
    fn two_programs_never_write_to_the_same_set() {
        let at = tempfile::tempdir().unwrap();
        let path = at.path().join("set.json.work");
        let first = Notes::open(&path).unwrap();
        assert!(Notes::open(&path).is_err());
        drop(first);
        // Python opens files this way, and has to be noticed as well.
        let python = OpenOptions::new().append(true).open(&path).unwrap();
        assert!(Notes::open(&path).is_err());
        drop(python);
        assert!(Notes::open(&path).is_ok());
    }
}
