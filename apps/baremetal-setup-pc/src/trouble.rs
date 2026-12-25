//! What can go wrong: a title, a sentence that says what is so, and a way out. The technical side goes to the log.

use std::fmt;
use std::io::{self, ErrorKind};
use std::path::Path;

use crate::cable;
use crate::say::gb as size;

/// Which kind of trouble it is, for whoever decides what to offer next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The drive or folder the set goes to is not there.
    Gone,
    /// A file the set is made from cannot be read, was changed, or is damaged.
    Source,
    /// No room where the set goes to.
    Full,
    /// The drive's file system will not do.
    Format,
    /// Another program writes to the same set.
    Busy,
    /// A drive gives back other data than it was given.
    Unsound,
    /// Parts of a finished set are wrong.
    Damaged,
    /// The connection to the iPhone: no service on this PC, no cable, locked, not trusted.
    Phone,
    /// BareMetal VI is not on the iPhone.
    NoApp,
    PhoneFull,
    /// Something arrived damaged on the iPhone.
    PhoneDamaged,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trouble {
    pub kind: Kind,
    /// A few words, shown large.
    pub title: String,
    /// What is so.
    pub text: String,
    /// What to do about it.
    pub way: String,
    /// For the log.
    pub detail: String,
}

/// How a piece of work ends early.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Halt {
    /// The person wanted it.
    Stopped,
    Trouble(Trouble),
}

impl From<Trouble> for Halt {
    fn from(trouble: Trouble) -> Halt {
        Halt::Trouble(trouble)
    }
}

impl fmt::Display for Trouble {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {} [{}]", self.kind, self.text, self.detail)
    }
}

/// The button beside "Try again" that leads to the pages before.
pub const CHANGE: &str = "Change files or place";
/// The trouble with a way out in the Microsoft Store.
const NO_SERVICE: &str = "Apple Devices missing";
/// How the app gets onto an iPhone. This program cannot put it there.
pub const INSTALL: &str = "It is a file that ends in .ipa. Install it with your signing service";

/// Formatting is the same way out for every drive that will not do.
pub const FORMAT: &str = "Format it as exFAT: in File Explorer right-click the drive, choose Format, then \
                          exFAT. This deletes everything on it.";

impl Trouble {
    pub fn new(
        kind: Kind,
        title: &str,
        text: impl Into<String>,
        way: &str,
        detail: impl fmt::Display,
    ) -> Trouble {
        Trouble {
            kind,
            title: title.to_owned(),
            text: text.into(),
            way: way.to_owned(),
            detail: detail.to_string(),
        }
    }

    /// Whether the way out is in the Microsoft Store.
    pub fn needs_the_store(&self) -> bool {
        self.title == NO_SERVICE
    }

    /// Whether trying again is of no use before something else was chosen.
    pub fn needs_a_choice(&self) -> bool {
        self.way.starts_with(&format!("Press {CHANGE}"))
    }

    /// A folder the set must not go into. `why`: a sentence.
    pub fn not_here(why: &str, detail: impl fmt::Display) -> Trouble {
        Trouble::new(
            Kind::Other,
            "Choose another place",
            why,
            "Press Change files or place and choose another folder for it.",
            detail,
        )
    }

    /// Another drive has the letter of the one the copy began on.
    pub fn other_drive(at: &Path) -> Trouble {
        Trouble::new(
            Kind::Gone,
            "Another drive",
            format!("{} is another drive now.", root_of(at)),
            "Connect the first one again. The copy then goes on by itself. To copy to this one, press Stop.",
            "another number in set.json.work, or none",
        )
    }

    pub fn other_packs(detail: impl fmt::Display) -> Trouble {
        Trouble::new(
            Kind::Source,
            "Other packs",
            "This set was made from other packs than those that are chosen.",
            "Press Change files or place and choose the packs it was made from, or make a new set.",
            detail,
        )
    }

    /// Files that had arrived were not on the iPhone any more, again and again.
    pub fn files_go_away() -> Trouble {
        Trouble::new(
            Kind::Other,
            "Copy interrupted",
            "Files that were copied are not on the iPhone any more.",
            "Close BareMetal VI on the iPhone, then try again. What is copied stays.",
            "missing or of another size just before the list was sent",
        )
    }

