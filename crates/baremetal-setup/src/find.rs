//! Where a set of the game's files lies: in a folder somebody chose, or dropped into the app's `Documents`.

use std::path::{Path, PathBuf};

use crate::Places;
use crate::set::{Home, LIST, Set, SetFile};
use crate::trouble::{Kind, Trouble};

/// A set that was found.
#[derive(Clone, Debug)]
pub struct Found {
    /// The folder that holds it: `set.json` is in it or in its `bootpack`.
    pub folder: PathBuf,
    /// Its name from the list, else the folder's.
    pub name: String,
    /// What the whole set weighs, and what of it is there by now.
    pub bytes: u64,
    pub here: u64,
    pub(crate) set: Set,
    /// The list's own text.
    pub(crate) text: String,
    /// The list itself, to tell a damaged file from a drive that is gone.
    pub(crate) list: PathBuf,
    /// Where each file of the list is, or should be.
    pub(crate) files: Vec<PathBuf>,
    whole: usize,
}

impl Found {
    /// Whether every file is there with its whole size. Files that come over a cable grow for a while.
    pub fn complete(&self) -> bool {
        self.whole == self.files.len()
    }

    /// How many files a player would count in it.
    pub fn counted(&self) -> usize {
        self.set.counted()
    }

    /// Whether another set than this one is on the phone: bringing this one in replaces it.
    pub fn replaces(&self, places: &Places) -> bool {
        crate::look::list(places).is_ok_and(|here| here.is_some_and(|here| here.id != self.set.id))
    }

    /// Reads the list in `folder` or its `bootpack`; `Ok(None)`: there is none.
    fn read(folder: &Path, already: Option<&Places>) -> Result<Option<Found>, Trouble> {
        // The set the app uses is no set that was found.
        let inner = already.is_none_or(|p| p.documents() != folder);
        let lists = [
            Some(folder.join(LIST)),
            inner.then(|| folder.join("bootpack").join(LIST)),
        ];
        let Some(list) = lists.into_iter().flatten().find(|l| l.is_file()) else {
            return Ok(None);
        };
        let text = std::fs::read_to_string(&list)
            .map_err(|e| Trouble::list(format!("{}: {e}", list.display())))?;
        let set = Set::read(&text)?;
        let size = |path: &Path| {
            std::fs::metadata(path)
                .ok()
                .filter(|m| m.is_file())
                .map(|m| m.len())
        };
        let (mut files, mut here, mut whole) = (Vec::new(), 0, 0);
        for file in &set.files {
            let places = candidates(folder, file, already);
            // The first that has its whole size, else the first that is there at all.
            let found = places.iter().find(|p| size(p) == Some(file.bytes));
            whole += usize::from(found.is_some());
            let found = found.or_else(|| places.iter().find(|p| size(p).is_some()));
            here += found.and_then(|p| size(p)).unwrap_or(0).min(file.bytes);
            files.push(found.unwrap_or(&places[0]).clone());
        }
        let last = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned());
        let name = Some(set.name.trim().to_owned()).filter(|n| !n.is_empty());
        let name = name.or_else(|| last(folder)).unwrap_or_default();
        let (folder, bytes) = (folder.to_owned(), set.bytes);
        Ok(Some(Found {
            folder,
            name,
            bytes,
            here,
            set,
            text,
            list,
            files,
            whole,
        }))
    }
}

/// Where `file` may lie in a set in `folder`: beside the list, in the folder for its kind, or in folders
/// beside the list. For a set in `Documents` also where it belongs, if it was moved there already.
fn candidates(folder: &Path, file: &SetFile, already: Option<&Places>) -> Vec<PathBuf> {
    let mut out = vec![
        folder.join(file.flat()),
        folder.join(file.home.folder()).join(&file.path),
    ];
    if file.home == Home::Bootpack {
        out.push(folder.join(&file.path));
    }
    out.extend(already.map(|p| p.file(file)));
    out
}

/// The set in `folder`, which a person chose. A drive's top folder will do as well: it is looked for up to
/// two folders deeper. Of several the complete one counts, then the newest.
pub fn find(folder: &Path) -> Result<Found, Trouble> {
    let (sets, why) = sets_below(folder, None, &|_| true);
    let Some(found) = best(sets) else {
        return Err(why.unwrap_or_else(|| nothing(folder)));
    };
    // Somebody who opened the set and chose `bootpack` in it: the rest of the set is out of reach.
    let part = |home: Home| {
        found
            .set
            .files
            .iter()
            .zip(&found.files)
            .filter(move |(f, _)| f.home == home)
    };
    let gone = |home: Home| part(home).count() > 0 && part(home).all(|(_, p)| !p.is_file());
    if found.list.parent() == Some(folder) && gone(Home::Game) && !gone(Home::Bootpack) {
        let text =
            "This is only part of the game set. Go back and choose the folder that contains it.";
        return Err(Trouble::new(
            Kind::NoSet,
            text,
            format!("{} has no game folder", folder.display()),
        ));
    }
    Ok(found)
}

/// The set somebody put into the app's `Documents` over the cable, complete or still on its way.
pub fn dropped(places: &Places) -> Option<Found> {
    // What the app itself has there.
    const OURS: [&str; 7] = [
        "bootpack",
        "game",
        "library-cache",
        "translations",
        "baremetal",
        "release",
        "native-translations",
    ];
    best(
        sets_below(places.documents(), Some(places), &|name| {
            !OURS.contains(&name)
        })
        .0,
    )
}

fn best(mut sets: Vec<Found>) -> Option<Found> {
    sets.sort_by(|a, b| {
        (a.complete(), &a.set.made, a.here).cmp(&(b.complete(), &b.set.made, b.here))
    });
    sets.pop()
}

/// All sets in `folder` and up to two folders deeper, and why a list that is there was not used.
fn sets_below(
    folder: &Path,
    already: Option<&Places>,
    wanted: &dyn Fn(&str) -> bool,
) -> (Vec<Found>, Option<Trouble>) {
    let (mut sets, mut why) = (Vec::new(), None);
    let mut open = vec![(folder.to_owned(), 0)];
    let mut looked = 0;
    while let Some((at, depth)) = open.pop() {
        looked += 1;
        match Found::read(&at, already) {
            Ok(Some(found)) => {
                sets.push(found);
                continue;
            }
            Ok(None) => {}
            Err(e) => why = Some(e),
        }
        if depth == 2 || looked > 400 {
            continue;
        }
        for entry in std::fs::read_dir(&at)
            .into_iter()
            .flatten()
            .flatten()
            .take(400)
        {
            let name = entry.file_name().to_string_lossy().into_owned();
            let system = name.starts_with(['.', '$']) || name == "System Volume Information";
            if !system && (depth > 0 || wanted(&name)) && entry.path().is_dir() {
                open.push((entry.path(), depth + 1));
            }
        }
    }
    (sets, why)
}

fn nothing(folder: &Path) -> Trouble {
    let packs = |at: &Path| {
        let mut entries = std::fs::read_dir(at).into_iter().flatten().flatten();
        entries.any(|e| e.path().extension().is_some_and(|e| e == "gpk"))
    };
    if packs(folder) || packs(&folder.join("bootpack")) {
        let text =
            "The file list (set.json) is missing. Create the game set on the computer again.";
        return Trouble::new(
            Kind::NoSet,
            text,
            format!("packs without a list in {}", folder.display()),
        );
    }
    Trouble::no_set(folder.display().to_string())
}
