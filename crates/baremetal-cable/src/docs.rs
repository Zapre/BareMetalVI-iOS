//! The app's `Documents` on the phone: what lies there, what room there is, and the few things that may be
//! changed. Bringing a file is in `put`.

use std::time::{Duration, Instant};

use crate::afc::{Afc, NO_READING, NO_ROOM, NOT_EMPTY, NOT_THERE, TO_READ, op};
use crate::lockdown::Lockdown;
use crate::notes::note;
use crate::phone::{Fault, Phone};
use crate::put::{Known, Pace, Room, Ways};
use crate::trouble::Trouble;
use crate::wire::{Broken, Patience, quiet};
use crate::{COMING, Entry, FLOOR, Service, look, mux};

/// The most that [`Docs::read`] brings in one call, so that none takes longer than some seconds.
const GULP: usize = 16 << 20;
/// What one question reads or writes. More at once makes no difference once several are on their way.
pub(crate) const PIECE: usize = 1 << 20;
/// Questions on their way when a folder is looked through.
const LOOKS: usize = 32;
/// The longest list of a folder, and the longest answer to a question that asks for no list and no bytes.
const LIST: usize = 64 << 20;
pub(crate) const SHORT: usize = 64 << 10;

/// The app's `Documents` folder on the phone.
///
/// Paths are given from there, with `/`: `levels.rpf.gpk`, `bootpack/set.json`; "" is the folder itself. The
/// line is opened again by itself when it broke or the phone was away for a while. Every call that has nobody to
/// tell how far it is ends within ten seconds.
///
/// Keep it while a file is paused: it knows which parts of an unfinished file were compared already.
pub struct Docs {
    pub(crate) desk: Desk,
    pub(crate) main: Option<Afc>,
    /// For comparing one part while the next is on its way.
    pub(crate) second: Option<Afc>,
    pub(crate) ways: Ways,
    pub(crate) room: Room,
    pub(crate) known: Option<Known>,
}

/// The phone, its doorkeeper, and the app whose folder it is.
pub(crate) struct Desk {
    phone: Phone,
    bundle: String,
    door: Option<Lockdown>,
    /// The doorkeeper did not answer a question about the room and is not asked again.
    deaf: bool,
}

/// What a step of [`Docs::run`] gets.
pub(crate) struct Turn<'a> {
    desk: &'a mut Desk,
    line: &'a mut Afc,
    patience: Patience<'a>,
    /// The line broke the first time, and nobody knows how far the phone had come.
    again: bool,
    /// The phone wants one question at a time.
    single: bool,
}

/// What the phone says about a file or a folder.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct About {
    pub bytes: u64,
    pub folder: bool,
    /// Neither a folder nor a file with bytes of its own.
    pub link: bool,
    /// Nanoseconds since 1970.
    pub changed: u64,
    pub born: u64,
}

impl About {
    /// From a list of words that each end with a zero: a key, its value, the next key.
    fn read(answer: &[u8]) -> About {
        let mut about = About::default();
        let mut words = answer.split(|b| *b == 0).map(String::from_utf8_lossy);
        while let (Some(key), Some(value)) = (words.next(), words.next()) {
            let number = || value.parse().unwrap_or(0);
            match &*key {
                "st_size" => about.bytes = number(),
                "st_ifmt" => {
                    about.folder = value == "S_IFDIR";
                    about.link = value != "S_IFDIR" && value != "S_IFREG";
                }
                "st_mtime" => about.changed = number(),
                "st_birthtime" => about.born = number(),
                _ => {}
            }
        }
        about
    }

    fn entry(self, name: &str) -> Entry {
        Entry {
            name: name.to_owned(),
            bytes: if self.folder { 0 } else { self.bytes },
            folder: self.folder,
            changed: self.changed,
        }
    }

    /// The trouble of something being under a name that is wanted for something else.
    pub fn taken(self, path: &str) -> Trouble {
        Trouble::Taken {
            name: last(path).to_owned(),
            bytes: if self.folder { 0 } else { self.bytes },
        }
    }
}

