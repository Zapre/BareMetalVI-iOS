//! One piece of work from its beginning to its end: pack the graphics programs if they are not, copy, check, mend.
//!
//! What it works at is written down in `last.json` until it is done. So the program can be ended at any moment, by
//! whatever, and offers to go on when it is started again.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

use baremetal_json::{Json, object};
use baremetal_setup::hex;

use crate::app::{App, Page, fault, last_words};
use crate::cable::{PhoneInfo, Seen};
use crate::check::{changed_since, check, names, of_other_packs};
use crate::graphics::{self, Loose};
use crate::look;
use crate::make::{self, List, Make, WORK, Which};
use crate::notes::{Beside, Notes, beside};
use crate::pieces::{self, Collected, Entry, Pieces, collect};
use crate::send::{Question, Send};
use crate::sha::sha256;
use crate::system::{self, Awake, Drive, Plugged, drive_of, half_of_the_cores};
use crate::trouble::{CHANGE, Halt, Kind, Trouble};
use crate::work::{Control, Step};
use crate::{cable, files, list, log, say, ways};

/// What the last start was at.
const LAST: &str = "last.json";
/// How long to wait before something that is away is looked for again.
pub const AGAIN: Duration = Duration::from_secs(1);
/// A question that has not been there for so long was not read yet: whoever presses meant something else.
pub const QUIET: Duration = Duration::from_millis(if cfg!(test) { 60 } else { 500 });

/// What a set is made of.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    Pieces {
        pieces: Pieces,
        loose: Option<Loose>,
    },
    /// A finished set.
    Set(PathBuf),
}

/// Where it goes.
#[derive(Clone, Debug, PartialEq)]
pub enum To {
    Phone,
    /// The set's own folder.
    Folder(PathBuf),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Job {
    pub from: Source,
    pub to: To,
    /// Nothing is copied: the set in the folder is compared with its list.
    pub only_check: bool,
    /// Only what is damaged in the set in the folder is written again.
    pub repair: bool,
    /// The time that goes into the list. It stays the same when the copy goes on.
    pub made: String,
    /// The number of the set in its folder (`set.json.work`), as soon as it has one. Another drive with the same
    /// letter does not have it.
    pub number: Option<String>,
    /// The hash of the finished list that was in the folder when this began, if there was one.
    pub list: Option<String>,
}

/// How work ended.
#[derive(Clone, Debug, PartialEq)]
pub enum End {
    Done {
        files: usize,
        bytes: u64,
        checked: bool,
        mended: usize,
    },
    Stopped,
    Trouble(Trouble),
}

/// A question that waits for its answer.
pub struct Asked {
    /// Its own number. An answer names it, so that none ever counts for another question.
    pub number: u64,
    pub since: Instant,
    pub what: Question,
}

/// Work that runs or ran.
pub struct Work {
    pub job: Job,
    pub control: Arc<Control>,
    /// The steps of its bar.
    pub steps: Vec<Step>,
    /// What it waits for.
    pub waits: Option<Trouble>,
    pub question: Option<Asked>,
    pub answer: Option<bool>,
    pub end: Option<End>,
    /// The set is damaged, and what it was made from is on this computer.
    pub mends: bool,
    /// What the iPhone is called.
    pub phone: Option<String>,
}

impl Work {
    fn new(job: Job) -> Work {
        Work {
            job,
            control: Arc::default(),
            steps: Vec::new(),
            waits: None,
            question: None,
            answer: None,
            end: None,
            mends: false,
            phone: None,
        }
    }

    /// Takes the answer to the question with this number.
    pub fn answered(&mut self, number: u64, yes: bool) {
        let this = |q: &Asked| q.number == number && q.since.elapsed() >= QUIET;
        if self.answer.is_none() && self.question.as_ref().is_some_and(this) {
            self.answer = Some(yes);
        }
    }