    /// Writing to the place the set goes to did not work.
    pub fn place(at: &Path, error: &io::Error) -> Trouble {
        let detail = format!("{}: {error}", at.display());
        let root = root_of(at);
        match error.kind() {
            ErrorKind::StorageFull | ErrorKind::QuotaExceeded => {
                return Trouble::new(
                    Kind::Full,
                    "No room left",
                    format!("{root} is full."),
                    "Remove files from it, then try again. What is copied stays.",
                    detail,
                );
            }
            ErrorKind::FileTooLarge => {
                return Trouble::new(
                    Kind::Format,
                    "Wrong format",
                    format!("{root} cannot hold files this large."),
                    FORMAT,
                    detail,
                );
            }
            _ => {}
        }
        if is_gone(error) || crate::files::is_gone(at) {
            return Trouble::gone(at, detail);
        }
        if error.kind() == ErrorKind::PermissionDenied {
            return Trouble::new(
                Kind::Other,
                "Cannot write here",
                format!("Windows does not allow writing to {}.", at.display()),
                "Choose another folder. If the drive has a switch against writing, turn it off.",
                detail,
            );
        }
        Trouble::new(
            Kind::Other,
            "Cannot write here",
            format!("{} could not be written.", at.display()),
            "Connect the drive again, without a hub if there is one, then try again. What is copied stays.",
            detail,
        )
    }

    pub fn gone(at: &Path, detail: impl fmt::Display) -> Trouble {
        Trouble::new(
            Kind::Gone,
            "Drive not found",
            format!("{} is not there any more.", root_of(at)),
            "Connect it again. The work then goes on by itself.",
            detail,
        )
    }

    /// Too little room, before the start or in the middle.
    pub fn full(at: &Path, need: u64, have: u64) -> Trouble {
        Trouble::new(
            Kind::Full,
            "Not enough space",
            format!(
                "{} has {} free, {} are needed.",
                root_of(at),
                size(have),
                size(need)
            ),
            "Remove files from it, or choose another place. What is copied stays.",
            format!("need {need}, have {have}"),
        )
    }

    pub fn busy(at: &Path, detail: impl fmt::Display) -> Trouble {
        Trouble::new(
            Kind::Busy,
            "Already in use",
            "Another program is writing to this game set.",
            "End the other program, then try again.",
            format!("{}: {detail}", at.display()),
        )
    }

    /// Reading a file the set is made from did not work.
    pub fn source(path: &Path, error: &io::Error) -> Trouble {
        let detail = format!("{}: {error}", path.display());
        let (title, text, way) = match error.kind() {
            ErrorKind::UnexpectedEof => (
                "File not complete",
                format!("{} ends before its size.", path.display()),
                "Wait until nothing writes to it any more, then try again.",
            ),
            _ => (
                "File not found",
                format!("{} cannot be read.", path.display()),
                "Connect the drive it is on, or press Change files or place and choose the folder with it.",
            ),
        };
        Trouble::new(Kind::Source, title, text, way, detail)
    }

    pub fn changed(path: &Path) -> Trouble {
        Trouble::new(
            Kind::Source,
            "File was changed",
            format!("{} was changed while it was read.", path.display()),
            "Wait until nothing writes to it any more, then try again.",
            "another size or time than at the start",
        )
    }

    /// A file of a finished set is not what the set's own list says.
    pub fn damaged_source(path: &Path) -> Trouble {
        Trouble::new(
            Kind::Damaged,
            "File damaged",
            format!(
                "{} is not what the list of its game set says.",
                path.display()
            ),
            "Make the set again from the packs, or copy it again from where it came.",
            "another hash than in set.json",
        )
    }

    pub fn unsound(at: &Path, file: &str) -> Trouble {
        Trouble::new(
            Kind::Unsound,
            "Drive not reliable",
            format!(
                "{} gave back other data than was written to it, in {file}.",
                root_of(at)
            ),
            "Use another USB port or another drive.",
            format!("{file} read back wrong after it was written again"),
        )
    }

