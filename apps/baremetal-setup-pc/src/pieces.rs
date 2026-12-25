//! What a set is made from: the finished packs, the game's own program, the films, the graphics programs. Each
//! is looked at before the first byte is copied, by the same rules as in `tools/ios/make_set.py`: a set is made
//! whole or not at all, and the person hears everything that is missing at once.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use baremetal_json::Json;
use baremetal_setup::{Home, SetFile, size};

use crate::files;
use crate::notes::Key;

/// What belongs to a pack: the pack, the note that it is whole, and what is laid over it.
const ENDINGS: [&str; 7] = [
    ".gpk",
    ".gpk.done",
    ".gpk.add",
    ".gpk.more",
    ".gpk.extra",
    ".gpk.views",
    ".gpk.views.done",
];
pub const FILMS: &str = "films/films.bin";
/// An empty file that tells the app that the packs have no films of their own any more.
const ALONE: &str = "films/films.alone";
/// What the packed graphics programs consist of (`tools/ios/pack_graphics.py`). The first two have to be there.
const GRAPHICS: [&str; 5] = [
    "PREBUILT",
    "entries.bmc",
    "compile-once/created-pipelines.bin",
    "compile-once/created-shaders.bin",
    "compile-once/limits",
];
/// The version of the game the app was made for: when its program was built and how much memory it takes, as the
/// program's own header says.
const BUILT: u32 = 0x6AF7_83D4;
const IMAGE: u32 = 0x0B06_D000;
const CONFIG: &str = "MicrosoftGame.Config";
/// What the game's program needs beside it. The list is explained in `tools/ios/make_set.py`.
const LOOSE: [&str; 17] = [
    CONFIG,
    "Bink2Scarlett.dll",
    "XCurl.dll",
    "XboxBvhBuilder.dll",
    "amd_fidelityfx_loader_xbox.dll",
    "amd_fidelityfx_upscaler_xbox.dll",
    "concrt140.dll",
    "libHttpClient.GDK.dll",
    "msvcp140.dll",
    "msvcp140_1.dll",
    "msvcp140_2.dll",
    "msvcp140_atomic_wait.dll",
    "msvcp140_codecvt_ids.dll",
    "vccorlib140.dll",
    "vcomp140.dll",
    "vcruntime140.dll",
    "vcruntime140_1.dll",
];
/// A pack whose streams lie in blocks larger than this is of the older form: every small request of the game
/// unpacks a whole block, about fourteen times the work of the newer packs (measured on 23 December 2026).
const SLOW_BLOCK: u32 = 1 << 20;
/// Folders in folders: the packs lie four deep, a folder chosen by hand may hold anything.
const DEEPEST: usize = 6;

/// One file of the set: where it belongs in the app, and where it is now.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub home: Home,
    pub path: String,
    /// `None`: an empty file that is nowhere yet.
    pub source: Option<PathBuf>,
    pub bytes: u64,
    pub changed: u64,
    /// What a finished set says of it, if it comes from one.
    pub row: Option<SetFile>,
}

impl Entry {
    fn new(home: Home, path: &str, source: &Path, meta: &std::fs::Metadata) -> Entry {
        Entry {
            home,
            path: path.to_owned(),
            source: Some(source.to_owned()),
            bytes: meta.len(),
            changed: files::changed(meta),
            row: None,
        }
    }

    /// Its place in the app.
    pub fn key(&self) -> String {
        format!("{}/{}", self.home.folder(), self.path)
    }

    pub fn note(&self) -> Key {
        Key {
            key: self.key(),
            bytes: self.bytes,
            changed: self.changed,
        }
    }

    /// Its name in the set, which is one folder without folders in it.
    pub fn flat(&self) -> String {
        let key = self.key();
        let path = key.strip_prefix("bootpack/").unwrap_or(&key);
        path.replace('/', "+")
    }
}

/// The folders and files the person agreed to.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pieces {
    pub game: Option<PathBuf>,
    pub packs: Vec<PathBuf>,
    pub films: Option<PathBuf>,
    pub graphics: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Of {
    Game,
    Packs,
    Films,
    Graphics,
}

