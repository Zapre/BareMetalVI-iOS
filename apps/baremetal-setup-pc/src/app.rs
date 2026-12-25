//! What the program knows and does. What the window shows follows from [`State`] (`page.rs`). What a person does
//! comes in through [`App::act`]. The work itself runs in a thread of its own (`job.rs`), the window or none.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

use baremetal_json::{Json, object};

use crate::browse::{Browse, For};
use crate::cable::{Cable, Seen};
use crate::choice::{self, Choice};
use crate::graphics::Loose;
use crate::job::{Job, Source, To, Work};
use crate::log::Log;
use crate::look::{self, Found};
use crate::make::{self, Have, Sizes};
use crate::notes::Notes;
use crate::pieces::{self, Collected, Of, Pieces};
use crate::system::{self, Drive};
use crate::ways::{self, Target};
use crate::{files, lock, page, say, trouble};

/// So often the drives and the cable are looked at.
const EVERY: Duration = Duration::from_secs(2);
/// A folder chosen by hand is looked through for no longer than this.
const LOOK_INTO: Duration = Duration::from_secs(20);
/// A folder that is read sooner than this is shown at once. The page says that it waits for any other.
pub const AT_ONCE: Duration = Duration::from_millis(150);
/// What is said of a press that cannot be right.
const ODD: &str = "That did not work. Try again.";

/// What lies outside the program. The tests put something of their own in its place.
pub trait Around: Send + Sync {
    fn drives(&self) -> Vec<Drive>;
    /// Where the search begins.
    fn starts(&self, drives: &[Drive]) -> Vec<PathBuf>;
    fn free(&self, at: &Path) -> Option<u64>;
    fn cable(&self) -> &dyn Cable;
    /// Shows a folder or an address with the program that is there for it.
    fn open(&self, what: &str) -> bool;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Start,
    Where,
    /// A copy runs, is paused, waits or was stopped.
    Work,
    Done,
    Trouble,
}

/// What lies over the page.
#[derive(Clone, Debug, PartialEq)]
pub enum Sheet {
    /// The things of one kind that were found, to choose another one.
    Change(Of),
    /// The finished sets that were found.
    Sets,
    /// What it takes when there are no packs.
    Needed,
    Browse(Browse),
    /// Whether the copy is to be stopped.
    Stop,
}

pub struct State {
    /// The next piece of work begins paused, however quick it is.
    #[cfg(test)]
    pub held: bool,
    /// Instead of [`AT_ONCE`]: on a busy computer even a small folder may take seconds.
    #[cfg(test)]
    pub at_once: Duration,
    pub page: Page,
    /// Counts the changes.
    pub version: u64,
    pub drives: Vec<Drive>,
    /// `None`: not looked at yet.
    pub seen: Option<Seen>,
    pub searching: bool,
    pub found: Vec<Found>,
    /// The archives of every game that was found.
    archives: BTreeMap<PathBuf, Vec<String>>,
    pub choice: Choice,
    /// Everything of the present choice. `None`: it is being put together.
    pub all: Option<Arc<Collected>>,
    /// What each folder has that a set could go into and that is there already.
    pub missing: BTreeMap<PathBuf, Have>,
    pub target: Option<Target>,
    /// The person chose the target, not the program.
    target_by_hand: bool,
    /// The folder on this PC that is offered: the one the set itself goes into.
    pub home: Option<PathBuf>,
    /// A copy that an earlier start of the program did not finish.
    pub last: Option<Job>,
    pub work: Option<Work>,
    pub sheet: Option<Sheet>,
    /// Counts the questions that were asked.
    pub asked: u64,
    /// Counts the looks into folders.
    turn: u64,
    /// Somebody should look at the window: something ended or has to be decided.
    pub calls: bool,
}

impl State {
    pub fn new(last: Option<Job>) -> State {
        State {
            #[cfg(test)]
            held: false,
            #[cfg(test)]
            at_once: Duration::from_secs(60),
            page: Page::Start,
            version: 1,
            drives: Vec::new(),
            seen: None,
            searching: true,
            found: Vec::new(),
            archives: BTreeMap::new(),
            choice: Choice::default(),
            all: None,
            missing: BTreeMap::new(),
            target: None,
            target_by_hand: false,
            home: None,
            last,
            work: None,
            sheet: None,
            asked: 0,
            turn: 0,
            calls: false,
        }
    }

    /// Whether the chooser still shows what this look into a folder was for.
    fn is_at(&self, turn: u64) -> bool {
        matches!(&self.sheet, Some(Sheet::Browse(b)) if b.turn == turn)
    }