impl Desk {
    /// A line to the folder. One after the other: a phone refuses some of several that are begun at once. Perhaps
    /// it also refuses one while it has not noticed yet that another is over, so there is a pause between tries.
    pub fn line(&mut self, patience: &mut Patience) -> Result<Afc, Fault> {
        for pause in [Some(0), Some(100), Some(300), None] {
            let mut door = match self.door.take() {
                Some(door) => door,
                None => {
                    self.find_again(patience)?;
                    Lockdown::open(&self.phone, patience)?
                }
            };
            match Afc::open(&self.phone, &mut door, &self.bundle, patience) {
                // The session may have ended long ago without anybody noticing.
                Err(Fault::Broken(Broken::Closed | Broken::Socket(_))) if pause.is_some() => {}
                Err(why) => return Err(why),
                Ok(line) => {
                    self.door = Some(door);
                    return Ok(line);
                }
            }
            patience.pause(Duration::from_millis(pause.unwrap_or_default()))?;
        }
        Err(Broken::Closed.into())
    }

    /// Looks the phone up again: it gets another number whenever it is plugged in.
    fn find_again(&mut self, patience: &mut Patience) -> Result<(), Fault> {
        let all = mux::phones(&self.phone.service, patience)?;
        let mut all = all.into_iter();
        let same = all.find(|l| l.serial == self.phone.listed.serial);
        self.phone.listed = same.ok_or(Trouble::Unplugged)?;
        Ok(())
    }

    /// What is really empty on the phone, asked now. Its doorkeeper and its file service both say so; the lower
    /// figure counts, because only the first is known from daily use, and it may be out of reach.
    pub fn free(&mut self, line: &mut Afc, patience: &mut Patience) -> Result<u64, Fault> {
        let by_door = match self.ask_door(&mut patience.at_most(quiet() / 4)) {
            Err(why @ Fault::Broken(Broken::Stopped)) => return Err(why),
            Err(_) => {
                note("the doorkeeper does not say what room there is");
                (self.deaf, self.door) = (true, None);
                None
            }
            Ok(free) => free,
        };
        let device = line.one(op::DEVICE, &[], &[], SHORT, patience)?;
        let device = device.unwrap_or_default();
        let mut words = device.split(|b| *b == 0).map(String::from_utf8_lossy);
        let found = words.any(|w| w == "FSFreeBytes");
        let by_files = words.next().filter(|_| found);
        let by_files = by_files.and_then(|w| w.parse().ok());
        let both = [by_door, by_files].into_iter().flatten();
        both.min().ok_or_else(|| {
            note("the phone does not say what room there is");
            Trouble::odd().into()
        })
    }

    fn ask_door(&mut self, patience: &mut Patience) -> Result<Option<u64>, Fault> {
        if self.deaf {
            return Ok(None);
        }
        if let Some(door) = &mut self.door
            && let Ok(free) = door.free(patience)
        {
            return Ok(free);
        }
        // It may have ended long ago: once more with a new one.
        self.door = None;
        self.door
            .insert(Lockdown::open(&self.phone, patience)?)
            .free(patience)
    }

    /// Finds out why a line broke that does not come back by itself.
    pub fn why(&mut self, broken: &Broken) -> Trouble {
        note(format!("the line broke: {}", broken.why()));
        self.door = None;
        let short = quiet() / 5;
        let patience = &mut Patience::new(short).until(Instant::now() + short);
        let door = (self.find_again(patience)).and_then(|()| Lockdown::open(&self.phone, patience));
        match door.and_then(|mut door| door.locked(patience)) {
            Err(Fault::Is(trouble)) => trouble,
            Ok(true) => Trouble::Locked,
            Ok(false) if !matches!(broken, Broken::Silent) => Trouble::broken(),
            _ => Trouble::silent(),
        }
    }
}

