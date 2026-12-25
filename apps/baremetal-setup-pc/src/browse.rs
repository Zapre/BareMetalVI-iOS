//! The folders of this computer, inside the program's own window: to name something the search did not find.

use std::path::{Path, PathBuf};

use crate::app::Around;
use crate::pieces::{Films, Game};
use crate::system::{self, drive_of};
use crate::{list, look, say};

/// More folders than anybody looks through. A path can also be typed.
pub const MOST: usize = 500;

/// What a folder is chosen for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum For {
    Game,
    Packs,
    /// Packs beside those that are chosen already.
    MorePacks,
    Films,
    Graphics,
    Set,
    /// Where the set goes.
    Place,
}

impl For {
    pub fn named(name: &str) -> Option<For> {
        Some(match name {
            "game" => For::Game,
            "packs" => For::Packs,
            "more-packs" => For::MorePacks,
            "films" => For::Films,
            "graphics" => For::Graphics,
            "set" => For::Set,
            "place" => For::Place,
            _ => return None,
        })
    }

    pub fn title(self) -> &'static str {
        match self {
            For::Game => "Folder with the game",
            For::Packs | For::MorePacks => "Folder with packs",
            For::Films => "Folder with the films",
            For::Graphics => "Folder with graphics programs",
            For::Set => "Folder with a game set",
            For::Place => "Folder for the game set",
        }
    }

    pub fn nothing_here(self) -> &'static str {
        match self {
            For::Game => "The game is not in this folder.",
            For::Packs | For::MorePacks => "There are no finished packs in this folder.",
            For::Films => "There is no film file in this folder.",
            For::Graphics => "There are no graphics programs in this folder.",
            For::Set => "There is no finished game set in this folder.",
            For::Place => "The set cannot go into this folder.",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Inner {
    pub path: PathBuf,
    pub name: String,
    /// Beside the name of a drive: how much room it has.
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Browse {
    pub of: For,
    /// `None`: the drives.
    pub at: Option<PathBuf>,
    pub inner: Vec<Inner>,
    /// There are more folders than are shown.
    pub more: bool,
    /// What lies in this very folder, as far as one look tells.
    pub here: Option<String>,
    /// The folder is being looked through.
    pub busy: bool,
    /// What came out of it, if it was not what was looked for.
    pub said: Option<String>,
    /// Which look into a folder this is. What an earlier one finds counts for nothing any more.
    pub turn: u64,
}

impl Browse {
    pub fn begin(of: For) -> Browse {
        Browse {
            of,
            at: None,
            inner: Vec::new(),
            more: false,
            here: None,
            busy: false,
            said: None,
            turn: 0,
        }
    }

    /// The same chooser, in another folder.
    pub fn into(self, at: Option<&Path>, around: &dyn Around) -> Browse {
        let drives = around.drives();
        let mut out = Browse::begin(self.of);
        let Some(at) = at else {
            let usual = system::home().into_iter().flat_map(|home| {
                ["Downloads", "Desktop", "Documents"].map(|name| Inner {
                    path: home.join(name),
                    name: name.to_owned(),
                    text: String::new(),
                })
            });
            out.inner = usual.filter(|i| i.path.is_dir()).collect();
            out.inner.extend(drives.iter().map(|d| Inner {
                path: d.root.clone(),
                name: format!("{} {}", d.name(), d.label).trim().to_owned(),
                text: format!("{} free", say::gb(d.free)),
            }));
            return out;
        };
        let entries: Vec<_> = std::fs::read_dir(at)
            .into_iter()
            .flatten()
            .flatten()
            .collect();
        let (mut files, mut folders) = (Vec::new(), Vec::new());
        for entry in &entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.path().is_dir() {
                let hidden = name.starts_with(['.', '$']) || name == "System Volume Information";
                if !hidden {
                    folders.push(name);
                }
            } else {
                files.push(name);
            }
        }
        folders.sort_by_key(|name| name.to_lowercase());
        out.more = folders.len() > MOST;
        folders.truncate(MOST);
        out.inner = folders
            .into_iter()
            .map(|name| Inner {
                path: at.join(&name),
                name,
                text: String::new(),
            })
            .collect();
        out.here = match self.of {
            For::Place => {
                let free = drive_of(&drives, at)
                    .map(|d| d.free)
                    .or_else(|| around.free(at));
                free.map(|free| format!("{} free here.", say::gb(free)))
            }
            _ => here(at, &files),
        };
        out.at = Some(at.to_owned());
        out
    }
}

/// What one look at the files of a folder tells.
fn here(at: &Path, files: &[String]) -> Option<String> {
    let has = |name: &str| files.iter().any(|f| f.eq_ignore_ascii_case(name));
    let packs = files.iter().filter(|f| f.ends_with(".gpk")).count() as u64;
    let mut films = files.iter().filter(|f| f.to_lowercase().ends_with(".bin"));
    if has(list::LIST) {
        Some("A game set is in this folder.".to_owned())
    } else if packs > 0 {
        Some(format!(
            "{} in this folder.",
            say::count(packs, "pack is", "packs are")
        ))
    } else if Game::at(at).is_some() {
        Some("The game is in this folder.".to_owned())
    } else if has("PREBUILT") || files.iter().any(|f| look::is_key(f)) {
        Some("Graphics programs are in this folder.".to_owned())
    } else {
        let film_file = films.find_map(|f| Films::read(&at.join(f)))?;
        let films = say::count(film_file.count.into(), "film", "films");
        Some(format!("A file with {films} is in this folder."))
    }
}