    /// How large the set will be, as far as that is known.
    pub fn bytes(&self) -> Option<u64> {
        if let Some(set) = &self.choice.set {
            return Some(set.bytes);
        }
        let more = self.choice.loose.as_ref().map_or(0, Loose::packed_bytes);
        self.all.as_ref().map(|all| all.bytes() + more)
    }

    /// Whether a set can be made of what is chosen.
    pub fn is_whole(&self) -> bool {
        self.choice.set.is_some() || self.all.as_ref().is_some_and(|all| all.is_whole())
    }

    /// Whether it can go on to the next page. While the search is under way the films and the graphics programs may
    /// still turn up, and a set without them would only look finished. The search ends soon by itself.
    pub fn is_ready(&self) -> bool {
        let pieces = &self.choice.pieces;
        let graphics = pieces.graphics.is_some() || self.choice.loose.is_some();
        let all = self.choice.set.is_some() || (pieces.films.is_some() && graphics);
        self.is_whole() && (all || !self.searching)
    }

    /// Work that is not at its end.
    pub fn running(&self) -> Option<&Work> {
        self.work.as_ref().filter(|w| w.end.is_none())
    }

    fn add(&mut self, new: Found) {
        let place = |f: &Found| match f {
            Found::Game(game) => (0, game.folder.clone()),
            Found::Packs(packs) => (1, packs.folder.clone()),
            Found::Films(path, _) => (2, path.clone()),
            Found::Graphics(folder, _) => (3, folder.clone()),
            Found::Loose(loose) => (4, loose.folder.clone()),
            Found::Set(set) => (5, set.folder.clone()),
        };
        let at = place(&new);
        match self.found.iter_mut().find(|old| place(old) == at) {
            Some(old) => *old = new,
            None => self.found.push(new),
        }
    }

    /// Chooses anew after something was found or changed.
    fn decide(&mut self) {
        let before = (self.choice.pieces.clone(), self.choice.set.clone());
        let archives = &self.archives;
        self.choice.decide(&self.found, |game| {
            archives.get(game).cloned().unwrap_or_default()
        });
        if before != (self.choice.pieces.clone(), self.choice.set.clone()) {
            self.all = None;
        }
    }

    /// Follows what is plugged in and how much room there is.
    fn aim(&mut self) {
        let ways = ways::ways(self);
        let still = self.target.as_ref().is_some_and(|target| {
            let mut same = ways.iter().filter(|w| w.target.as_ref() == Some(target));
            same.any(|w| w.can)
        });
        if !still || !self.target_by_hand {
            self.target = ways::best(&ways);
            self.target_by_hand = false;
        }
    }

    /// The folders a set could go into, there or not. Whoever holds the state never looks at a drive: one that is
    /// slow would stop the window.
    fn homes(&self) -> Vec<PathBuf> {
        let plugged = self
            .drives
            .iter()
            .filter(|d| d.plugged == system::Plugged::Usb);
        plugged
            .map(|d| d.root.join(crate::list::NAME))
            .chain(self.home.clone())
            .collect()
    }

    #[cfg(test)]
    pub fn set_of(&mut self, bytes: u64) {
        self.choice.set = Some(look::FoundSet {
            folder: "C:\\Sets\\BareMetal VI game set".into(),
            made: "2026-12-23T16:05+01:00".to_owned(),
            changed: 1,
            files: 96,
            bytes,
        });
    }
}

/// What is changed after a folder was looked into.
type Then = Box<dyn FnOnce(&mut State) + Send>;

pub struct App {
    state: Mutex<State>,
    turned: Condvar,
    pub around: Box<dyn Around>,
    /// The program's own folder.
    pub own: PathBuf,
    pub log: Log,
    pub sizes: Sizes,
    /// Hashes of the files sets were made from, so that none is read twice.
    pub memory: Notes,
    /// The computer is kept from going to sleep now.
    pub awake: AtomicBool,
    over: AtomicBool,
    began: Instant,
}