impl Docs {
    /// The folder of the app with one of these ids, or of the one that is ours under another id: see [`look()`].
    pub fn open(service: &Service, bundles: &[&str]) -> Result<Docs, Trouble> {
        let quiet = quiet();
        let until = Instant::now() + quiet;
        let (phone, app, door) = look::find(service, bundles, quiet)?;
        let mut docs = Docs {
            desk: Desk {
                phone,
                bundle: app.id,
                door: Some(door),
                deaf: false,
            },
            main: None,
            second: None,
            ways: Ways::default(),
            room: Room::default(),
            known: None,
        };
        docs.run_until(until, |_| Ok(()))?;
        // Now, while somebody is there to unlock the phone: a locked one begins nothing new.
        let until = Instant::now() + quiet / 5;
        match docs.desk.line(&mut Patience::new(quiet).until(until)) {
            Ok(line) => docs.second = Some(line),
            Err(_) => {
                note("no second line to the phone: comparing takes turns with sending");
                docs.ways.alone = true;
            }
        }
        Ok(docs)
    }

    /// Which phone this is: see [`crate::PhoneInfo::mark`].
    pub fn mark(&self) -> String {
        self.desk.phone.listed.mark()
    }

    /// Whether [`Docs::put`] compares by reading every byte back over the cable. Otherwise the phone itself reads
    /// what it has written and says its hash, if it can: that costs the cable nothing. Off to begin with.
    pub fn read_back_over_cable(&mut self, yes: bool) {
        self.ways.by_cable = yes;
    }

    /// Does something on the line, and once more on a new one if the old one broke; if that was over several
    /// questions at once, then with one at a time. Has an answer, or the reason why there is none, within ten
    /// seconds.
    fn run<T>(&mut self, step: impl FnMut(Turn) -> Result<T, Fault>) -> Result<T, Trouble> {
        self.run_until(Instant::now() + quiet(), step)
    }

    fn run_until<T>(
        &mut self,
        until: Instant,
        mut step: impl FnMut(Turn) -> Result<T, Fault>,
    ) -> Result<T, Trouble> {
        let mut why = Broken::Silent;
        for again in [false, true] {
            let mut patience = Patience::new(quiet()).until(until);
            let line = match self.main.take() {
                Some(line) => Ok(line),
                None => self.desk.line(&mut patience),
            };
            let mut line = match line {
                Ok(line) => line,
                Err(Fault::Is(trouble)) => return Err(trouble),
                Err(Fault::Broken(broken)) => {
                    why = broken;
                    break;
                }
            };
            let turn = Turn {
                desk: &mut self.desk,
                line: &mut line,
                patience,
                again,
                single: self.ways.single,
            };
            let end = step(turn);
            let ahead = line.ahead();
            // With an answer still to come, or after one that made no sense, it is of no use any more.
            if ahead == 0 && !matches!(end, Err(Fault::Broken(_))) {
                self.main = Some(line);
            }
            match end {
                Ok(done) => return Ok(done),
                Err(Fault::Is(trouble)) => return Err(trouble),
                Err(Fault::Broken(broken)) => why = broken,
            }
            let several = ahead > 1 || matches!(why, Broken::Refused);
            if several && !self.ways.single {
                self.ways.one_at_a_time();
            } else if matches!(why, Broken::Silent) {
                break;
            }
        }
        Err(self.desk.why(&why))
    }

    /// What is really empty on the phone, asked anew. Without what iOS says it could clear.
    pub fn free(&mut self) -> Result<u64, Trouble> {
        self.run(|mut t| t.desk.free(t.line, &mut t.patience))
    }

