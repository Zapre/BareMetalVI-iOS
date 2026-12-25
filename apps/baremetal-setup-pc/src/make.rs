//! Makes the set in a folder: every file is read once, hashed as a whole and in parts, and written on the way.
//!
//! Stopped, paused, killed or left without its drive, the same call goes on from there. A file grows under
//! another name (`.coming`) and gets its own when all of it is on the drive. Every finished part of 64 MiB is on
//! the drive before it is noted, together with what the hash of the whole file had come to. So a copy that goes on
//! neither writes nor reads a finished part again.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, channel, sync_channel};
use std::sync::{Arc, Mutex};

use baremetal_setup::{SetFile, hex, words};

use crate::notes::{Notes, Part};
use crate::pieces::Entry;
use crate::sha::{Digest, Sha, sha256};
use crate::trouble::{Halt, Trouble};
use crate::work::Control;
use crate::{files, list, lock, system};

/// The ending of a file that is not finished yet.
pub const COMING: &str = ".coming";
/// The notes beside the list while the set is being made.
pub const WORK: &str = "set.json.work";

/// What tests make smaller.
#[derive(Clone, Copy, Debug)]
pub struct Sizes {
    /// The list has a hash for every so many bytes of a file: what the app fetches at once when it repairs.
    pub part: u64,
    /// What is read and written at once.
    pub piece: usize,
}

impl Default for Sizes {
    fn default() -> Sizes {
        Sizes {
            part: crate::cable::PART,
            piece: 4 << 20,
        }
    }
}

/// A set on its way into a folder.
pub struct Make<'a> {
    pub entries: &'a [Entry],
    /// The set's own folder.
    pub home: &'a Path,
    pub sizes: Sizes,
    /// How many files are copied at the same time.
    pub lanes: usize,
    pub control: &'a Control,
    /// What is free where the set goes, asked anew.
    pub free: &'a (dyn Fn() -> Option<u64> + Sync),
    /// What has to stay free there.
    pub spare: u64,
    /// The hashes of files that were read before, for whatever place.
    pub memory: Option<&'a Notes>,
    /// The number of this set, if it was begun earlier: see [`begin`].
    pub number: Option<&'a str>,
    /// Asked once, before the first file of another finished set is changed. `Err`: it stays as it is.
    pub replaces: &'a (dyn Fn() -> Result<(), Halt> + Sync),
}

/// What a finished set is known by.
pub struct Made {
    pub files: Vec<SetFile>,
}