impl App {
    /// `own`: the folder for its notes. Nobody else may use it at the same time.
    pub fn new(own: &Path, around: Box<dyn Around>, sizes: Sizes) -> std::io::Result<Arc<App>> {
        std::fs::create_dir_all(own)?;
        let log = Log::open(own);
        let memory = Notes::open(&own.join("sources.log"))?.renew()?;
        let last = Job::remembered(own);
        if last.is_some() {
            log.say("the last copy was not finished");
        }
        let app = Arc::new(App {
            state: Mutex::new(State::new(last)),
            turned: Condvar::new(),
            around,
            own: own.to_owned(),
            log,
            sizes,
            memory,
            awake: AtomicBool::new(false),
            over: AtomicBool::new(false),
            began: Instant::now(),
        });
        for work in [App::watch, App::collect] {
            let app = app.clone();
            std::thread::spawn(move || work(&app));
        }
        app.search();
        Ok(app)
    }

    pub fn read<T>(&self, how: impl FnOnce(&State) -> T) -> T {
        how(&lock(&self.state))
    }

    pub fn change<T>(&self, how: impl FnOnce(&mut State) -> T) -> T {
        let mut state = lock(&self.state);
        let out = how(&mut state);
        state.version += 1;
        drop(state);
        self.turned.notify_all();
        out
    }

    /// Changes the work that runs, if there is any.
    pub fn work(&self, how: impl FnOnce(&mut Work)) {
        self.change(|s| {
            if let Some(work) = &mut s.work {
                how(work);
            }
        });
    }

    /// Waits up to `time` for another version than `version`, and gives the one there is.
    pub fn wait(&self, version: u64, time: Duration) -> u64 {
        let state = lock(&self.state);
        let (state, _) = self
            .turned
            .wait_timeout_while(state, time, |s| s.version == version && !self.is_over())
            .unwrap_or_else(PoisonError::into_inner);
        state.version
    }

    /// What the window shows.
    pub fn page(&self) -> Json {
        self.read(page::page)
    }

    pub fn is_busy(&self) -> bool {
        self.read(|s| s.running().is_some())
    }

    pub fn is_over(&self) -> bool {
        self.over.load(Relaxed)
    }

    /// Ends everything. Work that runs stops within a second and can go on at the next start.
    pub fn end(&self) {
        self.over.store(true, Relaxed);
        self.read(|s| {
            if let Some(work) = s.running() {
                work.control.stop();
            }
        });
        self.turned.notify_all();
    }

    /// Whether somebody has to look at the window. Asked once, it is forgotten.
    pub fn calls(&self) -> bool {
        std::mem::take(&mut lock(&self.state).calls)
    }

    // ---- Threads

    fn search(self: &Arc<App>) {
        self.change(|s| s.searching = true);
        let app = self.clone();
        std::thread::spawn(move || {
            let drives = app.around.drives();
            let starts = app.around.starts(&drives);
            let how = look::search(&starts, look::LONGEST, &app.over, &|found| app.found(found));
            app.log.say(&format!(
                "looked at {} folders in {:.1} s{}",
                how.folders,
                how.took.as_secs_f64(),
                if how.all { "" } else { ", not all of them" }
            ));
            app.change(|s| s.searching = false);
        });
    }

    fn found(&self, found: Found) {
        let after = self.began.elapsed().as_secs_f64();
        self.log
            .note(&format!("found after {after:.1} s: {}", described(&found)));
        // A folder with thousands of files is read before anybody has to wait for it.
        let archives = match &found {
            Found::Game(game) => Some((game.folder.clone(), game.archives())),
            _ => None,
        };
        self.change(|s| {
            s.archives.extend(archives);
            s.add(found);
            s.decide();
        });
    }

    /// Puts together what belongs into the set, each time the choice is another one.
    fn collect(self: &Arc<App>) {
        let mut state = lock(&self.state);
        while !self.is_over() {
            let wanted = (state.choice.pieces.clone(), state.choice.set.clone());
            let nothing = wanted.0 == Pieces::default() && wanted.1.is_none();
            if state.all.is_some() || nothing {
                state = self
                    .turned
                    .wait_timeout(state, Duration::from_secs(1))
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
                continue;
            }
            drop(state);
            let all = match &wanted.1 {
                Some(set) => Collected {
                    entries: pieces::from_set(&set.folder).map_or(Vec::new(), |(e, _)| e),
                    ..Collected::default()
                },
                None => pieces::collect(&wanted.0),
            };
            let set = wanted.1.as_ref().map(|s| s.folder.as_path());
            let missing = self.missing(self.read(State::homes), &all, set);
            self.change(|s| {
                if (&s.choice.pieces, &s.choice.set) == (&wanted.0, &wanted.1) {
                    s.all = Some(Arc::new(all));
                    s.missing = missing;
                    s.aim();
                }
            });
            state = lock(&self.state);
        }
    }

