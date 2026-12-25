//! Reads a finished set back from its drive, compares every byte with the list, and writes again what is wrong.

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

use baremetal_setup::SetFile;

use crate::files::{self, Buffer};
use crate::make::{Make, Sizes, WORK};
use crate::notes::Notes;
use crate::pieces::Entry;
use crate::sha::{Digest, Sha};
use crate::trouble::{Halt, Trouble};
use crate::work::Control;
use crate::{lock, trouble};

/// A file that is not as the list says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bad {
    /// Its place in the list.
    pub file: usize,
    /// The parts that are wrong. None: it is missing or has another size.
    pub parts: Vec<usize>,
}

/// Where a file of the set lies.
pub fn place(home: &Path, file: &SetFile) -> PathBuf {
    home.join(file.flat())
}

/// Compares the set in `home` with its list, several parts at the same time.
pub fn check(
    home: &Path,
    set: &[SetFile],
    piece: usize,
    threads: usize,
    control: &Control,
) -> Result<Vec<Bad>, Halt> {
    let (mut bad, mut tasks) = (Vec::new(), Vec::new());
    for (i, file) in set.iter().enumerate() {
        if files::size(&place(home, file)) == Some(file.bytes) {
            tasks.extend((0..file.parts.len()).map(|part| (i, part)));
        } else {
            control.there(file.bytes);
            bad.push(Bad {
                file: i,
                parts: Vec::new(),
            });
        }
    }
    if !bad.is_empty() && files::is_gone(home) {
        return Err(Trouble::gone(home, "no file of the set can be reached").into());
    }
    let next = AtomicUsize::new(0);
    let (failed, over) = (Mutex::new(None), AtomicBool::new(false));
    let wrong = Mutex::new(Vec::new());
    let work = || {
        let mut buffer = Buffer::new(piece);
        let go = || match over.load(Relaxed) {
            true => Err(Halt::Stopped),
            false => control.go(),
        };
        while let Some(&(i, part)) = tasks.get(next.fetch_add(1, Relaxed)) {
            let file = &set[i];
            control.at(&file.key());
            let moved = |bytes| control.moved(bytes);
            match read_part(&place(home, file), file, part, &mut buffer, &go, &moved) {
                Ok(digest) if digest == Some(file.parts[part]) => {}
                Ok(_) => lock(&wrong).push((i, part)),
                Err(halt) => {
                    if !over.swap(true, Relaxed) {
                        *lock(&failed) = Some(halt);
                    }
                    break;
                }
            }
        }
    };
    std::thread::scope(|scope| {
        for _ in 1..threads.max(1) {
            scope.spawn(work);
        }
        work();
    });
    if let Some(halt) = lock(&failed).take() {
        return Err(halt);
    }
    let mut wrong = std::mem::take(&mut *lock(&wrong));
    wrong.sort_unstable();
    for (i, part) in wrong {
        match bad
            .last_mut()
            .filter(|b| b.file == i && !b.parts.is_empty())
        {
            Some(last) => last.parts.push(part),
            None => bad.push(Bad {
                file: i,
                parts: vec![part],
            }),
        }
    }
    bad.sort_by_key(|b| b.file);
    Ok(bad)
}

/// The hash of one part of a file as it lies on the drive; `None`: the file ends before the part does, or the drive
/// cannot read it.
fn read_part(
    path: &Path,
    file: &SetFile,
    part: usize,
    buffer: &mut Buffer,
    go: &dyn Fn() -> Result<(), Halt>,
    moved: &dyn Fn(u64),
) -> Result<Option<Digest>, Halt> {
    let (at, len) = file.span(part);
    let source = match files::open_on_the_drive(path) {
        Ok(source) => source,
        Err(e) if files::is_gone(path) => return Err(Trouble::gone(path, e).into()),
        Err(_) => return Ok(None),
    };
    let (mut sha, mut done) = (Sha::default(), 0);
    while done < len {
        go()?;
        let got = match files::read_up_to(&source, buffer, at + done) {
            Ok(got) => got as u64,
            Err(e) if files::is_gone(path) => return Err(Trouble::gone(path, e).into()),
            // A place the drive cannot read any more. It is written again like a wrong one.
            Err(_) => 0,
        };
        let got = got.min(len - done);
        if got == 0 {
            moved(len - done);
            return Ok(None);
        }
        sha.update(&buffer[..got as usize]);
        done += got;
        moved(got);
    }
    Ok(Some(sha.finish()))
}

