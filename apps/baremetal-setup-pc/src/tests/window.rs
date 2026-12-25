//! The program as a person meets it: what its page shows, what a press does, and who else may talk to it.

use std::io::{Read as _, Write as _};
use std::net::TcpStream;
use std::ops::Deref;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use baremetal_json::{Json, object};

use super::{MIB, MadeUp, SMALL, noise, pack, put};
use crate::app::{AT_ONCE, App, Sheet, State};
use crate::around;
use crate::cable::{self, stand_in::Folder};
use crate::job::End;
use crate::list;
use crate::look::Found;
use crate::server::Server;
use crate::system::{Drive, Plugged};
use crate::trouble::{Trouble, root_of};

struct Try {
    app: Running,
    phone: Folder,
    made_up: MadeUp,
}

/// The program, until the end of a test or of its own.
struct Running {
    app: Arc<App>,
    /// Those who keep it for ever: a server waits for the next request and never writes anything.
    servers: usize,
}

impl Deref for Running {
    type Target = Arc<App>;

    fn deref(&self) -> &Arc<App> {
        &self.app
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.app.end();
        // Nothing may still write into the folder when it goes.
        let end = Instant::now() + Duration::from_secs(20);
        while Arc::strong_count(&self.app) > 1 + self.servers && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

const GB: u64 = 1_000_000_000;

impl Try {
    /// The program, started on a computer with the made-up game.
    fn new() -> Try {
        Try::with(|_| ())
    }

    fn with(before: impl FnOnce(&MadeUp)) -> Try {
        let made_up = MadeUp::new();
        before(&made_up);
        Try::on(made_up)
    }

    fn on(made_up: MadeUp) -> Try {
        std::fs::create_dir_all(made_up.path("phone")).unwrap();
        let phone = Folder::new(&made_up.path("phone"));
        phone.set(|how| {
            how.part = SMALL.part;
            how.state = "no-phone".to_owned();
        });
        let around = around::MadeUp::new(vec![made_up.path("")], phone.clone());
        let app = App::new(&made_up.path("own"), Box::new(around), SMALL).unwrap();
        let app = Running { app, servers: 0 };
        Try {
            app,
            phone,
            made_up,
        }
    }

    /// The program ends and is started again on the same computer.
    fn again(self) -> Try {
        let Try { app, made_up, .. } = self;
        drop(app);
        Try::on(made_up)
    }

    /// Waits until the page is as wanted.
    fn until(&self, what: &str, wanted: impl Fn(&Json) -> bool) -> Json {
        let end = Instant::now() + Duration::from_secs(150);
        let mut version = 0;
        loop {
            let page = self.app.page();
            if wanted(&page) {
                return page;
            }
            assert!(Instant::now() < end, "{what}: {}", page.pretty());
            version = self.app.wait(version, Duration::from_millis(50));
        }
    }

    fn until_page(&self, name: &str) -> Json {
        self.until(name, |p| text(p, "page") == name)
    }

    /// The first page, with everything on it.
    fn found(&self) -> Json {
        self.until("all found", |p| {
            p.at("main.off") == Some(&Json::Bool(false))
        })
    }

    fn searched(&self) {
        self.until("the search is over", |_| !self.app.read(|s| s.searching));
    }

    fn press(&self, button: &Json) -> Result<Json, String> {
        assert_eq!(button.get("off"), Some(&Json::Bool(false)), "{button}");
        self.app.act(button.get("act").unwrap())
    }

    /// Presses the button with this name, wherever it is on the page.
    fn click(&self, title: &str) {
        let page = self.app.page();
        if page.at("sheet.asks") == Some(&Json::Bool(true)) {
            // Nobody has read a question that has only just come, and no answer counts.
            std::thread::sleep(crate::job::QUIET);
        }
        let mut all = Vec::new();
        everything(&page, &mut all);
        let is = |b: &&Json| b.get("act").is_some() && text(b, "title") == title;
        let button = all.into_iter().find(is);
        let button = button.unwrap_or_else(|| panic!("no button {title}: {}", page.pretty()));
        self.press(button)
            .unwrap_or_else(|e| panic!("{title}: {e}"));
    }

    fn drive(&self, letter: &str, format: &str) -> PathBuf {
        // The made-up drives are folders. Their names are those of folders here, not letters.
        let root = self.made_up.path(letter);
        std::fs::create_dir_all(&root).unwrap();
        root.join(format)
    }
}

fn text<'a>(json: &'a Json, name: &str) -> &'a str {
    json.get(name).and_then(Json::as_str).unwrap_or_default()
}

/// Every object of a page.
fn everything<'a>(json: &'a Json, out: &mut Vec<&'a Json>) {
    match json {
        Json::Object(inner) => {
            out.push(json);
            inner.iter().for_each(|(_, value)| everything(value, out));
        }
        Json::List(inner) => inner.iter().for_each(|value| everything(value, out)),
        _ => {}
    }
}

/// Every text a person reads.
fn words(json: &Json, name: &str, out: &mut Vec<String>) {
    match json {
        // Paths, and names of files, are not our words.
        _ if matches!(
            name,
            "act"
                | "path"
                | "field"
                | "id"
                | "page"
                | "form"
                | "picture"
                | "icon"
                | "mark"
                | "version"
        ) => {}
        Json::Text(text) if !text.is_empty() => out.push(text.clone()),
        Json::Object(inner) => inner
            .iter()
            .for_each(|(name, value)| words(value, name, out)),
        Json::List(inner) => inner.iter().for_each(|value| words(value, name, out)),
        _ => {}
    }
}

/// Matter of fact, whole sentences, nothing for programmers.
fn is_plain(page: &Json) {
    let mut all = Vec::new();
    words(page, "", &mut all);
    for text in all {
        for bad in [
            "!", "error", "Error", "null", "0x", "  ", "Some(", "\u{2014}", "..",
        ] {
            assert!(!text.contains(bad), "{bad:?} in {text:?}");
        }
        assert!(text.trim() == text && text.len() < 420, "{text:?}");
        // Only the button "Back" may be spoken of as going back, and no text does that.
        assert!(!text.to_lowercase().contains("go back"), "{text:?}");
        if text.contains(' ') && text.contains(". ") {
            assert!(text.ends_with(['.', '?', ':']), "{text:?}");
        }
    }
}

fn row<'a>(page: &'a Json, id: &str) -> &'a Json {
    let rows = page.get("rows").and_then(Json::as_list).unwrap();
    let mut rows = rows.iter().filter(|r| text(r, "id") == id);
    rows.next()
        .unwrap_or_else(|| panic!("no row {id}: {}", page.pretty()))
}

fn lines(row: &Json) -> String {
    let lines = row.get("text").and_then(Json::as_list).unwrap();
    let lines: Vec<&str> = lines.iter().filter_map(Json::as_str).collect();
    lines.join(" ")
}

fn act(what: &str) -> Json {
    object([("do", what.into())])
}

/// The game and the packs are found first. A set that is begun then would have no graphics programs, and nobody
/// would say so.
#[test]
fn nothing_begins_while_the_rest_is_still_searched_for() {
    let try_ = Try::new();
    try_.found();
    try_.searched();
    let without = |searching: bool| {
        try_.app.change(|s| {
            s.searching = searching;
            s.choice.pieces.graphics = None;
        });
        let page = try_.app.page();
        (lines(row(&page, "graphics")), page.at("main.off").cloned())
    };
    assert_eq!(without(true), ("Searching.".to_owned(), Some(true.into())));
    assert!(try_.app.act(&act("next")).is_err());
    // Not there at all: that is said, and the person decides.
    let (said, off) = without(false);
    assert!(said.starts_with("None found."), "{said}");
    assert_eq!(off, Some(false.into()));
    try_.app.act(&act("next")).unwrap();
}