    /// Looks at the drives and at the cable, again and again.
    fn watch(self: &Arc<App>) {
        while !self.is_over() {
            let began = Instant::now();
            let drives = self.around.drives();
            // While a file is on its way over the cable there is nothing new to see, and nobody should ask.
            let sends = self.read(|s| s.running().is_some_and(|w| w.job.to == To::Phone));
            let seen = (!sends).then(|| self.around.cable().look());
            let set = |s: &State| s.choice.set.as_ref().map(|set| set.folder.clone());
            let (homes, all, set) = self.read(|s| (s.homes(), s.all.clone(), set(s)));
            let missing = all.map_or_else(BTreeMap::new, |all| {
                self.missing(homes, &all, set.as_deref())
            });
            let now = lock(&self.state);
            let same = now.drives == drives
                && (seen.is_none() || now.seen == seen)
                && now.missing == missing
                && now.home.is_some();
            drop(now);
            if !same {
                self.see(drives, seen, missing);
            }
            let rest = EVERY.saturating_sub(began.elapsed());
            let state = lock(&self.state);
            _ = self
                .turned
                .wait_timeout_while(state, rest, |_| !self.is_over());
        }
    }

    /// For each of the folders that is there already: what it has of the set. `set`: the folder of the one that is to
    /// be copied.
    fn missing(
        &self,
        homes: Vec<PathBuf>,
        all: &Collected,
        set: Option<&Path>,
    ) -> BTreeMap<PathBuf, Have> {
        let there = homes.into_iter().filter(|home| home.is_dir());
        let look = |home: PathBuf| {
            let have = Have {
                missing: make::missing(&all.entries, &home),
                set: make::which(&all.entries, &home, Some(&self.memory)),
                itself: set.is_some_and(|set| files::same(set, &home)),
            };
            (home, have)
        };
        there.map(look).collect()
    }

    fn see(&self, drives: Vec<Drive>, seen: Option<Seen>, missing: BTreeMap<PathBuf, Have>) {
        let word = |seen: &Seen| match seen {
            Seen::NoService => "no service",
            Seen::NoPhone => "no iPhone",
            Seen::Locked => "locked",
            Seen::NotTrusted => "not trusted",
            Seen::NoApp(_) => "without the app",
            Seen::Ready(_) => "ready",
        };
        let proposed = ways::proposed_folder(&drives, system::home().as_deref());
        let proposed = proposed.map(|folder| ways::home_in(&folder));
        let (told, plugged) = self.change(|s| {
            let before = s.seen.as_ref().map(word);
            let now = seen.as_ref().map(word);
            let other = |a: &[Drive], b: &[Drive]| {
                a.len() != b.len()
                    || a.iter()
                        .zip(b)
                        .any(|(a, b)| (&a.root, &a.format) != (&b.root, &b.format))
            };
            let plugged = other(&s.drives, &drives).then(|| drives.clone());
            s.drives = drives;
            s.seen = seen.or_else(|| s.seen.take());
            s.missing = missing;
            s.home = s.home.take().or(proposed);
            s.aim();
            (now.filter(|now| before != Some(now)), plugged)
        });
        if let Some(told) = told {
            self.log.say(&format!("cable: {told}"));
        }
        for drive in plugged.into_iter().flatten() {
            self.log.say(&format!(
                "drive {} {} {:?}{}, {} of {} free",
                drive.name(),
                drive.format,
                drive.plugged,
                if drive.turns { ", turns" } else { "" },
                say::gb(drive.free),
                say::gb(drive.total)
            ));
        }
    }

    // ---- What a person does