/// How the list is written.
pub enum List<'a> {
    /// Anew, with this time in it.
    New(&'a str),
    /// The set is a copy of a finished one, and so is its list.
    Copy(&'a str),
}

impl Make<'_> {
    pub fn make(&self, how: &List) -> Result<Made, Halt> {
        let place = |e: std::io::Error| Trouble::place(self.home, &e);
        for entry in self.entries {
            // In every spelling: writing begins with giving the old file another name.
            let over = |source: &PathBuf| files::same(source, &self.target(entry));
            if entry.source.as_ref().is_some_and(over) {
                return Err(Trouble::not_here(
                    "The set would lie on top of the files it is made from.",
                    entry.path.as_str(),
                )
                .into());
            }
        }
        let listed = self.home.join(list::LIST);
        let finished = listed.is_file();
        let there = list::read(self.home);
        let other = finished && which(self.entries, self.home, self.memory) == Which::Other;
        if other {
            (self.replaces)()?;
        }
        let begun = self.home.join(WORK).is_file();
        let notes = begin(self.home, self.number)?;
        let first = First {
            make: self,
            old: there.as_ref().map(|(set, _)| set.files.as_slice()),
            // Where there is no finished set, nobody has to be asked.
            open: Mutex::new(!finished),
            touched: AtomicBool::new(false),
        };
        if other {
            first.clear()?;
        }
        let old: HashMap<String, &SetFile> = there
            .iter()
            .flat_map(|(set, _)| &set.files)
            .map(|f| (f.key(), f))
            .collect();
        self.room(missing(self.entries, self.home))?;

        // The largest first: it has to be read from one end to the other, and the small ones fit in beside it.
        let mut order: Vec<usize> = (0..self.entries.len()).collect();
        order.sort_by_key(|i| std::cmp::Reverse(self.entries[*i].bytes));
        let next = AtomicUsize::new(0);
        let (failed, over) = (Mutex::new(None), AtomicBool::new(false));
        let rows: Vec<Mutex<Option<SetFile>>> =
            self.entries.iter().map(|_| Mutex::new(None)).collect();
        let lane = || {
            while !over.load(Relaxed)
                && let Some(&i) = order.get(next.fetch_add(1, Relaxed))
            {
                let entry = &self.entries[i];
                match self.one(entry, &notes, old.get(&entry.key()).copied(), &first, &over) {
                    Ok(row) => *lock(&rows[i]) = Some(row),
                    Err(halt) => {
                        // The first one says why; the others only end because of it.
                        if !over.swap(true, Relaxed) {
                            *lock(&failed) = Some(halt);
                        }
                        break;
                    }
                }
            }
        };
        std::thread::scope(|scope| {
            for _ in 1..self.lanes.max(1) {
                scope.spawn(lane);
            }
            lane();
        });
        if let Some(halt) = lock(&failed).take() {
            if finished && !begun && !first.touched.load(Relaxed) {
                // It was only compared so far: it is as finished as before.
                notes.remove();
            }
            return Err(halt);
        }

        let mut files = Vec::with_capacity(rows.len());
        for (row, entry) in rows.into_iter().zip(self.entries) {
            let row = row
                .into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // Every lane ended without trouble, so every file has its row.
            let mut row = row.ok_or(Halt::Stopped)?;
            row.what = words(&entry.key());
            files.push(row);
        }
        let text = match (how, &there) {
            (List::Copy(text), _) => (*text).to_owned(),
            // Nothing is different: it is still the same set, and an iPhone that has it knows it again.
            (_, Some((set, text))) if set.files == files => text.clone(),
            (List::New(made), _) => list::text(&files, list::NAME, made),
        };
        if !listed.is_file() || there.is_none_or(|(_, old)| old != text) {
            files::write_whole(&listed, &text).map_err(place)?;
        }
        notes.remove();
        Ok(Made { files })
    }

    pub fn target(&self, entry: &Entry) -> PathBuf {
        self.home.join(entry.flat())
    }

    /// Trouble if there is no room for `bytes` more.
    fn room(&self, bytes: u64) -> Result<(), Halt> {
        let need = if bytes == 0 { 0 } else { bytes + self.spare };
        match (self.free)() {
            Some(free) if free < need => Err(Trouble::full(self.home, need, free).into()),
            None if !self.home.exists() => {
                Err(Trouble::gone(self.home, "its free room cannot be asked for").into())
            }
            _ => Ok(()),
        }
    }

    /// Sees to it that one file is in the set, and gives what the list says of it.
    fn one(
        &self,
        entry: &Entry,
        notes: &Notes,
        old: Option<&SetFile>,
        first: &First,
        over: &AtomicBool,
    ) -> Result<SetFile, Halt> {
        let (target, key) = (self.target(entry), entry.note());
        let coming = files::with_ending(&target, COMING);
        self.control.at(&entry.key());
        let whole = |path: &Path| files::size(path) == Some(entry.bytes);
        if let Some(row) = notes.row(&key) {
            // Noted just before it got its name: only the name is missing then.
            if !whole(&target) && whole(&coming) {
                _ = std::fs::rename(&coming, &target);
            }
            if whole(&target) {
                self.control.there(entry.bytes);
                return Ok(row);
            }
        }
        if whole(&target)
            && let Some(old) = old
        {
            // A file of a finished set. If what it was made from is still the same, it need not be written again.
            let known = entry.row.clone();
            let known = known.or_else(|| self.memory.and_then(|m| m.row(&key)));
            let row = match known {
                Some(row) => {
                    self.control.there(entry.bytes);
                    row
                }
                None => {
                    let row = read(self, entry, &notes.parts(&key), over, None)?;
                    if let Some(memory) = self.memory {
                        _ = memory.put_row(&key, &row);
                    }
                    row
                }
            };
            if row.sha256 == old.sha256 && row.bytes == old.bytes {
                notes
                    .put_row(&key, &row)
                    .map_err(|e| Trouble::place(self.home, &e))?;
                return Ok(row);
            }
            self.control.again(entry.bytes);
            // The same names and sizes, and yet it is another set.
            first.may()?;
        }
        first.touched.store(true, Relaxed);
        let row = self.copy(entry, notes, over)?;
        if old.is_some_and(|old| old.sha256 != row.sha256) {
            first.may()?;
        }
        Ok(row)
    }

    /// Copies one file.
    pub fn copy(&self, entry: &Entry, notes: &Notes, over: &AtomicBool) -> Result<SetFile, Halt> {
        let (target, key) = (self.target(entry), entry.note());
        let coming = files::with_ending(&target, COMING);
        let place = |e: std::io::Error| Trouble::place(&target, &e);
        if files::size(&coming).is_none() && files::size(&target).is_some() {
            // Another file has its name: it is written over where it lies. A drive that holds a set has no room for
            // a second one beside it.
            std::fs::rename(&target, &coming).map_err(place)?;
        }
        let there = files::size(&coming).unwrap_or(0);
        let mut how = OpenOptions::new();
        // What is there of it stays: parts of it are finished.
        how.write(true).create(true).truncate(false);
        let out = Out {
            file: how.open(&coming).map_err(place)?,
            path: &target,
            there,
            notes,
        };
        let row = read(self, entry, &notes.parts(&key), over, Some(&out))?;
        out.file.set_len(entry.bytes).map_err(place)?;
        out.file.sync_all().map_err(place)?;
        drop(out);
        // First the note, then the name: between the two there is a whole file under the other name, and the next
        // start knows it for what it is.
        notes.put_row(&key, &row).map_err(place)?;
        std::fs::rename(&coming, &target).map_err(place)?;
        if let Some(memory) = self.memory {
            // Only a note: without it the file is read once more some day.
            _ = memory.put_row(&key, &row);
        }
        Ok(row)
    }
}