    pub fn trouble(&self) -> Option<&Trouble> {
        match &self.end {
            Some(End::Trouble(trouble)) => Some(trouble),
            _ => None,
        }
    }
}

impl Job {
    pub fn copy(from: Source, to: To) -> Job {
        Job {
            from,
            to,
            only_check: false,
            repair: false,
            made: log::now(),
            number: None,
            list: None,
        }
    }

    pub fn check(folder: PathBuf) -> Job {
        Job {
            only_check: true,
            ..Job::copy(Source::Set(folder.clone()), To::Folder(folder))
        }
    }

    /// `from`: what the set in `folder` was made of.
    pub fn repair(from: Source, folder: PathBuf) -> Job {
        Job {
            repair: true,
            ..Job::copy(from, To::Folder(folder))
        }
    }

    /// The folder of the set that is damaged if this ends so: the one that is written, or the one that is copied on.
    pub fn damaged(&self) -> Option<&Path> {
        match (&self.from, &self.to) {
            (Source::Set(folder), _) | (_, To::Folder(folder)) => Some(folder),
            _ => None,
        }
    }

    fn json(&self) -> Json {
        let word = |w: &Option<String>| w.as_deref().map_or(Json::Null, Json::from);
        let path = |p: &Path| Json::from(p.display().to_string());
        let maybe = |p: Option<&PathBuf>| p.map_or(Json::Null, |p| path(p));
        let from = match &self.from {
            Source::Set(folder) => object([("set", path(folder))]),
            Source::Pieces { pieces, loose } => object([
                ("game", maybe(pieces.game.as_ref())),
                (
                    "packs",
                    pieces
                        .packs
                        .iter()
                        .map(|p| path(p))
                        .collect::<Vec<_>>()
                        .into(),
                ),
                ("films", maybe(pieces.films.as_ref())),
                ("graphics", maybe(pieces.graphics.as_ref())),
                ("loose", maybe(loose.as_ref().map(|l| &l.folder))),
            ]),
        };
        object([
            ("version", 1u64.into()),
            ("from", from),
            (
                "to",
                match &self.to {
                    To::Phone => Json::Null,
                    To::Folder(home) => path(home),
                },
            ),
            ("made", self.made.as_str().into()),
            ("number", word(&self.number)),
            ("list", word(&self.list)),
        ])
    }

    fn read(text: &str) -> Option<Job> {
        let note = Json::parse(text).ok()?;
        let path =
            |from: &Json, name: &str| from.get(name).and_then(Json::as_str).map(PathBuf::from);
        let word = |name: &str| note.get(name).and_then(Json::as_str).map(str::to_owned);
        let from = note.get("from")?;
        let source = match path(from, "set") {
            Some(folder) => Source::Set(folder),
            None => Source::Pieces {
                pieces: Pieces {
                    game: path(from, "game"),
                    packs: from
                        .get("packs")?
                        .as_list()?
                        .iter()
                        .filter_map(|p| Some(PathBuf::from(p.as_str()?)))
                        .collect(),
                    films: path(from, "films"),
                    graphics: path(from, "graphics"),
                },
                loose: match path(from, "loose") {
                    // Away: then it is no copy that could go on.
                    Some(folder) => Some(Loose::read(&folder)?),
                    None => None,
                },
            },
        };
        Some(Job {
            from: source,
            to: path(&note, "to").map_or(To::Phone, To::Folder),
            only_check: false,
            repair: false,
            made: word("made")?,
            number: word("number"),
            list: word("list"),
        })
    }

    /// The copy that an earlier start did not finish.
    pub fn remembered(own: &Path) -> Option<Job> {
        Job::read(&files::read_text(&own.join(LAST)).ok()?)
    }

    fn remember(&self, own: &Path) {
        // Only a note: without it the person chooses once more, and the copy still goes on where it was.
        _ = files::write_whole(&own.join(LAST), &self.json().to_string());
    }

