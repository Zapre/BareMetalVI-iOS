//! Brings a set over the cable into the app's `Documents` on the iPhone, file by file and its list last. The app
//! finds it there and moves every file to its place, which takes no extra room.
//!
//! What is there and right is not sent again, whether it lies where this program put it or where the app moved it.
//! A file that is in the way is only replaced after the person was asked, with its name and size. Saves, settings
//! and everything else of the app are never touched.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Duration;

use baremetal_setup::{COMING, End, SetFile, words};

use crate::cable::{self, Cable, FLOOR, Phone, PhoneInfo, Seen, Source};
use crate::make::{List, Sizes, hash};
use crate::notes::{Key, Notes, Part};
use crate::pieces::Entry;
use crate::sha::{Digest, from_hex, sha256};
use crate::trouble::{Halt, Kind, Trouble};
use crate::work::Control;
use crate::{list, lock};

/// What the app wrote down about the files at their places (`crates/baremetal-setup/src/record.rs`).
const CHECKED: &str = "release/setup/checked.log";
/// So often a file is tried again when the connection breaks off without anything having moved.
const PATIENCE: u32 = 3;

/// Something only the person can decide. Everything waits for the answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Question {
    /// Files in the app's folder that have the names of ours and are something else.
    Replace(Vec<(String, u64)>),
    /// Game files the app uses now. The new ones only fit if these are removed on the way.
    Older(Vec<(String, u64)>),
    /// Another finished set lies in this folder.
    OtherSet(PathBuf),
}

pub struct Send<'a> {
    pub cable: &'a dyn Cable,
    pub entries: &'a [Entry],
    pub list: List<'a>,
    pub sizes: Sizes,
    pub control: &'a Control,
    /// Hashes of the files here, from earlier runs.
    pub memory: &'a Notes,
    /// What this program brought to this iPhone and compared there.
    pub sent: &'a Notes,
    /// The iPhone the copy began with.
    pub whose: &'a PhoneInfo,
    /// Answers `true`: do it.
    pub ask: &'a (dyn Fn(Question) -> Result<bool, Halt> + Sync),
    /// Hears what is in the way, and `None` once it is not any more.
    pub waits: &'a (dyn Fn(Option<&Trouble>) + Sync),
    /// How long to wait before the iPhone is looked at again.
    pub pause: Duration,
}

/// What an iPhone has of one of our files.
#[derive(Clone, Copy, Debug, PartialEq)]
enum There {
    /// The same, compared, under our name.
    Right,
    /// The same, compared by the app, where the app uses it.
    InPlace,
    /// The same size, and nobody knows what is in it.
    Unknown,
    /// Something else of this size.
    Other(u64),
    /// So many bytes of an unfinished one.
    Half(u64),
}

/// What the iPhone has, seen over one connection. It is looked at anew over the next one: nobody knows what happened
/// to it in between.
struct Plan {
    there: Vec<There>,
    /// Older versions at the places where the app uses them: our place in the list, the path, the size.
    older: Vec<(usize, String, u64)>,
}

/// What stays true over all connections of one copy.
struct Kept {
    /// The person agreed to replace these.
    agreed: HashSet<String>,
    remove_older: bool,
    /// What the bar has of each file. A connection that breaks off does not set it back.
    counted: Vec<u64>,
    /// The list was sent: the app may be taking the set, or have taken it, before its answer reached us.
    handed: bool,
}

