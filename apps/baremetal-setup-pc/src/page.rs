//! What the window shows, and every word in it, as a function of what the program knows. The page in the browser
//! only draws it (`web/setup.js`).

use baremetal_json::{Json, object};
use baremetal_setup::words;

use crate::app::{Page, Sheet, State};
use crate::browse::{self, Browse, For};
use crate::cable::Seen;
use crate::choice;
use crate::job::{End, Source, To, Work};
use crate::pieces::Of;
use crate::send::Question;
use crate::system::{Plugged, drive_of};
use crate::trouble::{CHANGE, INSTALL, Trouble, root_of};
use crate::ways::{self, Mark, Target, Way};
use crate::work::{Progress, Step};
use crate::{list, say};

/// Something to press.
struct Button {
    title: String,
    /// What it does, as [`crate::app::App::act`] takes it.
    act: Json,
    /// It cannot be pressed now.
    off: bool,
}

impl Button {
    fn new(title: impl Into<String>, act: &str) -> Button {
        Button {
            title: title.into(),
            act: object([("do", act.into())]),
            off: false,
        }
    }

    fn with(mut self, name: &str, value: impl Into<Json>) -> Button {
        self.act.set(name, value.into());
        self
    }

    fn off_if(mut self, off: bool) -> Button {
        self.off = off;
        self
    }

    fn json(self) -> Json {
        object([
            ("title", self.title.into()),
            ("act", self.act),
            ("off", self.off.into()),
        ])
    }
}

fn buttons(all: Vec<Button>) -> Json {
    all.into_iter().map(Button::json).collect::<Vec<_>>().into()
}

fn texts(all: Vec<String>) -> Json {
    let all = all.into_iter().filter(|t| !t.is_empty());
    all.map(Json::from).collect::<Vec<_>>().into()
}

fn mark(mark: Mark) -> Json {
    let name = match mark {
        Mark::None => "",
        Mark::Good => "good",
        Mark::Warn => "warn",
        Mark::Bad => "bad",
        Mark::Busy => "busy",
    };
    name.into()
}

/// One line of a list: what it is, what is known of it, whether it is right, and a button.
struct Row {
    id: String,
    icon: &'static str,
    title: String,
    /// A path, which may lose folders from its middle; several have a line each.
    path: Option<String>,
    text: Vec<String>,
    mark: Mark,
    button: Option<Button>,
    /// The whole row can be pressed: one of several is chosen.
    pick: Option<Button>,
    chosen: bool,
}

impl Row {
    fn new(id: impl Into<String>, icon: &'static str, title: impl Into<String>, mark: Mark) -> Row {
        Row {
            id: id.into(),
            icon,
            title: title.into(),
            path: None,
            text: Vec::new(),
            mark,
            button: None,
            pick: None,
            chosen: false,
        }
    }

    fn text(mut self, text: impl Into<String>) -> Row {
        self.text.push(text.into());
        self
    }

    fn json(self) -> Json {
        object([
            ("id", self.id.into()),
            ("icon", self.icon.into()),
            ("title", self.title.into()),
            ("path", self.path.map_or(Json::Null, Json::from)),
            ("text", texts(self.text)),
            ("mark", mark(self.mark)),
            ("button", self.button.map_or(Json::Null, Button::json)),
            ("pick", self.pick.map_or(Json::Null, Button::json)),
            ("chosen", self.chosen.into()),
        ])
    }
}

/// How far the work is.
struct Run {
    at: Option<f64>,
    halted: bool,
    left: String,
    middle: String,
    right: String,
    now: String,
    /// The steps and where the work is among them.
    stages: Vec<(&'static str, &'static str)>,
}