    /// One press of a button. Gives what the page needs to know at once, else nothing; an error is a sentence for
    /// the person.
    pub fn act(self: &Arc<App>, what: &Json) -> Result<Json, String> {
        let text = |name: &str| what.get(name).and_then(Json::as_str).unwrap_or_default();
        let number = |name: &str| what.get(name).and_then(Json::as_u64).map(|n| n as usize);
        match text("do") {
            "next" => self.change(|s| {
                if !s.is_ready() {
                    return Err("Something is still missing.".to_owned());
                }
                s.aim();
                (s.page, s.sheet) = (Page::Where, None);
                Ok(())
            })?,
            "back" => self.change(|s| {
                if s.running().is_some() {
                    return;
                }
                if s.page == Page::Done {
                    // What comes now goes somewhere else.
                    s.target_by_hand = false;
                }
                s.page = match s.page {
                    Page::Work | Page::Trouble | Page::Done if s.is_whole() => Page::Where,
                    _ => Page::Start,
                };
                s.sheet = None;
                s.aim();
            }),
            "close" => self.change(|s| s.sheet = None),
            "needed" => self.show_sheet(Sheet::Needed),
            "sets" => self.show_sheet(Sheet::Sets),
            "change" => self.show_sheet(Sheet::Change(of(text("of"))?)),
            "take" => self.take(text("of"), number("n").unwrap_or(usize::MAX))?,
            "without-graphics" => self.change(|s| {
                s.choice.without_graphics();
                (s.sheet, s.all) = (None, None);
            }),
            "new-set" => self.change(|s| {
                s.choice.by_hand.set = true;
                (s.choice.set, s.sheet) = (None, None);
                s.all = None;
            }),
            "browse" => {
                let browse = Browse::begin(For::named(text("of")).ok_or(ODD)?);
                self.look_into(browse, None)?;
            }
            "into" => {
                let path = PathBuf::from(text("path").trim().trim_matches('"'));
                self.look_into(self.browse()?, Some(path))?;
            }
            "up" => {
                let browse = self.browse()?;
                let up = browse.at.as_deref().and_then(Path::parent);
                let up = up.map(Path::to_owned);
                self.look_into(browse, up)?;
            }
            "choose" => self.choose()?,
            "search" => {
                if !self.read(|s| s.searching) {
                    self.search();
                }
                self.change(|s| s.sheet = None);
            }
            "pick" => self.change(|s| {
                let ways = ways::ways(s);
                let id = text("id");
                let way = ways
                    .iter()
                    .filter(|w| w.can)
                    .filter_map(|w| w.target.as_ref());
                if let Some(target) = way.clone().find(|t| t.id() == id) {
                    (s.target, s.target_by_hand) = (Some(target.clone()), true);
                }
            }),
            "begin" => self.begin_chosen()?,
            "check" => {
                let set = self.read(|s| s.choice.set.clone());
                let set = set.ok_or("There is no game set to check.")?;
                self.begin(Job::check(set.folder))?;
            }
            "again" => {
                let job = self.read(|s| s.work.as_ref().map(|w| w.job.clone()));
                self.begin(job.ok_or("There is nothing to go on with.")?)?;
            }
            "repair" => {
                let job = self.read(|s| {
                    let work = s.work.as_ref().filter(|w| w.mends)?;
                    let from = Source::Pieces {
                        pieces: s.choice.pieces.clone(),
                        loose: s.choice.loose.clone(),
                    };
                    Some(Job::repair(from, work.job.damaged()?.to_owned()))
                });
                self.begin(job.ok_or("There is nothing to repair.")?)?;
            }
            "resume-last" => {
                let job = self.read(|s| s.last.clone());
                self.begin(job.ok_or("There is nothing to go on with.")?)?;
            }
            "forget-last" => {
                Job::forget(&self.own);
                self.change(|s| s.last = None);
            }
            "pause" | "go" | "skip" => self.read(|s| {
                if let Some(work) = s.running() {
                    match text("do") {
                        "skip" => work.control.skip(),
                        on => work.control.pause(on == "pause"),
                    }
                }
            }),
            // A check changes nothing, so there is nothing to ask.
            "stop" => self.change(|s| match s.running() {
                Some(work) if work.job.only_check => work.control.stop(),
                Some(_) => s.sheet = Some(Sheet::Stop),
                None => {}
            }),
            "stop-yes" => self.change(|s| {
                s.sheet = None;
                if let Some(work) = s.running() {
                    work.control.stop();
                }
            }),
            "yes" | "no" => {
                let number = what.get("n").and_then(Json::as_u64).unwrap_or(0);
                self.work(|w| w.answered(number, text("do") == "yes"));
            }
            "details" => return Ok(object([("text", self.details().into())])),
            "open-folder" => {
                let folder = self.read(|s| match s.work.as_ref().map(|w| &w.job.to) {
                    Some(To::Folder(home)) => Some(home.display().to_string()),
                    _ => None,
                });
                if !folder.is_some_and(|f| self.around.open(&f)) {
                    return Err("The folder cannot be shown.".to_owned());
                }
            }
            "store" => {
                if !self
                    .around
                    .open("ms-windows-store://search/?query=Apple%20Devices")
                {
                    return Err("The Microsoft Store cannot be opened.".to_owned());
                }
            }
            "quit" => {
                if self.is_busy() {
                    return Err("A copy is running.".to_owned());
                }
                self.log.say("closed by hand");
                self.end();
            }
            _ => return Err(ODD.to_owned()),
        }
        // What was just pressed shows at once, also where only the work itself was told.
        self.change(|_| ());
        Ok(Json::Null)
    }

