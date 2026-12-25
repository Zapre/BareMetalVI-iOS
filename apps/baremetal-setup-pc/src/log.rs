//! What the program did, for whoever has to find out why something did not work. It stays on this computer; the
//! person can copy it with one button.
//!
//! It names files and folders, but not the person: their own folder is written as `%USERPROFILE%`. What a drive or
//! an iPhone is called, its numbers and the key of the window are not in it.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::{list, lock, system};

/// The file begins anew when it is larger.
const LONGEST: u64 = 1 << 20;
const KEPT: usize = 400;

pub struct Log {
    file: Mutex<Option<File>>,
    kept: Mutex<VecDeque<String>>,
    /// The person's own folder, and what stands in its place.
    home: Option<String>,
}

impl Log {
    /// Writes into `folder`/log.txt. Without the file it still keeps the last lines.
    pub fn open(folder: &Path) -> Log {
        let path = folder.join("log.txt");
        if crate::files::size(&path).is_some_and(|size| size > LONGEST) {
            _ = std::fs::rename(&path, folder.join("log-before.txt"));
        }
        let file = OpenOptions::new().append(true).create(true).open(&path);
        Log {
            file: Mutex::new(file.ok()),
            kept: Mutex::default(),
            home: system::home().map(|h| h.display().to_string()),
        }
    }

    /// Only into the file: what lies all over somebody's drives is not for "Copy details".
    pub fn note(&self, text: &str) -> String {
        let line = format!("{} {}", now(), self.clean(text));
        if let Some(file) = &mut *lock(&self.file) {
            _ = writeln!(file, "{line}");
        }
        line
    }

    pub fn say(&self, text: &str) {
        let line = self.note(text);
        let mut kept = lock(&self.kept);
        if kept.len() == KEPT {
            kept.pop_front();
        }
        kept.push_back(line);
    }

    /// Without the name of the person.
    pub fn clean(&self, text: &str) -> String {
        let text = text.replace(['\r', '\n'], " ");
        match self.home.as_deref().filter(|h| h.len() > 3) {
            Some(home) => without(&text, home, "%USERPROFILE%"),
            None => text,
        }
    }

    /// The same for several lines, which stay lines.
    pub fn clean_lines(&self, text: &str) -> String {
        text.lines().map(|line| self.clean(line) + "\n").collect()
    }

    /// The last `count` lines.
    pub fn last(&self, count: usize) -> Vec<String> {
        let kept = lock(&self.kept);
        kept.iter()
            .skip(kept.len().saturating_sub(count))
            .cloned()
            .collect()
    }
}

/// Replaces `what`, large or small letters, with either kind of slash.
fn without(text: &str, what: &str, by: &str) -> String {
    let plain = |s: &str| s.replace('/', "\\").to_ascii_lowercase();
    let (small, what) = (plain(text), plain(what));
    let (mut out, mut at) = (String::new(), 0);
    // Only ASCII letters change, so every place in one is the same place in the other.
    while let Some(next) = small[at..].find(&what) {
        out += &text[at..at + next];
        out += by;
        at += next + what.len();
    }
    out + &text[at..]
}

/// The time on the wall, as in a set's list.
pub fn now() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let seconds = i64::try_from(seconds).unwrap_or(0);
    list::when(seconds, system::clock_is_ahead_by(seconds))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_does_not_name_the_person() {
        let folder = tempfile::tempdir().unwrap();
        let log = Log::open(folder.path());
        let home = system::home().unwrap().display().to_string();
        log.say(&format!(
            "found {home}\\Games\\x and {}/y\nagain",
            home.to_uppercase()
        ));
        let line = log.last(1).remove(0);
        assert!(
            line.contains("%USERPROFILE%\\Games\\x and %USERPROFILE%/y again"),
            "{line}"
        );
        let written = std::fs::read_to_string(folder.path().join("log.txt")).unwrap();
        assert_eq!(written.trim_end(), line);
        let name = Path::new(&home)
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(!line.contains(&name), "{line}");
    }

    #[test]
    fn a_name_with_other_letters_keeps_its_place() {
        assert_eq!(without("Ä C:/Users/É/x", "c:\\users\\É", "~"), "Ä ~/x");
    }

    #[test]
    fn a_long_log_begins_anew_and_keeps_the_one_before() {
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(
            folder.path().join("log.txt"),
            vec![b'x'; LONGEST as usize + 1],
        )
        .unwrap();
        Log::open(folder.path()).say("new");
        assert!(crate::files::size(&folder.path().join("log.txt")).unwrap() < 100);
        assert!(folder.path().join("log-before.txt").is_file());
    }
}
