//! What we wrote down: which files were compared and when, how far a check is, how far a copy is.
//!
//! Three files in `Documents/release/setup`. All are only notes: without them, or with a damaged one, files
//! are read once more, and nothing wrong is taken for right.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use crate::files;
use crate::set::{Set, SetFile};
use crate::sha::{Digest, from_hex, hex};

/// What is known of a file: it was compared with the list's hash `sha256` at `at`.
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    pub sha256: Digest,
    /// Size and time of change when it was compared. Another size or time: somebody wrote to it since.
    pub bytes: u64,
    pub changed: u64,
    pub at: u64,
    /// The parts that were wrong; none: the file was right.
    pub bad: Vec<u32>,
    /// Every part was compared, so all but the bad ones are right.
    pub sure: bool,
}

/// What the records say about a file as it lies there now.
#[derive(Clone, Debug, PartialEq)]
pub enum Known {
    /// Compared at that time and not changed since.
    Right(u64),
    /// Known to be damaged, in these parts. `sure`: only in these; else any other may be damaged too.
    Bad {
        parts: Vec<u32>,
        sure: bool,
    },
    Nothing,
}

/// `checked.log`: a line for each file that was compared, the last one for a file counts.
pub struct Records {
    file: PathBuf,
    known: BTreeMap<String, Record>,
    /// The file ends in the middle of a line, or is mostly old lines: written anew with the next record.
    renew: bool,
    lines: usize,
}

impl Records {
    pub fn open(notes: &Path) -> Records {
        let file = notes.join("checked.log");
        let text = std::fs::read(&file).unwrap_or_default();
        let text = String::from_utf8_lossy(&text);
        let mut out = Records {
            file,
            known: BTreeMap::new(),
            renew: false,
            lines: 0,
        };
        for line in text.split_inclusive('\n') {
            match line.strip_suffix('\n') {
                Some(line) => {
                    out.lines += 1;
                    if let Some((key, record)) = read_line(line) {
                        out.known.insert(key, record);
                    }
                }
                None => out.renew = true,
            }
        }
        out.renew |= out.lines > 2 * out.known.len() + 200;
        out
    }

    /// What is known of `file`, which has `bytes` and was changed at `changed`.
    pub fn of(&self, file: &SetFile, bytes: u64, changed: u64) -> Known {
        let Some(record) = self
            .known
            .get(&file.key())
            .filter(|r| r.sha256 == file.sha256)
        else {
            return Known::Nothing;
        };
        let same = (record.bytes, record.changed) == (bytes, changed);
        match record.bad.is_empty() {
            true if same => Known::Right(record.at),
            true => Known::Nothing,
            // Once damaged it stays so until somebody has compared it again and found it right.
            false => Known::Bad {
                parts: record.bad.clone(),
                sure: record.sure && same,
            },
        }
    }

    /// Writes down that `file`, which lies at `path`, is right in every part.
    pub fn right(&mut self, file: &SetFile, path: &Path) -> io::Result<()> {
        self.put(file, path, Vec::new(), true)
    }

    /// Writes down which parts of it are bad; `sure`: all others were compared and are right.
    pub fn bad(
        &mut self,
        file: &SetFile,
        path: &Path,
        bad: Vec<u32>,
        sure: bool,
    ) -> io::Result<()> {
        self.put(file, path, bad, sure)
    }

    fn put(&mut self, file: &SetFile, path: &Path, bad: Vec<u32>, sure: bool) -> io::Result<()> {
        let meta = std::fs::metadata(path)?;
        let record = Record {
            sha256: file.sha256,
            bytes: meta.len(),
            changed: files::changed(&meta),
            at: files::now(),
            bad,
            sure,
        };
        let line = write_line(&file.key(), &record);
        self.known.insert(file.key(), record);
        self.lines += 1;
        if self.renew {
            let all: String = self.known.iter().map(|(k, r)| write_line(k, r)).collect();
            files::write_whole(&self.file, &all)?;
            (self.renew, self.lines) = (false, self.known.len());
            return Ok(());
        }
        append(&self.file, &line)
    }
}

fn append(file: &Path, line: &str) -> io::Result<()> {
    if let Some(folder) = file.parent() {
        std::fs::create_dir_all(folder)?;
    }
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)?
        .write_all(line.as_bytes())
}

fn write_line(key: &str, r: &Record) -> String {
    let bad: Vec<String> = r.bad.iter().map(u32::to_string).collect();
    let bad = match bad.is_empty() {
        true => "right".to_owned(),
        false => format!("{}{}", if r.sure { "" } else { "~" }, bad.join(",")),
    };
    format!(
        "{} {} {} {} {bad} {key}\n",
        hex(&r.sha256),
        r.bytes,
        r.changed,
        r.at
    )
}

fn read_line(line: &str) -> Option<(String, Record)> {
    let mut words = line.splitn(6, ' ');
    let sha256 = from_hex(words.next()?)?;
    let bytes = words.next()?.parse().ok()?;
    let changed = words.next()?.parse().ok()?;
    let at = words.next()?.parse().ok()?;
    let list = words.next()?;
    let sure = !list.starts_with('~');
    let bad = match list.trim_start_matches('~') {
        "right" => Vec::new(),
        list => list
            .split(',')
            .map(|p| p.parse().ok())
            .collect::<Option<Vec<u32>>>()?,
    };
    Some((
        words.next()?.to_owned(),
        Record {
            sha256,
            bytes,
            changed,
            at,
            bad,
            sure,
        },
    ))
}