struct View {
    /// `list`: words on the left, a list on the right. `open`: words, and something along the lower edge.
    form: &'static str,
    picture: &'static str,
    step: String,
    title: String,
    text: Vec<String>,
    /// A path that belongs to the text, on a line of its own.
    path: Option<String>,
    main: Option<Button>,
    others: Vec<Button>,
    back: bool,
    rows: Vec<Row>,
    /// What to do next, one after the other: a number or a symbol, a title and a line.
    steps: Vec<(&'static str, String, String)>,
    /// The lines of the steps are paths.
    paths: bool,
    run: Option<Run>,
}

impl View {
    fn new(form: &'static str, picture: &'static str, step: &str, title: &str) -> View {
        View {
            form,
            picture,
            step: step.to_owned(),
            title: title.to_owned(),
            text: Vec::new(),
            path: None,
            main: None,
            others: Vec::new(),
            back: false,
            rows: Vec::new(),
            steps: Vec::new(),
            paths: false,
            run: None,
        }
    }
}

/// The whole page.
pub fn page(state: &State) -> Json {
    let (name, view) = match (state.page, &state.work) {
        (Page::Start, _) if state.last.is_some() => ("unfinished", unfinished(state)),
        (Page::Start, _) => ("start", start(state)),
        (Page::Where, _) => ("where", places(state)),
        (Page::Work, Some(work)) => ("work", working(work)),
        (Page::Done, Some(work)) => ("done", done(state, work)),
        (Page::Trouble, Some(work)) => ("trouble", trouble(work)),
        _ => ("start", start(state)),
    };
    let sheet = question(state).or_else(|| state.sheet.as_ref().map(|s| sheet(state, s)));
    let line = if view.paths { "path" } else { "text" };
    let steps = view.steps.into_iter().map(|(mark, title, text)| {
        object([
            ("mark", mark.into()),
            ("title", title.into()),
            (line, text.into()),
        ])
    });
    object([
        ("version", env!("CARGO_PKG_VERSION").into()),
        ("page", name.into()),
        ("form", view.form.into()),
        ("picture", view.picture.into()),
        ("step", view.step.into()),
        ("title", view.title.into()),
        ("text", texts(view.text)),
        ("path", view.path.map_or(Json::Null, Json::from)),
        ("main", view.main.map_or(Json::Null, Button::json)),
        ("others", buttons(view.others)),
        (
            "back",
            if view.back {
                Button::new("Back", "back").json()
            } else {
                Json::Null
            },
        ),
        (
            "rows",
            view.rows
                .into_iter()
                .map(Row::json)
                .collect::<Vec<_>>()
                .into(),
        ),
        ("steps", steps.collect::<Vec<_>>().into()),
        ("run", view.run.map_or(Json::Null, run_json)),
        ("sheet", sheet.unwrap_or_default()),
        // Closing the window then asks once.
        ("busy", state.running().is_some().into()),
    ])
}

fn run_json(run: Run) -> Json {
    let stages = run
        .stages
        .into_iter()
        .map(|(title, mark)| object([("title", title.into()), ("mark", mark.into())]));
    object([
        ("at", run.at.map_or(Json::Null, Json::from)),
        (
            "percent",
            run.at.map_or(Json::Null, |at| (at.floor() as u64).into()),
        ),
        ("halted", run.halted.into()),
        ("left", run.left.into()),
        ("middle", run.middle.into()),
        ("right", run.right.into()),
        ("now", run.now.into()),
        ("stages", stages.collect::<Vec<_>>().into()),
    ])
}

// ---- The first page: what was found

fn start(state: &State) -> View {
    let mut view = View::new("list", "files", "Step 1 of 3", "Your files");
    if let Some(set) = &state.choice.set {
        view.title = "Game set".to_owned();
        view.text = vec![
            "This PC has a finished game set.".to_owned(),
            "You can copy it to the iPhone or to a drive.".to_owned(),
        ];
        let mut row = Row::new("set", "files", "Game set", Mark::Good);
        row.path = Some(set.folder.display().to_string());
        let made = say::day(&set.made).map_or(String::new(), |day| format!("Made {day}. "));
        let files = say::count(set.files as u64, "file", "files");
        row = row.text(format!("{made}{files}, {}.", say::gb(set.bytes)));
        row.button = Some(Button::new("Change", "sets"));
        view.rows.push(row);
        view.others.push(Button::new("Check files", "check"));
    } else {
        view.text.push(
            match (state.searching, state.found.is_empty()) {
                (true, true) => "Looking through this PC for your copy of the game and its packs.",
                _ => "The game set for the iPhone is made from these. They are only read, never changed.",
            }
            .to_owned(),
        );
        view.rows
            .extend([game(state), packs(state), films(state), graphics(state)]);
    }
    view.rows.push(iphone(state));
    view.rows.push(drives(state));
    let main = Button::new("Choose where to copy", "next");
    view.main = Some(main.off_if(!state.is_ready()));
    if !state.searching && state.choice.set.is_none() && !state.is_whole() {
        view.others.push(Button::new("Search again", "search"));
    }
    view
}

/// What is wrong with one kind of thing: the first of it, and how many more there are.
fn wrong(state: &State, of: Of) -> Option<String> {
    let all = state.all.as_ref()?;
    let mut wrong = all.wrong.iter().filter(|w| w.of == of);
    let first = wrong.next()?.text.clone();
    Some(match wrong.count() {
        0 => first,
        1 => format!("{first} One more thing is wrong."),
        more => format!("{first} {more} more things are wrong."),
    })
}

fn row_for(state: &State, of: Of, there: bool) -> Row {
    let (id, icon, title) = match of {
        Of::Game => ("game", "pad", "Game"),
        Of::Packs => ("packs", "files", "Packs"),
        Of::Films => ("films", "play", "Films"),
        Of::Graphics => ("graphics", "brush", "Graphics programs"),
    };
    let mark = match there {
        true => Mark::Good,
        false if state.searching => Mark::Busy,
        false => Mark::Bad,
    };
    let mut row = Row::new(id, icon, title, mark);
    let title = if there { "Change" } else { "Choose folder" };
    let act = if there {
        ("change", id)
    } else {
        ("browse", id)
    };
    row.button = Some(Button::new(title, act.0).with("of", act.1));
    row
}

fn game(state: &State) -> Row {
    let folder = state.choice.pieces.game.as_ref();
    let row = row_for(state, Of::Game, folder.is_some());
    let Some(folder) = folder else {
        return match state.searching {
            true => row.text("Searching."),
            false => row.text("Not found. Choose the folder with your copy of the game."),
        };
    };
    let mut row = row;
    row.path = Some(folder.display().to_string());
    match (wrong(state, Of::Game), &state.all) {
        (Some(wrong), _) => {
            row.mark = Mark::Bad;
            row.text(wrong)
        }
        (None, Some(all)) => {
            let version = baremetal_setup::VERSION;
            let archives = say::count(all.archives as u64, "archive", "archives");
            row.text(format!("Version {version}, {archives}."))
        }
        (None, None) => busy(row),
    }
}

fn busy(mut row: Row) -> Row {
    row.mark = Mark::Busy;
    row
}

fn paths(folders: &[std::path::PathBuf]) -> Vec<String> {
    folders.iter().map(|p| p.display().to_string()).collect()
}

fn packs(state: &State) -> Row {
    let folders = &state.choice.pieces.packs;
    let mut row = row_for(state, Of::Packs, !folders.is_empty());
    if folders.is_empty() {
        if state.searching {
            return row.text("Searching.");
        }
        row.button = Some(Button::new("What is needed", "needed"));
        return row.text("None found on this PC. The program cannot make them itself yet.");
    }
    row.path = Some(paths(folders).join("\n"));
    let Some(all) = &state.all else {
        return busy(row);
    };
    let size = say::gb(all.packs_bytes);
    let count = match all.archives {
        0 => format!(
            "{}, {size}.",
            say::count(all.packed as u64, "pack", "packs")
        ),
        of => format!("{} of {of} finished, {size}.", all.packed),
    };
    if let Some(wrong) = wrong(state, Of::Packs) {
        row.mark = Mark::Bad;
        return row.text(count).text(wrong);
    }
    if all.slow {
        row.mark = Mark::Warn;
        return row.text(format!(
            "{count} Older packs. The game works, but loads much slower."
        ));
    }
    row.text(count)
}

fn films(state: &State) -> Row {
    let path = state.choice.pieces.films.as_ref();
    let mut row = row_for(state, Of::Films, path.is_some());
    if let Some(wrong) = wrong(state, Of::Films) {
        row.mark = Mark::Bad;
        row.path = path.map(|p| p.display().to_string());
        return row.text(wrong);
    }
    let Some(path) = path else {
        if state.searching {
            return row.text("Searching.");
        }
        row.mark = Mark::Warn;
        return row.text("None found. The game then has no films.");
    };
    row.path = Some(path.display().to_string());
    match state.all.as_ref().map(|all| all.films) {
        None => busy(row),
        Some(None) => row.text("Not needed. The films are in the packs."),
        Some(Some(films)) => {
            let count = say::count(films.count.into(), "film", "films");
            row.text(format!("{count}, {}.", say::gb(films.bytes)))
        }
    }
}

fn graphics(state: &State) -> Row {
    let (packed, loose) = (&state.choice.pieces.graphics, &state.choice.loose);
    let mut row = row_for(state, Of::Graphics, packed.is_some() || loose.is_some());
    if let Some(wrong) = wrong(state, Of::Graphics) {
        row.mark = Mark::Bad;
        row.path = packed.as_ref().map(|p| p.display().to_string());
        return row.text(wrong);
    }
    let count = |n: usize| say::count(n as u64, "program", "programs");
    if let Some(loose) = loose {
        row.path = Some(loose.folder.display().to_string());
        return row.text(format!(
            "{}. {DRAW} They are packed first, in a few minutes.",
            count(loose.count)
        ));
    }
    let Some(folder) = packed else {
        if state.searching {
            return row.text("Searching.");
        }
        row.mark = Mark::Warn;
        let how = if state.choice.by_hand.graphics {
            "Left out"
        } else {
            "None found"
        };
        return row.text(format!(
            "{how}. {DRAW} Without them the game only runs on an iPhone that already has them."
        ));
    };
    row.path = Some(folder.display().to_string());
    match state.all.as_ref().map(|all| all.graphics) {
        None => busy(row),
        Some(n) => row.text(format!("{}. {DRAW}", count(n.unwrap_or(0)))),
    }
}

/// What graphics programs are.
const DRAW: &str = "They draw the picture on the iPhone.";

fn iphone(state: &State) -> Row {
    let row = |title: &str, mark| Row::new("phone", "phone", title, mark);
    match &state.seen {
        None => row("iPhone", Mark::Busy).text("Looking for it."),
        Some(Seen::NoPhone) => row("iPhone", Mark::None)
            .text("Not connected. Connect it to this PC with its cable, or use a drive."),
        Some(Seen::NoService) => {
            let mut row = row("iPhone", Mark::None).text(
                "Windows cannot talk to an iPhone yet. Install Apple Devices from the Microsoft Store, or use a drive.",
            );
            row.button = Some(store());
            row
        }
        Some(Seen::Locked) => {
            row("iPhone", Mark::Warn).text("Connected, but locked. Unlock it with its code.")
        }
        Some(Seen::NotTrusted) => {
            row("iPhone", Mark::Warn).text("Connected. Unlock it, tap Trust and enter its code.")
        }
        Some(Seen::NoApp(phone)) => row(&ways::name(phone), Mark::Warn)
            .text(format!("BareMetal VI is not on this iPhone. {INSTALL}.")),
        Some(Seen::Ready(phone)) => row(&ways::name(phone), Mark::Good).text(format!(
            "iOS {}, {} free. BareMetal VI is installed.",
            phone.ios,
            say::gb(phone.free)
        )),
    }
}

fn store() -> Button {
    Button::new("Open the Store", "store")
}

fn drives(state: &State) -> Row {
    let plugged = state.drives.iter().filter(|d| d.plugged == Plugged::Usb);
    let all: Vec<String> = plugged
        .map(|d| format!("{} {}, {} free", d.name(), d.format, say::gb(d.free)))
        .collect();
    match all.is_empty() {
        true => Row::new("drives", "drive", "USB drives", Mark::None).text("None connected."),
        false => Row::new("drives", "drive", "USB drives", Mark::Good)
            .text(format!("{}.", all.join(". "))),
    }
}

/// A copy that was not finished when the program ended.
fn unfinished(state: &State) -> View {
    let mut view = View::new("open", "files", "Last copy", "Not finished");
    let Some(job) = &state.last else {
        return view;
    };
    let to = match &job.to {
        To::Phone => "the iPhone".to_owned(),
        To::Folder(home) => root_of(home),
    };
    view.text = vec![
        format!("The copy to {to} was not finished."),
        "What was copied is still there. It goes on where it was.".to_owned(),
    ];
    view.main = Some(Button::new("Resume copy", "resume-last"));
    view.others.push(Button::new(CHANGE, "forget-last"));
    let from = match &job.from {
        Source::Set(folder) => folder.display().to_string(),
        Source::Pieces { pieces, .. } => paths(&pieces.packs).join("\n"),
    };
    let (mark, to) = match &job.to {
        To::Phone => ("phone", "BareMetal VI on the iPhone".to_owned()),
        To::Folder(home) => ("folder", home.display().to_string()),
    };
    view.paths = true;
    view.steps = vec![
        ("files", "From".to_owned(), from),
        (mark, "To".to_owned(), to),
    ];
    view
}

// ---- The second page: where to

fn places(state: &State) -> View {
    let mut view = View::new("list", "files", "Step 2 of 3", "Where to");
    view.back = true;
    let bytes = state.bytes().unwrap_or(0);
    view.text = vec![
        format!("The game set takes {}.", say::gb(bytes)),
        "Straight to the iPhone is the shortest way.".to_owned(),
    ];
    let ways = ways::ways(state);
    let chosen = ways
        .iter()
        .find(|w| w.can && w.target.is_some() && w.target == state.target);
    let title = match chosen.map(|w| (&w.target, w)) {
        Some((Some(Target::Phone), _)) => "Copy to the iPhone".to_owned(),
        Some((Some(Target::Drive(root)), way)) if way.there => format!("Check {}", root_of(root)),
        Some((_, way)) if way.there => "Check this folder".to_owned(),
        Some((Some(Target::Drive(root)), _)) => format!("Copy to {}", root_of(root)),
        Some(_) if state.choice.set.is_some() => "Copy to this folder".to_owned(),
        Some(_) => "Make the set here".to_owned(),
        None => "Choose a place".to_owned(),
    };
    view.main = Some(Button::new(title, "begin").off_if(chosen.is_none()));
    let chosen = chosen.and_then(|w| w.target.clone());
    view.rows = ways
        .into_iter()
        .map(|way| place(way, chosen.as_ref()))
        .collect();
    if state.seen == Some(Seen::NoService) {
        // The first is always the iPhone.
        view.rows[0].button = Some(store());
    }
    view
}

fn place(way: Way, chosen: Option<&Target>) -> Row {
    let id = way.target.as_ref().map_or("none".to_owned(), Target::id);
    let mut row = Row::new(id.clone(), way.icon, way.title, way.mark);
    row.text = way.text;
    if way.target == Some(Target::Folder) {
        row.path = (!row.text.is_empty()).then(|| row.text.remove(0));
        row.button = Some(Button::new("Change", "browse").with("of", "place"));
    }
    if way.can {
        row.chosen = way.target.as_ref() == chosen;
        row.pick = Some(Button::new("", "pick").with("id", id));
    }
    row
}

// ---- The third page: at work

fn stage(step: Step) -> &'static str {
    match step {
        Step::Pack => "Pack",
        Step::Copy => "Copy",
        Step::Check => "Check",
    }
}