/// What stands between a finished set and the first change to it.
struct First<'a> {
    make: &'a Make<'a>,
    /// The files of the finished set.
    old: Option<&'a [SetFile]>,
    /// It may be written over.
    open: Mutex<bool>,
    /// Something was written.
    touched: AtomicBool,
}

impl First<'_> {
    /// Asks, unless that was done already. The other files wait meanwhile.
    fn may(&self) -> Result<(), Halt> {
        let mut open = lock(&self.open);
        if !*open {
            (self.make.replaces)()?;
            self.clear_away()?;
            *open = true;
        }
        Ok(())
    }

    /// The person has agreed.
    fn clear(&self) -> Result<(), Halt> {
        *lock(&self.open) = true;
        self.clear_away()
    }

    /// The old list goes first: from now on it says nothing true. Then the files that only the old set has.
    fn clear_away(&self) -> Result<(), Halt> {
        self.touched.store(true, Relaxed);
        let home = self.make.home;
        let list = home.join(list::LIST);
        match std::fs::remove_file(&list) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(Trouble::place(&list, &e).into());
            }
            _ => {}
        }
        let ours: HashSet<String> = self.make.entries.iter().map(Entry::flat).collect();
        for old in self.old.unwrap_or_default() {
            let path = home.join(old.flat());
            if !ours.contains(&old.flat()) && files::size(&path) == Some(old.bytes) {
                // One that stays only takes room.
                _ = std::fs::remove_file(path);
            }
        }
        Ok(())
    }
}

/// What a folder has of a set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Have {
    /// Bytes that still have to be written.
    pub missing: u64,
    pub set: Which,
    /// It is the very set that is to be copied.
    pub itself: bool,
}

/// Which finished set lies in a folder, beside the one that is to go there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Which {
    None,
    /// The same one.
    Same,
    /// The same names and sizes. Whether it is the same shows when our files are read.
    Alike,
    Other,
}

/// Compares the list in `home` with what is known of our files. Nothing is read but the list.
pub fn which(entries: &[Entry], home: &Path, memory: Option<&Notes>) -> Which {
    if !home.join(list::LIST).is_file() {
        return Which::None;
    }
    // What cannot be read may be anybody's.
    list::read(home).map_or(Which::Other, |(set, _)| {
        fits(&set.files, entries, false, memory)
    })
}

/// Whether the files of a set are ours. `loose`: its graphics programs are not among ours yet, and are passed over.
pub fn fits(set: &[SetFile], entries: &[Entry], loose: bool, memory: Option<&Notes>) -> Which {
    let old = set.iter().map(|f| (f.key(), f));
    let old: HashMap<String, &SetFile> =
        old.filter(|(key, _)| !loose || !is_graphics(key)).collect();
    if old.len() != entries.len() {
        return Which::Other;
    }
    let mut sure = true;
    for entry in entries {
        let Some(old) = old.get(&entry.key()).filter(|f| f.bytes == entry.bytes) else {
            return Which::Other;
        };
        let known = entry.row.clone();
        match known.or_else(|| memory.and_then(|m| m.row(&entry.note()))) {
            Some(known) if known.sha256 != old.sha256 => return Which::Other,
            Some(_) => {}
            None => sure &= entry.bytes == 0,
        }
    }
    if sure { Which::Same } else { Which::Alike }
}

