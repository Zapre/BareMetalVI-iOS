//! The list that comes with the game's files: `set.json`, made on the computer by `tools/ios/make_set.py`.

use std::collections::HashSet;

use baremetal_json::Json;

use crate::sha::{Digest, from_hex, hex, sha256};
use crate::trouble::Trouble;

/// The newest form of the list this version reads.
const VERSION: u64 = 1;
/// How the list is called, in `Documents/bootpack` and in a set on a drive.
pub const LIST: &str = "set.json";
/// A longer list is none.
const LONGEST: usize = 32 << 20;

/// Where in the app's `Documents` a file belongs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Home {
    Bootpack,
    Game,
    LibraryCache,
    Translations,
}

impl Home {
    pub const ALL: [Home; 4] = [
        Home::Bootpack,
        Home::Game,
        Home::LibraryCache,
        Home::Translations,
    ];

    pub fn folder(self) -> &'static str {
        match self {
            Home::Bootpack => "bootpack",
            Home::Game => "game",
            Home::LibraryCache => "library-cache",
            Home::Translations => "translations",
        }
    }
}

/// One file of the game.
#[derive(Clone, Debug, PartialEq)]
pub struct SetFile {
    pub home: Home,
    /// Below its home, with `/`.
    pub path: String,
    pub bytes: u64,
    /// What it is, in a player's words.
    pub what: String,
    pub sha256: Digest,
    /// Bytes of a part (the last one may be shorter).
    pub part: u64,
    /// The hash of each part.
    pub parts: Vec<Digest>,
    /// The hash of the first and the last 4,096 bytes together, for the quick look.
    pub ends: Option<Digest>,
}

impl SetFile {
    /// Its place from `Documents`, which is also its name in our records.
    pub fn key(&self) -> String {
        format!("{}/{}", self.home.folder(), self.path)
    }

    /// The last piece of its path, as shown to the player.
    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }

    /// Its name in a set that is one folder without folders in it, as `make_set.py` makes them: a computer can
    /// only send files to an app over the cable, no folders.
    pub fn flat(&self) -> String {
        let folder = match self.home {
            Home::Bootpack => String::new(),
            home => format!("{}+", home.folder()),
        };
        folder + &self.path.replace('/', "+")
    }

    /// One of the small files that say a pack beside them is whole. Not counted when files are counted.
    pub fn is_marker(&self) -> bool {
        self.path.ends_with(".gpk.done")
    }

    /// The game itself.
    pub(crate) fn is_program(&self) -> bool {
        let ending = self.path.rsplit('.').next();
        self.home == Home::Game && ending.is_some_and(|e| e.eq_ignore_ascii_case("exe"))
    }

    /// Where part `index` begins and how long it is.
    pub fn span(&self, index: usize) -> (u64, u64) {
        let at = index as u64 * self.part;
        (at, self.part.min(self.bytes - at))
    }
}

/// A whole list.
#[derive(Clone, Debug, PartialEq)]
pub struct Set {
    pub name: String,
    pub made: String,
    /// Of all files together.
    pub bytes: u64,
    pub files: Vec<SetFile>,
    /// The hash of the list's own text: two sets with the same one are the same.
    pub id: Digest,
}