#[test]
fn from_the_first_page_to_a_finished_set_and_on_to_the_iphone() {
    let try_ = Try::new();
    let page = try_.found();
    is_plain(&page);
    assert_eq!(text(&page, "title"), "Your files");
    assert_eq!(lines(row(&page, "game")), "Version 1.0.2.1, 3 archives.");
    assert!(
        lines(row(&page, "packs")).starts_with("3 of 3 finished, "),
        "{}",
        page.pretty()
    );
    assert_eq!(lines(row(&page, "films")), "3 films, 1 MB.");
    assert_eq!(
        lines(row(&page, "graphics")),
        "7 programs. They draw the picture on the iPhone."
    );
    for id in ["game", "packs", "films", "graphics"] {
        assert_eq!(text(row(&page, id), "mark"), "good");
    }
    // Where to: the only place is a folder, and the person chooses which.
    try_.click("Choose where to copy");
    let page = try_.until_page("where");
    is_plain(&page);
    let place = try_.made_up.path("place");
    std::fs::create_dir_all(&place).unwrap();
    try_.app
        .act(&object([("do", "browse".into()), ("of", "place".into())]))
        .unwrap();
    let into = |path: &PathBuf| {
        let path = path.display().to_string();
        try_.app
            .act(&object([("do", "into".into()), ("path", path.into())]))
    };
    assert!(into(&place.join("nowhere")).is_err());
    into(&place).unwrap();
    is_plain(&try_.app.page());
    try_.click("Put the set here");
    try_.click("Make the set here");
    let page = try_.until_page("done");
    is_plain(&page);
    assert_eq!(text(&page, "title"), "Set is ready");
    let home = place.join(list::NAME);
    assert!(list::read(&home).is_some());
    assert!(crate::job::Job::remembered(&try_.made_up.path("own")).is_none());

    // From here the finished set is what goes on, without putting it together once more.
    try_.phone.set(|how| how.state = "ready".to_owned());
    try_.click("Copy it to the iPhone");
    let page = try_.until("the iPhone is there", |p| {
        text(p, "page") == "where"
            && p.at("main.title").and_then(Json::as_str) == Some("Copy to the iPhone")
    });
    is_plain(&page);
    try_.click("Copy to the iPhone");
    let page = try_.until_page("done");
    is_plain(&page);
    assert_eq!(page.get("steps").and_then(Json::as_list).unwrap().len(), 3);
    let places = baremetal_setup::Places::new(try_.made_up.path("phone"));
    let there = baremetal_setup::dropped(&places).expect("the app finds the set");
    assert!(there.complete());
    let sent = std::fs::read_to_string(try_.made_up.path("phone/set.json")).unwrap();
    assert_eq!(sent, super::listed(&home));
}

#[test]
fn a_copy_is_paused_stopped_and_goes_on_after_a_new_start() {
    let try_ = Try::new();
    try_.found();
    // Slow enough to be stopped in the middle.
    try_.phone.set(|how| {
        how.state = "ready".to_owned();
        how.speed = 3 << 20;
    });
    try_.until("the iPhone is seen", |p| {
        text(row(p, "phone"), "mark") == "good"
    });
    try_.click("Choose where to copy");
    try_.click("Copy to the iPhone");
    let some = |p: &Json| {
        p.at("run.at")
            .and_then(Json::as_f64)
            .is_some_and(|at| at > 5.0)
    };
    let page = try_.until("it moves", some);
    is_plain(&page);
    assert_eq!(page.get("busy"), Some(&Json::Bool(true)));
    // Nobody can begin a second one.
    let second = try_.app.act(&act("begin"));
    assert_eq!(second, Err("A copy is running already.".to_owned()));
    try_.click("Pause");
    let page = try_.until("paused", |p| text(p, "title") == "Paused");
    is_plain(&page);
    assert_eq!(page.at("run.halted"), Some(&Json::Bool(true)));
    try_.click("Resume");
    try_.until("goes on", |p| text(p, "title") == "Copying");
    try_.click("Stop");
    let page = try_.app.page();
    is_plain(&page);
    assert_eq!(
        page.at("sheet.title").and_then(Json::as_str),
        Some("Stop the copy?")
    );
    // Only a question so far.
    assert!(try_.app.is_busy());
    let sheet = page.get("sheet").unwrap();
    try_.press(sheet.get("main").unwrap()).unwrap();
    let page = try_.until("stopped", |p| text(p, "title") == "Stopped");
    is_plain(&page);
    assert_eq!(
        page.at("main.title").and_then(Json::as_str),
        Some("Resume copy")
    );

    // The program ends and is started again on the same computer.
    let half = try_.made_up.path("phone/levels.rpf.gpk.coming");
    let there = crate::files::size(&half).unwrap();
    assert!(there > 0);
    let try_ = try_.again();
    try_.phone.set(|how| how.state = "ready".to_owned());
    let page = try_.app.page();
    is_plain(&page);
    assert_eq!(
        (text(&page, "page"), text(&page, "title")),
        ("unfinished", "Not finished")
    );
    try_.click("Resume copy");
    try_.until_page("done");
    let places = baremetal_setup::Places::new(try_.made_up.path("phone"));
    assert!(baremetal_setup::dropped(&places).unwrap().complete());
    assert!(!half.exists());
}

/// A folder that plays a drive. It is a link, so it can go while files in it are open, as a drive can.
struct Plug {
    root: PathBuf,
    inside: PathBuf,
}

impl Plug {
    fn new(made_up: &MadeUp) -> Plug {
        let [root, inside] = ["E", "what is on E"].map(|name| made_up.path(name));
        std::fs::create_dir_all(&inside).unwrap();
        let named = (root.clone(), "E:".to_owned());
        crate::system::MADE_UP.write().unwrap().push(named);
        let plug = Plug { root, inside };
        plug.put_in();
        plug
    }

    fn put_in(&self) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(&self.inside, &self.root).unwrap();
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            let mut command = std::process::Command::new("cmd");
            command.args(["/C", "mklink", "/J"]);
            command.args([&self.root, &self.inside]);
            // No window of its own.
            command.creation_flags(0x0800_0000);
            assert!(command.output().unwrap().status.success());
        }
    }

    fn pull_out(&self) {
        #[cfg(unix)]
        std::fs::remove_file(&self.root).unwrap();
        #[cfg(windows)]
        std::fs::remove_dir(&self.root).unwrap();
    }
}

