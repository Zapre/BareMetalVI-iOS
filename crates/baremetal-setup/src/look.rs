//! The quick look at every start: is everything here, and what is known about it?

use std::collections::BTreeMap;
use std::fs::File;
use std::path::Path;

use baremetal_json::{Json, object};

use crate::record::{CopyLog, Known, Records};
use crate::set::{Home, Set, SetFile, words};
use crate::sha::sha256;
use crate::trouble::Trouble;
use crate::{Places, RESERVE, files, needs};

/// How the game's files are, all together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Nothing of the game is here.
    None,
    Incomplete,
    /// Everything is here, not everything was compared.
    Unchecked,
    Damaged,
    /// Every file is here and was compared with the list since it was last written.
    Ready,
}

/// How one file is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum State {
    Ok,
    Unchecked,
    Damaged,
    Short,
    Missing,
}

/// What is wrong with a file.
pub type Wrong = State;

/// A file that is not as it should be.
#[derive(Clone, Debug, PartialEq)]
pub struct Problem {
    pub file: String,
    /// In a player's words.
    pub what: String,
    pub kind: Wrong,
    /// What has to be brought to mend it.
    pub bytes: u64,
}

/// Files that are the same to a player.
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub what: String,
    pub files: usize,
    pub bytes: u64,
    /// The worst state among them.
    pub state: State,
}

/// The answer of [`look`].
#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    pub phase: Phase,
    /// Files that are here with their whole size, and files there should be; without the markers.
    pub have: usize,
    pub of: usize,
    /// Bytes that are here, also of files that are still on their way.
    pub bytes: u64,
    /// Bytes of the whole set; unknown without a list.
    pub whole: Option<u64>,
    /// When the last file was compared of which the check is oldest. Only when all were.
    pub checked_at: Option<u64>,
    pub problems: Vec<Problem>,
    /// The files by what they are to a player.
    pub kinds: Vec<Part>,
    /// A copy was begun and is not finished; going on with it is `bring` again.
    pub copying: bool,
    /// Why there is a list and it could not be used.
    pub list: Option<Trouble>,
}

impl Look {
    /// Whether the game can be started: everything is here and nothing is known to be damaged.
    pub fn playable(&self) -> bool {
        matches!(self.phase, Phase::Ready | Phase::Unchecked)
    }

    /// `game` of the app's state (contract 4.2). While a copy is not finished it names no problems: the
    /// files are not damaged or lost, they are on their way.
    pub fn game(&self) -> Json {
        let phase = match self.phase {
            Phase::None => "none",
            Phase::Incomplete => "incomplete",
            Phase::Unchecked => "unchecked",
            Phase::Damaged => "damaged",
            Phase::Ready => "ready",
        };
        let problems = self.problems.iter().filter(|_| !self.copying).map(|p| {
            object([
                ("file", p.file.clone().into()),
                ("what", p.what.clone().into()),
                ("kind", word(p.kind).into()),
                ("gb", gb(p.bytes)),
            ])
        });
        object([
            ("phase", phase.into()),
            ("have", self.have.into()),
            ("of", self.of.into()),
            ("gb", gb(self.bytes)),
            ("needGb", self.whole.map_or(Json::Null, |b| gb(b + RESERVE))),
            ("checkedAt", self.checked_at.map_or(Json::Null, Json::from)),
            // Without a list there is nothing to check with.
            ("list", self.whole.is_some().into()),
            ("problems", Json::List(problems.collect())),
        ])
    }

    /// The reply to `files.parts`.
    pub fn parts(&self) -> Json {
        let parts = self.kinds.iter().map(|p| {
            object([
                ("what", p.what.clone().into()),
                ("files", p.files.into()),
                ("gb", gb(p.bytes)),
                ("state", word(p.state).into()),
            ])
        });
        Json::List(parts.collect())
    }
}

fn word(state: State) -> &'static str {
    match state {
        State::Ok => "ok",
        State::Unchecked => "unchecked",
        State::Damaged => "damaged",
        State::Short => "short",
        State::Missing => "missing",
    }
}

/// Gigabytes with three digits after the point.
fn gb(bytes: u64) -> Json {
    ((bytes as f64 / 1e6).round() / 1e3).into()
}

/// The list on the phone; `None`: there is none.
pub(crate) fn list(places: &Places) -> Result<Option<Set>, Trouble> {
    match std::fs::read_to_string(places.list()) {
        Ok(text) => Set::read(&text).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Trouble::list(format!("{}: {e}", places.list().display()))),
    }
}