fn working(work: &Work) -> View {
    let step = if work.job.repair {
        "Repair"
    } else {
        "Step 3 of 3"
    };
    let mut view = View::new("open", "tour-1", step, "Copying");
    let progress = work.control.progress();
    let step = progress.as_ref().map_or(Step::Copy, |p| p.step);
    let stopped = work.end.is_some();
    let paused = progress.as_ref().is_some_and(|p| p.paused);
    let stopping = work.control.is_stopped() && !stopped;
    let to = match &work.job.to {
        To::Phone => "the iPhone".to_owned(),
        To::Folder(home) => root_of(home),
    };
    let (title, text) = match (&work.waits, step) {
        _ if stopped => (
            "Stopped",
            vec![match work.job.only_check {
                true => "Nothing was changed.".to_owned(),
                false => "What is copied stays. Resume copy goes on from there.".to_owned(),
            }],
        ),
        _ if stopping => ("Stopping", vec!["It stops after this file.".to_owned()]),
        (Some(trouble), _) => (
            trouble.title.as_str(),
            vec![trouble.text.clone(), trouble.way.clone()],
        ),
        _ if paused => (
            "Paused",
            vec!["Nothing is copied until you press Resume.".to_owned()],
        ),
        (None, Step::Pack) => (
            "Packing",
            vec![
                "Packing the graphics programs. This is done once.".to_owned(),
                stays_away("The copy"),
            ],
        ),
        (None, Step::Copy) if work.job.repair => (
            "Repairing",
            vec![
                "Only what is wrong is written again.".to_owned(),
                stays_away("The repair"),
            ],
        ),
        (None, Step::Copy) => {
            let hold = match &work.job.to {
                To::Phone => {
                    "Leave the iPhone connected and BareMetal VI closed until this is done."
                        .to_owned()
                }
                To::Folder(_) => format!("Leave {to} connected until this is done."),
            };
            ("Copying", vec![hold, stays_away("The copy")])
        }
        (None, Step::Check) => (
            "Checking",
            vec![
                format!("Every file is read back from {to} and compared."),
                match work.job.only_check || work.job.repair {
                    true => String::new(),
                    false => "You can skip this. The app compares every file again.".to_owned(),
                },
            ],
        ),
    };
    view.title = title.to_owned();
    view.text = text;
    if stopped {
        view.main = Some(match work.job.only_check {
            true => Button::new("Check again", "again"),
            false => Button::new("Resume copy", "again"),
        });
        view.others.push(Button::new(CHANGE, "back"));
    } else if !stopping {
        let pause = match paused {
            true => Button::new("Resume", "go"),
            false => Button::new("Pause", "pause"),
        };
        if work.waits.is_none() {
            view.others.push(pause);
        }
        if work.waits.as_ref().is_some_and(Trouble::needs_the_store) {
            view.others.push(store());
        }
        view.others.push(Button::new("Stop", "stop"));
        let can_skip = !work.job.only_check && !work.job.repair && work.waits.is_none();
        if step == Step::Check && can_skip && !paused {
            view.others.push(Button::new("Skip check", "skip"));
        }
    }
    let halted = stopped || paused || work.waits.is_some();
    view.run = progress.map(|p| run(work, &p, halted));
    view
}