impl Try {
    /// Begins a copy onto the drive and holds it. Gives the names of the files that are on the drive as soon as there
    /// is one with this `ending`.
    fn held_on(&self, plug: &Plug, ending: &str) -> Vec<String> {
        self.app.change(|s| {
            s.home = Some(plug.root.join(list::NAME));
            s.target = Some(crate::ways::Target::Folder);
            s.held = true;
        });
        for what in ["next", "begin"] {
            self.app.act(&act(what)).unwrap();
        }
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let names = std::fs::read_dir(plug.inside.join(list::NAME));
            let names = names.into_iter().flatten().flatten();
            let names: Vec<_> = names
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            if names.iter().any(|n| n.ends_with(ending)) {
                return names;
            }
            assert!(Instant::now() < end, "no {ending}: {names:?}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn sees_another_drive(&self) {
        let page = self.until("it sees it", |p| text(p, "title") == "Another drive");
        is_plain(&page);
        assert_eq!(text(&page, "page"), "work");
        assert!(page.to_string().contains("E: is another drive now."));
    }

    fn waits_for_the_drive(&self) {
        let page = self.until("it waits", |p| text(p, "title") == "Drive not found");
        is_plain(&page);
        assert_eq!(text(&page, "page"), "work");
        assert!(page.to_string().contains("E: is not there any more."));
    }
}

#[test]
fn a_drive_that_goes_away_is_waited_for_and_the_copy_goes_on_by_itself() {
    let try_ = Try::new();
    try_.found();
    let plug = Plug::new(&try_.made_up);
    // Files are on their way: the program has them open.
    try_.held_on(&plug, crate::make::COMING);
    plug.pull_out();
    try_.app.act(&act("go")).unwrap();
    try_.waits_for_the_drive();
    // An empty one with the same letter is another drive.
    std::fs::create_dir(&plug.root).unwrap();
    try_.sees_another_drive();
    // So is one with work of its own on it, and one with a finished set.
    let foreign = plug.root.join(list::NAME);
    put(&foreign.join(crate::make::WORK), b"{\"set\": \"12ab\"}\n");
    std::thread::sleep(2 * crate::job::AGAIN);
    try_.sees_another_drive();
    std::fs::remove_dir_all(&foreign).unwrap();
    let mut entries = try_.made_up.collect().entries;
    entries.retain(|e| !e.path.contains("levels"));
    super::make(&entries, &foreign);
    let before = super::listed(&foreign);
    std::thread::sleep(2 * crate::job::AGAIN);
    try_.sees_another_drive();
    assert_eq!(super::listed(&foreign), before);
    std::fs::remove_dir_all(&plug.root).unwrap();
    try_.waits_for_the_drive();
    plug.put_in();
    try_.until_page("done");
    let home = plug.root.join(list::NAME);
    let (set, _) = list::read(&home).unwrap();
    assert_eq!(set.files.len(), try_.made_up.collect().entries.len());
    assert!(!home.join(crate::make::WORK).exists());
}

/// The program was ended, and somebody presses "Resume copy" with the drive away, or with another one in its place.
#[test]
fn a_copy_that_goes_on_later_waits_for_the_first_drive() {
    let try_ = Try::new();
    try_.found();
    let plug = Plug::new(&try_.made_up);
    try_.held_on(&plug, crate::make::COMING);
    let try_ = try_.again();
    plug.pull_out();
    try_.click("Resume copy");
    try_.waits_for_the_drive();
    std::fs::create_dir(&plug.root).unwrap();
    try_.sees_another_drive();
    let nothing = std::fs::read_dir(&plug.root).unwrap().count();
    assert_eq!(nothing, 0, "another drive gets nothing");
    std::fs::remove_dir(&plug.root).unwrap();
    plug.put_in();
    // By itself, as the page says.
    try_.until_page("done");
    let (set, _) = list::read(&plug.root.join(list::NAME)).unwrap();
    assert_eq!(set.files.len(), try_.made_up.collect().entries.len());
}

/// The same after the last file, when only the list is left to know a drive by.
#[test]
fn a_drive_that_goes_away_during_the_check_is_known_by_its_list() {
    let try_ = Try::with(|made_up| {
        super::make(&made_up.collect().entries, &made_up.home());
    });
    try_.until("the set is found", |p| text(p, "title") == "Game set");
    let plug = Plug::new(&try_.made_up);
    let home = plug.root.join(list::NAME);
    super::make(&try_.made_up.collect().entries, &home);
    try_.app.change(|s| s.held = true);
    let job = crate::job::Job::check(home);
    try_.app.begin(job).unwrap();
    try_.until("it is held", |p| text(p, "title") == "Paused");
    plug.pull_out();
    try_.app.act(&act("go")).unwrap();
    try_.waits_for_the_drive();
    std::fs::create_dir(&plug.root).unwrap();
    try_.sees_another_drive();
    std::fs::remove_dir(&plug.root).unwrap();
    plug.put_in();
    let page = try_.until_page("done");
    assert_eq!(text(&page, "title"), "All files are right");
}

#[test]
fn another_set_in_the_folder_is_a_question_and_its_place_is_named() {
    let try_ = Try::with(|made_up| {
        std::fs::create_dir_all(made_up.path("place")).unwrap();
        let mut entries = made_up.collect().entries;
        entries.retain(|e| !e.path.contains("levels"));
        super::make(&entries, &made_up.path("place").join(list::NAME));
    });
    let home = try_.made_up.path("place").join(list::NAME);
    try_.app.change(|s| {
        s.choice.by_hand.set = true;
        s.home = Some(home.clone());
    });
    try_.found();
    let before = super::listed(&home);
    try_.click("Choose where to copy");
    let page = try_.until("it knows what is there", |p| {
        lines(row(p, "folder")).contains("Another game set is there.")
    });
    is_plain(&page);
    try_.click("Make the set here");
    let asks = |p: &Json| p.at("sheet.asks") == Some(&Json::Bool(true));
    let page = try_.until("it asks", asks);
    is_plain(&page);
    let title = page.at("sheet.title").and_then(Json::as_str);
    assert_eq!(title, Some("Replace the game set?"));
    try_.click("Stop the copy");
    try_.until("stopped", |p| text(p, "title") == "Stopped");
    assert_eq!(super::listed(&home), before);
    try_.click("Resume copy");
    try_.until("it asks again", asks);
    try_.click("Replace");
    try_.until_page("done");
    let (set, _) = list::read(&home).unwrap();
    assert_eq!(set.files.len(), try_.made_up.collect().entries.len());
}

#[test]
fn a_question_takes_one_answer_and_only_its_own() {
    let try_ = Try::new();
    try_.found();
    let folder = try_.made_up.path("place");
    try_.app.change(|s| s.held = true);
    let job = crate::job::Job::check(folder);
    // Only its state is looked at here.
    _ = try_.app.begin(job);
    let ago = |ms| {
        Instant::now()
            .checked_sub(Duration::from_millis(ms))
            .unwrap()
    };
    let answers = |since: Instant, presses: &[(u64, bool)]| {
        try_.app.change(|s| {
            let work = s.work.as_mut().unwrap();
            work.answer = None;
            work.question = Some(crate::job::Asked {
                number: 7,
                since,
                what: crate::send::Question::OtherSet("E:\\".into()),
            });
            for (number, yes) in presses {
                work.answered(*number, *yes);
            }
            work.answer
        })
    };
    assert_eq!(answers(ago(1000), &[(7, true)]), Some(true));
    assert_eq!(answers(ago(1000), &[(7, false), (7, true)]), Some(false));
    // The second half of a double press names the question before.
    assert_eq!(answers(ago(1000), &[(6, true)]), None);
    // Nobody reads that fast.
    assert_eq!(answers(Instant::now(), &[(7, true)]), None);
}

#[test]
fn a_set_does_not_go_into_the_folder_of_the_game() {
    let try_ = Try::new();
    try_.found();
    try_.click("Choose where to copy");
    let browse = |path: PathBuf| {
        try_.app
            .act(&object([("do", "browse".into()), ("of", "place".into())]))
            .unwrap();
        let path = path.display().to_string();
        try_.app
            .act(&object([("do", "into".into()), ("path", path.into())]))
            .unwrap();
        try_.click("Put the set here");
        try_.app.page()
    };
    let before = try_.app.read(|s| s.home.clone());
    for (folder, says) in [
        (
            "game",
            "This is the game\u{2019}s folder. Choose another one.",
        ),
        (
            "game/data",
            "This is the game\u{2019}s folder. Choose another one.",
        ),
        (
            "packs",
            "This is the folder with the packs. Choose another one.",
        ),
    ] {
        let page = browse(try_.made_up.path(folder));
        is_plain(&page);
        let mut all = Vec::new();
        words(page.get("sheet").unwrap(), "", &mut all);
        assert!(all.iter().any(|t| t == says), "{all:?}");
    }
    assert_eq!(try_.app.read(|s| s.home.clone()), before);
    // And whoever gets past the chooser: nothing is written there.
    let home = try_.made_up.path("game").join(list::NAME);
    try_.app.change(|s| {
        s.home = Some(home.clone());
        s.target = Some(crate::ways::Target::Folder);
    });
    try_.app.act(&act("begin")).unwrap();
    let page = try_.until_page("trouble");
    is_plain(&page);
    assert_eq!(text(&page, "title"), "Choose another place");
    assert!(!home.exists());
    // A file of another program with the name of our list makes no set of its folder.
    let cards = try_.made_up.path("cards");
    put(&cards.join(list::LIST), b"{}");
    try_.click("Change files or place");
    browse(cards.clone());
    let chosen = try_.app.read(|s| s.home.clone());
    assert_eq!(chosen, Some(cards.join(list::NAME)));
}

/// A computer in the network that is off, for example.
struct Slow {
    inner: around::MadeUp,
    slow: Arc<std::sync::atomic::AtomicBool>,
}

impl crate::app::Around for Slow {
    fn drives(&self) -> Vec<Drive> {
        if self.slow.load(std::sync::atomic::Ordering::Relaxed) {
            std::thread::sleep(Duration::from_secs(3));
        }
        self.inner.drives()
    }