    fn show_sheet(&self, sheet: Sheet) {
        self.change(|s| s.sheet = Some(sheet));
    }

    fn browse(&self) -> Result<Browse, String> {
        self.read(|s| match &s.sheet {
            Some(Sheet::Browse(browse)) => Ok(browse.clone()),
            _ => Err(ODD.to_owned()),
        })
    }

    /// Opens a folder in the chooser. A drive can take half a minute until it says that it is not there, so nobody
    /// waits for it: the page says what happens, and can be closed.
    fn look_into(self: &Arc<App>, browse: Browse, at: Option<PathBuf>) -> Result<(), String> {
        let asked = at.clone();
        let app = self.clone();
        let from = browse.clone();
        self.at_once(browse, at, move || {
            if let Some(at) = asked.as_deref().filter(|p| !p.is_absolute() || !p.is_dir()) {
                app.log.note(&format!("no such folder: {}", at.display()));
                return Err("There is no such folder.".to_owned());
            }
            let new = from.into(asked.as_deref(), &*app.around);
            Ok(Box::new(|s: &mut State| s.sheet = Some(Sheet::Browse(new))))
        })
    }

    /// Does `work` beside the page, with `browse` on it, and then changes what it says. If it takes long, the page
    /// shows that it is `at` something. When the chooser was closed or went on meanwhile, it changes nothing.
    fn at_once(
        self: &Arc<App>,
        browse: Browse,
        at: Option<PathBuf>,
        work: impl FnOnce() -> Result<Then, String> + Send + 'static,
    ) -> Result<(), String> {
        let turn = self.change(|s| {
            s.turn += 1;
            s.turn
        });
        let mark = move |s: &mut State| {
            if let Some(Sheet::Browse(now)) = &mut s.sheet {
                now.turn = turn;
            }
        };
        #[cfg(not(test))]
        let at_once = AT_ONCE;
        #[cfg(test)]
        let at_once = self.read(|s| s.at_once);
        let (tell, told) = mpsc::channel();
        std::thread::spawn(move || _ = tell.send(work()));
        if let Ok(said) = told.recv_timeout(at_once) {
            let then = said?;
            self.change(|s| {
                then(s);
                mark(s);
            });
            return Ok(());
        }
        self.show_sheet(Sheet::Browse(Browse {
            at: at.or_else(|| browse.at.clone()),
            busy: true,
            said: None,
            turn,
            ..browse.clone()
        }));
        let app = self.clone();
        std::thread::spawn(move || {
            let said = told.recv().unwrap_or_else(|_| Err(ODD.to_owned()));
            app.change(|s| {
                if !s.is_at(turn) {
                    return;
                }
                match said {
                    Ok(then) => {
                        then(s);
                        mark(s);
                    }
                    Err(said) => {
                        s.sheet = Some(Sheet::Browse(Browse {
                            busy: false,
                            said: Some(said),
                            turn,
                            ..browse
                        }));
                    }
                }
            });
        });
        Ok(())
    }

    /// Takes one of the things that were found.
    fn take(&self, of: &str, n: usize) -> Result<(), String> {
        self.change(|s| {
            let found = &s.found;
            let choice = &mut s.choice;
            let took = match of {
                "game" => choice::games(found).nth(n).map(|g| {
                    choice.pieces.game = Some(g.folder.clone());
                    choice.by_hand.game = true;
                }),
                "packs" => choice::packs(found).nth(n).map(|p| {
                    choice.pieces.packs = vec![p.folder.clone()];
                    choice.by_hand.packs = true;
                }),
                "films" => choice::films(found).nth(n).map(|(path, _)| {
                    choice.pieces.films = Some(path.clone());
                    choice.by_hand.films = true;
                }),
                "graphics" => {
                    let packed: Vec<_> = choice::packed_graphics(found).collect();
                    let took = match packed.get(n) {
                        Some((folder, _)) => Some((Some((*folder).clone()), None)),
                        None => choice::loose_graphics(found)
                            .nth(n.wrapping_sub(packed.len()))
                            .map(|l| (None, Some(l.clone()))),
                    };
                    took.map(|(packed, loose)| {
                        (choice.pieces.graphics, choice.loose) = (packed, loose);
                        choice.by_hand.graphics = true;
                    })
                }
                "set" => choice::sets(found).nth(n).map(|set| {
                    choice.set = Some(set.clone());
                    choice.by_hand.set = true;
                }),
                _ => None,
            };
            took.ok_or("This is not there any more.")?;
            if of != "set" && s.choice.set.is_some() {
                (s.choice.set, s.choice.by_hand.set) = (None, true);
            }
            (s.all, s.sheet) = (None, None);
            s.decide();
            Ok(())
        })
    }