/// Looks at sizes, first and last bytes and our notes. Reads no file whole: a set of 200 files takes some
/// hundredths of a second.
pub fn look(places: &Places) -> Look {
    match list(places) {
        Ok(Some(set)) => with_list(places, &set),
        Ok(None) => without_list(places, None),
        Err(why) => without_list(places, Some(why)),
    }
}

fn with_list(places: &Places, set: &Set) -> Look {
    let notes = places.notes();
    let records = Records::open(&notes);
    let mut out = empty();
    out.whole = Some(set.bytes);
    out.copying = CopyLog::read(&notes, &set.id).open;
    let (mut oldest, mut worst, mut any) = (u64::MAX, State::Ok, false);
    for file in &set.files {
        let path = places.file(file);
        let mut bytes = 0;
        let mut brings = file.bytes;
        let mut what = file.what.clone();
        let state = match std::fs::metadata(&path) {
            Ok(meta) if meta.is_file() => {
                bytes = meta.len();
                any = true;
                match records.of(file, bytes, files::changed(&meta)) {
                    _ if bytes != file.bytes => State::Short,
                    Known::Bad { parts, .. } => {
                        let parts = parts.iter().map(|p| *p as usize);
                        brings = parts
                            .filter(|p| *p < file.parts.len())
                            .map(|p| file.span(p).1)
                            .sum();
                        State::Damaged
                    }
                    _ if !ends_fit(&path, file) => State::Damaged,
                    // The app is newer or older than the set.
                    _ if file.is_program() && needs::is_another_version(&path) => {
                        what = another_version();
                        State::Damaged
                    }
                    Known::Right(at) => {
                        oldest = oldest.min(at);
                        State::Ok
                    }
                    Known::Nothing => State::Unchecked,
                }
            }
            _ => match std::fs::metadata(places.coming(file)) {
                Ok(meta) => {
                    bytes = meta.len();
                    any = true;
                    State::Missing
                }
                Err(_) => State::Missing,
            },
        };
        let bytes = bytes.min(file.bytes);
        out.bytes += bytes;
        worst = worst.max(state);
        if state >= State::Damaged {
            out.problems.push(Problem {
                file: file.path.clone(),
                what,
                kind: state,
                bytes: brings,
            });
        }
        if !file.is_marker() {
            out.of += 1;
            out.have += usize::from(state < State::Short);
            add(&mut out.kinds, &file.what, file.bytes, state);
        }
    }
    if any && worst < State::Missing && !needs::graphics_are_here(places) {
        out.lacks(Home::LibraryCache, needs::GRAPHICS);
        worst = State::Missing;
    }
    out.phase = match worst {
        _ if !any => Phase::None,
        State::Ok => Phase::Ready,
        State::Unchecked => Phase::Unchecked,
        State::Damaged => Phase::Damaged,
        State::Short | State::Missing => Phase::Incomplete,
    };
    out.checked_at = (out.phase == Phase::Ready).then_some(oldest);
    // The largest first: that is what the player will wait for.
    out.problems.sort_by_key(|p| std::cmp::Reverse(p.bytes));
    out
}

/// Without a list only what the files say themselves counts: a pack is whole if its marker is beside it and
/// its own tables lie inside it. What is missing can be told only of what the game never starts without.
fn without_list(places: &Places, why: Option<Trouble>) -> Look {
    let mut out = empty();
    out.list = why;
    let home = places.home(Home::Bootpack);
    let mut packs: BTreeMap<String, (bool, bool)> = BTreeMap::new();
    walk(&home, "", 0, &mut |path| {
        if let Some(pack) = path.strip_suffix(".done").filter(|p| p.ends_with(".gpk")) {
            packs.entry(pack.to_owned()).or_default().1 = true;
        } else if path.ends_with(".gpk") {
            packs.entry(path.to_owned()).or_default().0 = true;
        }
    });
    if packs.is_empty() {
        return out;
    }
    for pack in needs::PACKS {
        packs.entry(pack.to_owned()).or_default();
    }
    for (pack, (here, marked)) in packs {
        let key = format!("{}/{pack}", Home::Bootpack.folder());
        let bytes = std::fs::metadata(home.join(&pack)).map_or(0, |m| m.len());
        let state = match here {
            false => State::Missing,
            true if !marked || !pack_is_whole(&home.join(&pack), bytes) => State::Short,
            true if marker_bytes(&home.join(format!("{pack}.done")))
                .is_some_and(|n| n != bytes) =>
            {
                State::Short
            }
            true => State::Unchecked,
        };
        out.add_loose(pack, words(&key), bytes, state);
    }
    let entries = std::fs::read_dir(places.home(Home::Game)).into_iter();
    let names: Vec<String> = entries
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    let small = |name: &String| name.to_ascii_lowercase();
    match names.iter().find(|name| small(name).ends_with(".exe")) {
        Some(name) => {
            let path = places.home(Home::Game).join(name);
            let bytes = std::fs::metadata(&path).map_or(0, |m| m.len());
            let (what, state) = match needs::is_another_version(&path) {
                true => (another_version(), State::Damaged),
                false => (words("game/"), State::Unchecked),
            };
            out.add_loose(name.clone(), what, bytes, state);
        }
        None => out.lacks(Home::Game, "game"),
    }
    for name in needs::BESIDE {
        if !names.iter().any(|n| small(n) == name) {
            out.lacks(Home::Game, name);
        }
    }
    if !needs::graphics_are_here(places) {
        out.lacks(Home::LibraryCache, needs::GRAPHICS);
    }
    out.phase = if out.problems.is_empty() {
        Phase::Unchecked
    } else {
        Phase::Incomplete
    };
    out
}