    /// What is in a folder, by name. A folder that is not there has nothing in it.
    pub fn list(&mut self, folder: &str) -> Result<Vec<Entry>, Trouble> {
        let path = place(folder)?;
        let mut all = self.run(|mut t| {
            let names = match t.line.one(op::LIST, &[], &path, LIST, &mut t.patience)? {
                Ok(names) => names,
                Err(NOT_THERE | NO_READING) => return Ok(Vec::new()),
                Err(code) => return Err(refused("list a folder", code)),
            };
            let names = names.split(|b| *b == 0);
            let names = names.filter(|n| !matches!(*n, b"" | b"." | b".."));
            let names: Vec<&[u8]> = names.collect();
            let (mut asked, mut out) = (names.iter(), Vec::new());
            let most = if t.single { 1 } else { LOOKS };
            let patience = &mut t.patience.at_most(share(t.single));
            while out.len() < names.len() {
                while t.line.ahead() < most
                    && let Some(name) = asked.next()
                {
                    let path = [&path[..path.len() - 1], b"/", name, b"\0"].concat();
                    t.line.ask(op::ABOUT, &[], &path, &[], SHORT)?;
                }
                let about = match t.line.answer(patience)? {
                    Ok(about) => Some(About::read(&about)),
                    Err(NOT_THERE | NO_READING) => None,
                    Err(_) if t.line.ahead() > 0 => return Err(Broken::Refused.into()),
                    Err(_) => None,
                };
                let name = String::from_utf8_lossy(names[out.len()]).into_owned();
                out.push((name, about));
            }
            Ok(out)
        })?;
        all.sort_by(|a, b| a.0.cmp(&b.0));
        // One that went away in between is left out.
        let entry = |(name, about): (String, Option<About>)| Some(about?.entry(&name));
        Ok(all.into_iter().filter_map(entry).collect())
    }

    /// What there is under this name. `None`: nothing.
    pub fn stat(&mut self, path: &str) -> Result<Option<Entry>, Trouble> {
        let place = place(path)?;
        let about = self.run(|mut t| about(t.line, &place, &mut t.patience))?;
        Ok(about.map(|a| a.entry(last(path))))
    }

    /// Reads a piece of a file that begins at `from`. Says how many bytes it was: fewer than asked for at the end
    /// of the file, and at most sixteen MiB in one call.
    pub fn read(&mut self, path: &str, from: u64, into: &mut [u8]) -> Result<usize, Trouble> {
        let place = place(path)?;
        let most = into.len().min(GULP);
        self.run(|mut t| {
            let patience = &mut t.patience;
            let file = match t.line.open_file(&place, TO_READ, patience)? {
                Ok(file) => file,
                Err(NOT_THERE) => return Err(absent(path).into()),
                Err(code) => return Err(refused("open a file", code)),
            };
            let mut done = 0;
            let pace = Pace::default().at_once(t.single);
            let less = &mut patience.at_most(share(t.single));
            let end = read(t.line, file, from, most as u64, pace, less, |piece| {
                into[done..done + piece.len()].copy_from_slice(piece);
                done += piece.len();
            })?;
            let _ = t.line.one(op::CLOSE, &[file], &[], SHORT, patience)?;
            end.map(|_| done)
                .map_err(|code| refused("read a file", code))
        })
    }

    /// Gives a file another name. Without `asked` only one of our own unfinished files, and never over something
    /// that is there. What the app keeps for itself is refused in any case.
    pub fn rename(&mut self, from: &str, to: &str, asked: bool) -> Result<(), Trouble> {
        let (old, new) = (place(from)?, place(to)?);
        allowed(from, asked)?;
        allowed(to, true)?;
        self.run(|mut t| {
            let patience = &mut t.patience;
            let there = about(t.line, &old, patience)?;
            match (there, about(t.line, &new, patience)?) {
                // The first try had worked when the line broke.
                (None, Some(_)) if t.again => return Ok(()),
                (None, _) => return Err(absent(from).into()),
                (_, Some(other)) if !asked || other.folder => return Err(other.taken(to).into()),
                _ => {}
            }
            let both = [&old[..], &new].concat();
            match t.line.one(op::RENAME, &[], &both, SHORT, patience)? {
                Ok(_) => Ok(()),
                Err(code) => Err(refused("rename a file", code)),
            }
        })
    }