    /// Uses the folder that is open in the chooser: looks through it and takes what belongs there.
    fn choose(self: &Arc<App>) -> Result<(), String> {
        let browse = self.browse()?;
        let folder = browse.at.clone().ok_or("Choose a folder first.")?;
        if browse.busy {
            return Err("This folder is still looked through.".to_owned());
        }
        if browse.of == For::Place {
            let app = self.clone();
            let choice = self.read(|s| s.choice.clone());
            return self.at_once(browse, None, move || {
                let home = ways::home_in(&folder);
                let set = choice.set.as_ref().map(|s| s.folder.as_path());
                let (pieces, loose) = match set {
                    // What it was made from may be anywhere.
                    Some(_) => (&Pieces::default(), None),
                    None => (&choice.pieces, choice.loose.as_ref()),
                };
                if let Some(why) = ways::not_into(&home, pieces, loose, set) {
                    let said = format!("{why} Choose another one.");
                    return Ok(Box::new(move |s: &mut State| {
                        if let Some(Sheet::Browse(now)) = &mut s.sheet {
                            (now.busy, now.said) = (false, Some(said));
                        }
                    }));
                }
                app.log
                    .say(&format!("the set goes into {}", home.display()));
                Ok(Box::new(move |s: &mut State| {
                    s.home = Some(home);
                    (s.target, s.target_by_hand) = (Some(Target::Folder), true);
                    s.sheet = None;
                    s.missing.clear();
                    s.aim();
                }))
            });
        }
        let turn = self.change(|s| {
            s.turn += 1;
            s.sheet = Some(Sheet::Browse(Browse {
                busy: true,
                turn: s.turn,
                ..browse.clone()
            }));
            s.turn
        });
        let browse = Browse { turn, ..browse };
        let app = self.clone();
        std::thread::spawn(move || {
            let found = Mutex::new(Vec::new());
            let tell = |f| lock(&found).push(f);
            look::search(std::slice::from_ref(&folder), LOOK_INTO, &app.over, &tell);
            let found = std::mem::take(&mut *lock(&found));
            app.take_from(&browse, found);
        });
        Ok(())
    }

    pub fn take_from(&self, browse: &Browse, found: Vec<Found>) {
        let archives: Vec<(PathBuf, Vec<String>)> = choice::games(&found)
            .map(|g| (g.folder.clone(), g.archives()))
            .collect();
        for found in &found {
            self.log
                .say(&format!("chosen by hand: {}", described(found)));
        }
        self.change(|s| {
            if !s.is_at(browse.turn) {
                // The chooser was closed: nothing was chosen.
                return;
            }
            s.archives.extend(archives);
            // Only what lies in this folder is chosen from, then it stays chosen.
            let mut here = Choice::default();
            here.pieces.game = s
                .choice
                .pieces
                .game
                .clone()
                .filter(|_| browse.of != For::Game);
            here.by_hand.game = browse.of != For::Game;
            let known = &s.archives;
            here.decide(&found, |g| known.get(g).cloned().unwrap_or_default());
            let (choice, new) = (&mut s.choice, here.pieces);
            let set = choice::sets(&found).next().cloned();
            let took = match browse.of {
                For::Game => new.game.map(|game| {
                    (choice.pieces.game, choice.by_hand.game) = (Some(game), true);
                }),
                For::Packs => (!new.packs.is_empty()).then(|| {
                    (choice.pieces.packs, choice.by_hand.packs) = (new.packs, true);
                }),
                For::MorePacks => (!new.packs.is_empty()).then(|| {
                    let new = new
                        .packs
                        .into_iter()
                        .filter(|p| !choice.pieces.packs.contains(p));
                    let new: Vec<PathBuf> = new.collect();
                    choice.pieces.packs.extend(new);
                    choice.by_hand.packs = true;
                }),
                For::Films => new.films.map(|films| {
                    (choice.pieces.films, choice.by_hand.films) = (Some(films), true);
                }),
                For::Graphics if new.graphics.is_some() || here.loose.is_some() => {
                    (choice.pieces.graphics, choice.loose) = (new.graphics, here.loose);
                    choice.by_hand.graphics = true;
                    Some(())
                }
                For::Set => set.map(|set| {
                    (choice.set, choice.by_hand.set) = (Some(set), true);
                }),
                _ => None,
            };
            if took.is_none() {
                if let Some(Sheet::Browse(now)) = &mut s.sheet {
                    now.busy = false;
                    now.said = Some(browse.of.nothing_here().to_owned());
                }
                return;
            }
            if browse.of != For::Set && s.choice.set.is_some() {
                (s.choice.set, s.choice.by_hand.set) = (None, true);
            }
            for found in found {
                s.add(found);
            }
            (s.all, s.sheet) = (None, None);
            s.decide();
        });
    }