/// The window is not needed for the work.
fn stays_away(what: &str) -> String {
    format!("You can close this window. {what} goes on, and the window comes back at the end.")
}

fn run(work: &Work, progress: &Progress, halted: bool) -> Run {
    let at = 100.0 * progress.done as f64 / progress.of.max(1) as f64;
    let now = work
        .steps
        .iter()
        .position(|s| *s == progress.step)
        .unwrap_or(0);
    let stages = work.steps.iter().enumerate().map(|(i, step)| {
        let mark = match i.cmp(&now) {
            std::cmp::Ordering::Less => "done",
            std::cmp::Ordering::Equal => "now",
            std::cmp::Ordering::Greater => "next",
        };
        (stage(*step), mark)
    });
    // One step alone needs no list of steps.
    let stages: Vec<_> = if work.steps.len() > 1 {
        stages.collect()
    } else {
        Vec::new()
    };
    let left = progress.left.filter(|_| !halted);
    Run {
        // A hundred is said when all is over, not a moment before.
        at: Some(if progress.done < progress.of {
            at.min(99.9)
        } else {
            at
        }),
        halted,
        left: say::gb_of(progress.done, progress.of),
        middle: match progress.speed {
            speed if speed > 0 && !halted => say::speed(speed),
            _ => String::new(),
        },
        right: left.map_or(String::new(), |s| format!("{} left", say::time(s))),
        now: match progress.file.as_str() {
            "" => String::new(),
            _ if halted => String::new(),
            file => words(file),
        },
        stages,
    }
}