    pub fn forget(own: &Path) {
        _ = std::fs::remove_file(own.join(LAST));
    }
}

impl App {
    /// Starts a piece of work, one at a time.
    pub fn begin(self: &Arc<App>, job: Job) -> Result<(), String> {
        let control = self.change(|s| {
            if s.running().is_some() {
                return Err("A copy is running already.".to_owned());
            }
            let work = Work::new(job.clone());
            let control = work.control.clone();
            #[cfg(test)]
            control.pause(s.held);
            (s.work, s.page, s.sheet, s.last) = (Some(work), Page::Work, None, None);
            Ok(control)
        })?;
        if !job.only_check && !job.repair {
            job.remember(&self.own);
        }
        let (app, at_work) = (self.clone(), control.clone());
        std::thread::spawn(move || app.stay_awake(&at_work));
        let app = self.clone();
        std::thread::spawn(move || {
            app.log.say(&format!("begins: {}", described(&job)));
            let end = catch_unwind(AssertUnwindSafe(|| app.run(&job, &control)));
            let end = match end {
                Ok(end) => end,
                Err(panic) => End::Trouble(fault(&last_words(&*panic))),
            };
            app.ended(&job, end);
        });
        Ok(())
    }

    /// Keeps the computer from going to sleep while there is work, and only then: not in a pause.
    fn stay_awake(&self, control: &Arc<Control>) {
        let (mut awake, mut version) = (None, 0);
        while self.read(|s| {
            s.running()
                .is_some_and(|w| Arc::ptr_eq(&w.control, control))
        }) {
            match control.runs() {
                true => _ = awake.get_or_insert_with(Awake::new),
                false => awake = None,
            }
            self.awake.store(awake.is_some(), Relaxed);
            version = self.wait(version, Duration::from_secs(1));
        }
        self.awake.store(false, Relaxed);
    }

    fn ended(&self, job: &Job, end: End) {
        self.log.say(&match &end {
            End::Done {
                files,
                bytes,
                checked,
                mended,
            } => format!(
                "done: {files} files, {}{}, {mended} mended",
                say::gb(*bytes),
                if *checked {
                    ", compared"
                } else {
                    ", not compared"
                }
            ),
            End::Stopped => "stopped".to_owned(),
            End::Trouble(trouble) => format!("trouble {trouble}"),
        });
        let mut set = None;
        if matches!(end, End::Done { .. }) {
            Job::forget(&self.own);
            if let Source::Pieces { loose: Some(_), .. } = &job.from {
                // The set has them now.
                graphics::remove(&self.own.join("graphics"));
            }
            if let To::Folder(home) = &job.to {
                set = look::finished_set(home);
            }
        }
        let damaged = matches!(&end, End::Trouble(t) if t.kind == Kind::Damaged);
        let mends = damaged && !job.repair && self.can_mend(job);
        self.change(|s| {
            (s.page, s.calls) = match &end {
                End::Done { .. } => (Page::Done, true),
                End::Stopped => (Page::Work, false),
                End::Trouble(_) => (Page::Trouble, true),
            };
            if let Some(set) = set {
                // From here on this one is copied on, instead of putting everything together once more.
                s.choice.set = Some(set.clone());
                s.choice.by_hand.set = true;
                s.found.push(look::Found::Set(set));
                s.all = None;
            }
            s.sheet = None;
            if let Some(work) = &mut s.work {
                (work.waits, work.question, work.answer) = (None, None, None);
                (work.end, work.mends) = (Some(end), mends);
            }
        });
    }

    /// Whether the set of this job was made from the files that are chosen now, as far as that is known without
    /// reading them. What is written into it is compared with its list once more.
    fn can_mend(&self, job: &Job) -> bool {
        let choice = &self.read(|s| s.choice.clone());
        let Some((set, _)) = job.damaged().and_then(list::read) else {
            return false;
        };
        let all = collect(&choice.pieces);
        let loose = choice.loose.is_some();
        choice.pieces.game.is_some()
            && !choice.pieces.packs.is_empty()
            && all.is_whole()
            && make::fits(&set.files, &all.entries, loose, Some(&self.memory)) != Which::Other
    }