impl Make<'_> {
    /// Writes again what [`check`] found wrong, from the files the set was made of, and reads it back once more.
    /// `another`: what to say when one of these is not what the set was made of.
    pub fn mend(
        &self,
        set: &[SetFile],
        bad: &[Bad],
        another: &dyn Fn(&Entry) -> Trouble,
    ) -> Result<(), Halt> {
        let source = |file: &SetFile| -> Result<&Entry, Halt> {
            let key = file.key();
            let found = self.entries.iter().find(|e| e.key() == key);
            found.ok_or_else(|| Trouble::damaged(&names(set, bad)).into())
        };
        for bad in bad {
            let file = &set[bad.file];
            let entry = source(file)?;
            self.control.at(&file.key());
            let target = self.target(entry);
            if bad.parts.is_empty() {
                let path = self.home.join(WORK);
                let notes = Notes::open(&path).map_err(|e| Trouble::place(&path, &e))?;
                let row = self.copy(entry, &notes, &AtomicBool::new(false))?;
                notes.remove();
                if row.sha256 != file.sha256 {
                    // A file that is missing is said to be missing. This one would only look right.
                    _ = std::fs::remove_file(&target);
                    return Err(another(entry).into());
                }
            } else {
                self.mend_parts(entry, file, &bad.parts, another)?;
            }
            // What was written again has to be right now. If it is not, the drive cannot be relied on.
            let parts = match bad.parts.is_empty() {
                true => (0..file.parts.len()).collect(),
                false => bad.parts.clone(),
            };
            let mut buffer = Buffer::new(self.sizes.piece);
            for part in parts {
                let go = || self.control.go();
                let digest = read_part(&target, file, part, &mut buffer, &go, &|_| {})?;
                if digest != Some(file.parts[part]) {
                    return Err(Trouble::unsound(self.home, &file.path).into());
                }
            }
        }
        Ok(())
    }

    fn mend_parts(
        &self,
        entry: &Entry,
        file: &SetFile,
        parts: &[usize],
        another: &dyn Fn(&Entry) -> Trouble,
    ) -> Result<(), Halt> {
        let target = self.target(entry);
        let place = |e: std::io::Error| Trouble::place(&target, &e);
        let Some(path) = &entry.source else {
            return Ok(());
        };
        let source = files::open(path).map_err(|e| Trouble::source(path, &e))?;
        let out = OpenOptions::new()
            .write(true)
            .open(&target)
            .map_err(place)?;
        for &part in parts {
            let (at, len) = file.span(part);
            let mut bytes = vec![0; len as usize];
            for (i, piece) in bytes.chunks_mut(self.sizes.piece).enumerate() {
                self.control.go()?;
                let at = at + (i * self.sizes.piece) as u64;
                files::read_at(&source, piece, at).map_err(|e| Trouble::source(path, &e))?;
            }
            // Never one wrong part for another.
            if crate::sha::sha256(&bytes) != file.parts[part] {
                return Err(another(entry).into());
            }
            files::write_at(&out, &bytes, at).map_err(place)?;
            self.control.moved(len);
        }
        out.sync_all().map_err(place)?;
        Ok(())
    }
}

/// The file a set was made of just now is not the same any more.
pub fn changed_since(entry: &Entry) -> Trouble {
    let path = entry.source.clone().unwrap_or_default();
    match entry.row.is_some() {
        true => Trouble::damaged_source(&path),
        false => Trouble::changed(&path),
    }
}

/// The set was made of other packs than those that are here.
pub fn of_other_packs(entry: &Entry) -> Trouble {
    Trouble::other_packs(entry.path.as_str())
}

/// What the wrong files are called.
pub fn names(set: &[SetFile], bad: &[Bad]) -> Vec<String> {
    bad.iter().map(|b| set[b.file].path.clone()).collect()
}

/// Checks a set nothing is here to mend from.
pub fn only_check(
    home: &Path,
    set: &[SetFile],
    sizes: Sizes,
    threads: usize,
    control: &Control,
) -> Result<(), Halt> {
    let bad = check(home, set, sizes.piece, threads, control)?;
    match bad.is_empty() {
        true => Ok(()),
        false => Err(trouble::Trouble::damaged(&names(set, &bad)).into()),
    }
}