    /// Removes a file, or a folder with nothing in it. Without `asked` only one of our own unfinished files. What
    /// the app keeps for itself is refused in any case. What is not there is no trouble.
    pub fn remove(&mut self, path: &str, asked: bool) -> Result<(), Trouble> {
        let place = place(path)?;
        allowed(path, asked)?;
        self.run(|mut t| {
            match t
                .line
                .one(op::REMOVE, &[], &place, SHORT, &mut t.patience)?
            {
                Ok(_) | Err(NOT_THERE) => Ok(()),
                Err(NOT_EMPTY) => {
                    let text = format!("{path} on the iPhone is not empty. Nothing was changed.");
                    Err(Trouble::Other(text).into())
                }
                Err(code) => Err(refused("remove a file", code)),
            }
        })
    }

    /// Makes a folder, and those it lies in. One that is there already is no trouble.
    pub fn make_folder(&mut self, path: &str) -> Result<(), Trouble> {
        let place = place(path)?;
        allowed(path, true)?;
        self.run(|mut t| {
            match about(t.line, &place, &mut t.patience)? {
                Some(there) if there.folder => return Ok(()),
                Some(other) => return Err(other.taken(path).into()),
                None => {}
            }
            let made = (t.line).one(op::MAKE_FOLDER, &[], &place, SHORT, &mut t.patience)?;
            made.map(drop)
                .map_err(|code| refused("make a folder", code))
        })
    }
}

/// What the phone says about a path. `None`: there is nothing.
pub(crate) fn about(
    line: &mut Afc,
    path: &[u8],
    patience: &mut Patience,
) -> Result<Option<About>, Fault> {
    match line.one(op::ABOUT, &[], path, SHORT, patience)? {
        Ok(about) => Ok(Some(About::read(&about))),
        // Some versions of iOS say it one way, some the other.
        Err(NOT_THERE | NO_READING) => Ok(None),
        Err(code) => Err(refused("look at a file", code)),
    }
}

/// Reads `length` bytes of an open file, several questions ahead, and hands them over as they come. Says how many
/// there were, or the phone's word for "no".
pub(crate) fn read(
    line: &mut Afc,
    file: u64,
    from: u64,
    length: u64,
    pace: Pace,
    patience: &mut Patience,
    mut take: impl FnMut(&[u8]),
) -> Result<Result<u64, u64>, Fault> {
    if let Err(code) = line.one(op::SEEK, &[file, 0, from], &[], SHORT, patience)? {
        return Ok(Err(code));
    }
    let (mut asked, mut got, mut over) = (0, 0, None);
    let mut sizes = std::collections::VecDeque::new();
    loop {
        while over.is_none() && asked < length && sizes.len() < pace.reads {
            let size = (length - asked).min(pace.piece as u64);
            line.ask(op::READ, &[file, size], &[], &[], size as usize)?;
            sizes.push_back(size);
            asked += size;
        }
        let Some(size) = sizes.pop_front() else {
            return Ok(over.unwrap_or(Ok(got)));
        };
        match line.answer(patience)? {
            Ok(piece) if piece.is_empty() => over = over.or(Some(Ok(got))),
            Ok(piece) => {
                take(&piece);
                got += piece.len() as u64;
                // The next answer goes on where this one ended, even if it was a short one.
                asked -= size - piece.len() as u64;
            }
            Err(_) if !sizes.is_empty() => return Err(Broken::Refused.into()),
            Err(code) => over = Some(Err(code)),
        }
    }
}

/// How long to wait for the answer to one of several questions. So there is time left to ask them one at a time.
fn share(single: bool) -> Duration {
    quiet() / if single { 1 } else { 2 }
}