fn is_graphics(key: &str) -> bool {
    ["library-cache/", "translations/"]
        .iter()
        .any(|folder| key.starts_with(folder))
}

/// Bytes of a set that still have to be written into `home`.
pub fn missing(entries: &[Entry], home: &Path) -> u64 {
    let of = |entry: &Entry| {
        let target = home.join(entry.flat());
        let size = |path: &Path| files::size(path).unwrap_or(0).min(entry.bytes);
        entry.bytes - size(&target).max(size(&files::with_ending(&target, COMING)))
    };
    entries.iter().map(of).sum()
}

/// Begins a set in `home`, or goes on with it. From now on it is known by the number in its notes, also after its
/// drive was away. And a place that cannot be written to shows before anything takes long. `number`: the one it has
/// if it was begun earlier.
pub fn begin(home: &Path, number: Option<&str>) -> Result<Notes, Halt> {
    if files::is_gone(home) {
        return Err(Trouble::gone(home, "there is no such drive").into());
    }
    std::fs::create_dir_all(home).map_err(|e| Trouble::place(home, &e))?;
    let path = home.join(WORK);
    let notes = open_notes(&path)?;
    match (notes.number(), number) {
        (Some(there), Some(number)) if there != number => {
            return Err(Trouble::other_drive(home).into());
        }
        (Some(_), _) => {}
        (None, number) => {
            let number = number.map_or_else(|| hex(&system::random()), str::to_owned);
            notes
                .put_number(&number)
                .map_err(|e| Trouble::place(&path, &e))?;
        }
    }
    Ok(notes)
}

fn open_notes(path: &Path) -> Result<Notes, Halt> {
    Notes::open(path).map_err(|e| {
        // Another program has the file.
        let taken = cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33));
        match taken {
            true => Trouble::busy(path, e).into(),
            false => Trouble::place(path, &e).into(),
        }
    })
}

/// Where a file is written to while it is read.
struct Out<'a> {
    file: File,
    /// Its name when it is finished, for the troubles.
    path: &'a Path,
    /// How much of it was there at the start.
    there: u64,
    notes: &'a Notes,
}

struct Piece {
    at: u64,
    bytes: Vec<u8>,
}

/// Reads a file from one end to the other and gives what the list says of it; with `out` it is written there too.
/// `before`: its parts that were finished earlier.
fn read(
    make: &Make,
    entry: &Entry,
    before: &BTreeMap<usize, Part>,
    over: &AtomicBool,
    out: Option<&Out>,
) -> Result<SetFile, Halt> {
    let reading = Reading {
        entry,
        sizes: make.sizes,
        go: &|| match over.load(Relaxed) {
            true => Err(Halt::Stopped),
            false => make.control.go(),
        },
        moved: &|bytes| make.control.moved(bytes),
        there: &|bytes| make.control.there(bytes),
        at: &|| make.control.at(&entry.key()),
    };
    let Some(out) = out else {
        return reading.run(before, &mut |_, _| Ok(()), None);
    };
    let writing = Writing {
        out,
        room: &|bytes| make.room(bytes),
    };
    let mut done = |index: usize, part: Part| -> Result<(), Halt> {
        if entry.bytes <= make.sizes.part {
            return Ok(());
        }
        // What the notes say has to be on the drive, so the drive goes first.
        let failed = |e: std::io::Error| Trouble::place(out.path, &e);
        out.file.sync_data().map_err(failed)?;
        out.notes
            .put_part(&entry.note(), index, part)
            .map_err(failed)?;
        Ok(())
    };
    reading.run(before, &mut done, Some(&writing))
}

/// Reads and hashes a file that is not copied to a folder: what goes to the iPhone. `done` gets every finished part.
pub fn hash(
    entry: &Entry,
    sizes: Sizes,
    before: &BTreeMap<usize, Part>,
    go: &(dyn Fn() -> Result<(), Halt> + Sync),
    done: &mut dyn FnMut(usize, Part) -> Result<(), Halt>,
) -> Result<SetFile, Halt> {
    let reading = Reading {
        entry,
        sizes,
        go,
        moved: &|_| {},
        there: &|_| {},
        at: &|| {},
    };
    reading.run(before, done, None)
}

struct Writing<'a> {
    out: &'a Out<'a>,
    room: &'a (dyn Fn(u64) -> Result<(), Halt> + Sync),
}

