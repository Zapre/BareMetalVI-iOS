//! Where a set can go: to the iPhone on the cable, onto a drive, into a folder of this PC. Each with the room it
//! needs and the room there is, and with what is in the way.

use std::path::{Path, PathBuf};

use crate::app::State;
use crate::cable::{FLOOR, PhoneInfo, Seen};
use crate::graphics::Loose;
use crate::make::{Have, Which};
use crate::notes::{Beside, beside};
use crate::pieces::Pieces;
use crate::system::{Drive, Plugged, drive_of};
use crate::trouble::{FORMAT, INSTALL};
use crate::{files, list, make, say};

/// What stays free on a drive that is built in, and on one that is plugged in.
const SPARE_INSIDE: u64 = 5_000_000_000;
const SPARE: u64 = 1_000_000_000;
/// Bytes a second over the cable, measured on an iPhone 17 Pro Max: 23 to 32 million.
const CABLE: u64 = 27_000_000;

#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Phone,
    /// The top of a drive.
    Drive(PathBuf),
    /// The folder of [`State::home`].
    Folder,
}

impl Target {
    /// What the page calls it.
    pub fn id(&self) -> String {
        match self {
            Target::Phone => "phone".to_owned(),
            Target::Drive(root) => format!("drive:{}", root.display()),
            Target::Folder => "folder".to_owned(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    None,
    Good,
    Warn,
    Bad,
    Busy,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Way {
    pub target: Option<Target>,
    pub icon: &'static str,
    pub title: String,
    pub text: Vec<String>,
    pub mark: Mark,
    /// Whether it can be chosen as it is.
    pub can: bool,
    /// Every file is there already.
    pub there: bool,
}

/// The folder a set goes into, if a person names `folder`: a folder of its own in it, unless it is one already.
pub fn home_in(folder: &Path) -> PathBuf {
    let own = folder
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case(list::NAME));
    // Other programs call their files `set.json` too.
    let set =
        || list::read(folder).is_some() || beside(&folder.join(make::WORK)) != Beside::Nothing;
    match own || set() {
        true => folder.to_owned(),
        false => folder.join(list::NAME),
    }
}

/// Why a set cannot go into `home`: a sentence. Nothing is ever put among the files it is made from.
pub fn not_into(
    home: &Path,
    pieces: &Pieces,
    loose: Option<&Loose>,
    set: Option<&Path>,
) -> Option<&'static str> {
    let at = files::resolved(home);
    // Somebody may have everything at the top of a drive. A folder of its own on it is no harm.
    let holds = |folder: &Path| {
        let folder = files::resolved(folder);
        at == folder || (folder.parent().is_some() && at.starts_with(&folder))
    };
    let is_in = |folder: &Path| {
        let folder = files::resolved(folder);
        at == folder || (folder.parent().is_some() && at.parent() == Some(&folder))
    };
    let graphics = pieces.graphics.iter().chain(loose.map(|l| &l.folder));
    if pieces.game.as_deref().is_some_and(holds) {
        Some("This is the game\u{2019}s folder.")
    } else if set.is_some_and(holds) {
        Some("The game set that is copied is in this folder.")
    } else if pieces.packs.iter().any(|p| is_in(p)) {
        Some("This is the folder with the packs.")
    } else if { graphics }.any(|p| is_in(p)) {
        Some("This is the folder with the graphics programs.")
    } else {
        None
    }
}

/// How much has to stay free where `home` is.
pub fn spare(drives: &[Drive], home: &Path) -> u64 {
    match drive_of(drives, home).map(|d| d.plugged) {
        Some(Plugged::Inside) => SPARE_INSIDE,
        _ => SPARE,
    }
}

/// The folder that is proposed: on the drive with the most room that is built in.
pub fn proposed_folder(drives: &[Drive], home: Option<&Path>) -> Option<PathBuf> {
    let inside = drives.iter().filter(|d| d.plugged == Plugged::Inside);
    let best = inside.max_by_key(|d| d.free)?;
    // The top of the drive with Windows on it is no place for anybody's files.
    let own = home.filter(|h| drive_of(drives, h) == Some(best));
    Some(own.map_or_else(|| best.root.clone(), Path::to_owned))
}

/// All of them, in the order in which they are offered.
pub fn ways(state: &State) -> Vec<Way> {
    let bytes = state.bytes().unwrap_or(0);
    let mut out = vec![phone(state.seen.as_ref(), bytes)];
    let plugged = state.drives.iter().filter(|d| d.plugged == Plugged::Usb);
    out.extend(plugged.map(|d| drive(state, d, bytes)));
    if out.len() == 1 {
        let large = [32, 64, 128, 256, 512]
            .iter()
            .find(|gb| **gb * 1_000_000_000 > bytes + SPARE);
        let large = large.map_or("a larger one".to_owned(), |gb| {
            format!("one with {gb} GB or more")
        });
        out.push(Way {
            target: None,
            icon: "drive",
            title: "USB drive".to_owned(),
            text: vec![format!("Not connected. Use {large}, formatted as exFAT.")],
            mark: Mark::None,
            can: false,
            there: false,
        });
    }
    if let Some(home) = &state.home {
        out.push(this_pc(state, home, bytes));
    }
    out
}

fn phone(seen: Option<&Seen>, bytes: u64) -> Way {
    let way = |title: &str, text: Vec<String>, mark, can| Way {
        target: Some(Target::Phone),
        icon: "phone",
        title: title.to_owned(),
        text,
        mark,
        can,
        there: false,
    };
    let not = |text: &str| way("iPhone", vec![text.to_owned()], Mark::None, false);
    let locked = |text: &str| way("iPhone", vec![text.to_owned()], Mark::Warn, false);
    match seen {
        None => way(
            "iPhone",
            vec!["Looking for it.".to_owned()],
            Mark::Busy,
            false,
        ),
        Some(Seen::NoPhone) => not("Not connected. Connect it to this PC with its cable."),
        Some(Seen::NoService) => not(
            "Windows cannot talk to an iPhone yet. Install Apple Devices from the Microsoft Store and open it once.",
        ),
        Some(Seen::Locked) => locked("Connected, but locked. Unlock it with its code."),
        Some(Seen::NotTrusted) => locked("Connected. Unlock it, tap Trust and enter its code."),
        Some(Seen::NoApp(phone)) => way(
            &name(phone),
            vec![format!("BareMetal VI is not on this iPhone. {INSTALL}.")],
            Mark::Warn,
            false,
        ),
        Some(Seen::Ready(phone)) => {
            let need = bytes + FLOOR;
            let room = room(need, phone.free);
            let time = format!("Over the cable, {}.", say::time(bytes / CABLE));
            match phone.free >= need {
                true => way(&name(phone), vec![time, room], Mark::Good, true),
                // Files of an earlier copy on it are not counted here. The copy looks at them before it begins.
                false => way(
                    &name(phone),
                    vec![format!(
                        "{room} If a part of the set is on it already, less is needed."
                    )],
                    Mark::Warn,
                    true,
                ),
            }
        }
    }
}

pub fn name(phone: &PhoneInfo) -> String {
    match phone.name.trim() {
        "" => "iPhone".to_owned(),
        name => name.to_owned(),
    }
}

fn room(need: u64, have: u64) -> String {
    format!("{} needed, {} free.", say::gb(need), say::gb(have))
}

/// Whether the set that is to be copied is the one in `home`.
fn is_it(state: &State, home: &Path) -> bool {
    state
        .choice
        .set
        .as_ref()
        .is_some_and(|set| set.folder == home || state.missing.get(home).is_some_and(|h| h.itself))
}

/// What `home` has already of the set, what it still needs, and whether it is all of it, for certain.
fn there(state: &State, home: &Path, bytes: u64) -> (Option<String>, u64, bool) {
    let Some(Have { missing, set, .. }) = state.missing.get(home).copied() else {
        return (None, bytes, false);
    };
    let whole = missing == 0;
    let text = match set {
        Which::Other => {
            "Another game set is there. You are asked before it is replaced.".to_owned()
        }
        Which::Same if whole => "The set is there already. It is only compared.".to_owned(),
        Which::Alike if whole => "A game set is there already. It is compared first.".to_owned(),
        _ => match bytes.saturating_sub(missing) {
            0 => return (None, missing, false),
            have => format!("{} of it are there already.", say::gb(have)),
        },
    };
    (Some(text), missing, whole && set == Which::Same)
}

fn drive(state: &State, drive: &Drive, bytes: u64) -> Way {
    let home = drive.root.join(list::NAME);
    let (there, missing, whole) = there(state, &home, bytes);
    let need = if missing == 0 { 0 } else { missing + SPARE };
    let mut way = Way {
        target: Some(Target::Drive(drive.root.clone())),
        icon: "drive",
        title: format!("{} {}", drive.name(), drive.label)
            .trim()
            .to_owned(),
        text: Vec::new(),
        mark: Mark::Good,
        can: true,
        there: whole,
    };
    match drive.format.to_uppercase().as_str() {
        "EXFAT" | "APFS" | "HFS+" | "HFS" => {}
        "FAT" | "FAT32" => {
            way.text = vec![
                format!(
                    "Formatted as {}, which cannot hold files this large.",
                    drive.format
                ),
                FORMAT.to_owned(),
            ];
        }
        _ => {
            way.text = vec![
                format!(
                    "Formatted as {}, which an iPhone cannot read.",
                    drive.format
                ),
                FORMAT.to_owned(),
            ];
        }
    }
    if !way.text.is_empty() {
        (way.mark, way.can) = (Mark::Bad, false);
        return way;
    }
    if is_it(state, &home) {
        way.text.push("The set is on this drive.".to_owned());
        (way.mark, way.can) = (Mark::None, false);
        return way;
    }
    way.text.extend(there);
    if need > 0 {
        way.text.push(room(need, drive.free));
    }
    if drive.free < need {
        way.text
            .push("Remove files from it, or use a larger one.".to_owned());
        (way.mark, way.can) = (Mark::Bad, false);
    }
    way
}

fn this_pc(state: &State, home: &Path, bytes: u64) -> Way {
    let (there, missing, whole) = there(state, home, bytes);
    let need = if missing == 0 {
        0
    } else {
        missing + spare(&state.drives, home)
    };
    let mut way = Way {
        target: Some(Target::Folder),
        icon: "folder",
        title: "Folder on this PC".to_owned(),
        text: vec![home.display().to_string()],
        mark: Mark::Good,
        can: true,
        there: whole,
    };
    if is_it(state, home) {
        way.text
            .push("The set is in this folder. Choose Change for another one.".to_owned());
        (way.mark, way.can) = (Mark::None, false);
        return way;
    }
    way.text.extend(there);
    let on = drive_of(&state.drives, home);
    let Some(on) = on else {
        // A folder of another computer: how much room it has is asked when the copy begins.
        return way;
    };
    if need > 0 {
        way.text.push(room(need, on.free));
    }
    if on.format.to_uppercase().starts_with("FAT") {
        way.text = vec![
            way.text.swap_remove(0),
            format!(
                "{} is formatted as {}, which cannot hold files this large.",
                on.name(),
                on.format
            ),
        ];
        (way.mark, way.can) = (Mark::Bad, false);
    } else if on.free < need {
        way.text
            .push("Remove files there, or choose Change for another folder.".to_owned());
        (way.mark, way.can) = (Mark::Bad, false);
    }
    way
}

/// The first that can be chosen as it is: the iPhone, then a drive, then the folder.
pub fn best(ways: &[Way]) -> Option<Target> {
    ways.iter().find(|w| w.can).and_then(|w| w.target.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1_000_000_000;

    fn drive(root: &str, format: &str, free: u64, plugged: Plugged) -> Drive {
        Drive {
            root: root.into(),
            label: "Travel".into(),
            format: format.into(),
            total: 2 * free,
            free: free * GB,
            plugged,
            turns: false,
        }
    }

    fn state(drives: Vec<Drive>, seen: Seen) -> State {
        let mut state = State::new(None);
        state.drives = drives;
        state.seen = Some(seen);
        state.home = Some(PathBuf::from("D:\\").join(list::NAME));
        state.set_of(115 * GB);
        state
    }

    fn ready(free: u64) -> Seen {
        Seen::Ready(PhoneInfo {
            name: "Phone".into(),
            ios: "26.2".into(),
            total: 512 * GB,
            free: free * GB,
            app_build: None,
            bundle: None,
            mark: "1".into(),
        })
    }

    #[test]
    fn the_iphone_comes_first_then_a_drive_then_this_pc() {
        let all = || {
            vec![
                drive("D:\\", "NTFS", 300, Plugged::Inside),
                drive("E:\\", "exFAT", 300, Plugged::Usb),
            ]
        };
        let best_of = |s: &State| best(&ways(s));
        assert_eq!(best_of(&state(all(), ready(200))), Some(Target::Phone));
        let on_drive = Some(Target::Drive("E:\\".into()));
        assert_eq!(best_of(&state(all(), Seen::Locked)), on_drive);
        assert_eq!(
            best_of(&state(all()[..1].to_vec(), Seen::NoPhone)),
            Some(Target::Folder)
        );
        assert_eq!(
            best_of(&state(Vec::new(), Seen::NoPhone)),
            Some(Target::Folder)
        );
    }

    #[test]
    fn a_drive_that_will_not_do_says_why_and_what_to_do() {
        let of = |format: &str, free: u64| {
            let state = state(
                vec![drive("E:\\", format, free, Plugged::Usb)],
                Seen::NoPhone,
            );
            ways(&state).swap_remove(1)
        };
        let good = of("exFAT", 200);
        assert!(
            good.can && good.text == ["116 GB needed, 200 GB free."],
            "{good:?}"
        );
        assert_eq!(good.title, "E: Travel");
        for (format, why) in [
            ("FAT32", "cannot hold files this large"),
            ("NTFS", "cannot read"),
        ] {
            let bad = of(format, 200);
            assert!(!bad.can && bad.text[0].contains(why), "{bad:?}");
            assert_eq!(bad.text[1], FORMAT);
        }
        let small = of("exFAT", 64);
        assert!(
            !small.can && small.text[0] == "116 GB needed, 64 GB free.",
            "{small:?}"
        );
    }

    #[test]
    fn what_is_there_already_needs_no_room() {
        let mut state = state(
            vec![drive("E:\\", "exFAT", 60, Plugged::Usb)],
            Seen::NoPhone,
        );
        let home = PathBuf::from("E:\\").join(list::NAME);
        state
            .missing
            .insert(home.clone(), have(50 * GB, Which::None));
        let way = ways(&state).swap_remove(1);
        assert!(way.can, "{way:?}");
        assert_eq!(
            way.text,
            [
                "65 GB of it are there already.",
                "51 GB needed, 60 GB free."
            ]
        );
        // Only a set that is the same for certain is said to be only compared.
        for (set, there, says) in [
            (Which::Same, true, "It is only compared."),
            (Which::Alike, false, "It is compared first."),
            (Which::Other, false, "You are asked before it is replaced."),
        ] {
            state.missing.insert(home.clone(), have(0, set));
            let way = ways(&state).swap_remove(1);
            assert!(way.can && way.there == there, "{way:?}");
            assert!(
                way.text.len() == 1 && way.text[0].ends_with(says),
                "{way:?}"
            );
        }
    }

    fn have(missing: u64, set: Which) -> Have {
        Have {
            missing,
            set,
            itself: false,
        }
    }

    #[test]
    fn a_folder_is_only_taken_for_a_set_if_it_is_one() {
        let at = tempfile::tempdir().unwrap();
        let folder = at.path().join("cards");
        std::fs::create_dir_all(&folder).unwrap();
        for name in [list::LIST, make::WORK] {
            std::fs::write(folder.join(name), "{\"name\": \"a set of cards\"}").unwrap();
        }
        assert_eq!(home_in(&folder), folder.join(list::NAME));
        std::fs::write(folder.join(make::WORK), "{\"set\": \"12ab\"}\n").unwrap();
        assert_eq!(home_in(&folder), folder);
        let own = at.path().join(list::NAME);
        assert_eq!(home_in(&own), own);
    }

    #[test]
    fn a_set_does_not_go_among_what_it_is_made_from() {
        let at = tempfile::tempdir().unwrap();
        let folder = |name: &str| {
            let folder = at.path().join(name);
            std::fs::create_dir_all(&folder).unwrap();
            folder
        };
        let pieces = Pieces {
            game: Some(folder("game")),
            packs: vec![folder("packs")],
            films: None,
            graphics: Some(folder("graphics")),
        };
        let why = |home: PathBuf| not_into(&home, &pieces, None, None);
        for inside in ["game", "game/data", "game/x/../data/y", "packs", "graphics"] {
            for home in [folder(inside), folder(inside).join(list::NAME)] {
                assert!(why(home.clone()).is_some(), "{}", home.display());
            }
        }
        for beside in ["", "games", "elsewhere", "packs of films"] {
            assert_eq!(why(folder(beside).join(list::NAME)), None, "{beside}");
        }
        // Everything at the top of one drive: a folder of its own on it is no harm.
        let top = at.path().ancestors().last().unwrap().to_owned();
        let pieces = Pieces {
            game: Some(top.clone()),
            packs: vec![top.clone()],
            ..Pieces::default()
        };
        assert_eq!(not_into(&top.join(list::NAME), &pieces, None, None), None);
        assert!(not_into(&top, &pieces, None, None).is_some());
        let set = folder("a set");
        assert!(not_into(&set, &Pieces::default(), None, Some(&set)).is_some());
    }

    #[test]
    fn a_set_is_not_copied_onto_itself() {
        let drives = vec![drive("E:\\", "exFAT", 300, Plugged::Usb)];
        let mut state = state(drives, Seen::NoPhone);
        let mut of = |home: PathBuf| {
            state.choice.set.as_mut().unwrap().folder = home;
            ways(&state)
        };
        let on_drive = of(PathBuf::from("E:\\").join(list::NAME));
        assert!(
            !on_drive[1].can && on_drive[1].text == ["The set is on this drive."],
            "{on_drive:?}"
        );
        assert_eq!(best(&on_drive), Some(Target::Folder));
        let in_folder = of(PathBuf::from("D:\\").join(list::NAME));
        assert!(!in_folder[2].can && in_folder[1].can, "{in_folder:?}");
    }

    #[test]
    fn a_full_iphone_can_still_be_asked() {
        let way = ways(&state(Vec::new(), ready(64))).swap_remove(0);
        assert!(way.can && way.mark == Mark::Warn, "{way:?}");
        assert!(
            way.text[0].starts_with("119 GB needed, 64 GB free."),
            "{way:?}"
        );
    }

    #[test]
    fn the_folder_is_proposed_where_there_is_room() {
        let drives = [
            drive("C:\\", "NTFS", 300, Plugged::Inside),
            drive("D:\\", "NTFS", 200, Plugged::Inside),
            drive("E:\\", "exFAT", 900, Plugged::Usb),
        ];
        let home = Path::new("C:\\Users\\somebody");
        assert_eq!(proposed_folder(&drives, Some(home)).as_deref(), Some(home));
        let other = proposed_folder(&drives[1..], Some(home));
        assert_eq!(other.as_deref(), Some(Path::new("D:\\")));
        assert_eq!(proposed_folder(&[], Some(home)), None);
        let set = tempfile::tempdir().unwrap();
        assert_eq!(home_in(set.path()), set.path().join(list::NAME));
    }
}