// ---- The end

fn done(state: &State, work: &Work) -> View {
    let (step, title) = match (work.job.only_check, work.job.repair) {
        (true, _) => ("Game set", "Copied"),
        (_, true) => ("Game set", "Repaired"),
        _ => ("Step 3 of 3", "Copied"),
    };
    let mut view = View::new("open", "story", step, title);
    let Some(End::Done {
        files,
        bytes,
        checked,
        mended,
    }) = &work.end
    else {
        return view;
    };
    let files = say::count(*files as u64, "file", "files");
    let compared = if *checked { " and compared" } else { "" };
    let mended = match mended {
        0 => String::new(),
        n => format!(
            "{} written again.",
            say::count(*n as u64, "damaged file was", "damaged files were")
        ),
    };
    let size = say::gb(*bytes);
    if work.job.only_check {
        view.title = "All files are right".to_owned();
        view.text = vec![format!(
            "{files}, {size}, compared with the list of the set."
        )];
        view.main = Some(Button::new("Copy this set", "back"));
        view.others.push(Button::new("Close", "quit"));
        return view;
    }
    match &work.job.to {
        To::Phone => {
            view.text = vec![
                format!("{files}, {size}, are on the iPhone{compared}."),
                mended,
            ];
            view.steps = numbered([
                (
                    "Disconnect the cable",
                    "The files are on the iPhone.".to_owned(),
                ),
                (
                    "Open BareMetal VI",
                    "It finds the files by itself and checks every one.".to_owned(),
                ),
                (
                    "Leave it open",
                    "It then prepares the graphics. After that you can play.".to_owned(),
                ),
            ]);
            view.main = Some(Button::new("Close", "quit"));
        }
        To::Folder(home) if is_plugged(state, home) => {
            let root = root_of(home);
            view.text = vec![format!("{files}, {size}, are on {root}{compared}."), mended];
            view.steps = numbered([
                (
                    "Connect the drive",
                    format!("Eject {root} in Windows, then connect it to the iPhone."),
                ),
                (
                    "Start setup",
                    "Open BareMetal VI and tap Start setup, then USB drive or folder.".to_owned(),
                ),
                (
                    "Choose folder",
                    format!("Tap it, open the folder {} and tap Open.", list::NAME),
                ),
            ]);
            view.main = Some(Button::new("Close", "quit"));
            view.others
                .push(Button::new("Copy to another place", "back"));
        }
        To::Folder(home) => {
            if !work.job.repair {
                view.title = "Set is ready".to_owned();
            }
            view.text = vec![format!("{files}, {size}, are written{compared}."), mended];
            view.path = Some(home.display().to_string());
            view.main = Some(Button::new("Copy it to the iPhone", "back"));
            view.others.push(Button::new("Open folder", "open-folder"));
            view.others.push(Button::new("Close", "quit"));
        }
    }
    view
}