struct Reading<'a> {
    entry: &'a Entry,
    sizes: Sizes,
    go: &'a (dyn Fn() -> Result<(), Halt> + Sync),
    moved: &'a (dyn Fn(u64) + Sync),
    there: &'a (dyn Fn(u64) + Sync),
    at: &'a (dyn Fn() + Sync),
}

impl Reading<'_> {
    fn end_of(&self, index: usize) -> u64 {
        ((index as u64 + 1) * self.sizes.part).min(self.entry.bytes)
    }

    fn run(
        &self,
        before: &BTreeMap<usize, Part>,
        done: &mut dyn FnMut(usize, Part) -> Result<(), Halt>,
        writing: Option<&Writing>,
    ) -> Result<SetFile, Halt> {
        let entry = self.entry;
        let Some(path) = &entry.source else {
            return Ok(described(entry, sha256(&[]), Vec::new(), sha256(&[]), 1));
        };
        let there = writing.map_or(u64::MAX, |w| w.out.there);
        // The parts that need not even be read: finished one after the other from the start, up to the last one
        // whose note says what the hash of the whole file had come to.
        let mut parts: Vec<Digest> = Vec::new();
        let (mut begin, mut whole) = (0, Sha::default());
        while let Some(part) = before.get(&parts.len())
            && self.end_of(parts.len()) <= there
            && parts.len() as u64 * self.sizes.part < entry.bytes
        {
            parts.push(part.sha256);
            if let Some(state) = part.state {
                begin = parts.len();
                whole = Sha::resume(&state, self.end_of(begin - 1));
            }
        }
        parts.truncate(begin);
        if begin > 0 {
            (self.there)(self.end_of(begin - 1));
        }

        let source = files::open(path).map_err(|e| Trouble::source(path, &e))?;
        let whole = if entry.bytes <= self.sizes.piece as u64 {
            self.short(&source, path, writing, &mut parts)?
        } else {
            self.long(&source, path, before, whole, &mut parts, done, writing)?
        };

        // The first and the last bytes together, for the app's quick look at every start.
        let end = entry.bytes.min(list::END as u64);
        let mut ends = vec![0; 2 * end as usize];
        let (first, last) = ends.split_at_mut(end as usize);
        files::read_at(&source, first, 0)
            .and_then(|()| files::read_at(&source, last, entry.bytes - end))
            .map_err(|e| Trouble::source(path, &e))?;
        let now = source.metadata().map_err(|e| Trouble::source(path, &e))?;
        if (now.len(), files::changed(&now)) != (entry.bytes, entry.changed) {
            return Err(Trouble::changed(path).into());
        }
        let row = described(entry, whole, parts, sha256(&ends), self.sizes.part);
        // A finished set says what its files are. If one is not that any more, it must not go on from here.
        if entry.row.as_ref().is_some_and(|r| r.sha256 != row.sha256) {
            return Err(Trouble::damaged_source(path).into());
        }
        Ok(row)
    }

    /// A small file, in one go.
    fn short(
        &self,
        source: &File,
        path: &Path,
        writing: Option<&Writing>,
        parts: &mut Vec<Digest>,
    ) -> Result<Digest, Halt> {
        (self.go)()?;
        let mut bytes = vec![0; self.entry.bytes as usize];
        files::read_at(source, &mut bytes, 0).map_err(|e| Trouble::source(path, &e))?;
        if let Some(Writing { out, room }) = writing {
            room(self.entry.bytes)?;
            files::write_at(&out.file, &bytes, 0).map_err(|e| Trouble::place(out.path, &e))?;
        }
        (self.moved)(self.entry.bytes);
        let mut sha = Sha::default();
        sha.update(&bytes);
        parts.clear();
        for part in bytes.chunks(self.sizes.part as usize) {
            parts.push(sha256(part));
        }
        Ok(sha.finish())
    }

    /// A large one: one thread reads, one hashes the whole, and this one hashes the parts and writes them.
    #[allow(clippy::too_many_arguments)]
    fn long(
        &self,
        source: &File,
        path: &Path,
        before: &BTreeMap<usize, Part>,
        mut whole: Sha,
        parts: &mut Vec<Digest>,
        done: &mut dyn FnMut(usize, Part) -> Result<(), Halt>,
        writing: Option<&Writing>,
    ) -> Result<Digest, Halt> {
        let (begin, bytes) = (parts.len(), self.entry.bytes);
        let spare: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());
        let give_back = |piece: Arc<Piece>| {
            if let Some(piece) = Arc::into_inner(piece) {
                lock(&spare).push(piece.bytes);
            }
        };
        let (to_hash, for_hash) = sync_channel::<Arc<Piece>>(3);
        let (to_write, for_write) = sync_channel::<Arc<Piece>>(3);
        let (state_of, states) = channel::<Option<Digest>>();
        std::thread::scope(|scope| {
            let reader = scope.spawn(|| {
                // Moved in, so that both channels end with this thread.
                let (to_hash, to_write) = (to_hash, to_write);
                let mut index = begin;
                let mut at = begin as u64 * self.sizes.part;
                while at < bytes {
                    (self.go)()?;
                    let size = (self.end_of(index) - at).min(self.sizes.piece as u64) as usize;
                    let mut buffer = lock(&spare).pop().unwrap_or_default();
                    buffer.resize(size, 0);
                    files::read_at(source, &mut buffer, at)
                        .map_err(|e| Trouble::source(path, &e))?;
                    let piece = Arc::new(Piece { at, bytes: buffer });
                    at += size as u64;
                    index += usize::from(at == self.end_of(index));
                    if to_hash.send(piece.clone()).is_err() || to_write.send(piece).is_err() {
                        // Whoever took the pieces ended, and says why.
                        break;
                    }
                }
                Ok::<(), Halt>(())
            });
            let hasher = scope.spawn(|| {
                let state_of = state_of;
                for piece in for_hash {
                    whole.update(&piece.bytes);
                    let end = piece.at + piece.bytes.len() as u64;
                    if end.is_multiple_of(self.sizes.part) || end == bytes {
                        _ = state_of.send(whole.state());
                    }
                    give_back(piece);
                }
                whole.finish()
            });
            let mut take = |pieces: Receiver<Arc<Piece>>| {
                let (mut part, mut held) = (Sha::default(), Vec::new());
                for piece in pieces {
                    let (index, end) = (parts.len(), piece.at + piece.bytes.len() as u64);
                    // A part that was finished earlier, without a word on the hash of the whole: it was read
                    // for that hash, and is written only if it is not the same any more.
                    let known = before.get(&index);
                    let known =
                        known.filter(|_| writing.is_none_or(|w| self.end_of(index) <= w.out.there));
                    part.update(&piece.bytes);
                    if let Some(writing) = writing {
                        let begins = piece.at == index as u64 * self.sizes.part;
                        if begins && known.is_none() {
                            (writing.room)(self.end_of(index) - piece.at)?;
                        }
                        if known.is_none() {
                            write(writing.out, &piece)?;
                        }
                    }
                    (self.moved)(piece.bytes.len() as u64);
                    if known.is_some() && writing.is_some() {
                        held.push(piece);
                    } else {
                        give_back(piece);
                    }
                    if end < self.end_of(index) {
                        continue;
                    }
                    let digest = std::mem::take(&mut part).finish();
                    if let (Some(known), Some(writing)) = (known, writing)
                        && known.sha256 != digest
                    {
                        for piece in &held {
                            write(writing.out, piece)?;
                        }
                    }
                    held.drain(..).for_each(give_back);
                    parts.push(digest);
                    // The other thread ends only with the reader, and then this one is at the end as well.
                    let state = states.recv().ok().flatten();
                    done(
                        index,
                        Part {
                            sha256: digest,
                            state,
                        },
                    )?;
                    (self.at)();
                }
                Ok::<(), Halt>(())
            };
            let written = take(for_write);
            let read = reader.join().expect("reading does not panic");
            let whole = hasher.join().expect("hashing does not panic");
            // If the writing ended early it says why. If the reading did, the writing only saw the end of it.
            written?;
            read?;
            Ok(whole)
        })
    }
}

fn write(out: &Out, piece: &Piece) -> Result<(), Halt> {
    files::write_at(&out.file, &piece.bytes, piece.at)
        .map_err(|e| Trouble::place(out.path, &e).into())
}

fn described(entry: &Entry, whole: Digest, parts: Vec<Digest>, ends: Digest, part: u64) -> SetFile {
    let single = parts.len() < 2;
    SetFile {
        home: entry.home,
        path: entry.path.clone(),
        bytes: entry.bytes,
        what: words(&entry.key()),
        sha256: whole,
        part: if single { entry.bytes.max(1) } else { part },
        parts: if single { vec![whole] } else { parts },
        ends: Some(ends),
    }
}