/// Something that has to be put right first.
#[derive(Clone, Debug, PartialEq)]
pub struct Wrong {
    pub of: Of,
    pub text: String,
}

/// All of it together.
#[derive(Clone, Debug, Default)]
pub struct Collected {
    /// In the order of the list: whatever says that a pack is whole comes last.
    pub entries: Vec<Entry>,
    pub wrong: Vec<Wrong>,
    /// Archives of the game, and how many of them have a pack.
    pub archives: usize,
    pub packed: usize,
    pub packs_bytes: u64,
    /// The packs are of the older, slow form.
    pub slow: bool,
    pub films: Option<Films>,
    pub graphics: Option<usize>,
}

impl Collected {
    pub fn bytes(&self) -> u64 {
        self.entries.iter().map(|e| e.bytes).sum()
    }

    pub fn is_whole(&self) -> bool {
        self.wrong.is_empty() && !self.entries.is_empty()
    }

    fn say(&mut self, of: Of, text: impl Into<String>) {
        self.wrong.push(Wrong {
            of,
            text: text.into(),
        });
    }
}

// ---- Folders

/// Every file below `folder` as (path with `/`, whole path, what the system says of it), in the order of their names.
pub fn below(folder: &Path) -> Vec<(String, PathBuf, std::fs::Metadata)> {
    fn walk(
        at: &Path,
        before: &str,
        deep: usize,
        out: &mut Vec<(String, PathBuf, std::fs::Metadata)>,
    ) {
        let Ok(found) = std::fs::read_dir(at) else {
            return;
        };
        for entry in found.flatten() {
            let (Ok(kind), name) = (entry.file_type(), entry.file_name()) else {
                continue;
            };
            let path = format!("{before}{}", name.to_string_lossy());
            if kind.is_dir() {
                if deep < DEEPEST {
                    walk(&entry.path(), &format!("{path}/"), deep + 1, out);
                }
            } else if let Ok(meta) = std::fs::metadata(entry.path())
                && meta.is_file()
            {
                out.push((path, entry.path(), meta));
            }
        }
    }
    let mut out = Vec::new();
    walk(folder, "", 0, &mut out);
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// The files directly in `folder`.
fn files_in(folder: &Path) -> Vec<(String, PathBuf, std::fs::Metadata)> {
    let found = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let mut out: Vec<_> = found
        .filter_map(|e| {
            let meta = std::fs::metadata(e.path()).ok().filter(|m| m.is_file())?;
            let name = e.file_name().to_string_lossy().into_owned();
            Some((name, e.path(), meta))
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

// ---- The game

/// A copy of the game.
#[derive(Clone, Debug, PartialEq)]
pub struct Game {
    /// The folder with the program.
    pub folder: PathBuf,
    pub program: String,
    /// Why it is not the one the app was made for.
    pub wrong: Option<String>,
    /// What is missing beside the program.
    pub missing: Vec<String>,
}

impl Game {
    /// The game in `folder` or one directly below it.
    pub fn find(folder: &Path) -> Option<Game> {
        let mut places = vec![folder.to_owned()];
        let inner = std::fs::read_dir(folder).ok()?.flatten();
        let mut inner: Vec<PathBuf> = inner.map(|e| e.path()).filter(|p| p.is_dir()).collect();
        inner.sort();
        places.append(&mut inner);
        places.iter().find_map(|place| Game::at(place))
    }

    /// The game in exactly this folder: a program with archives beside it.
    pub fn at(folder: &Path) -> Option<Game> {
        let found = std::fs::read_dir(folder).ok()?.flatten();
        let names = found.map(|e| e.file_name().to_string_lossy().into_owned());
        let (mut programs, mut archives) = (Vec::new(), false);
        for name in names {
            let small = name.to_lowercase();
            archives |= small.ends_with(".rpf");
            if small.ends_with(".exe") {
                programs.push(name);
            }
        }
        if !archives || programs.is_empty() {
            return None;
        }
        programs.sort();
        let game = programs
            .iter()
            .position(|n| n.to_lowercase().starts_with("game"));
        let program = programs.swap_remove(game.unwrap_or(0));
        let missing = LOOSE.iter().filter(|n| !folder.join(n).is_file());
        Some(Game {
            wrong: version_problem(folder, &program),
            missing: missing.map(|n| (*n).to_owned()).collect(),
            folder: folder.to_owned(),
            program,
        })
    }

    pub fn is_right(&self) -> bool {
        self.wrong.is_none() && self.missing.is_empty()
    }

    /// The paths of its archives, with `/`.
    pub fn archives(&self) -> Vec<String> {
        let all = below(&self.folder).into_iter().map(|(path, ..)| path);
        all.filter(|p| {
            let small = p.to_lowercase();
            small.ends_with(".rpf") || small.ends_with(".ttpf")
        })
        .collect()
    }
}

/// Why the game in `folder` is not the one the app was made for; `None` if it is.
fn version_problem(folder: &Path, program: &str) -> Option<String> {
    let mut head = Vec::new();
    if let Ok(file) = File::open(folder.join(program)) {
        _ = file.take(4096).read_to_end(&mut head);
    }
    let number = |at: usize| {
        let four = head.get(at..at.checked_add(4)?)?;
        Some(u32::from_le_bytes(four.try_into().ok()?))
    };
    let at = number(60).unwrap_or(0) as usize;
    let is_program = head.starts_with(b"MZ") && number(at) == Some(u32::from_le_bytes(*b"PE\0\0"));
    if is_program && (number(at + 8), number(at + 80)) == (Some(BUILT), Some(IMAGE)) {
        return None;
    }
    let needs = baremetal_setup::VERSION;
    match named_version(folder).filter(|named| named != needs) {
        Some(named) => Some(format!(
            "This is version {named} of the game. The app needs version {needs}, no other one works."
        )),
        None => Some(format!(
            "{program} is not the program of version {needs} of the game, or it was changed. The app needs that one."
        )),
    }
}

/// The version the game's own description names.
fn named_version(folder: &Path) -> Option<String> {
    let mut text = Vec::new();
    let file = File::open(folder.join(CONFIG)).ok()?;
    file.take(1 << 20).read_to_end(&mut text).ok()?;
    let text = String::from_utf8_lossy(&text);
    let identity = text.split("<Identity").nth(1)?.split('>').next()?;
    let version = identity.split(" Version=\"").nth(1)?.split('"').next()?;
    let plain = !version.is_empty() && version.chars().all(|c| c.is_ascii_digit() || c == '.');
    plain.then(|| version.to_owned())
}

// ---- The packs

/// One pack, as it lies in a folder.
#[derive(Clone, Debug, PartialEq)]
pub struct Pack {
    /// The archive it stands for.
    pub archive: String,
    pub bytes: u64,
    /// When its note was written.
    pub finished: u64,
    /// Why it cannot go into a set.
    pub wrong: Option<String>,
    /// How many films were taken out of it.
    films: u64,
    slow: bool,
}

/// A folder with packs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Packs {
    pub folder: PathBuf,
    pub packs: Vec<Pack>,
    /// All its files that belong into a set.
    pub entries: Vec<Entry>,
    /// Notes that are here without the pack they speak of.
    orphans: Vec<String>,
}

impl Packs {
    /// Reads the packs below `folder`; the archives' paths begin here.
    pub fn read(folder: &Path) -> Packs {
        let mut out = Packs {
            folder: folder.to_owned(),
            ..Packs::default()
        };
        // The game has no other folders with archives in them. Whatever else lies beside the packs stays out.
        let all = ["", "data/", "films/", "pack/"].map(|inner| match inner {
            "" => files_in(folder),
            _ => below(&folder.join(inner))
                .into_iter()
                .map(|(path, whole, meta)| (format!("{inner}{path}"), whole, meta))
                .collect(),
        });
        for (path, whole, meta) in all.into_iter().flatten() {
            let wanted =
                ENDINGS.iter().any(|e| path.ends_with(e)) || path == FILMS || path == ALONE;
            if wanted {
                out.entries
                    .push(Entry::new(Home::Bootpack, &path, &whole, &meta));
            }
        }
        let marks: BTreeMap<&str, &Entry> = out
            .entries
            .iter()
            .filter_map(|e| Some((e.path.strip_suffix(".done")?, e)))
            .filter(|(pack, _)| pack.ends_with(".gpk"))
            .collect();
        let mut packs = Vec::new();
        for entry in &out.entries {
            let Some(archive) = entry.path.strip_suffix(".gpk") else {
                continue;
            };
            packs.push(read_pack(
                archive,
                entry,
                marks.get(entry.path.as_str()).copied(),
            ));
        }
        let there = |pack: &str| out.entries.iter().any(|e| e.path == pack);
        let orphans = marks.keys().filter(|pack| !there(pack));
        let orphans = orphans.map(|p| (*p).to_owned()).collect();
        out.packs = packs;
        out.orphans = orphans;
        out
    }

    pub fn bytes(&self) -> u64 {
        self.entries.iter().map(|e| e.bytes).sum()
    }

    /// The latest note.
    pub fn finished(&self) -> u64 {
        self.packs.iter().map(|p| p.finished).max().unwrap_or(0)
    }

    pub fn is_slow(&self) -> bool {
        let layered = |archive: &str| {
            let over = [".gpk.add", ".gpk.more", ".gpk.extra"].map(|e| format!("{archive}{e}"));
            self.entries.iter().any(|e| over.contains(&e.path))
        };
        self.packs.iter().any(|p| p.slow && !layered(&p.archive))
    }
}

/// What a pack's note says; older ones say nothing.
fn note_of(marker: &Entry) -> Json {
    let read = || -> Option<Json> {
        let mut text = String::new();
        let file = File::open(marker.source.as_ref()?).ok()?;
        file.take(1 << 20).read_to_string(&mut text).ok()?;
        Json::parse(&text).ok()
    };
    read().unwrap_or_default()
}

fn read_pack(archive: &str, entry: &Entry, marker: Option<&Entry>) -> Pack {
    let note = marker.map(note_of).unwrap_or_default();
    let number = |name: &str| note.get(name).and_then(Json::as_u64);
    let mut pack = Pack {
        archive: archive.to_owned(),
        bytes: entry.bytes,
        finished: marker.map_or(0, |m| m.changed),
        wrong: None,
        films: number("n film").unwrap_or(0),
        slow: false,
    };
    let name = &entry.path;
    if marker.is_none() {
        pack.wrong = Some(format!(
            "{name} is not finished. Wait until the packing has ended."
        ));
        return pack;
    }
    if let Some(said) = number("pack").filter(|said| *said != entry.bytes) {
        pack.wrong = Some(format!(
            "{name} has {} bytes and its note says {said}. One of the two is old.",
            entry.bytes
        ));
        return pack;
    }
    if let (Some(kept), Some(original)) = (number("kept"), number("original"))
        && kept < original
    {
        pack.wrong = Some(format!(
            "{name} holds only a part of its archive, {} of {}. Make the whole pack.",
            size(kept),
            size(original)
        ));
        return pack;
    }
    match read_head(entry) {
        Some(largest) => pack.slow = largest > SLOW_BLOCK,
        None => {
            pack.wrong = Some(format!(
                "{name} is damaged or was cut short. Make this pack again."
            ));
        }
    }
    pack
}

/// Looks at a pack's head and gives the size of its largest block; `None`: this is no whole pack.
fn read_head(entry: &Entry) -> Option<u32> {
    let file = File::open(entry.source.as_ref()?).ok()?;
    let mut head = [0; 48];
    files::read_at(&file, &mut head, 0).ok()?;
    let long = |at: usize| u64::from_le_bytes(*head[at..].first_chunk().expect("inside the head"));
    let tables = [long(24), long(32), long(40)];
    if !head.starts_with(b"GPK2") || tables.iter().any(|at| *at > entry.bytes) {
        return None;
    }
    // A row for each block: its place, its size here, its size unpacked.
    let blocks = u32::from_le_bytes(*head[20..].first_chunk().expect("inside the head"));
    let room = (entry.bytes - tables[1]) / 16;
    let mut rows = vec![0; 16 * u64::from(blocks.min(1 << 16)).min(room) as usize];
    files::read_at(&file, &mut rows, tables[1]).ok()?;
    let unpacked = rows.as_chunks::<16>().0.iter();
    let unpacked =
        unpacked.map(|row| u32::from_le_bytes(*row[12..].first_chunk().expect("the last four")));
    Some(unpacked.max().unwrap_or(0))
}

/// The folder the packs' paths begin in, if `packs` lie directly in `folder`: the pack of a story mission lies in
/// `pack/story000` below it, that of a texture in `data/ttdb/<kind>` or in `pack/story000/data/ttdb/<kind>`.
pub fn packs_begin_at(folder: &Path, packs: &[String]) -> PathBuf {
    let is = |at: &Path, name: &str| at.file_name().is_some_and(|n| n.eq_ignore_ascii_case(name));
    let up = |at: &Path, by: usize| at.ancestors().nth(by).map(Path::to_owned);
    let ttdb = |at: &Path| is(at, "ttdb") && at.parent().is_some_and(|d| is(d, "data"));
    let data = (0..2).find(|by| folder.ancestors().nth(*by).is_some_and(ttdb));
    let at = data.and_then(|by| up(folder, by + 2));
    // A folder that is only called `pack` by chance has packs in it whose names have nothing to do with it.
    let name = folder
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase());
    let named = name.is_some_and(|n| packs.iter().any(|p| p.to_lowercase().starts_with(&n)));
    let at = at.or_else(|| named.then(|| folder.to_owned()));
    match at {
        Some(at) if at.parent().is_some_and(|p| is(p, "pack")) => up(&at, 2).unwrap_or(at),
        Some(at) => at,
        None => folder.to_owned(),
    }
}

// ---- The films

/// A file with the converted films.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Films {
    pub count: u32,
    pub version: u32,
    pub bytes: u64,
    pub changed: u64,
}

impl Films {
    /// What the head of the file says; `None`: it is none, or not whole.
    pub fn read(path: &Path) -> Option<Films> {
        let file = File::open(path).ok()?;
        let meta = file.metadata().ok()?;
        let mut head = [0; 40];
        files::read_at(&file, &mut head, 0).ok()?;
        if !head.starts_with(b"BMFILMS1") {
            return None;
        }
        let word = |at: usize| u32::from_le_bytes(*head[at..].first_chunk().expect("in the head"));
        let long = |at: usize| u64::from_le_bytes(*head[at..].first_chunk().expect("in the head"));
        // The table of the films is the last thing in the file.
        let whole = long(16).checked_add(long(24)) == Some(meta.len());
        whole.then(|| Films {
            version: word(8),
            count: word(12),
            bytes: meta.len(),
            changed: files::changed(&meta),
        })
    }
}

// ---- The graphics programs

/// The packed graphics programs in `folder`: (path, entry) for each file, and how many programs there are.
fn graphics(folder: &Path) -> Option<(Vec<Entry>, usize)> {
    let mut entries = Vec::new();
    for name in GRAPHICS {
        let path = folder.join("library-cache").join(name);
        if let Ok(meta) = std::fs::metadata(&path)
            && meta.is_file()
        {
            entries.push(Entry::new(Home::LibraryCache, name, &path, &meta));
        }
    }
    let has = |name: &str| entries.iter().any(|e: &Entry| e.path == name);
    if !has(GRAPHICS[0]) || !has(GRAPHICS[1]) {
        return None;
    }
    let count = count_of_programs(&folder.join("library-cache").join(GRAPHICS[1]))?;
    for (path, whole, meta) in below(&folder.join("translations")) {
        let Some((translator, "entries.bmc")) = path.split_once('/') else {
            continue;
        };
        if is_translator(translator) {
            entries.push(Entry::new(Home::Translations, &path, &whole, &meta));
        }
    }
    Some((entries, count))
}

/// The shaders' first form lies in a folder with the name of the translator that made them.
pub fn is_translator(name: &str) -> bool {
    let known = |c: char| c.is_ascii_digit() || ('a'..='f').contains(&c);
    name.len() == 16 && name.chars().all(known)
}

/// How many graphics programs the packed file has; `None`: it is none.
pub fn count_of_programs(path: &Path) -> Option<usize> {
    let file = File::open(path).ok()?;
    let mut head = [0; 16];
    files::read_at(&file, &mut head, 0).ok()?;
    let count = u32::from_le_bytes(*head[8..].first_chunk().expect("inside the head"));
    (head.starts_with(b"BMCACHE1") && count > 0).then_some(count as usize)
}

/// The folder with the packed graphics programs, if `folder` is it or its `library-cache`.
pub fn graphics_in(folder: &Path) -> Option<PathBuf> {
    let inner = folder.file_name().is_some_and(|n| n == "library-cache");
    let up = inner.then(|| folder.parent()).flatten();
    [Some(folder), up]
        .into_iter()
        .flatten()
        .find(|f| graphics(f).is_some())
        .map(Path::to_owned)
}

// ---- All of it

/// Everything that belongs into the set, and everything that is wrong with it.
pub fn collect(pieces: &Pieces) -> Collected {
    let mut out = Collected::default();
    let mut entries: BTreeMap<String, Entry> = BTreeMap::new();
    let mut add = |out: &mut Collected, of: Of, entry: Entry| {
        if entry.path.contains('+') {
            let text = format!("{} cannot be used, it has a + in its name.", entry.path);
            out.say(of, text);
        }
        let twin = entries.get(&entry.key());
        match twin {
            None => _ = entries.insert(entry.key(), entry),
            // A file that is in two folders and the same in both is no trouble.
            Some(twin) if (twin.bytes, twin.changed) == (entry.bytes, entry.changed) => {}
            Some(twin) => {
                let name = |e: &Entry| e.source.as_ref().map(|p| p.display().to_string());
                let (one, two) = (name(twin), name(&entry));
                out.say(
                    of,
                    format!(
                        "{} is there twice: {} and {}. Leave one of the folders out.",
                        entry.path,
                        one.unwrap_or_default(),
                        two.unwrap_or_default()
                    ),
                );
            }
        }
    };

    let folders: Vec<Packs> = pieces.packs.iter().map(|f| Packs::read(f)).collect();
    let (mut cut, mut films, mut alone) = (0, false, false);
    let (mut packed, mut finished) = (Vec::new(), Vec::new());
    for folder in &folders {
        out.slow |= folder.is_slow();
        for pack in &folder.packs {
            packed.push(pack.archive.clone());
            match &pack.wrong {
                Some(why) => out.say(Of::Packs, why.clone()),
                None => {
                    cut += pack.films;
                    finished.push(pack.archive.clone());
                }
            }
        }
        for pack in &folder.orphans {
            // Its pack may lie in one of the other folders, with a note of its own.
            if !folders
                .iter()
                .any(|f| f.entries.iter().any(|e| e.path == *pack))
            {
                out.say(Of::Packs, format!("{pack} is missing."));
            }
        }
        for entry in &folder.entries {
            films |= entry.path == FILMS;
            alone |= entry.path == ALONE;
            out.packs_bytes += entry.bytes;
            add(&mut out, Of::Packs, entry.clone());
        }
    }
    packed.sort();
    packed.dedup();
    if packed.is_empty() {
        out.say(Of::Packs, "There are no finished packs (*.gpk) here.");
    }

    if let Some(path) = &pieces.films {
        match (Films::read(path), std::fs::metadata(path)) {
            (Some(read), Ok(meta)) if !films => {
                out.films = Some(read);
                films = true;
                add(
                    &mut out,
                    Of::Films,
                    Entry::new(Home::Bootpack, FILMS, path, &meta),
                );
            }
            (Some(_), _) => {}
            _ => out.say(
                Of::Films,
                "This is not a whole film file. Choose another folder.",
            ),
        }
    }
    if cut > 0 && !films {
        out.say(
            Of::Films,
            "The file with the films is missing. Choose its folder.".to_owned(),
        );
    }
    if cut > 0 && !alone {
        let entry = Entry {
            home: Home::Bootpack,
            path: ALONE.to_owned(),
            source: None,
            bytes: 0,
            changed: 0,
            row: None,
        };
        add(&mut out, Of::Films, entry);
    }

    match pieces.game.as_deref().map(|f| (f, Game::find(f))) {
        None => out.say(
            Of::Game,
            "The folder with your copy of the game is missing.",
        ),
        Some((_, None)) => out.say(
            Of::Game,
            "This is not the game: there is no program (.exe) with archives (.rpf) beside it.",
        ),
        Some((_, Some(game))) => {
            if let Some(why) = &game.wrong {
                out.say(Of::Game, why.clone());
            }
            if !game.missing.is_empty() {
                let one = if game.missing.len() == 1 { "is" } else { "are" };
                let names = crate::say::list(&game.missing);
                out.say(Of::Game, format!(
                        "{names} {one} missing in this folder. Choose the folder with the whole game."
                    ));
            }
            let loose = LOOSE
                .iter()
                .filter(|n| !game.missing.iter().any(|m| m == *n));
            for name in loose.copied().chain([game.program.as_str()]) {
                let path = game.folder.join(name);
                if let Ok(meta) = std::fs::metadata(&path) {
                    add(
                        &mut out,
                        Of::Game,
                        Entry::new(Home::Game, name, &path, &meta),
                    );
                }
            }
            let archives = game.archives();
            let without: Vec<&String> = archives
                .iter()
                .filter(|a| packed.binary_search(a).is_err())
                .collect();
            out.archives = archives.len();
            out.packed = archives.iter().filter(|a| finished.contains(a)).count();
            if !without.is_empty() && !packed.is_empty() {
                let first: Vec<&str> = without.iter().take(3).map(|a| a.as_str()).collect();
                let more = if without.len() > 3 { " and others" } else { "" };
                out.say(
                    Of::Packs,
                    format!(
                        "{} of {} archives of the game have no pack yet: {}{more}.",
                        without.len(),
                        archives.len(),
                        first.join(", ")
                    ),
                );
            }
        }
    }

    if let Some(folder) = &pieces.graphics {
        match graphics(folder) {
            Some((found, count)) => {
                out.graphics = Some(count);
                for entry in found {
                    add(&mut out, Of::Graphics, entry);
                }
            }
            None => out.say(
                Of::Graphics,
                "There are no graphics programs in this folder.",
            ),
        }
    }

    if out.archives == 0 {
        out.packed = finished.len();
    }
    out.entries = entries.into_values().collect();
    let home = |h: Home| Home::ALL.iter().position(|x| *x == h);
    out.entries.sort_by(|a, b| {
        let order = |e: &Entry| (e.path.ends_with(".gpk.done"), home(e.home));
        order(a).cmp(&order(b)).then_with(|| a.path.cmp(&b.path))
    });
    out
}

/// What a finished set in `folder` consists of, taken from its own list. `None`: there is no set, or not all of it.
pub fn from_set(folder: &Path) -> Option<(Vec<Entry>, String)> {
    let (set, text) = crate::list::read(folder)?;
    let mut entries = Vec::new();
    for file in &set.files {
        let path = place_in_set(folder, file)?;
        let meta = std::fs::metadata(&path).ok()?;
        let mut entry = Entry::new(file.home, &file.path, &path, &meta);
        entry.row = Some(file.clone());
        entries.push(entry);
    }
    Some((entries, text))
}

/// Where a file of a set lies: flat, or in the folder for its kind. Only with its whole size.
fn place_in_set(folder: &Path, file: &SetFile) -> Option<PathBuf> {
    let places = [
        folder.join(file.flat()),
        folder.join(file.home.folder()).join(&file.path),
    ];
    places
        .into_iter()
        .find(|p| files::size(p) == Some(file.bytes))
}
