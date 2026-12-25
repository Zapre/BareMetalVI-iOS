//! What can go wrong, as a sentence for the player and a line for the log.

use std::fmt;
use std::io;

/// Which kind of trouble it is, for whoever decides what to offer next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// There is no set of the game where one was looked for.
    NoSet,
    /// The list of the files cannot be used.
    List,
    /// There is no list on the phone, so nothing can be compared.
    NoList,
    /// The set is of no use here: another version of the game, or no graphics programs. Nothing was copied.
    Unfit,
    /// The drive or the folder went away.
    Gone,
    /// Not enough room on the phone.
    Full,
    /// Files on the drive are missing or damaged; everything else was brought in.
    Source,
    /// The phone's own storage refused.
    Phone,
}

/// Why something did not work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trouble {
    pub kind: Kind,
    /// One or two plain sentences, shown as they are.
    pub text: String,
    /// For the log.
    pub detail: String,
}

impl fmt::Display for Trouble {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({:?}: {})", self.text, self.kind, self.detail)
    }
}

impl std::error::Error for Trouble {}

/// Bytes as a player reads them: 12.4 GB, 340 MB.
pub fn size(bytes: u64) -> String {
    match bytes as f64 {
        b if b >= 99.5e9 => format!("{:.0} GB", b / 1e9),
        b if b >= 0.95e9 => format!("{:.1} GB", b / 1e9),
        b => format!("{:.0} MB", (b / 1e6).max(1.0)),
    }
}

impl Trouble {
    pub(crate) fn new(kind: Kind, text: impl Into<String>, detail: impl Into<String>) -> Trouble {
        Trouble {
            kind,
            text: text.into(),
            detail: detail.into(),
        }
    }

    pub(crate) fn list(detail: impl Into<String>) -> Trouble {
        let text = "The file list is damaged. Copy the game set from the computer again.";
        Trouble::new(Kind::List, text, detail)
    }

    pub(crate) fn newer(version: u64) -> Trouble {
        let text = "This game set needs a newer version of the app. Install that version first.";
        Trouble::new(Kind::List, text, format!("version {version}"))
    }

    pub(crate) fn no_set(detail: impl Into<String>) -> Trouble {
        let text =
            "There is no game set in this folder. Choose the folder created on the computer.";
        Trouble::new(Kind::NoSet, text, detail)
    }

    pub(crate) fn another_version() -> Trouble {
        let text = format!(
            "This game set was made from a different version of the game. The app needs version {}.",
            crate::VERSION
        );
        Trouble::new(Kind::Unfit, text, "the program's header is another one")
    }

    pub(crate) fn no_graphics() -> Trouble {
        let text = "This game set contains no graphics programs, and this iPhone has none yet. Create the set again with them included.";
        Trouble::new(
            Kind::Unfit,
            text,
            "no library-cache/PREBUILT, here or in the set",
        )
    }

    pub(crate) fn no_list() -> Trouble {
        let text =
            "These files came without a list, so they cannot be checked. You can still play.";
        Trouble::new(Kind::NoList, text, "no set.json in Documents/bootpack")
    }

    pub(crate) fn gone(detail: impl Into<String>) -> Trouble {
        let text = "The drive or folder is no longer there. Reconnect it, then resume.";
        Trouble::new(Kind::Gone, text, detail)
    }

    pub(crate) fn full(more: u64, detail: impl Into<String>) -> Trouble {
        let text = format!(
            "This iPhone needs {} more free space for the game. Free some up, then resume.",
            size(more)
        );
        Trouble::new(Kind::Full, text, detail)
    }

    /// Before a copy: it needs room that is there only if iOS clears it.
    pub(crate) fn little_room(empty: u64, need: u64, detail: impl Into<String>) -> Trouble {
        let text = format!(
            "This iPhone has only {} of free space and the game needs {}. Free up more, or choose the folder again to try anyway.",
            size(empty),
            size(need)
        );
        Trouble::new(Kind::Full, text, detail)
    }

    /// In the middle of a copy: iOS did not clear what it counts as free.
    pub(crate) fn not_cleared(more: u64, detail: impl Into<String>) -> Trouble {
        let text = format!(
            "This iPhone needs {} more free space. What iOS could free up by itself does not count. Delete apps or videos, then resume.",
            size(more)
        );
        Trouble::new(Kind::Full, text, detail)
    }

    /// Writing or moving on the phone failed.
    pub(crate) fn phone(what: impl fmt::Display, error: &io::Error) -> Trouble {
        if error.kind() == io::ErrorKind::StorageFull {
            let text = "This iPhone is full. Free up some space, then resume.";
            return Trouble::new(Kind::Full, text, format!("{what}: {error}"));
        }
        let text = "The iPhone could not save a file. Close other apps, then resume.";
        Trouble::new(Kind::Phone, text, format!("{what}: {error}"))
    }
}