/// The last piece of a path.
pub(crate) fn last(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn absent(path: &str) -> Trouble {
    Trouble::Other(format!("There is no {} on the iPhone.", last(path)))
}

/// The phone said no.
pub(crate) fn refused(what: &str, code: u64) -> Fault {
    note(format!("the phone refused to {what}: {code}"));
    Fault::Is(match code {
        NO_ROOM => Trouble::Full {
            need: FLOOR,
            have: 0,
        },
        _ => Trouble::Other(format!(
            "The iPhone refused to {what}. Unlock it and try again."
        )),
    })
}

/// How the phone's file service calls a path, with the zero it wants at the end. One that leads out of the
/// folder is refused.
pub(crate) fn place(path: &str) -> Result<Vec<u8>, Trouble> {
    let fine = |piece: &str| !matches!(piece, "" | "." | "..") && !piece.contains(['\0', '\\']);
    if path.is_empty() {
        return Ok(b"/Documents\0".to_vec());
    }
    if !path.split('/').all(fine) {
        note("a path that is none");
        let text = format!("The iPhone cannot have a file called {}.", last(path));
        return Err(Trouble::Other(text));
    }
    Ok(format!("/Documents/{path}\0").into_bytes())
}

/// Whether something under this name may be changed at all, and without a person having been asked.
pub(crate) fn allowed(path: &str, asked: bool) -> Result<(), Trouble> {
    let text = if own(path) {
        "This belongs to the saves and settings of BareMetal VI on the iPhone. Nothing was changed."
    } else if !asked && !path.ends_with(COMING) {
        "This file on the iPhone was not made by this program. Nothing was changed."
    } else {
        return Ok(());
    };
    note("something that is not ours was not touched");
    Err(Trouble::Other(text.to_owned()))
}

/// What the app keeps for itself in `Documents`: saves (`baremetal`), settings and notes (`release`), logs, and
/// the files of the test builds. None of it ever comes from a computer over this cable.
fn own(path: &str) -> bool {
    const FOLDERS: [&str; 4] = ["baremetal", "release", "logs", "native-translations"];
    const FILES: [&str; 11] = [
        "baremetal.env",
        "baremetal.toml",
        "phone-defaults.txt",
        "controls.json",
        "prefs.json",
        "title-values.txt",
        "autoboot",
        "server.txt",
        "vpad-pending",
        "keys.txt",
        "offline",
    ];
    let first = path.split('/').next().unwrap_or(path).to_lowercase();
    first.is_empty()
        || first.starts_with('.')
        || FOLDERS.contains(&&*first)
        || FILES.contains(&&*first)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_stay_in_the_folder() {
        assert_eq!(place("").unwrap(), b"/Documents\0");
        assert_eq!(
            place("game+a b.exe.coming").unwrap(),
            b"/Documents/game+a b.exe.coming\0"
        );
        for bad in ["/a", "a/", "a//b", "../a", "a/../b", ".", "a\0b", "a\\b"] {
            assert!(place(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn what_the_app_keeps_for_itself_is_never_touched_and_the_rest_only_when_asked() {
        for own in [
            "baremetal/data/x/saves/one",
            "Release/prefs.json",
            "logs/baremetal.log",
            "baremetal.env",
            ".checked-build",
            "",
        ] {
            assert!(allowed(own, true).is_err(), "{own}");
        }
        for file in ["levels.rpf.gpk", "bootpack/set.json", "releases.gpk"] {
            assert!(allowed(file, false).is_err(), "{file}");
            assert!(allowed(file, true).is_ok(), "{file}");
        }
        assert!(allowed("levels.rpf.gpk.coming", false).is_ok());
        assert!(allowed("baremetal/a.coming", false).is_err());
    }

    #[test]
    fn what_the_phone_says_about_a_file_is_read_whatever_else_it_says() {
        let said = b"st_size\x00123\x00st_blocks\x008\x00st_nlink\x001\x00st_ifmt\0S_IFREG\0\
            st_mtime\x001766480000000000001\x00st_birthtime\x001766470000000000002\x00";
        let expected = About {
            bytes: 123,
            changed: 1_766_480_000_000_000_001,
            born: 1_766_470_000_000_000_002,
            ..About::default()
        };
        assert_eq!(About::read(said), expected);
        assert!(About::read(b"st_ifmt\0S_IFDIR\0").folder);
        assert!(About::read(b"st_ifmt\0S_IFLNK\0LinkTarget\0a\0").link);
        assert_eq!(About::read(b""), About::default());
    }
}