    fn run(&self, job: &Job, control: &Control) -> End {
        let done = match (&job.to, job.only_check) {
            (To::Folder(home), true) => self.only_check(home, control),
            (To::Folder(home), false) if job.repair => self.mend(job, home, control),
            (To::Folder(home), false) => self.to_folder(job, home, control),
            (To::Phone, _) => self.to_phone(job, control),
        };
        match done {
            Ok(end) => end,
            Err(Halt::Stopped) => End::Stopped,
            Err(Halt::Trouble(trouble)) => End::Trouble(trouble),
        }
    }

    fn steps(&self, control: &Control, steps: &[(Step, u64)]) {
        control.begin(steps);
        self.work(|w| w.steps = steps.iter().map(|(step, _)| *step).collect());
    }

    fn waits(&self, trouble: Option<&Trouble>) {
        let told = self.change(|s| {
            let work = s.work.as_mut()?;
            let news = work.waits.as_ref() != trouble;
            work.waits = trouble.cloned();
            if news && trouble.is_some() {
                s.calls = true;
            }
            news.then_some(())
        });
        if told.is_some() {
            self.log.say(&match trouble {
                Some(trouble) => format!("waits: {trouble}"),
                None => "goes on".to_owned(),
            });
        }
    }

    /// Everything that goes into the set, and the text of its list if it has one. `steps`: what comes after the
    /// packing.
    fn entries(
        &self,
        job: &Job,
        steps: &[Step],
        control: &Control,
    ) -> Result<(Vec<Entry>, Option<String>), Halt> {
        let (pieces, loose) = match &job.from {
            Source::Set(folder) => {
                let (entries, text) = pieces::from_set(folder).ok_or_else(|| not_there(folder))?;
                let bytes = entries.iter().map(|e| e.bytes).sum();
                let steps: Vec<_> = steps.iter().map(|step| (*step, bytes)).collect();
                self.steps(control, &steps);
                return Ok((entries, Some(text)));
            }
            Source::Pieces { pieces, loose } => (pieces, loose),
        };
        let mut pieces = pieces.clone();
        let before = collect(&pieces);
        whole(&before)?;
        let of = |bytes: u64| steps.iter().map(move |step| (*step, bytes));
        let Some(loose) = loose else {
            self.steps(control, &of(before.bytes()).collect::<Vec<_>>());
            return Ok((before.entries, None));
        };
        let to = self.own.join("graphics");
        let packed = loose.is_packed_in(&to);
        let mut all = vec![(Step::Pack, if packed { 0 } else { loose.bytes })];
        all.extend(of(before.bytes() + loose.packed_bytes()));
        self.steps(control, &all);
        if !packed {
            let free = || self.around.free(&to);
            let free: &(dyn Fn() -> Option<u64> + Sync) = &free;
            if let Some(have) = free().filter(|have| *have < loose.packed_bytes()) {
                return Err(Trouble::full(&to, loose.packed_bytes(), have).into());
            }
            control.at("library-cache/entries.bmc");
            loose.pack(&to, half_of_the_cores(), control, free)?;
            self.log
                .say(&format!("{} graphics programs packed", loose.count));
        }
        control.next();
        pieces.graphics = Some(to);
        let after = collect(&pieces);
        whole(&after)?;
        control.of(after.bytes());
        Ok((after.entries, None))
    }