fn numbered(steps: [(&str, String); 3]) -> Vec<(&'static str, String, String)> {
    let numbers = ["1", "2", "3"].into_iter();
    numbers
        .zip(steps)
        .map(|(number, (title, text))| (number, title.to_owned(), text))
        .collect()
}

/// Whether a set lies on something that can be put into an iPhone.
fn is_plugged(state: &State, home: &std::path::Path) -> bool {
    drive_of(&state.drives, home).is_some_and(|d| d.plugged == Plugged::Usb)
}

fn trouble(work: &Work) -> View {
    let check = work.job.only_check;
    let progress = work.control.progress().filter(|p| p.done > 0 && !check);
    // Where nothing was copied, no copy was interrupted.
    let step = match &progress {
        _ if check => "Files checked",
        _ if work.job.repair => "Not repaired",
        Some(_) => "Copy interrupted",
        None => "Not copied",
    };
    let mut view = View::new("open", "support", step, "Interrupted");
    let again = Button::new(if check { "Check again" } else { "Try again" }, "again");
    let change = Button::new(CHANGE, "back");
    let trouble = work.trouble();
    // The bright button is the one that helps.
    (view.main, view.others) = match trouble {
        Some(_) if work.mends => (Some(Button::new("Repair", "repair")), vec![change]),
        Some(trouble) if trouble.needs_a_choice() => (Some(change), vec![again]),
        Some(trouble) if trouble.needs_the_store() => (Some(again), vec![store(), change]),
        _ => (Some(again), vec![change]),
    };
    if let Some(Trouble {
        title, text, way, ..
    }) = trouble
    {
        view.title.clone_from(title);
        if view.step == *title {
            // Not the same words twice.
            view.step = "Step 3 of 3".into();
        }
        view.text = vec![text.clone(), way.clone()];
        if work.mends {
            let way = "The game and its packs are on this PC. Repair writes only what is wrong.";
            view.text = vec![text.clone(), way.to_owned()];
        }
    }
    view.others.push(Button::new("Copy details", "details"));
    view.run = progress.map(|p| run(work, &p, true));
    view
}

// ---- What lies over a page

struct Over {
    title: String,
    text: Vec<String>,
    rows: Vec<Row>,
    /// Numbered lines.
    steps: Vec<String>,
    /// A line to type a path into.
    field: Option<String>,
    busy: bool,
    main: Option<Button>,
    others: Vec<Button>,
    /// Nothing but a button closes it.
    asks: bool,
}

impl Over {
    fn new(title: impl Into<String>) -> Over {
        Over {
            title: title.into(),
            text: Vec::new(),
            rows: Vec::new(),
            steps: Vec::new(),
            field: None,
            busy: false,
            main: None,
            others: Vec::new(),
            asks: false,
        }
    }