    /// `names`: what is wrong in a set.
    pub fn damaged(names: &[String]) -> Trouble {
        let first = names[..names.len().min(3)].join(", ");
        let more = match names.len().saturating_sub(3) {
            0 => String::new(),
            more => format!(" and {more} more"),
        };
        Trouble::new(
            Kind::Damaged,
            "Set damaged",
            format!("Damaged or missing: {first}{more}."),
            "Press Change files or place and choose the game and its packs.",
            names.join(", "),
        )
    }

    /// What the cable says, in our words.
    pub fn phone(trouble: &cable::Trouble) -> Trouble {
        let detail = cable::name(trouble);
        let new = |kind, title, text: &str, way| Trouble::new(kind, title, text, way, &detail);
        match trouble {
            cable::Trouble::NoService => new(
                Kind::Phone,
                NO_SERVICE,
                "Windows cannot talk to an iPhone yet.",
                "Install Apple Devices from the Microsoft Store and open it once. The copy then goes on by itself.",
            ),
            cable::Trouble::Unplugged => new(
                Kind::Phone,
                "iPhone disconnected",
                "The connection to the iPhone has ended.",
                "Connect the cable again. The copy then goes on by itself.",
            ),
            cable::Trouble::Locked => new(
                Kind::Phone,
                "iPhone locked",
                "The copy waits for the iPhone.",
                "Unlock it with its code. The copy then goes on by itself.",
            ),
            cable::Trouble::NotTrusted => new(
                Kind::Phone,
                "Trust this PC",
                "The iPhone does not trust this PC yet.",
                "Unlock the iPhone, tap Trust and enter its code. The copy then goes on by itself.",
            ),
            cable::Trouble::NoApp => new(
                Kind::NoApp,
                "App missing",
                "BareMetal VI is not on this iPhone.",
                "It is a file that ends in .ipa. Install it with your signing service, then try again.",
            ),
            cable::Trouble::Full { need, have } => Trouble::phone_full(*need, *have),
            // Asked before the copy began, so this one came in the meantime.
            cable::Trouble::Taken { name, bytes } => Trouble::new(
                Kind::Other,
                "File in the way",
                format!(
                    "The iPhone already has another file {name} ({}).",
                    size(*bytes)
                ),
                "Try again. The program then asks whether to replace it.",
                &detail,
            ),
            cable::Trouble::Damaged(file) => Trouble::new(
                Kind::PhoneDamaged,
                "File damaged",
                format!("{file} arrived damaged on the iPhone."),
                "Use another cable or USB port, then try again. Only this file is sent again.",
                &detail,
            ),
            // The cable's own words: what happened, then what to do about it.
            cable::Trouble::Other(words) => {
                let (text, way) = match words.split_once(". ") {
                    Some((text, way)) => (format!("{text}."), way),
                    None => (words.clone(), "Connect the iPhone again and try again."),
                };
                let way = format!("{way} What is copied stays.");
                Trouble::new(Kind::Other, "Copy interrupted", text, &way, &detail)
            }
        }
    }

    /// Somebody plugged in another iPhone in the middle of a copy.
    pub fn other_phone() -> Trouble {
        Trouble::new(
            Kind::Phone,
            "Another iPhone",
            "This is not the iPhone the copy began with.",
            "Connect the first one again. The copy then goes on by itself.",
            "another mark than at the start",
        )
    }

    pub fn phone_full(need: u64, have: u64) -> Trouble {
        // iOS can refuse a file while it still names enough free space, or say nothing about it any more.
        let what = if have > 0 && have < need {
            let (have, need) = (size(have), size(need));
            format!("The iPhone has {have} free, {need} are needed.")
        } else {
            "The iPhone is full.".to_owned()
        };
        Trouble::new(
            Kind::PhoneFull,
            "Not enough space",
            what,
            "On the iPhone open Settings, General, iPhone Storage and remove apps or videos. What is copied stays.",
            format!("need {need}, have {have}"),
        )
    }
}

/// `E:\`, or the whole path where there is no such beginning.
pub fn root_of(path: &Path) -> String {
    #[cfg(any(test, feature = "stand-in"))]
    if let Some((_, name)) = crate::system::made_up_drive(path) {
        return name;
    }
    let text = path.display().to_string();
    match text.as_bytes() {
        [letter, b':', ..] if letter.is_ascii_alphabetic() => format!("{}:", &text[..1]),
        _ => text,
    }
}