    /// Finds out where the set goes before anything else happens, and keeps it: this very folder on this very drive.
    fn settle<'a>(&self, job: &Job, home: &'a Path, control: &Control) -> Result<Place<'a>, Halt> {
        let (pieces, loose, set) = match &job.from {
            Source::Set(folder) => (&Pieces::default(), None, Some(folder.as_path())),
            Source::Pieces { pieces, loose } => (pieces, loose.as_ref(), None),
        };
        if let Some(why) = ways::not_into(home, pieces, loose, set) {
            // Nothing was begun that could go on.
            Job::forget(&self.own);
            return Err(Trouble::not_here(why, home.display()).into());
        }
        let place = |number: String, list| Place {
            home,
            number: Some(number),
            lists: Vec::from_iter(list),
            made: Some(job.made.clone()),
        };
        // On a drive that is built in, what is not there any more was removed, and nobody can bring it back.
        let drives = self.around.drives();
        let inside = drive_of(&drives, home).is_some_and(|d| d.plugged == Plugged::Inside);
        if let Some(number) = &job.number {
            let mut place = place(number.clone(), job.list.clone());
            if let Source::Set(folder) = &job.from {
                // This list is all that is left of the work when it ends.
                place.lists.extend(hash_of_list(folder));
            }
            if place.is_there() {
                return Ok(place);
            }
            if !inside {
                self.wait_for(&place, control)?;
                return Ok(place);
            }
        }
        let mut last = None;
        let number = loop {
            // Work that was begun earlier goes on, whoever began it.
            let number = match beside(&home.join(WORK)) {
                Beside::Set(Some(number)) => number,
                _ => hex(&system::random()),
            };
            // A finished set is known by its list, and stays finished until something in it is changed.
            if home.join(list::LIST).is_file() {
                break number;
            }
            match make::begin(home, Some(&number)) {
                Ok(_) => break number,
                Err(Halt::Trouble(trouble)) if trouble.kind == Kind::Gone => {
                    self.waits(Some(&trouble));
                    last = Some(trouble);
                    while files::is_gone(home) {
                        control.go()?;
                        control.wait(AGAIN)?;
                    }
                }
                Err(halt) => return Err(halt),
            }
        };
        if last.is_some() {
            self.waits(None);
        }
        let place = place(number.clone(), hash_of_list(home));
        let job = Job {
            number: Some(number),
            list: place.lists.first().cloned(),
            ..job.clone()
        };
        job.remember(&self.own);
        self.work(|w| w.job = job);
        Ok(place)
    }

    fn to_folder(&self, job: &Job, home: &Path, control: &Control) -> Result<End, Halt> {
        let mut place = self.settle(job, home, control)?;
        let (entries, text) = self.entries(job, &[Step::Copy, Step::Check], control)?;
        let drives = self.around.drives();
        let (slow, threads) = (self.is_slow(&drives, home, &entries), half_of_the_cores());
        let free = || self.around.free(home);
        // Once is enough, however often the drive goes away.
        let agreed = AtomicBool::new(false);
        let replaces = || {
            if !agreed.load(Relaxed) {
                if !self.ask(Question::OtherSet(home.to_owned()), control)? {
                    return Err(Halt::Stopped);
                }
                agreed.store(true, Relaxed);
            }
            Ok(())
        };
        let make = Make {
            entries: &entries,
            home,
            sizes: self.sizes,
            lanes: if slow { 1 } else { (threads / 2).clamp(1, 4) },
            control,
            free: &free,
            spare: ways::spare(&drives, home),
            memory: Some(&self.memory),
            number: place.number.as_deref(),
            replaces: &replaces,
        };
        let list = match &text {
            Some(text) => List::Copy(text),
            None => List::New(&job.made),
        };
        let made = self.while_there(&place, control, || make.make(&list))?;
        self.log.say("everything is copied");
        place.lists.extend(hash_of_list(home));
        control.next();
        let threads = if slow { 1 } else { threads };
        let check = || check(home, &made.files, self.sizes.piece, threads, control);
        let (mut checked, mut mended) = (true, 0);
        match self.while_there(&place, control, check) {
            Ok(bad) if bad.is_empty() => {}
            Ok(bad) => {
                self.log.say(&format!(
                    "read back wrong: {}",
                    names(&made.files, &bad).join(", ")
                ));
                let mend = || make.mend(&made.files, &bad, &changed_since);
                self.while_there(&place, control, mend)?;
                mended = bad.len();
            }
            Err(Halt::Stopped) if control.was_skipped() => checked = false,
            Err(halt) => return Err(halt),
        }
        Ok(End::Done {
            files: made.files.len(),
            bytes: made.files.iter().map(|f| f.bytes).sum(),
            checked,
            mended,
        })
    }

    /// Whether a disk that turns is part of it: it reads one file after the other best.
    fn is_slow(&self, drives: &[Drive], home: &Path, entries: &[Entry]) -> bool {
        let turns = |path: &Path| drive_of(drives, path).is_some_and(|d| d.turns);
        turns(home)
            || entries
                .iter()
                .filter_map(|e| e.source.as_deref())
                .any(turns)
    }

    /// Does `work`, and once more when the drive it needs was away and is back.
    fn while_there<T>(
        &self,
        place: &Place,
        control: &Control,
        work: impl Fn() -> Result<T, Halt>,
    ) -> Result<T, Halt> {
        loop {
            match work() {
                Err(Halt::Trouble(trouble)) if trouble.kind == Kind::Gone => {
                    self.waits(Some(&trouble));
                }
                other => return other,
            }
            self.wait_for(place, control)?;
            control.over_again();
        }
    }

    /// Waits for the drive with our set on it. Not just any drive with this letter.
    fn wait_for(&self, place: &Place, control: &Control) -> Result<(), Halt> {
        while !place.is_there() {
            let trouble = match files::is_gone(place.home) {
                true => Trouble::gone(place.home, "there is no such drive"),
                false => Trouble::other_drive(place.home),
            };
            self.waits(Some(&trouble));
            control.go()?;
            control.wait(AGAIN)?;
        }
        self.waits(None);
        Ok(())
    }

    fn only_check(&self, home: &Path, control: &Control) -> Result<End, Halt> {
        let (set, _) = list::read(home).ok_or_else(|| not_there(home))?;
        let place = Place::finished(home);
        let bytes = set.files.iter().map(|f| f.bytes).sum();
        self.steps(control, &[(Step::Check, bytes)]);
        let turns = drive_of(&self.around.drives(), home).is_some_and(|d| d.turns);
        let threads = if turns { 1 } else { half_of_the_cores() };
        let check = || crate::check::only_check(home, &set.files, self.sizes, threads, control);
        self.while_there(&place, control, check)?;
        Ok(End::Done {
            files: set.files.len(),
            bytes,
            checked: true,
            mended: 0,
        })
    }

    /// Compares the set with its list and writes what is wrong anew, from the files it was made of.
    fn mend(&self, job: &Job, home: &Path, control: &Control) -> Result<End, Halt> {
        let (set, _) = list::read(home).ok_or_else(|| not_there(home))?;
        let place = Place::finished(home);
        let (entries, _) = self.entries(job, &[Step::Check, Step::Copy], control)?;
        if make::fits(&set.files, &entries, false, Some(&self.memory)) == Which::Other {
            return Err(Trouble::other_packs("other names, sizes or hashes").into());
        }
        let drives = self.around.drives();
        let slow = self.is_slow(&drives, home, &entries);
        let threads = if slow { 1 } else { half_of_the_cores() };
        let check = || check(home, &set.files, self.sizes.piece, threads, control);
        let bad = self.while_there(&place, control, check)?;
        control.next();
        let bytes = |bad: &crate::check::Bad| -> u64 {
            let file = &set.files[bad.file];
            match bad.parts.is_empty() {
                true => file.bytes,
                false => bad.parts.iter().map(|part| file.span(*part).1).sum(),
            }
        };
        control.of(bad.iter().map(bytes).sum());
        let wrong = names(&set.files, &bad).join(", ");
        self.log.say(&format!("to be written again: {wrong}"));
        let make = Make {
            entries: &entries,
            home,
            sizes: self.sizes,
            lanes: 1,
            control,
            free: &|| self.around.free(home),
            spare: ways::spare(&drives, home),
            memory: Some(&self.memory),
            number: None,
            replaces: &|| Ok(()),
        };
        let mend = || make.mend(&set.files, &bad, &of_other_packs);
        self.while_there(&place, control, mend)?;
        Ok(End::Done {
            files: set.files.len(),
            bytes: set.files.iter().map(|f| f.bytes).sum(),
            checked: true,
            mended: bad.len(),
        })
    }

    fn to_phone(&self, job: &Job, control: &Control) -> Result<End, Halt> {
        let (entries, text) = self.entries(job, &[Step::Copy], control)?;
        let phone = self.phone(control)?;
        // What is on it is noted for each iPhone by itself, without its name or number.
        let path = self.own.join(format!("sent-{}.log", phone.mark));
        let sent = Notes::open(&path).map_err(|e| Trouble::place(&path, &e))?;
        self.work(|w| w.phone = Some(ways::name(&phone)));
        let send = Send {
            cable: self.around.cable(),
            entries: &entries,
            list: match &text {
                Some(text) => List::Copy(text),
                None => List::New(&job.made),
            },
            sizes: self.sizes,
            control,
            memory: &self.memory,
            sent: &sent,
            whose: &phone,
            ask: &|question| self.ask(question, control),
            waits: &|trouble| self.waits(trouble),
            pause: AGAIN,
        };
        send.send()?;
        Ok(End::Done {
            files: entries.len(),
            bytes: entries.iter().map(|e| e.bytes).sum(),
            checked: true,
            mended: 0,
        })
    }

    /// The iPhone on the cable, as soon as there is one with the app on it.
    fn phone(&self, control: &Control) -> Result<PhoneInfo, Halt> {
        loop {
            control.go()?;
            let trouble = match self.around.cable().look() {
                Seen::Ready(phone) => {
                    self.waits(None);
                    return Ok(phone);
                }
                seen => Trouble::phone(&cable::why_not(&seen)),
            };
            if trouble.kind != Kind::Phone {
                return Err(trouble.into());
            }
            self.waits(Some(&trouble));
            control.wait(AGAIN)?;
        }
    }

    /// Asks the person and waits for the answer.
    fn ask(&self, question: Question, control: &Control) -> Result<bool, Halt> {
        self.log.say(&match &question {
            Question::Replace(files) => format!("asks: replace {}", listed(files)),
            Question::Older(files) => format!("asks: remove the older {}", listed(files)),
            Question::OtherSet(home) => format!("asks: replace the set in {}", home.display()),
        });
        self.change(|s| {
            s.calls = true;
            s.sheet = None;
            s.asked += 1;
            if let Some(work) = &mut s.work {
                let asked = Asked {
                    number: s.asked,
                    since: Instant::now(),
                    what: question,
                };
                (work.question, work.answer) = (Some(asked), None);
            }
        });
        loop {
            let answer = self.read(|s| s.work.as_ref().and_then(|w| w.answer));
            if answer.is_some() || control.is_stopped() {
                self.work(|w| (w.question, w.answer) = (None, None));
                let answer = answer.ok_or(Halt::Stopped)?;
                self.log
                    .say(if answer { "answer: yes" } else { "answer: no" });
                return Ok(answer);
            }
            let version = self.read(|s| s.version);
            self.wait(version, Duration::from_millis(500));
        }
    }
}