impl Set {
    /// Reads a list and checks that it fits together: a damaged list must not make right files look wrong.
    pub fn read(text: &str) -> Result<Set, Trouble> {
        if text.len() > LONGEST {
            return Err(Trouble::list("longer than any list"));
        }
        let json = Json::parse(text).map_err(|e| Trouble::list(format!("{LIST}: {e}")))?;
        match json.get("version").and_then(Json::as_u64) {
            Some(1..=VERSION) => {}
            Some(newer) => return Err(Trouble::newer(newer)),
            None => return Err(Trouble::list("no version in it")),
        }
        let word = |name| {
            json.get(name)
                .and_then(Json::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let mut files = Vec::new();
        let (mut seen, mut bytes, mut lines) = (HashSet::new(), 0u64, String::new());
        for entry in json
            .get("files")
            .and_then(Json::as_list)
            .unwrap_or_default()
        {
            let wrong = |why: &str| {
                let path = entry
                    .get("path")
                    .and_then(Json::as_str)
                    .unwrap_or("a file without a path");
                Trouble::list(format!("{path}: {why}"))
            };
            let file = read_file(entry).map_err(wrong)?;
            // The phone's disk tells large and small letters apart, a drive usually does not.
            if !seen.insert(file.key().to_lowercase()) {
                return Err(wrong("there twice"));
            }
            bytes = bytes
                .checked_add(file.bytes)
                .ok_or_else(|| wrong("too large"))?;
            lines.push_str(&line(&file));
            files.push(file);
        }
        if files.is_empty() {
            return Err(Trouble::list("no files in it"));
        }
        if json.get("bytes").and_then(Json::as_u64) != Some(bytes) {
            return Err(Trouble::list(format!(
                "its files have {bytes} bytes, it says otherwise"
            )));
        }
        let sum = json.get("sum").map(|sum| sum.as_str().and_then(from_hex));
        if sum.is_some_and(|sum| sum != Some(sha256(lines.as_bytes()))) {
            return Err(Trouble::list("its own sum does not fit"));
        }
        // Whatever says that a pack is whole comes after everything it speaks of.
        files.sort_by_key(SetFile::is_marker);
        Ok(Set {
            name: word("name"),
            made: word("made"),
            bytes,
            files,
            id: sha256(text.as_bytes()),
        })
    }

    /// The files a player would count: all but the markers.
    pub fn counted(&self) -> usize {
        self.files.iter().filter(|f| !f.is_marker()).count()
    }
}

/// What the list's own sum is made over: a line for each file, in the order of the list.
fn line(file: &SetFile) -> String {
    let one = file.parts.len() < 2;
    let parts: Vec<String> = if one {
        Vec::new()
    } else {
        file.parts.iter().map(|p| hex(p)).collect()
    };
    let mib = if one { 0 } else { file.part >> 20 };
    format!(
        "{} {} {} {mib} {}\n",
        file.key(),
        file.bytes,
        hex(&file.sha256),
        parts.join(",")
    )
}

fn read_file(entry: &Json) -> Result<SetFile, &'static str> {
    let path = entry
        .get("path")
        .and_then(Json::as_str)
        .ok_or("no path")?
        .to_owned();
    if !allowed(&path) {
        return Err("a path that is not allowed");
    }
    let home = match entry.get("in").map(Json::as_str) {
        None => Home::Bootpack,
        Some(name) => {
            let known = Home::ALL.into_iter().find(|h| Some(h.folder()) == name);
            known.ok_or("a folder that is not known")?
        }
    };
    let bytes = entry.get("bytes").and_then(Json::as_u64).ok_or("no size")?;
    let digest = |json: &Json| json.as_str().and_then(from_hex);
    let sha = entry.get("sha256").and_then(digest).ok_or("no hash")?;
    let ends = entry
        .get("ends")
        .map(|e| digest(e).ok_or("a hash that is none"))
        .transpose()?;
    let (part, parts) = match entry.get("parts") {
        None => (bytes.max(1), vec![sha]),
        Some(parts) => {
            let mib = parts
                .get("mib")
                .and_then(Json::as_u64)
                .filter(|m| (1..=1024).contains(m));
            let part = mib.ok_or("parts of no size")? << 20;
            let list = parts
                .get("sha256")
                .and_then(Json::as_list)
                .ok_or("parts without hashes")?;
            let list: Option<Vec<Digest>> = list.iter().map(digest).collect();
            let list = list.ok_or("a part's hash that is none")?;
            if list.len() as u64 != bytes.div_ceil(part).max(1) {
                return Err("not as many parts as its size needs");
            }
            if list.len() == 1 && list[0] != sha {
                return Err("two different hashes for one part");
            }
            (part, list)
        }
    };
    let mut file = SetFile {
        home,
        path,
        bytes,
        what: String::new(),
        sha256: sha,
        part,
        parts,
        ends,
    };
    file.what = match entry
        .get("what")
        .and_then(Json::as_str)
        .filter(|w| !w.trim().is_empty())
    {
        Some(what) => what.to_owned(),
        None => words(&file.key()),
    };
    Ok(file)
}

/// Whether a path from a list may be used: below its folder, plain, and none of the names we use ourselves.
fn allowed(path: &str) -> bool {
    let plain = |piece: &str| {
        !piece.is_empty()
            && piece != "."
            && piece != ".."
            && !piece.ends_with(['.', ' '])
            && !piece.contains(|c: char| {
                c.is_control() || matches!(c, '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            })
    };
    let own = path == LIST || path.ends_with(crate::COMING);
    path.len() <= 512 && path.split('/').all(plain) && !own
}

/// What the file `key` (its place from `Documents`) is, in a player's words.
pub fn words(key: &str) -> String {
    let table = Json::parse(include_str!("words.json")).unwrap_or_default();
    let rows = table
        .get("words")
        .and_then(Json::as_list)
        .unwrap_or_default();
    let found = rows
        .iter()
        .filter_map(Json::as_list)
        .find_map(|row| match row {
            [Json::Text(start), Json::Text(what)] => {
                key.starts_with(start.as_str()).then(|| what.clone())
            }
            _ => None,
        });
    found.unwrap_or_else(|| "Other files".to_owned())
}