impl Send<'_> {
    pub fn send(&self) -> Result<(), Halt> {
        let ahead = Ahead::new(self.entries.len(), self.control);
        std::thread::scope(|scope| {
            scope.spawn(|| ahead.work(self));
            let end = self.all(&ahead);
            ahead.end();
            end
        })
    }

    fn all(&self, ahead: &Ahead<'_>) -> Result<(), Halt> {
        let mut kept = Kept {
            agreed: HashSet::new(),
            remove_older: false,
            counted: vec![0; self.entries.len()],
            handed: false,
        };
        let (mut tried, mut at) = (0, None);
        loop {
            let mut docs = self.connect()?;
            let trouble = match self.over_one_line(&mut *docs, &mut kept, ahead) {
                Err(Halt::Trouble(trouble)) => trouble,
                other => return other,
            };
            let odd = trouble.kind == Kind::Other;
            if !odd && trouble.kind != Kind::Phone {
                return Err(trouble.into());
            }
            // Something that moved in between makes it another trouble than the last one.
            let done = self.control.progress().map(|p| p.done);
            tried = if done == at { tried + 1 } else { 1 };
            at = done;
            if odd && tried > PATIENCE {
                return Err(trouble.into());
            }
            (self.waits)(Some(&trouble));
            self.control.wait(self.pause)?;
        }
    }

    /// Everything that is left to do, over one connection.
    fn over_one_line(
        &self,
        docs: &mut dyn Phone,
        kept: &mut Kept,
        ahead: &Ahead,
    ) -> Result<(), Halt> {
        if kept.handed && self.is_handed_over(docs, ahead)? {
            return Ok(());
        }
        for _ in 0..PATIENCE {
            let mut plan = self.plan(docs, kept, ahead)?;
            for (i, entry) in self.entries.iter().enumerate() {
                self.control.at(&entry.key());
                self.one(docs, i, entry, &mut plan, kept, ahead)?;
            }
            // The list says that all of it is there, so that is looked at once more, just before.
            if self.all_there(docs, &plan)? {
                return self.hand_over(docs, &plan, kept, ahead);
            }
        }
        Err(Trouble::files_go_away().into())
    }

    /// The app's folder, as soon as there is one. What is in the way meanwhile is shown.
    fn connect(&self) -> Result<Box<dyn Phone>, Halt> {
        loop {
            self.control.go()?;
            let trouble = match self.cable.look() {
                // Half of the set on one iPhone and half on another one would be of no use to either.
                Seen::Ready(phone) if !self.is_ours(&phone) => Trouble::other_phone(),
                Seen::Ready(_) => match self.cable.open() {
                    // Looked at and opened are two moments, and in between somebody can change the plug.
                    Ok(docs) if docs.mark() != self.whose.mark => Trouble::other_phone(),
                    Ok(docs) => {
                        (self.waits)(None);
                        return Ok(docs);
                    }
                    Err(trouble) => Trouble::phone(&trouble),
                },
                seen => Trouble::phone(&cable::why_not(&seen)),
            };
            if trouble.kind != Kind::Phone {
                return Err(trouble.into());
            }
            (self.waits)(Some(&trouble));
            self.control.wait(self.pause)?;
        }
    }

    /// Not by its name and its size: two iPhones of one family can have the same.
    fn is_ours(&self, phone: &PhoneInfo) -> bool {
        phone.mark == self.whose.mark
    }

    // ---- What there is to do

    fn plan(&self, docs: &mut dyn Phone, kept: &mut Kept, ahead: &Ahead) -> Result<Plan, Halt> {
        let there = files_on(docs)?;
        let checked = self.checked(docs)?;
        let mut plan = Plan {
            there: Vec::with_capacity(self.entries.len()),
            older: Vec::new(),
        };
        let mut in_the_way = Vec::new();
        for (i, entry) in self.entries.iter().enumerate() {
            self.control.go()?;
            let (flat, key) = (entry.flat(), entry.key());
            let half = there.get(&format!("{flat}{COMING}"));
            let mut state = There::Half(half.map_or(0, |e| e.bytes.min(entry.bytes)));
            if let Some(found) = there.get(&flat) {
                state = match self.sent.row(&sent_key(&flat, found)) {
                    _ if found.bytes != entry.bytes => There::Other(found.bytes),
                    Some(row) if row.sha256 == ahead.row(i)?.sha256 => There::Right,
                    Some(_) => There::Other(found.bytes),
                    None => There::Unknown,
                };
            }
            if let There::Other(bytes) = state {
                in_the_way.push((flat, bytes));
            }
            if let Some(place) = docs.stat(&key).map_err(phone)?.filter(|e| !e.folder) {
                let known = checked.get(&key).filter(|c| {
                    (c.bytes, c.changed, c.bytes) == (place.bytes, place.changed, entry.bytes)
                });
                let same = match known {
                    Some(known) => known.sha256 == ahead.row(i)?.sha256,
                    None => false,
                };
                match same {
                    true if !matches!(state, There::Other(_)) => state = There::InPlace,
                    true => {}
                    false => plan.older.push((i, key, place.bytes)),
                }
            }
            plan.there.push(state);
        }
        // Our own list from an earlier copy, but a file of it is gone.
        let mut too_early = false;
        if let Some(old) = there.get(list::LIST) {
            if self.list_is_there(docs, list::LIST, old, ahead)? {
                too_early = plan.there.iter().any(|t| matches!(t, There::Half(_)));
            } else {
                in_the_way.push((list::LIST.to_owned(), old.bytes));
            }
        }
        let new = |(name, _): &(String, u64)| !kept.agreed.contains(name);
        let new: Vec<_> = in_the_way.iter().filter(|f| new(f)).cloned().collect();
        if !new.is_empty() {
            self.may(Question::Replace(new.clone()))?;
            kept.agreed.extend(new.into_iter().map(|(name, _)| name));
        }
        // Halves of files that are in no set any more would only take room. Whatever this program did not begin
        // itself is not its own, whatever it is called.
        let ours: HashSet<String> = self.entries.iter().map(Entry::flat).collect();
        for half in there.keys().filter_map(|n| n.strip_suffix(COMING)) {
            if !ours.contains(half) && half != list::LIST && self.sent.has_begun(half) {
                docs.remove(&format!("{half}{COMING}"), false)
                    .map_err(phone)?;
            }
        }
        self.room(docs, &plan, kept)?;
        // The old list goes first: from now on it says nothing true about the files beside it.
        if too_early || in_the_way.iter().any(|(name, _)| name == list::LIST) {
            docs.remove(list::LIST, true).map_err(phone)?;
        }
        Ok(plan)
    }

    /// Whether every file is on the iPhone as large as it has to be. They were compared when they arrived; since
    /// then somebody can have removed some.
    fn all_there(&self, docs: &mut dyn Phone, plan: &Plan) -> Result<bool, Halt> {
        let there = files_on(docs)?;
        for (entry, state) in self.entries.iter().zip(&plan.there) {
            let found = match state {
                There::InPlace => docs.stat(&entry.key()).map_err(phone)?.map(|e| e.bytes),
                _ => there.get(&entry.flat()).map(|e| e.bytes),
            };
            if found != Some(entry.bytes) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether the list had arrived although nobody heard of it. The app may have moved the files meanwhile.
    fn is_handed_over(&self, docs: &mut dyn Phone, ahead: &Ahead) -> Result<bool, Halt> {
        let mut listed = false;
        for path in [list::LIST, list::LIST_TAKEN] {
            if let Some(there) = docs.stat(path).map_err(phone)? {
                listed |= self.list_is_there(docs, path, &there, ahead)?;
            }
        }
        if !listed {
            return Ok(false);
        }
        let there = files_on(docs)?;
        for entry in self.entries {
            let mut found = there.get(&entry.flat()).map(|e| e.bytes);
            if found != Some(entry.bytes) {
                found = docs.stat(&entry.key()).map_err(phone)?.map(|e| e.bytes);
            }
            if found != Some(entry.bytes) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn may(&self, question: Question) -> Result<(), Halt> {
        match (self.ask)(question)? {
            true => Ok(()),
            false => Err(Halt::Stopped),
        }
    }

    /// Whether the list on the phone is ours to the letter. Only asked when all files are there: before that the
    /// new list is not known.
    fn list_is_there(
        &self,
        docs: &mut dyn Phone,
        path: &str,
        old: &cable::Entry,
        ahead: &Ahead,
    ) -> Result<bool, Halt> {
        if old.bytes > 16 << 20 {
            return Ok(false);
        }
        let text = read_all(docs, path, old.bytes)?;
        let Ok(set) = baremetal_setup::Set::read(&String::from_utf8_lossy(&text)) else {
            return Ok(false);
        };
        if set.files.len() != self.entries.len() {
            return Ok(false);
        }
        for (i, file) in set.files.iter().enumerate() {
            // Sizes first: a hash may still have to be worked out.
            if file.key() != self.entries[i].key() || file.bytes != self.entries[i].bytes {
                return Ok(false);
            }
        }
        for (i, file) in set.files.iter().enumerate() {
            if file.sha256 != ahead.row(i)?.sha256 {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// What the app says of the files at their places, by their keys.
    fn checked(&self, docs: &mut dyn Phone) -> Result<BTreeMap<String, Checked>, Halt> {
        let Some(log) = docs.stat(CHECKED).map_err(phone)? else {
            return Ok(BTreeMap::new());
        };
        let text = read_all(docs, CHECKED, log.bytes.min(16 << 20))?;
        let text = String::from_utf8_lossy(&text);
        Ok(text.lines().filter_map(read_checked).collect())
    }

    /// Trouble if it does not all fit. Older game files of the app count only after a question.
    fn room(&self, docs: &mut dyn Phone, plan: &Plan, kept: &mut Kept) -> Result<(), Halt> {
        let (mut need, mut freed) = (0, 0);
        for (entry, there) in self.entries.iter().zip(&plan.there) {
            match there {
                There::Right | There::InPlace | There::Unknown => {}
                There::Half(half) => need += entry.bytes - half,
                There::Other(bytes) => {
                    need += entry.bytes;
                    freed += bytes;
                }
            }
        }
        if need == 0 {
            return Ok(());
        }
        let (need, have) = (need + FLOOR, docs.free().map_err(phone)? + freed);
        if have >= need {
            return Ok(());
        }
        let older: u64 = plan.older.iter().map(|(.., bytes)| bytes).sum();
        if have + older < need {
            return Err(Trouble::phone_full(need, have).into());
        }
        if !kept.remove_older {
            let older = plan.older.iter();
            let older = older.map(|(_, path, bytes)| (path.clone(), *bytes));
            self.may(Question::Older(older.collect()))?;
            kept.remove_older = true;
        }
        Ok(())
    }

    // ---- One file

    fn one(
        &self,
        docs: &mut dyn Phone,
        i: usize,
        entry: &Entry,
        plan: &mut Plan,
        kept: &mut Kept,
        ahead: &Ahead,
    ) -> Result<(), Halt> {
        let flat = entry.flat();
        if matches!(plan.there[i], There::Half(_) | There::Other(_))
            && kept.counted[i] == entry.bytes
        {
            // It was there once and is gone: the bar must not say that nothing is left to do.
            self.control.again(entry.bytes);
            kept.counted[i] = 0;
        }
        let mut empty = Cursor::new([]);
        let mut file;
        let source: &mut dyn Source = match &entry.source {
            None => &mut empty,
            Some(path) => {
                file = File::open(path).map_err(|e| Trouble::source(path, &e))?;
                &mut file
            }
        };
        loop {
            match plan.there[i] {
                There::Right | There::InPlace => {
                    self.control.there(entry.bytes - kept.counted[i]);
                    kept.counted[i] = entry.bytes;
                    return Ok(());
                }
                There::Other(bytes) => {
                    if !kept.agreed.contains(&flat) {
                        self.may(Question::Replace(vec![(flat.clone(), bytes)]))?;
                        kept.agreed.insert(flat.clone());
                    }
                    docs.remove(&flat, true).map_err(phone)?;
                    plan.there[i] = There::Half(0);
                }
                There::Unknown | There::Half(_) => {}
            }
            let half = match plan.there[i] {
                There::Unknown => entry.bytes,
                // A connection that broke off may have left more of it than was there at the start.
                _ => (docs.stat(&format!("{flat}{COMING}")).map_err(phone)?)
                    .map_or(0, |e| e.bytes.min(entry.bytes)),
            };
            if kept.remove_older {
                self.make_room(docs, i, entry.bytes - half, plan)?;
            }
            // Only a note: without it a half stays on the iPhone if its file is in no set any more.
            _ = self.sent.put_begun(&flat);
            let counted = &mut kept.counted[i];
            let mut tell = |done: u64| {
                if done > *counted {
                    // What was there already says nothing about the speed.
                    let new = done - *counted;
                    let old = half.saturating_sub(*counted).min(new);
                    self.control.there(old);
                    self.control.moved(new - old);
                    *counted = done;
                }
                self.control.runs() && !ahead.failed()
            };
            let sha = |part: usize| ahead.part(i, part);
            let end = docs.put(source, entry.bytes, &sha, &flat, &mut tell);
            // If a file here is not what it was, that is the trouble, not what the phone says to it.
            ahead.trouble()?;
            match end {
                Ok(End::Done) => plan.there[i] = There::Right,
                // Paused or stopped. A paused one goes on over the same connection.
                Ok(End::Stopped) => self.control.go()?,
                Err(cable::Trouble::Taken { bytes, .. }) => {
                    plan.there[i] = There::Other(bytes);
                    self.control.again(kept.counted[i]);
                    kept.counted[i] = 0;
                }
                Err(trouble) => return Err(phone(trouble)),
            }
            if plan.there[i] == There::Right {
                self.note(docs, &flat, &ahead.row(i)?)?;
            }
        }
    }

    /// Writes down that a file on the phone is right, with the time the phone gives it.
    fn note(&self, docs: &mut dyn Phone, flat: &str, row: &SetFile) -> Result<(), Halt> {
        if let Some(there) = docs.stat(flat).map_err(phone)? {
            // Only a note: without it the file is read back once more some day.
            _ = self.sent.put_row(&sent_key(flat, &there), row);
        }
        Ok(())
    }

    /// Removes older game files, the one that file `i` replaces first, until `bytes` more fit.
    fn make_room(
        &self,
        docs: &mut dyn Phone,
        i: usize,
        bytes: u64,
        plan: &mut Plan,
    ) -> Result<(), Halt> {
        while !plan.older.is_empty() && docs.free().map_err(phone)? < bytes + FLOOR {
            self.control.go()?;
            let own = plan.older.iter().position(|(of, ..)| *of == i);
            let (_, path, _) = &plan.older[own.unwrap_or(0)];
            if docs.stat(path).map_err(phone)?.is_some() {
                docs.remove(path, true).map_err(phone)?;
            }
            plan.older.remove(own.unwrap_or(0));
        }
        Ok(())
    }

    // ---- The end

    /// The list goes last: once it is there the app takes the set for its own.
    fn hand_over(
        &self,
        docs: &mut dyn Phone,
        plan: &Plan,
        kept: &mut Kept,
        ahead: &Ahead,
    ) -> Result<(), Halt> {
        let is = |what: There| plan.there.iter().all(|t| *t == what);
        let taken = list::LIST_TAKEN;
        if is(There::InPlace)
            && let Some(old) = docs.stat(taken).map_err(phone)?
            && self.list_is_there(docs, taken, &old, ahead)?
        {
            // The app has taken this very set already.
            return Ok(());
        }
        if let Some(old) = docs.stat(list::LIST).map_err(phone)? {
            if self.list_is_there(docs, list::LIST, &old, ahead)? {
                return Ok(());
            }
            // Somebody put it there while we were at work.
            self.may(Question::Replace(vec![(list::LIST.to_owned(), old.bytes)]))?;
            docs.remove(list::LIST, true).map_err(phone)?;
        }
        let text = match &self.list {
            List::Copy(text) => (*text).to_owned(),
            List::New(made) => {
                let mut files = Vec::with_capacity(self.entries.len());
                for (i, entry) in self.entries.iter().enumerate() {
                    let mut row = ahead.row(i)?;
                    row.what = words(&entry.key());
                    files.push(row);
                }
                list::text(&files, list::NAME, made)
            }
        };
        let digest = sha256(text.as_bytes());
        kept.handed = true;
        let end = docs.put(
            &mut Cursor::new(text.as_bytes()),
            text.len() as u64,
            &|part| (part == 0).then_some(digest),
            list::LIST,
            &mut |_| self.control.go().is_ok(),
        );
        match end.map_err(phone)? {
            End::Done => Ok(()),
            End::Stopped => Err(Halt::Stopped),
        }
    }
}

fn phone(trouble: cable::Trouble) -> Halt {
    Trouble::phone(&trouble).into()
}

/// The files beside each other in the app's folder.
fn files_on(docs: &mut dyn Phone) -> Result<HashMap<String, cable::Entry>, Halt> {
    let all = docs.list("").map_err(phone)?.into_iter();
    let files = all.filter(|e| !e.folder);
    Ok(files.map(|e| (e.name.clone(), e)).collect())
}

/// What a file on the phone is known by in our notes.
fn sent_key(flat: &str, there: &cable::Entry) -> Key {
    Key {
        key: flat.to_owned(),
        bytes: there.bytes,
        changed: there.changed,
    }
}

fn read_all(docs: &mut dyn Phone, path: &str, bytes: u64) -> Result<Vec<u8>, Halt> {
    let (mut out, mut done) = (vec![0; bytes as usize], 0);
    while done < out.len() {
        match docs
            .read(path, done as u64, &mut out[done..])
            .map_err(phone)?
        {
            0 => break,
            got => done += got,
        }
    }
    out.truncate(done);
    Ok(out)
}

/// A line of what the app wrote down: hash, size, time of change, when, `right` or the wrong parts, the file.
struct Checked {
    sha256: Digest,
    bytes: u64,
    changed: u64,
}

fn read_checked(line: &str) -> Option<(String, Checked)> {
    let words: Vec<&str> = line.splitn(6, ' ').collect();
    let [sha256, bytes, changed, _, "right", key] = words[..] else {
        // The last line for a file counts: one that is damaged since is no help.
        let key = words.get(5)?;
        let nothing = Checked {
            sha256: [0; 32],
            bytes: u64::MAX,
            changed: 0,
        };
        return Some(((*key).to_owned(), nothing));
    };
    let checked = Checked {
        sha256: from_hex(sha256)?,
        bytes: bytes.parse().ok()?,
        changed: changed.parse().ok()?,
    };
    Some((key.to_owned(), checked))
}

// ---- The hashes

/// Works out the hashes of all files in a thread of its own, ahead of the cable: a drive reads many times faster
/// than the cable takes.
struct Ahead<'a> {
    files: Mutex<Known>,
    turned: Condvar,
    control: &'a Control,
}

struct Known {
    parts: Vec<BTreeMap<usize, Digest>>,
    rows: Vec<Option<SetFile>>,
    halt: Option<Halt>,
    ended: bool,
}

impl Ahead<'_> {
    fn new(files: usize, control: &Control) -> Ahead<'_> {
        Ahead {
            files: Mutex::new(Known {
                parts: vec![BTreeMap::new(); files],
                rows: vec![None; files],
                halt: None,
                ended: false,
            }),
            turned: Condvar::new(),
            control,
        }
    }

    fn work(&self, send: &Send) {
        for (i, entry) in send.entries.iter().enumerate() {
            if let Err(halt) = self.file(send, i, entry) {
                lock(&self.files).halt = Some(halt);
                self.turned.notify_all();
                return;
            }
        }
    }

    fn file(&self, send: &Send, i: usize, entry: &Entry) -> Result<(), Halt> {
        let key = entry.note();
        let row = match send.memory.row(&key) {
            // What a finished set says of its file counts more than our memory of it.
            Some(row) if entry.row.as_ref().is_none_or(|r| r.sha256 == row.sha256) => row,
            _ => {
                let before = send.memory.parts(&key);
                let digests = before.iter().map(|(part, known)| (*part, known.sha256));
                lock(&self.files).parts[i].extend(digests);
                let go = || match lock(&self.files).ended {
                    true => Err(Halt::Stopped),
                    false => Ok(()),
                };
                let mut done = |index: usize, part: Part| {
                    lock(&self.files).parts[i].insert(index, part.sha256);
                    self.turned.notify_all();
                    _ = send.memory.put_part(&key, index, part);
                    Ok(())
                };
                let row = hash(entry, send.sizes, &before, &go, &mut done)?;
                _ = send.memory.put_row(&key, &row);
                row
            }
        };
        lock(&self.files).rows[i] = Some(row);
        self.turned.notify_all();
        Ok(())
    }

    /// The hash of a part, as soon as it is known. `None`: it never will be.
    fn part(&self, i: usize, part: usize) -> Option<Digest> {
        self.wait(|files| {
            let row = files.rows[i].as_ref();
            let known = row.and_then(|row| row.parts.get(part));
            known.or_else(|| files.parts[i].get(&part)).copied()
        })
        .ok()
    }

    /// What the list says of a file, as soon as it is known.
    fn row(&self, i: usize) -> Result<SetFile, Halt> {
        self.wait(|files| files.rows[i].clone())
    }

    fn wait<T>(&self, ready: impl Fn(&Known) -> Option<T>) -> Result<T, Halt> {
        let mut files = lock(&self.files);
        loop {
            if let Some(ready) = ready(&files) {
                return Ok(ready);
            }
            if let Some(halt) = &files.halt {
                return Err(halt.clone());
            }
            if files.ended || self.control.is_stopped() {
                return Err(Halt::Stopped);
            }
            // The person may stop meanwhile, hence no wait without an end.
            let waited = self.turned.wait_timeout(files, Duration::from_millis(200));
            files = waited.unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    fn failed(&self) -> bool {
        lock(&self.files).halt.is_some()
    }

    fn trouble(&self) -> Result<(), Halt> {
        match &lock(&self.files).halt {
            Some(halt) => Err(halt.clone()),
            None => Ok(()),
        }
    }

    fn end(&self) {
        lock(&self.files).ended = true;
        self.turned.notify_all();
    }
}