/// Where a set goes, and what it is known by there after its drive was away.
struct Place<'a> {
    home: &'a Path,
    number: Option<String>,
    /// Hashes of the finished lists that may lie there.
    lists: Vec<String>,
    /// The time in the list this work writes.
    made: Option<String>,
}

impl Place<'_> {
    /// A finished set, which has nothing but its list.
    fn finished(home: &Path) -> Place<'_> {
        Place {
            home,
            number: None,
            lists: Vec::from_iter(hash_of_list(home)),
            made: None,
        }
    }

    fn is_there(&self) -> bool {
        match (beside(&self.home.join(WORK)), &self.number) {
            (Beside::Set(Some(there)), Some(number)) => there == *number,
            _ => list::read(self.home).is_some_and(|(set, text)| {
                self.made.as_ref() == Some(&set.made)
                    || self.lists.contains(&hex(&sha256(text.as_bytes())))
            }),
        }
    }
}

fn hash_of_list(home: &Path) -> Option<String> {
    let text = files::read_text(&home.join(list::LIST)).ok()?;
    Some(hex(&sha256(text.as_bytes())))
}

fn listed(files: &[(String, u64)]) -> String {
    let names: Vec<String> = files
        .iter()
        .map(|(name, bytes)| format!("{name} ({bytes})"))
        .collect();
    names.join(", ")
}