    fn json(self) -> Json {
        object([
            ("title", self.title.into()),
            ("text", texts(self.text)),
            (
                "rows",
                self.rows
                    .into_iter()
                    .map(Row::json)
                    .collect::<Vec<_>>()
                    .into(),
            ),
            ("steps", texts(self.steps)),
            ("field", self.field.map_or(Json::Null, Json::from)),
            ("busy", self.busy.into()),
            ("main", self.main.map_or(Json::Null, Button::json)),
            ("others", buttons(self.others)),
            ("asks", self.asks.into()),
        ])
    }
}

/// Files that are in the way, or old ones that would make room.
fn question(state: &State) -> Option<Json> {
    let asked = state.running()?.question.as_ref()?;
    // Every answer says which question it is for.
    let answer = |title: &str, act: &str| Button::new(title, act).with("n", asked.number);
    let (files, mut over) = match &asked.what {
        Question::OtherSet(home) => {
            let mut over = Over::new("Replace the game set?");
            let at = root_of(home);
            over.text = vec![
                format!("Another game set is on {at} and will be replaced."),
                "Until the copy is done there is no finished set on it.".to_owned(),
            ];
            let mut row = Row::new("home", "folder", "", Mark::None);
            row.path = Some(home.display().to_string());
            over.rows.push(row);
            over.main = Some(answer("Replace", "yes"));
            over.others.push(answer("Stop the copy", "no"));
            over.asks = true;
            return Some(over.json());
        }
        Question::Replace(files) => {
            let mut over = Over::new("Replace these files?");
            let (count, names) = match files.len() {
                1 => ("a file".to_owned(), "name"),
                n => (say::count(n as u64, "file", "files"), "names"),
            };
            over.text.push(format!(
                "BareMetal VI on the iPhone already has {count} with the same {names} and other content. Saves and settings stay."
            ));
            over.main = Some(answer("Replace", "yes"));
            (files, over)
        }
        Question::Older(files) => {
            let mut over = Over::new("Remove the older game files?");
            over.text.push(
                "There is only room if the older game files are removed. You cannot play until the copy is done. Saves and settings stay."
                    .to_owned(),
            );
            over.main = Some(answer("Remove and copy", "yes"));
            (files, over)
        }
    };
    // The largest first: they say the most about what this is.
    let mut files: Vec<_> = files.iter().collect();
    files.sort_by_key(|(_, bytes)| std::cmp::Reverse(*bytes));
    let shown = if files.len() > 5 { 4 } else { files.len() };
    let (first, rest) = files.split_at(shown);
    for (path, bytes) in first {
        let name = path.rsplit(['/', '+']).next().unwrap_or(path);
        over.rows.push(
            Row::new(path.as_str(), "files", say::what(path), Mark::None)
                .text(format!("{name}, {}", say::gb(*bytes))),
        );
    }
    if !rest.is_empty() {
        let bytes = rest.iter().map(|(_, bytes)| bytes).sum();
        let title = format!("{} more files", rest.len());
        over.rows
            .push(Row::new("rest", "files", title, Mark::None).text(say::gb(bytes)));
    }
    over.others.push(answer("Stop the copy", "no"));
    over.asks = true;
    Some(over.json())
}

fn sheet(state: &State, sheet: &Sheet) -> Json {
    match sheet {
        Sheet::Needed => needed().json(),
        Sheet::Stop => {
            let mut over = Over::new("Stop the copy?");
            over.text
                .push("What is copied stays. You can go on with it at any time.".to_owned());
            over.main = Some(Button::new("Stop", "stop-yes"));
            over.others.push(Button::new("Keep copying", "close"));
            over.json()
        }
        Sheet::Change(of) => change(state, *of).json(),
        Sheet::Sets => {
            let mut over = Over::new("Game sets on this PC");
            for (i, set) in choice::sets(&state.found).enumerate() {
                let files = say::count(set.files as u64, "file", "files");
                let made = say::day(&set.made).map_or(String::new(), |day| format!("Made {day}. "));
                let mut row = Row::new(format!("{i}"), "files", "", Mark::None)
                    .text(format!("{made}{files}, {}.", say::gb(set.bytes)));
                row.path = Some(set.folder.display().to_string());
                row.chosen = state
                    .choice
                    .set
                    .as_ref()
                    .is_some_and(|s| s.folder == set.folder);
                row.pick = Some(Button::new("", "take").with("of", "set").with("n", i));
                over.rows.push(row);
            }
            over.main = Some(Button::new("Choose another folder", "browse").with("of", "set"));
            over.others.push(Button::new("Make a new set", "new-set"));
            over.others.push(Button::new("Close", "close"));
            over.json()
        }
        Sheet::Browse(browse) => folders(browse).json(),
    }
}

fn needed() -> Over {
    let mut over = Over::new("What is needed");
    over.text = vec![
        "The game as sold is too large for a phone. The game set is made from packs: the game\u{2019}s own archives, made smaller once.".to_owned(),
        "This program cannot make packs yet. Other tools do that and need most of a day. Then these must be on this PC or a drive:".to_owned(),
    ];
    over.steps = vec![
        "A folder with a finished pack for each archive of the game: files that end in .gpk, each with its .gpk.done.".to_owned(),
        "The file with the converted films.".to_owned(),
        "The folder with the graphics programs for the iPhone.".to_owned(),
    ];
    over.main = Some(Button::new("Search again", "search"));
    over.others
        .push(Button::new("Choose folder", "browse").with("of", "packs"));
    over.others.push(Button::new("Close", "close"));
    over
}