    // ---- The work

    fn begin_chosen(self: &Arc<App>) -> Result<(), String> {
        let job = self.read(|s| {
            let ways = ways::ways(s);
            let mut can = ways.iter().filter(|w| w.can && w.target.is_some());
            let way = can
                .find(|w| w.target == s.target)
                .ok_or("Choose a place first.")?;
            let to = match &way.target {
                Some(Target::Phone) => To::Phone,
                Some(Target::Drive(root)) => To::Folder(root.join(crate::list::NAME)),
                _ => To::Folder(s.home.clone().ok_or("Choose a folder first.")?),
            };
            let from = match &s.choice.set {
                Some(set) => Source::Set(set.folder.clone()),
                None => Source::Pieces {
                    pieces: s.choice.pieces.clone(),
                    loose: s.choice.loose.clone(),
                },
            };
            Ok::<_, String>(Job::copy(from, to))
        })?;
        self.begin(job)
    }

    /// The text for whoever has to find out why something did not work.
    fn details(&self) -> String {
        let trouble = self.read(|s| {
            let work = s.work.as_ref()?;
            let trouble = work.trouble().or(work.waits.as_ref())?;
            Some(format!("{}\n{trouble}\n", trouble.title))
        });
        let mut out = format!("BareMetal VI Setup {}\n", env!("CARGO_PKG_VERSION"));
        out += &trouble.map_or(String::new(), |t| self.log.clean_lines(&t));
        for (title, lines) in [("Log", self.log.last(80)), ("Cable", crate::cable::notes())] {
            if !lines.is_empty() {
                out += &format!("\n{title}\n{}\n", lines.join("\n"));
            }
        }
        out
    }
}

fn of(name: &str) -> Result<Of, String> {
    match name {
        "game" => Ok(Of::Game),
        "packs" => Ok(Of::Packs),
        "films" => Ok(Of::Films),
        "graphics" => Ok(Of::Graphics),
        _ => Err(ODD.to_owned()),
    }
}

/// For the log.
fn described(found: &Found) -> String {
    match found {
        Found::Game(game) => {
            let state = if game.is_right() {
                "right"
            } else {
                "not the right one"
            };
            format!("game in {}, {state}", game.folder.display())
        }
        Found::Packs(packs) => format!(
            "{} packs in {}, {}, {} not finished{}",
            packs.packs.len(),
            packs.folder.display(),
            say::gb(packs.bytes()),
            packs.packs.iter().filter(|p| p.wrong.is_some()).count(),
            if packs.is_slow() { ", older form" } else { "" }
        ),
        Found::Films(path, films) => format!("{} films in {}", films.count, path.display()),
        Found::Graphics(folder, count) => {
            format!("{count} graphics programs, packed, in {}", folder.display())
        }
        Found::Loose(loose) => {
            format!(
                "{} graphics programs, not packed, in {}",
                loose.count,
                loose.folder.display()
            )
        }
        Found::Set(set) => format!(
            "set of {} files, {}, in {}",
            set.files,
            say::gb(set.bytes),
            set.folder.display()
        ),
    }
}

/// What a panic said.
pub fn last_words(panic: &(dyn std::any::Any + Send)) -> String {
    let text = panic.downcast_ref::<String>().cloned();
    text.or_else(|| panic.downcast_ref::<&str>().map(|s| (*s).to_owned()))
        .unwrap_or_else(|| "no words".to_owned())
}

/// A fault of the program itself.
pub fn fault(detail: &str) -> trouble::Trouble {
    trouble::Trouble::new(
        trouble::Kind::Other,
        "Something went wrong",
        "The program made a mistake and stopped this copy.",
        "Try again. What is copied stays. If it happens again, press Copy details and pass them on.",
        detail,
    )
}