/// `check.log`: how far a check of every byte is. It is there only while one is not finished.
pub struct Journal {
    file: PathBuf,
    /// By file of the list: its size and time of change, and what its parts were.
    done: HashMap<usize, (u64, u64, HashMap<u32, bool>)>,
}

/// A check that stopped longer ago than this starts over.
const STALE: u64 = 12 * 3600;

impl Journal {
    pub fn open(notes: &Path, set: &Set) -> io::Result<Journal> {
        let file = notes.join("check.log");
        let head = |at: u64| format!("check {} {at}", hex(&set.id));
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let mut lines = text
            .split_inclusive('\n')
            .filter_map(|l| l.strip_suffix('\n'));
        let started = lines.next().and_then(|first| {
            let at = first.rsplit(' ').next()?.parse::<u64>().ok()?;
            (first == head(at) && files::now().saturating_sub(at) < STALE).then_some(at)
        });
        let mut out = Journal {
            file,
            done: HashMap::new(),
        };
        if started.is_none() {
            files::write_whole(&out.file, &format!("{}\n", head(files::now())))?;
            return Ok(out);
        }
        for line in lines {
            let mut words = line.split(' ').map(|w| w.parse::<u64>().ok());
            let mut next = || words.next().flatten();
            let (Some(at), Some(bytes), Some(changed), Some(part), Some(right)) =
                (next(), next(), next(), next(), next())
            else {
                continue;
            };
            out.note(at as usize, (bytes, changed), part as u32, right == 1);
        }
        if !text.ends_with('\n') {
            append(&out.file, "\n")?;
        }
        Ok(out)
    }

    /// What part `part` of file `index` was, if the file is still the same.
    pub fn part(&self, index: usize, (bytes, changed): (u64, u64), part: u32) -> Option<bool> {
        let (b, c, parts) = self.done.get(&index)?;
        (bytes, changed)
            .eq(&(*b, *c))
            .then(|| parts.get(&part).copied())
            .flatten()
    }

    fn note(&mut self, index: usize, (bytes, changed): (u64, u64), part: u32, right: bool) {
        let entry = self
            .done
            .entry(index)
            .or_insert_with(|| (bytes, changed, HashMap::new()));
        if (entry.0, entry.1) != (bytes, changed) {
            *entry = (bytes, changed, HashMap::new());
        }
        entry.2.insert(part, right);
    }

    pub fn put(&mut self, index: usize, was: (u64, u64), part: u32, right: bool) -> io::Result<()> {
        self.note(index, was, part, right);
        let right = u8::from(right);
        append(
            &self.file,
            &format!("{index} {} {} {part} {right}\n", was.0, was.1),
        )
    }

    pub fn finish(self) {
        _ = std::fs::remove_file(self.file);
    }
}

/// `copy.log`: a copy that is not finished. Which set and how many bytes, then a line for each part that is
/// right in a file that is still on its way, written when the disk has the part. So a copy goes on where it
/// was even if the app was killed. Nobody but us writes to such a file, or this could not be believed.
#[derive(Debug, Default)]
pub struct CopyLog {
    file: PathBuf,
    set: String,
    /// Bytes to bring in when it began.
    pub of: u64,
    /// It waits to go on. `false`: there is none, or it came to its end and the source lacked something.
    pub open: bool,
    known: HashMap<usize, HashSet<u32>>,
}

const ENDED: &str = "end";

impl CopyLog {
    /// What an earlier copy of the set with the hash `id` left; empty if there was none.
    pub fn read(notes: &Path, id: &Digest) -> CopyLog {
        let mut out = CopyLog {
            file: notes.join("copy.log"),
            set: hex(id),
            ..CopyLog::default()
        };
        let text = std::fs::read_to_string(&out.file).unwrap_or_default();
        // Without its end a line may have lost a digit.
        let mut lines = text
            .split_inclusive('\n')
            .filter_map(|l| l.strip_suffix('\n'));
        let first = lines.next().and_then(|l| l.strip_prefix("copy "));
        let Some((set, of)) = first.and_then(|l| l.split_once(' ')) else {
            return out;
        };
        let Some(of) = of.parse().ok().filter(|_| set == out.set) else {
            return out;
        };
        (out.of, out.open) = (of, true);
        for line in lines {
            if line == ENDED {
                out.open = false;
            }
            let numbers = line.split_once(' ');
            if let Some((Ok(file), Ok(part))) = numbers.map(|(f, p)| (f.parse(), p.parse())) {
                out.known.entry(file).or_default().insert(part);
            }
        }
        out
    }

    /// The parts of file `index` of the list that are right.
    pub fn known(&self, index: usize) -> HashSet<u32> {
        self.known.get(&index).cloned().unwrap_or_default()
    }

    /// The file this was about is not there any more.
    pub fn forget(&mut self, index: usize) {
        self.known.remove(&index);
    }

    /// Begins a copy of `of` bytes, or goes on with one.
    pub fn begin(&mut self, of: u64) -> io::Result<()> {
        (self.of, self.open) = (of, true);
        let mut text = format!("copy {} {of}\n", self.set);
        for (index, parts) in &self.known {
            for part in parts {
                text.push_str(&format!("{index} {part}\n"));
            }
        }
        files::write_whole(&self.file, &text)
    }

    pub fn put(&mut self, index: usize, part: u32) -> io::Result<()> {
        self.known.entry(index).or_default().insert(part);
        append(&self.file, &format!("{index} {part}\n"))
    }

    /// It came to its end, but not everything could be brought.
    pub fn end(&mut self) -> io::Result<()> {
        self.open = false;
        append(&self.file, &format!("{ENDED}\n"))
    }

    pub fn remove(&self) {
        _ = std::fs::remove_file(&self.file);
    }
}