fn change(state: &State, of: Of) -> Over {
    let (id, title) = match of {
        Of::Game => ("game", "Game"),
        Of::Packs => ("packs", "Packs"),
        Of::Films => ("films", "Films"),
        Of::Graphics => ("graphics", "Graphics programs"),
    };
    let mut over = Over::new(title);
    let pieces = &state.choice.pieces;
    let mut add = |path: &std::path::Path, text: String, chosen: bool| {
        let i = over.rows.len();
        let mut row = Row::new(format!("{i}"), "folder", "", Mark::None).text(text);
        row.path = Some(path.display().to_string());
        row.chosen = chosen;
        row.pick = Some(Button::new("", "take").with("of", id).with("n", i));
        over.rows.push(row);
    };
    let found = &state.found;
    match of {
        Of::Game => {
            for game in choice::games(found) {
                let text = match game.is_right() {
                    true => format!("Version {}.", baremetal_setup::VERSION),
                    false => match game.wrong {
                        Some(_) => {
                            format!(
                                "Not version {}, which the app needs.",
                                baremetal_setup::VERSION
                            )
                        }
                        None => "Files of it are missing.".to_owned(),
                    },
                };
                add(
                    &game.folder,
                    text,
                    pieces.game.as_ref() == Some(&game.folder),
                );
            }
        }
        Of::Packs => {
            for packs in choice::packs(found) {
                let good = packs.packs.iter().filter(|p| p.wrong.is_none()).count();
                let form = if packs.is_slow() { " Older form." } else { "" };
                let count = say::count(good as u64, "finished pack", "finished packs");
                let text = format!("{count}, {}.{form}", say::gb(packs.bytes()));
                add(&packs.folder, text, pieces.packs.contains(&packs.folder));
            }
        }
        Of::Films => {
            for (path, films) in choice::films(found) {
                let count = say::count(films.count.into(), "film", "films");
                let text = format!("{count}, {}.", say::gb(films.bytes));
                add(path, text, pieces.films.as_ref() == Some(path));
            }
        }
        Of::Graphics => {
            let count = |n: usize| say::count(n as u64, "program", "programs");
            for (folder, n) in choice::packed_graphics(found) {
                let chosen = pieces.graphics.as_ref() == Some(folder);
                add(folder, format!("{}, packed.", count(n)), chosen);
            }
            for loose in choice::loose_graphics(found) {
                let chosen = state
                    .choice
                    .loose
                    .as_ref()
                    .is_some_and(|l| l.folder == loose.folder);
                let text = format!("{}, not packed yet.", count(loose.count));
                add(&loose.folder, text, chosen);
            }
        }
    }
    if over.rows.len() > 1 {
        over.text
            .push("Found on this PC. Choose the one to use.".to_owned());
    }
    over.main = Some(Button::new("Choose another folder", "browse").with("of", id));
    if of == Of::Packs {
        over.others
            .push(Button::new("Add a folder", "browse").with("of", "more-packs"));
    }
    if of == Of::Graphics {
        over.others
            .push(Button::new("Leave out", "without-graphics"));
    }
    over.others.push(Button::new("Close", "close"));
    over
}

fn folders(browse: &Browse) -> Over {
    let mut over = Over::new(browse.of.title());
    let at = browse.at.as_ref().map(|p| p.display().to_string());
    over.field = Some(at.unwrap_or_default());
    over.busy = browse.busy;
    let said = browse.said.clone().or_else(|| browse.here.clone());
    over.text = vec![match (browse.busy, said) {
        (true, _) => "Looking through this folder.".to_owned(),
        (false, Some(said)) => said,
        (false, None) if browse.at.is_none() => "Open a folder, or paste its path.".to_owned(),
        (false, None) if browse.inner.is_empty() => "There are no folders in here.".to_owned(),
        (false, None) => String::new(),
    }];
    if browse.more && !browse.busy {
        over.text.push(format!(
            "Only the first {} are shown. Type the path.",
            browse::MOST
        ));
    }
    for inner in &browse.inner {
        let mut row = Row::new(
            inner.name.as_str(),
            "folder",
            inner.name.as_str(),
            Mark::None,
        );
        row = row.text(inner.text.as_str());
        row.pick = Some(Button::new("", "into").with("path", inner.path.display().to_string()));
        over.rows.push(row);
    }
    let title = match browse.of {
        For::Place => "Put the set here",
        For::MorePacks => "Add this folder",
        _ => "Use this folder",
    };
    let off = browse.at.is_none() || browse.busy;
    over.main = Some(Button::new(title, "choose").off_if(off));
    if browse.at.is_some() {
        over.others
            .push(Button::new("Up", "up").off_if(browse.busy));
    }
    over.others.push(Button::new("Close", "close"));
    over
}