/// Whether an error says that the drive itself is away.
fn is_gone(error: &io::Error) -> bool {
    // Not ready, no such device, not connected, volume taken out, no longer available, nothing in the drive, device
    // removed; and four ways to say that another computer's folder cannot be reached.
    const AWAY: [i32; 11] = [21, 433, 1167, 1006, 55, 1112, 1617, 53, 59, 64, 67];
    cfg!(windows) && error.raw_os_error().is_some_and(|e| AWAY.contains(&e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_iphone_is_never_said_to_have_more_than_is_needed() {
        let text = |need, have| Trouble::phone_full(need, have).text;
        assert_eq!(
            text(116_000_000_000, 64_000_000_000),
            "The iPhone has 64 GB free, 116 GB are needed."
        );
        assert_eq!(text(4_100_000_000, 200_000_000_000), "The iPhone is full.");
        assert_eq!(text(4_100_000_000, 0), "The iPhone is full.");
    }

    /// The cable knows best what happened, and nothing of it is lost on the way to the person.
    #[test]
    fn what_the_cable_says_reaches_the_person() {
        let said = |words: &str| {
            let trouble = Trouble::phone(&cable::Trouble::Other(words.into()));
            (trouble.text, trouble.way)
        };
        assert_eq!(
            said("The iPhone does not answer. Unlock it, then try again."),
            (
                "The iPhone does not answer.".to_owned(),
                "Unlock it, then try again. What is copied stays.".to_owned()
            )
        );
        assert_eq!(said("It is broken.").0, "It is broken.");
    }

    /// Every trouble has all three, in whole sentences, without a code and without shouting.
    #[test]
    fn every_trouble_says_what_is_so_and_what_to_do() {
        let at = Path::new("E:\\BareMetal VI game set\\levels.rpf.gpk");
        let io = |kind: ErrorKind| io::Error::from(kind);
        let mut all = vec![
            Trouble::place(at, &io(ErrorKind::StorageFull)),
            Trouble::place(at, &io(ErrorKind::FileTooLarge)),
            Trouble::place(at, &io(ErrorKind::PermissionDenied)),
            Trouble::place(at, &io(ErrorKind::Other)),
            Trouble::gone(at, ""),
            Trouble::full(at, 110_800_000_000, 64_000_000_000),
            Trouble::busy(at, ""),
            Trouble::source(at, &io(ErrorKind::NotFound)),
            Trouble::source(at, &io(ErrorKind::UnexpectedEof)),
            Trouble::changed(at),
            Trouble::damaged_source(at),
            Trouble::unsound(at, "levels.rpf.gpk"),
            Trouble::damaged(&["a".into(), "b".into(), "c".into(), "d".into()]),
            Trouble::other_phone(),
            Trouble::not_here("This is the game's folder.", ""),
            Trouble::other_drive(at),
            Trouble::other_packs("levels.rpf.gpk"),
            Trouble::files_go_away(),
        ];
        all.extend(
            [
                cable::Trouble::NoService,
                cable::Trouble::Unplugged,
                cable::Trouble::Locked,
                cable::Trouble::NotTrusted,
                cable::Trouble::NoApp,
                cable::Trouble::Full {
                    need: 9_000_000_000,
                    have: 4_100_000_000,
                },
                cable::Trouble::Taken {
                    name: "levels.rpf.gpk".into(),
                    bytes: 7_500_000_000,
                },
                cable::Trouble::Damaged("levels.rpf.gpk".into()),
                cable::Trouble::Other("The connection keeps breaking. Try another cable.".into()),
            ]
            .iter()
            .map(Trouble::phone),
        );
        for trouble in &all {
            for sentence in [&trouble.text, &trouble.way] {
                assert!(sentence.ends_with('.'), "{trouble}");
                assert!(
                    !sentence.contains('!') && !sentence.contains("AFC"),
                    "{trouble}"
                );
                assert!(!sentence.contains("os error"), "{trouble}");
            }
            assert!(trouble.title.len() <= 22, "{}", trouble.title);
        }
    }

    #[test]
    fn a_drive_is_called_by_its_letter() {
        assert_eq!(root_of(Path::new("E:\\x\\y")), "E:");
        assert_eq!(root_of(Path::new("/media/x")), "/media/x");
    }
}