/// Everything has to be there before the first byte is copied.
fn whole(all: &Collected) -> Result<(), Halt> {
    let Some(first) = all.wrong.first() else {
        return Ok(());
    };
    let details: Vec<&str> = all.wrong.iter().map(|w| w.text.as_str()).collect();
    Err(Trouble::new(
        Kind::Source,
        "Something is missing",
        first.text.clone(),
        &format!("Press {CHANGE} and choose the folder with it."),
        details.join(" "),
    )
    .into())
}

fn not_there(set: &Path) -> Trouble {
    Trouble::new(
        Kind::Source,
        "Set not found",
        format!(
            "The game set in {} is not complete any more.",
            set.display()
        ),
        &format!("If its drive is not connected, connect it and try again. Else press {CHANGE}."),
        "no list, or a file of it is missing",
    )
}

fn described(job: &Job) -> String {
    let from = match &job.from {
        Source::Set(folder) => format!("the set in {}", folder.display()),
        Source::Pieces { pieces, loose } => {
            let mut all: Vec<(&str, &Path)> = Vec::new();
            all.extend(pieces.game.iter().map(|p| ("game", p.as_path())));
            all.extend(pieces.packs.iter().map(|p| ("packs", p.as_path())));
            all.extend(pieces.films.iter().map(|p| ("films", p.as_path())));
            let graphics = pieces.graphics.iter().map(|p| ("graphics", p.as_path()));
            all.extend(graphics);
            let loose = loose.iter();
            all.extend(loose.map(|l| ("graphics to pack", l.folder.as_path())));
            let all = all
                .iter()
                .map(|(what, path)| format!("{what} {}", path.display()));
            all.collect::<Vec<_>>().join(", ")
        }
    };
    match (&job.to, job.only_check) {
        (_, true) => format!("check {from}"),
        (To::Folder(home), _) if job.repair => format!("repair {} from {from}", home.display()),
        (To::Phone, _) => format!("{from}, to the iPhone"),
        (To::Folder(home), _) => format!("{from}, into {}", home.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unfinished_copy_is_remembered_to_the_letter() {
        let own = tempfile::tempdir().unwrap();
        assert_eq!(Job::remembered(own.path()), None);
        let pieces = Pieces {
            game: Some("D:\\Games\\\"x\" é".into()),
            packs: vec!["D:\\a".into(), "C:\\b".into()],
            films: None,
            graphics: Some("D:\\g".into()),
        };
        let from = Source::Pieces {
            pieces,
            loose: None,
        };
        for to in [To::Phone, To::Folder("E:\\BareMetal VI game set".into())] {
            for from in [from.clone(), Source::Set("D:\\set".into())] {
                let mut job = Job::copy(from, to.clone());
                if to != To::Phone {
                    (job.number, job.list) = (Some("12ab".to_owned()), Some("34cd".to_owned()));
                }
                job.remember(own.path());
                assert_eq!(Job::remembered(own.path()), Some(job));
            }
        }
        Job::forget(own.path());
        assert_eq!(Job::remembered(own.path()), None);
        std::fs::write(own.path().join(LAST), "{\"version\": 1").unwrap();
        assert_eq!(Job::remembered(own.path()), None);
    }
}
