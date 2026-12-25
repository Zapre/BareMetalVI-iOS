//! The game's files on the phone, without anything of iOS: are they here, are they right, and how they get
//! here.
//!
//! The game is a set of packed files made on a computer, with a list (`set.json`) that names every file,
//! its size and its hashes ([`set`]). Everything below is about making the app's `Documents` equal to it.
//!
//! - [`look`]: at every start, in some hundredths of a second: sizes, first and last bytes, and what the
//!   last check found. It never reads a file whole.
//! - [`check`]: every byte is read and compared, several parts at once.
//! - [`bring`]: brings in from a folder what is not right here, and compares while it copies. It is one
//!   function for the first copy, for going on after a stop and for repairing, because all three ask the
//!   same question: which parts are not right here?
//! - [`take`]: the same for a set that lies in `Documents` already (dropped there over the cable): it moves.
//!
//! What must never happen, and why it cannot:
//!
//! - *A half file that looks whole.* A file grows under another name ([`COMING`]) and gets its own only when
//!   every part of it was compared. A file that is repaired where it lies is noted as damaged before the
//!   first byte is written, and stays so until every part is right.
//! - *A finished part that has to be brought twice.* Every part is noted once the disk has it, so a copy goes
//!   on where it was even after the app was killed.
//! - *A full phone.* Nothing begins without room for all of it and [`RESERVE`] on top, and a copy stops while
//!   there is still [`FLOOR`] really empty, whatever iOS says it could clear.
//! - *A set that cannot run.* The app is made for one version of the game ([`VERSION`]), and the phone cannot
//!   make the graphics programs itself: both are asked before the first byte is copied.

mod bring;
mod files;
mod find;
mod look;
mod needs;
mod record;
mod set;
mod sha;
mod trouble;
mod work;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

pub use bring::{bring, take};
pub use find::{Found, dropped, find};
pub use look::{Look, Part, Phase, Problem, State, Wrong, look};
pub use needs::VERSION;
pub use set::{Home, LIST, Set, SetFile, words};
pub use sha::{Digest, Sha256, hex, sha256};
pub use trouble::{Kind, Trouble, size};
pub use work::{End, Progress, Tell, check};

/// The ending of a file that is still being brought in.
pub const COMING: &str = ".coming";
/// What has to stay free on the phone next to the game's files: the game itself writes about 3.5 GB of
/// caches (measured on the phone on 19 December 2026).
pub const RESERVE: u64 = 4_000_000_000;
/// A copy stops when less than this is really empty, whoever took the rest.
pub const FLOOR: u64 = 2_000_000_000;

/// The room on the phone, in bytes.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Room {
    /// Really empty, by the disk's word. `None`: it does not say.
    pub empty: Option<u64>,
    /// What there could be if iOS removed what it can get again. `None`: nobody asked.
    pub promised: Option<u64>,
}

impl Room {
    /// What a copy may begin on.
    pub fn most(self) -> Option<u64> {
        self.empty.max(self.promised)
    }

    /// What it goes by while it runs.
    pub fn least(self) -> Option<u64> {
        self.empty.or(self.promised)
    }

    /// Whether iOS says that clearly more could be made than there is.
    pub fn more_is_promised(self) -> bool {
        matches!((self.empty, self.promised), (Some(empty), Some(could)) if could > empty + FLOOR)
    }
}

/// Where everything lies, from the app's `Documents`.
#[derive(Clone, Debug)]
pub struct Places {
    documents: PathBuf,
    promised: Option<fn() -> Option<u64>>,
}

impl Places {
    pub fn new(documents: impl Into<PathBuf>) -> Places {
        Places {
            documents: documents.into(),
            promised: None,
        }
    }

    /// How the app asks iOS for the free room, which counts in what iOS could remove: on 19 December 2026 the
    /// disk said 22 GB where the phone's settings said 89. A copy may begin on that word. While it runs only
    /// what is really empty counts: in 56 starts of the game on 22 and 23 December nothing was ever removed
    /// for our files, down to 7.8 GB.
    pub fn free_by(mut self, ask: fn() -> Option<u64>) -> Places {
        self.promised = Some(ask);
        self
    }

    pub(crate) fn room(&self) -> Room {
        Room {
            empty: files::free(&self.documents),
            promised: self.promised.and_then(|ask| ask()),
        }
    }

    pub fn documents(&self) -> &Path {
        &self.documents
    }

    /// Where a file of the set belongs.
    pub fn file(&self, file: &SetFile) -> PathBuf {
        self.home(file.home).join(&file.path)
    }

    /// The same file while it is still being brought in.
    pub(crate) fn coming(&self, file: &SetFile) -> PathBuf {
        let mut path = self.file(file).into_os_string();
        path.push(COMING);
        path.into()
    }

    pub fn home(&self, home: Home) -> PathBuf {
        self.documents.join(home.folder())
    }

    pub fn list(&self) -> PathBuf {
        self.home(Home::Bootpack).join(LIST)
    }

    /// Our own notes: what was checked, how far a copy is.
    pub(crate) fn notes(&self) -> PathBuf {
        self.documents.join("release").join("setup")
    }
}