fn another_version() -> String {
    format!("{} (another version)", words("game/"))
}

fn empty() -> Look {
    Look {
        phase: Phase::None,
        have: 0,
        of: 0,
        bytes: 0,
        whole: None,
        checked_at: None,
        problems: Vec::new(),
        kinds: Vec::new(),
        copying: false,
        list: None,
    }
}

impl Look {
    /// Something the game does not start without is not there, and no list named it.
    fn lacks(&mut self, home: Home, name: &str) {
        let what = words(&format!("{}/{name}", home.folder()));
        self.add_loose(name.to_owned(), what, 0, State::Missing);
    }

    fn add_loose(&mut self, file: String, what: String, bytes: u64, state: State) {
        self.of += 1;
        self.have += usize::from(state < State::Short);
        self.bytes += bytes;
        add(&mut self.kinds, &what, bytes, state);
        if state >= State::Damaged {
            self.problems.push(Problem {
                file,
                what,
                kind: state,
                bytes: 0,
            });
        }
    }
}

fn add(parts: &mut Vec<Part>, what: &str, bytes: u64, state: State) {
    match parts.iter_mut().find(|p| p.what == what) {
        Some(part) => {
            part.files += 1;
            part.bytes += bytes;
            part.state = part.state.max(state);
        }
        None => parts.push(Part {
            what: what.to_owned(),
            files: 1,
            bytes,
            state,
        }),
    }
}

/// The bytes the list's `ends` is made of: the first and the last 4,096 (all of a shorter file, twice).
const END: u64 = 4096;

fn ends_fit(path: &Path, file: &SetFile) -> bool {
    if let Some(ends) = file.ends {
        return read_ends(path, file.bytes).is_some_and(|bytes| sha256(&bytes) == ends);
    }
    !file.path.ends_with(".gpk") || pack_is_whole(path, file.bytes)
}

fn read_ends(path: &Path, bytes: u64) -> Option<Vec<u8>> {
    let one = bytes.min(END);
    let mut out = vec![0; 2 * one as usize];
    let file = File::open(path).ok()?;
    let (first, last) = out.split_at_mut(one as usize);
    files::read_at(&file, first, 0).ok()?;
    files::read_at(&file, last, bytes - one).ok()?;
    Some(out)
}

/// Whether the pack's own tables, which lie at its end, are inside a file of `bytes`. The first 48 bytes:
/// `GPK2`, a version, and from byte 24 on where the three tables begin (crates/baremetal-hle, gpk.rs).
fn pack_is_whole(path: &Path, bytes: u64) -> bool {
    let mut head = [0; 48];
    let read = File::open(path).and_then(|f| files::read_at(&f, &mut head, 0));
    let table = |at: usize| u64::from_le_bytes(std::array::from_fn(|i| head[at + i]));
    read.is_ok() && head.starts_with(b"GPK2") && [24, 32, 40].iter().all(|&at| table(at) <= bytes)
}

/// The size of the pack that some markers name. The game does not use a pack of another size.
fn marker_bytes(marker: &Path) -> Option<u64> {
    let text = std::fs::read_to_string(marker).ok()?;
    Json::parse(&text).ok()?.get("pack")?.as_u64()
}

/// Calls `each` with the path of every file below `folder`, with `/`.
fn walk(folder: &Path, below: &str, depth: usize, each: &mut dyn FnMut(&str)) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = if below.is_empty() {
            name
        } else {
            format!("{below}/{name}")
        };
        match entry.file_type() {
            Ok(kind) if kind.is_dir() && depth < 8 => walk(&entry.path(), &path, depth + 1, each),
            Ok(kind) if kind.is_file() => each(&path),
            _ => {}
        }
    }
}