    fn starts(&self, drives: &[Drive]) -> Vec<PathBuf> {
        self.inner.starts(drives)
    }

    fn free(&self, at: &std::path::Path) -> Option<u64> {
        self.inner.free(at)
    }

    fn cable(&self) -> &dyn cable::Cable {
        self.inner.cable()
    }

    fn open(&self, what: &str) -> bool {
        self.inner.open(what)
    }
}

#[test]
fn a_folder_that_takes_long_is_waited_for_in_the_open_and_can_be_left() {
    let made_up = MadeUp::new();
    let phone = Folder::new(&made_up.path("phone"));
    phone.set(|how| how.state = "no-phone".to_owned());
    let slow = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let around = Slow {
        inner: around::MadeUp::new(vec![made_up.path("")], phone.clone()),
        slow: slow.clone(),
    };
    let app = App::new(&made_up.path("own"), Box::new(around), SMALL).unwrap();
    let app = Running { app, servers: 0 };
    let try_ = Try {
        app,
        phone,
        made_up,
    };
    try_.found();
    let open = object([("do", "browse".into()), ("of", "place".into())]);
    try_.app.act(&open).unwrap();
    slow.store(true, std::sync::atomic::Ordering::Relaxed);
    try_.app.change(|s| s.at_once = AT_ONCE);
    let place = try_.made_up.path("game").display().to_string();
    let into = object([("do", "into".into()), ("path", place.as_str().into())]);
    let began = Instant::now();
    try_.app.act(&into).unwrap();
    assert!(began.elapsed() < Duration::from_secs(3), "{began:?}");
    let page = try_.app.page();
    is_plain(&page);
    assert_eq!(page.at("sheet.busy"), Some(&Json::Bool(true)));
    assert!(page.to_string().contains("Looking through this folder."));
    let there = |p: &Json| {
        p.at("sheet.busy") == Some(&Json::Bool(false))
            && p.at("sheet.field").and_then(Json::as_str) == Some(place.as_str())
    };
    try_.until("it is there", there);
    // Closed meanwhile: what comes then opens nothing.
    try_.app.act(&into).unwrap();
    try_.app.act(&act("close")).unwrap();
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(try_.app.page().get("sheet"), Some(&Json::Null));
}

#[test]
fn a_chooser_that_was_closed_chooses_nothing() {
    let try_ = Try::with(|made_up| {
        for i in 0..1500 {
            std::fs::create_dir_all(made_up.path("many").join(format!("{i}"))).unwrap();
        }
        let films = made_up.path("films-final.bin");
        std::fs::copy(films, made_up.path("many/other.bin")).unwrap();
    });
    try_.found();
    try_.searched();
    let before = try_.app.read(|s| s.choice.pieces.films.clone());
    let many = try_.made_up.path("many").display().to_string();
    try_.app
        .act(&object([("do", "browse".into()), ("of", "films".into())]))
        .unwrap();
    try_.app
        .act(&object([("do", "into".into()), ("path", many.into())]))
        .unwrap();
    let page = try_.app.page();
    assert!(
        page.to_string()
            .contains("Only the first 500 are shown. Type the path."),
        "{page}"
    );
    is_plain(&page);
    let shown = page.at("sheet.rows").and_then(Json::as_list).unwrap();
    assert_eq!(shown.len(), 500);
    // The folder is still looked through when the chooser is closed, and then the films in it are found.
    let chooser = || {
        try_.app.read(|s| match &s.sheet {
            Some(Sheet::Browse(browse)) => browse.clone(),
            _ => panic!("no chooser"),
        })
    };
    let other = try_.made_up.path("many/other.bin");
    let films = |found: &Found| match found {
        Found::Films(_, films) => Some(Found::Films(other.clone(), *films)),
        _ => None,
    };
    let found = || try_.app.read(|s| s.found.iter().find_map(films).unwrap());
    let closed = chooser();
    try_.app.act(&act("close")).unwrap();
    try_.app.take_from(&closed, vec![found()]);
    assert_eq!(try_.app.read(|s| s.choice.pieces.films.clone()), before);
    // Nor does it count for the chooser that was opened next. What that one finds does.
    try_.app
        .act(&object([("do", "browse".into()), ("of", "films".into())]))
        .unwrap();
    try_.app.take_from(&closed, vec![found()]);
    assert_eq!(try_.app.read(|s| s.choice.pieces.films.clone()), before);
    try_.app.take_from(&chooser(), vec![found()]);
    let now = try_.app.read(|s| s.choice.pieces.films.clone());
    assert_eq!(now, Some(other.clone()));
}

#[test]
fn a_computer_may_sleep_while_a_copy_is_paused() {
    let try_ = Try::new();
    try_.found();
    let plug = Plug::new(&try_.made_up);
    let awake = || try_.app.awake.load(std::sync::atomic::Ordering::Relaxed);
    let until = |wanted: bool| {
        let end = Instant::now() + Duration::from_secs(10);
        while awake() != wanted {
            assert!(Instant::now() < end, "awake is not {wanted}");
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    try_.held_on(&plug, crate::make::COMING);
    std::thread::sleep(Duration::from_millis(100));
    until(false);
    plug.pull_out();
    try_.app.act(&act("go")).unwrap();
    try_.waits_for_the_drive();
    until(true);
    try_.app.act(&act("pause")).unwrap();
    until(false);
    try_.app.act(&act("go")).unwrap();
    until(true);
    plug.put_in();
    try_.until_page("done");
    until(false);
}

#[test]
fn a_drive_that_goes_away_before_the_first_file_is_known_again() {
    let try_ = Try::with(with_loose_programs);
    try_.found();
    let plug = Plug::new(&try_.made_up);
    // It is held while the graphics programs are packed: nothing was copied yet.
    let names = try_.held_on(&plug, crate::make::WORK);
    assert_eq!(names, [crate::make::WORK]);
    plug.pull_out();
    try_.app.act(&act("go")).unwrap();
    try_.waits_for_the_drive();
    plug.put_in();
    try_.until_page("done");
}

#[test]
fn without_packs_the_first_page_says_what_is_needed() {
    let try_ = Try::with(|made_up| std::fs::remove_dir_all(made_up.path("packs")).unwrap());
    let page = try_.until("the search is over", |p| {
        text(row(p, "packs"), "mark") == "bad" && text(row(p, "game"), "mark") == "good"
    });
    is_plain(&page);
    assert_eq!(
        lines(row(&page, "packs")),
        "None found on this PC. The program cannot make them itself yet."
    );
    assert_eq!(page.at("main.off"), Some(&Json::Bool(true)));
    assert!(try_.app.act(&act("next")).is_err());
    try_.click("What is needed");
    let page = try_.app.page();
    is_plain(&page);
    let mut all = Vec::new();
    words(page.get("sheet").unwrap(), "", &mut all);
    let all = all.join(" ");
    for what in [
        "most of a day",
        ".gpk",
        ".gpk.done",
        "films",
        "graphics programs",
        "cannot make packs",
    ] {
        assert!(all.contains(what), "{what}: {all}");
    }
}

#[test]
fn every_row_says_what_is_wrong_with_it() {
    let try_ = Try::with(|made_up| {
        std::fs::remove_file(made_up.path("packs/levels.rpf.gpk.done")).unwrap();
        std::fs::remove_dir_all(made_up.path("graphics")).unwrap();
        std::fs::remove_file(made_up.path("game/XCurl.dll")).unwrap();
    });
    let page = try_.until("looked through", |p| {
        text(row(p, "packs"), "mark") == "bad" && text(row(p, "graphics"), "mark") == "warn"
    });
    is_plain(&page);
    assert!(
        lines(row(&page, "game")).contains("XCurl.dll"),
        "{}",
        page.pretty()
    );
    assert!(
        lines(row(&page, "packs")).starts_with("2 of 3 finished"),
        "{}",
        page.pretty()
    );
    assert!(lines(row(&page, "graphics")).contains("only runs on an iPhone that already has them"));
    // Another folder by hand: the one with the game is not one with films.
    try_.app
        .act(&object([("do", "browse".into()), ("of", "films".into())]))
        .unwrap();
    let game = try_.made_up.path("game").display().to_string();
    try_.app
        .act(&object([("do", "into".into()), ("path", game.into())]))
        .unwrap();
    try_.click("Use this folder");
    let said = |p: &Json| p.at("sheet.busy") == Some(&Json::Bool(false));
    let page = try_.until("it has looked", said);
    is_plain(&page);
    let mut all = Vec::new();
    words(page.get("sheet").unwrap(), "", &mut all);
    assert!(
        all.contains(&"There is no film file in this folder.".to_owned()),
        "{all:?}"
    );
}

#[test]
fn what_is_chosen_by_hand_stays_and_can_be_left_out() {
    let try_ = Try::new();
    try_.found();
    try_.searched();
    let other = try_.made_up.path("other-films.bin");
    std::fs::copy(try_.made_up.path("films-final.bin"), &other).unwrap();
    try_.app.act(&act("search")).unwrap();
    let films = |p: &Json| text(row(p, "films"), "path").to_owned();
    try_.until("both films are found", |_| {
        try_.app
            .read(|s: &State| crate::choice::films(&s.found).count() == 2)
    });
    let page = try_.app.page();
    try_.app
        .act(&object([("do", "change".into()), ("of", "films".into())]))
        .unwrap();
    is_plain(&try_.app.page());
    let rows = try_.app.page();
    let rows = rows
        .at("sheet.rows")
        .and_then(Json::as_list)
        .unwrap()
        .to_vec();
    assert_eq!(rows.len(), 2);
    let another = rows
        .iter()
        .find(|r| text(r, "path") != films(&page))
        .unwrap();
    try_.press(another.get("pick").unwrap()).unwrap();
    assert_eq!(films(&try_.app.page()), text(another, "path"));
    // A search does not take it back.
    try_.searched();
    try_.app.act(&act("search")).unwrap();
    try_.searched();
    assert_eq!(films(&try_.found()), text(another, "path"));
    try_.app
        .act(&object([
            ("do", "change".into()),
            ("of", "graphics".into()),
        ]))
        .unwrap();
    try_.click("Leave out");
    let page = try_.found();
    assert!(
        lines(row(&page, "graphics")).starts_with("Left out."),
        "{}",
        page.pretty()
    );
}

#[test]
fn a_file_in_the_way_is_a_question_with_its_name_and_size() {
    let try_ = Try::with(|made_up| put(&made_up.path("phone/levels.rpf.gpk"), &noise(3, 3 * MIB)));
    try_.phone.set(|how| how.state = "ready".to_owned());
    try_.found();
    try_.until("the iPhone is seen", |p| {
        text(row(p, "phone"), "mark") == "good"
    });
    try_.click("Choose where to copy");
    try_.click("Copy to the iPhone");
    let page = try_.until("it asks", |p| p.at("sheet.asks") == Some(&Json::Bool(true)));
    is_plain(&page);
    assert_eq!(
        page.at("sheet.title").and_then(Json::as_str),
        Some("Replace these files?")
    );
    let rows = page.at("sheet.rows").and_then(Json::as_list).unwrap();
    assert_eq!(
        (text(&rows[0], "title"), lines(&rows[0])),
        (
            "Streets, buildings and land",
            "levels.rpf.gpk, 3 MB".to_owned()
        )
    );
    try_.click("Stop the copy");
    try_.until("stopped", |p| text(p, "title") == "Stopped");
    assert_eq!(
        crate::files::size(&try_.made_up.path("phone/levels.rpf.gpk")),
        Some(3 * MIB as u64)
    );
    try_.click("Resume copy");
    try_.until("it asks again", |p| {
        p.at("sheet.asks") == Some(&Json::Bool(true))
    });
    try_.click("Replace");
    try_.until_page("done");
}

#[test]
fn every_state_of_the_iphone_has_its_words() {
    let try_ = Try::new();
    try_.found();
    for (state, mark, says) in [
        ("no-phone", "", "Not connected."),
        (
            "no-service",
            "",
            "Install Apple Devices from the Microsoft Store",
        ),
        ("locked", "warn", "Unlock it with its code."),
        ("not-trusted", "warn", "tap Trust"),
        ("no-app", "warn", "BareMetal VI is not on this iPhone."),
        ("ready", "good", "BareMetal VI is installed."),
    ] {
        try_.phone.set(|how| how.state = state.to_owned());
        let page = try_.until(state, |p| lines(row(p, "phone")).contains(says));
        assert_eq!(text(row(&page, "phone"), "mark"), mark);
        is_plain(&page);
    }
}

#[test]
fn a_trouble_says_what_to_do_and_its_details_name_nobody() {
    let try_ = Try::new();
    try_.found();
    try_.phone.set(|how| {
        how.state = "ready".to_owned();
        how.room = 4 * GB;
    });
    try_.until("the iPhone is seen", |p| {
        text(row(p, "phone"), "mark") == "good"
    });
    try_.app.act(&act("next")).unwrap();
    try_.app
        .act(&object([("do", "pick".into()), ("id", "phone".into())]))
        .unwrap();
    try_.app.act(&act("begin")).unwrap();
    let page = try_.until_page("trouble");
    is_plain(&page);
    assert_eq!(text(&page, "title"), "Not enough space");
    let details = try_.app.act(&act("details")).unwrap();
    let details = text(&details, "text");
    assert!(
        details.contains("Not enough space") && details.contains("\nLog\n"),
        "{details}"
    );
    if let Some(home) = crate::system::home() {
        assert!(!details.contains(&home.display().to_string()), "{details}");
    }
    // What was used is named, and not everything that lies on the drives.
    let line = |what: &str| details.lines().find(|l| l.contains(what));
    let used = line("begins: game ").unwrap_or_default();
    assert!(
        ["\\packs, films", "graphics", "to the iPhone"]
            .iter()
            .all(|what| used.replace('/', "\\").contains(what)),
        "{details}"
    );
    assert_eq!(line("found after"), None, "{details}");
    // Room is made, and the same button brings it to its end.
    try_.phone.set(|how| how.room = 100 * GB);
    try_.click("Try again");
    try_.until_page("done");
}

#[test]
fn a_trouble_only_names_buttons_that_are_there() {
    let try_ = Try::new();
    try_.found();
    try_.phone.set(|how| how.state = "ready".to_owned());
    try_.until("the iPhone is seen", |p| {
        text(row(p, "phone"), "mark") == "good"
    });
    try_.app.act(&act("next")).unwrap();
    try_.app
        .act(&object([("do", "pick".into()), ("id", "phone".into())]))
        .unwrap();
    // The search saw it. Now it is gone, and only its note is left.
    std::fs::remove_file(try_.made_up.path("packs/levels.rpf.gpk")).unwrap();
    try_.app.act(&act("begin")).unwrap();
    let page = try_.until_page("trouble");
    assert_eq!(text(&page, "title"), "Something is missing");
    is_plain(&page);
    let mut texts = Vec::new();
    words(&page, "", &mut texts);
    let pressed = "Press Change files or place";
    assert!(texts.iter().any(|t| t.starts_with(pressed)), "{texts:?}");
    // The button it names is the bright one: trying again alone would end the same way.
    let main = page.at("main.title").and_then(Json::as_str);
    assert_eq!(main, Some("Change files or place"));
    assert!(texts.iter().any(|t| t == "Try again"), "{texts:?}");
    // Nothing was copied, so nothing was interrupted.
    assert_eq!(text(&page, "step"), "Not copied");
    // A fault whose title is what usually stands above it: not the same words twice.
    let control = try_.app.read(|s| s.work.as_ref().unwrap().control.clone());
    control.begin(&[(crate::work::Step::Copy, 10)]);
    control.moved(5);
    assert_eq!(text(&try_.app.page(), "step"), "Copy interrupted");
    let breaks = Trouble::phone(&cable::Trouble::Other("It breaks off. Try again.".into()));
    try_.app.change(|s| {
        s.work.as_mut().unwrap().end = Some(End::Trouble(breaks));
    });
    let page = try_.app.page();
    assert_eq!(text(&page, "title"), "Copy interrupted");
    assert_eq!(text(&page, "step"), "Step 3 of 3");
}

#[test]
fn drives_are_named_with_what_they_can_do() {
    let try_ = Try::new();
    try_.found();
    let page = try_.app.change(|s| {
        s.drives = ["exFAT", "NTFS"]
            .iter()
            .map(|format| Drive {
                root: try_.drive("usb", format),
                label: "Travel".to_owned(),
                format: (*format).to_owned(),
                total: 500 * GB,
                free: 400 * GB,
                plugged: Plugged::Usb,
                turns: false,
            })
            .collect();
        s.page = crate::app::Page::Where;
        crate::page::page(s)
    });
    is_plain(&page);
    let root = |format: &str| format!("drive:{}", try_.drive("usb", format).display());
    assert_eq!(text(row(&page, &root("exFAT")), "mark"), "good");
    let bad = row(&page, &root("NTFS"));
    assert!(
        lines(bad).contains("an iPhone cannot read") && lines(bad).contains("exFAT"),
        "{bad}"
    );
    assert_eq!(bad.get("pick"), Some(&Json::Null));
    assert!(!root_of(&try_.drive("usb", "NTFS")).is_empty());
}

/// Its graphics programs are not packed yet.
fn with_loose_programs(made_up: &MadeUp) {
    std::fs::remove_dir_all(made_up.path("graphics")).unwrap();
    for i in 0..40u64 {
        let name = format!("{:064x}", i * 0x1234_5678_9ABC + 1);
        put(
            &made_up.path("metal-cache").join(name),
            &noise(i, 3000).repeat(3),
        );
    }
    put(&made_up.path("metal-cache/PREBUILT"), b"v1\n");
}

#[test]
fn loose_graphics_programs_are_packed_on_the_way() {
    let try_ = Try::with(with_loose_programs);
    let page = try_.found();
    is_plain(&page);
    assert_eq!(
        lines(row(&page, "graphics")),
        "40 programs. They draw the picture on the iPhone. They are packed first, in a few minutes."
    );
    let place = try_.made_up.path("place");
    std::fs::create_dir_all(&place).unwrap();
    try_.app.change(|s| s.home = Some(place.join(list::NAME)));
    try_.app.act(&act("next")).unwrap();
    try_.app
        .act(&object([("do", "pick".into()), ("id", "folder".into())]))
        .unwrap();
    try_.app.act(&act("begin")).unwrap();
    let page = try_.until_page("done");
    is_plain(&page);
    let set = place.join(list::NAME);
    assert_eq!(
        crate::pieces::count_of_programs(&set.join("library-cache+entries.bmc")),
        Some(40)
    );
    // What was packed for it is not left behind.
    assert!(!try_.made_up.path("own/graphics").exists());
}

#[test]
fn a_folder_the_program_did_not_make_stays() {
    let mine = "own/graphics/mine.txt";
    for before in [|_: &MadeUp| (), with_loose_programs as fn(&MadeUp)] {
        let try_ = Try::with(|made_up| {
            before(made_up);
            put(&made_up.path(mine), b"mine");
        });
        try_.found();
        let home = try_.made_up.path("place").join(list::NAME);
        std::fs::create_dir_all(try_.made_up.path("place")).unwrap();
        try_.app.change(|s| {
            s.home = Some(home);
            s.target = Some(crate::ways::Target::Folder);
        });
        try_.app.act(&act("begin")).unwrap();
        try_.until_page("done");
        assert!(try_.made_up.path(mine).exists());
        assert!(!try_.made_up.path("own/graphics/library-cache").exists());
    }
}

#[test]
fn a_check_finds_what_is_damaged() {
    let try_ = Try::with(|made_up| {
        super::make(&made_up.collect().entries, &made_up.home());
    });
    let page = try_.until("the set is found", |p| text(p, "title") == "Game set");
    is_plain(&page);
    assert_eq!(text(row(&page, "set"), "mark"), "good");
    try_.click("Check files");
    let page = try_.until_page("done");
    is_plain(&page);
    assert_eq!(text(&page, "title"), "All files are right");
    let levels = try_.made_up.home().join("levels.rpf.gpk");
    let mut bytes = std::fs::read(&levels).unwrap();
    bytes[7] ^= 1;
    std::fs::write(&levels, bytes).unwrap();
    try_.app.act(&act("again")).unwrap();
    let page = try_.until_page("trouble");
    is_plain(&page);
    assert!(
        try_.app
            .act(&act("details"))
            .unwrap()
            .to_string()
            .contains("levels.rpf.gpk")
    );
    // Its packs are on this computer, so it can be put right.
    try_.click("Repair");
    let page = try_.until_page("done");
    is_plain(&page);
    assert_eq!(text(&page, "title"), "Repaired");
    assert!(
        page.to_string()
            .contains("1 damaged file was written again.")
    );
    try_.app.act(&act("back")).unwrap();
    try_.app.act(&act("back")).unwrap();
    try_.click("Check files");
    assert_eq!(
        text(&try_.until_page("done"), "title"),
        "All files are right"
    );
}

/// The packs on this computer are other ones: a set is never put together from two.
#[test]
fn a_set_is_only_repaired_from_what_it_was_made_of() {
    let damaged = |made_up: &MadeUp| {
        super::make(&made_up.collect().entries, &made_up.home());
        let levels = made_up.home().join("levels.rpf.gpk");
        let mut bytes = std::fs::read(&levels).unwrap();
        bytes[7] ^= 1;
        std::fs::write(&levels, bytes).unwrap();
    };
    let main = |p: &Json| {
        let title = p.at("main.title").and_then(Json::as_str);
        title.unwrap_or_default().to_owned()
    };
    // Another size: that shows without reading them, and nothing is offered.
    let try_ = Try::with(|made_up| {
        damaged(made_up);
        put(
            &made_up.path("packs/levels.rpf.gpk"),
            &pack(777, 3 * MIB, 1 << 18),
        );
        put(&made_up.path("packs/levels.rpf.gpk.done"), b"{}");
    });
    try_.searched();
    try_.found();
    let check = || crate::job::Job::check(try_.made_up.home());
    try_.app.begin(check()).unwrap();
    let page = try_.until_page("trouble");
    is_plain(&page);
    assert_eq!(main(&page), "Change files or place");
    assert!(!page.to_string().contains("Repair"), "{page}");
    assert!(try_.app.act(&act("repair")).is_err());
    // The same size: it shows when they are read, and nothing of them stays in the set.
    let try_ = Try::with(|made_up| {
        damaged(made_up);
        put(
            &made_up.path("packs/levels.rpf.gpk"),
            &pack(777, 3 * MIB + MIB / 2, 1 << 18),
        );
    });
    try_.searched();
    try_.found();
    let levels = try_.made_up.home().join("levels.rpf.gpk");
    let before = std::fs::read(&levels).unwrap();
    let check = || crate::job::Job::check(try_.made_up.home());
    try_.app.begin(check()).unwrap();
    try_.until_page("trouble");
    try_.click("Repair");
    let page = try_.until("it is refused", |p| text(p, "title") == "Other packs");
    is_plain(&page);
    assert_eq!(text(&page, "step"), "Not repaired");
    assert!(std::fs::read(&levels).unwrap() == before);
    // Gone altogether: a file of other packs does not take its place.
    std::fs::remove_file(&levels).unwrap();
    try_.app.begin(check()).unwrap();
    try_.until("it is missed", |p| text(p, "title") == "Set damaged");
    try_.click("Repair");
    try_.until("it is refused", |p| text(p, "title") == "Other packs");
    assert!(!levels.exists());
}

#[test]
fn the_store_can_be_opened_wherever_it_is_named() {
    let try_ = Try::new();
    try_.found();
    let has_store = |page: &Json| {
        let mut all = Vec::new();
        everything(page, &mut all);
        all.iter().any(|b| text(b, "title") == "Open the Store")
    };
    try_.phone.set(|how| how.state = "no-service".to_owned());
    let page = try_.until("no service", |p| {
        lines(row(p, "phone")).contains("Microsoft Store")
    });
    assert!(has_store(&page));
    try_.click("Choose where to copy");
    assert!(has_store(&try_.until_page("where")));
    // And while a copy waits for it.
    let job = crate::job::Job::copy(
        crate::job::Source::Pieces {
            pieces: try_.made_up.pieces.clone(),
            loose: None,
        },
        crate::job::To::Phone,
    );
    try_.app.begin(job).unwrap();
    let page = try_.until("it waits", |p| text(p, "title") == "Apple Devices missing");
    is_plain(&page);
    assert!(has_store(&page));
}

#[test]
fn a_new_set_is_made_although_there_is_one() {
    let try_ = Try::with(|made_up| {
        super::make(&made_up.collect().entries, &made_up.home());
    });
    try_.until("the set is found", |p| text(p, "title") == "Game set");
    try_.click("Change");
    is_plain(&try_.app.page());
    try_.click("Make a new set");
    let page = try_.found();
    assert_eq!(text(&page, "title"), "Your files");
}

#[test]
fn what_is_there_already_is_only_checked() {
    let try_ = Try::with(|made_up| {
        std::fs::create_dir_all(made_up.path("place")).unwrap();
        super::make(
            &made_up.collect().entries,
            &made_up.path("place").join(list::NAME),
        );
    });
    try_.app.change(|s| {
        s.choice.by_hand.set = true;
        s.home = Some(try_.made_up.path("place").join(list::NAME));
    });
    try_.found();
    try_.click("Choose where to copy");
    let page = try_.until("it knows what is there", |p| {
        lines(row(p, "folder")).contains("A game set is there already.")
    });
    is_plain(&page);
    // Nobody has read our files yet, so nobody knows whether it is the same one.
    let list = try_.made_up.path("place").join(list::NAME);
    let before = super::listed(&list);
    try_.click("Make the set here");
    assert_eq!(text(&try_.until_page("done"), "title"), "Set is ready");
    assert_eq!(super::listed(&list), before);
    // Now it is known for certain.
    try_.app.act(&act("new-set")).unwrap();
    try_.app.act(&act("back")).unwrap();
    try_.found();
    try_.app.act(&act("next")).unwrap();
    let page = try_.until("it knows that it is the same", |p| {
        p.at("main.title").and_then(Json::as_str) == Some("Check this folder")
    });
    is_plain(&page);
    let row = lines(row(&page, "folder"));
    assert!(row.contains("The set is there already."), "{page}");
    try_.click("Check this folder");
    assert_eq!(text(&try_.until_page("done"), "title"), "Set is ready");
}

// ---- Who may talk to it

struct Line {
    server: Arc<Server>,
    try_: Try,
    host: String,
    key: String,
}

impl Line {
    fn new() -> Line {
        let mut try_ = Try::new();
        let server = Server::start(try_.app.clone()).unwrap();
        try_.app.servers = 1;
        let address = server.address();
        let rest = address.strip_prefix("http://").unwrap();
        let (host, key) = rest.split_once('/').unwrap();
        let (host, key) = (host.to_owned(), key.trim_end_matches('/').to_owned());
        assert!(
            host.starts_with("127.0.0.1:") && key.len() == 32,
            "{address}"
        );
        Line {
            server,
            try_,
            host,
            key,
        }
    }

    fn raw(&self, request: &str) -> String {
        let mut stream = TcpStream::connect(&self.host).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut out = Vec::new();
        _ = stream.read_to_end(&mut out);
        String::from_utf8_lossy(&out).into_owned()
    }

    fn get(&self, path: &str, headers: &str) -> String {
        self.raw(&format!(
            "GET /{path} HTTP/1.1\r\nHost: {}\r\n{headers}\r\n",
            self.host
        ))
    }

    fn post(&self, headers: &str, body: &str) -> String {
        let (key, host) = (&self.key, &self.host);
        let length = body.len();
        self.raw(&format!(
            "POST /{key}/do HTTP/1.1\r\nHost: {host}\r\nContent-Length: {length}\r\n{headers}\r\n{body}"
        ))
    }
}

fn code(answer: &str) -> u16 {
    let code = answer.split(' ').nth(1).and_then(|c| c.parse().ok());
    code.unwrap_or_else(|| panic!("{answer:?}"))
}

#[test]
fn only_the_page_itself_gets_an_answer() {
    let line = Line::new();
    let (key, host) = (line.key.clone(), line.host.clone());
    let page = line.get(&format!("{key}/"), "Sec-Fetch-Site: none\r\n");
    assert_eq!(code(&page), 200);
    for header in [
        "Cache-Control: no-store",
        "X-Content-Type-Options: nosniff",
        "X-Frame-Options: DENY",
        "Referrer-Policy: no-referrer",
        "Content-Security-Policy: default-src 'none'; script-src 'self'",
        "frame-ancestors 'none'",
    ] {
        assert!(page.contains(header), "{header}");
    }
    assert!(!page.contains("Access-Control"));
    for name in [
        "look.css",
        "setup.css",
        "setup.js",
        "icon.svg",
        "pictures.js",
        "fonts/text.woff2",
    ] {
        let answer = line.get(&format!("{key}/{name}"), "Sec-Fetch-Site: same-origin\r\n");
        assert_eq!(code(&answer), 200, "{name}");
    }
    // Without the key, with a wrong one, and with something that only looks like a file.
    let wrong = format!(
        "{}{}",
        &key[..31],
        if key.ends_with('0') { '1' } else { '0' }
    );
    for path in [
        "",
        "look.css",
        &wrong,
        &format!("{wrong}/"),
        &format!("{key}x/"),
        &format!("{key}/../x"),
        &format!("{key}/nothing"),
    ] {
        assert_eq!(code(&line.get(path, "")), 404, "{path}");
    }
    // Another name for this computer, as a page of somewhere else would have to use.
    let port = host.split_once(':').unwrap().1;
    for name in [
        format!("localhost:{port}"),
        format!("evil.example:{port}"),
        "127.0.0.1".to_owned(),
        String::new(),
    ] {
        let answer = line.raw(&format!("GET /{key}/ HTTP/1.1\r\nHost: {name}\r\n\r\n"));
        assert_eq!(code(&answer), 421, "{name}");
    }
    let twice = line.raw(&format!(
        "GET /{key}/ HTTP/1.1\r\nHost: {host}\r\nHost: x\r\n\r\n"
    ));
    assert_eq!(code(&twice), 421);
    for headers in [
        "Origin: http://evil.example\r\n",
        "Origin: null\r\n",
        "Sec-Fetch-Site: cross-site\r\n",
        "Sec-Fetch-Site: same-site\r\n",
    ] {
        assert_eq!(
            code(&line.get(&format!("{key}/"), headers)),
            403,
            "{headers}"
        );
    }
    assert!(line.server.address().contains(&key));
}

#[test]
fn a_press_only_comes_from_the_page() {
    let line = Line::new();
    line.try_.found();
    let own = format!("Origin: http://{}\r\n", line.host);
    let json = "Content-Type: application/json\r\n";
    let body = act("next").to_string();
    for headers in [
        json.to_owned(),
        own.clone(),
        format!("{own}Content-Type: text/plain\r\n"),
        format!("Origin: http://evil.example\r\n{json}"),
        format!("{own}{json}Sec-Fetch-Site: none\r\n"),
        format!("{own}{json}Sec-Fetch-Site: cross-site\r\n"),
    ] {
        assert_eq!(code(&line.post(&headers, &body)), 403, "{headers}");
    }
    assert_eq!(text(&line.try_.app.page(), "page"), "start");
    let answer = line.post(
        &format!("{own}{json}Sec-Fetch-Site: same-origin\r\n"),
        &body,
    );
    assert_eq!(code(&answer), 200, "{answer}");
    assert!(
        answer.ends_with("{\"ok\":true,\"answer\":null}"),
        "{answer}"
    );
    assert_eq!(text(&line.try_.app.page(), "page"), "where");
    // What makes no sense is refused, and what cannot be done says why.
    let good = format!("{own}{json}");
    assert_eq!(code(&line.post(&good, "{\"do\"")), 400);
    let answer = line.post(&good, "{\"do\": \"x\"}");
    assert!(answer.contains("\"ok\":false"), "{answer}");
    assert_eq!(code(&line.post(&good, &" ".repeat(70 << 10))), 413);
    let long = line.get(
        &format!("{}/", line.key),
        &format!("X: {}\r\n", "x".repeat(20 << 10)),
    );
    assert_eq!(code(&long), 431);
    let other = line.raw(&format!(
        "PUT /{}/ HTTP/1.1\r\nHost: {}\r\n{good}\r\n",
        line.key, line.host
    ));
    assert_eq!(code(&other), 405);
}

/// Any program on this computer can open connections and say nothing.
#[test]
fn a_press_is_heard_among_many_silent_connections() {
    let line = Line::new();
    line.try_.found();
    let headers = format!(
        "Origin: http://{}\r\nContent-Type: application/json\r\n",
        line.host
    );
    let body = act("close").to_string();
    let mut silent = Vec::new();
    for _ in 0..20 {
        silent.extend((0..6).map(|_| TcpStream::connect(&line.host).unwrap()));
        assert_eq!(code(&line.post(&headers, &body)), 200);
    }
}

#[test]
fn refused_requests_do_not_fill_the_log() {
    let line = Line::new();
    for _ in 0..60 {
        assert_eq!(code(&line.get("nothing", "")), 404);
    }
    let details = line.try_.app.act(&act("details")).unwrap();
    let about = text(&details, "text").matches(" refused, ").count();
    assert_eq!(about, 1, "{details}");
}

#[test]
fn a_window_hears_every_change_and_is_missed_when_it_goes() {
    let line = Line::new();
    assert!(line.server.alone_for().is_some() && !line.server.was_seen());
    let mut stream = TcpStream::connect(&line.host).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let (key, host) = (&line.key, &line.host);
    let request = format!(
        "GET /{key}/events HTTP/1.1\r\nHost: {host}\r\nSec-Fetch-Site: same-origin\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).unwrap();
    let mut heard = String::new();
    let mut until = |what: &str| {
        let end = Instant::now() + Duration::from_secs(20);
        let mut piece = [0; 65536];
        while !heard.contains(what) {
            assert!(Instant::now() < end, "{what}: {heard}");
            let got = stream.read(&mut piece).unwrap();
            assert!(got > 0, "{what}: {heard}");
            heard += &String::from_utf8_lossy(&piece[..got]);
        }
        heard.clear();
    };
    until("text/event-stream");
    until("\"title\":\"Your files\"");
    assert!(line.server.alone_for().is_none() && line.server.was_seen());
    line.try_.found();
    line.try_.app.act(&act("next")).unwrap();
    until("\"title\":\"Where to\"");
    // Closed: nobody tells the program, it notices.
    drop(stream);
    let end = Instant::now() + Duration::from_secs(10);
    while line.server.alone_for().is_none() {
        assert!(Instant::now() < end, "it never notices");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_program_that_ends_is_no_longer_shown_by_the_next_start() {
    let line = Line::new();
    let address = line.server.address();
    // It is given a second each time, and this computer may be busy.
    assert!((0..20).any(|_| crate::server::answers(&address)));
    assert!(!crate::server::answers(&format!("{address}x")));
    line.try_.app.end();
    assert!(!crate::server::answers(&address));
}

#[test]
fn films_that_are_missing_are_missed() {
    let try_ = Try::with(|made_up| std::fs::remove_file(made_up.path("films-final.bin")).unwrap());
    let page = try_.until("looked through", |p| text(row(p, "films"), "mark") == "bad");
    is_plain(&page);
    assert!(
        lines(row(&page, "films")).starts_with("The file with the films is missing."),
        "{}",
        page.pretty()
    );
    assert_eq!(page.at("main.off"), Some(&Json::Bool(true)));
}

/// Packs of the older form are said to be slow, and still work.
#[test]
fn the_older_form_of_packs_is_named() {
    let try_ = Try::with(|made_up| {
        put(
            &made_up.path("packs/levels.rpf.gpk"),
            &pack(1, 3 * MIB + MIB / 2, 2 << 20),
        );
    });
    let page = try_.found();
    is_plain(&page);
    assert_eq!(text(row(&page, "packs"), "mark"), "warn");
    assert!(
        lines(row(&page, "packs")).contains("Older packs."),
        "{}",
        page.pretty()
    );
}
