//! BareMetal VI Setup: the one program on the PC that makes the game set and brings it to the iPhone.
//!
//! It has no window of its own. It serves a page to this computer only (`server.rs`) and shows it with Edge, which
//! every Windows has. What the page shows is decided in `page.rs`, what a press does in `app.rs`, and the work is in
//! `job.rs`. The set itself (`make.rs`, `check.rs`) is the one of `tools/ios/make_set.py`, to the letter.

// Without this Windows opens a black window beside ours.
#![cfg_attr(not(test), windows_subsystem = "windows")]

mod app;
mod around;
mod browse;
mod cable;
mod check;
mod choice;
mod files;
mod graphics;
mod job;
mod list;
mod log;
mod look;
mod make;
mod notes;
mod page;
mod pieces;
mod say;
mod send;
mod server;
mod sha;
mod system;
mod trouble;
mod ways;
mod work;

#[cfg(test)]
mod tests;

use std::ffi::OsString;
use std::fs::{File, TryLockError};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use app::{App, Around};
use make::Sizes;
use server::Server;

/// The title of the page, and so of its window.
const TITLE: &str = "BareMetal VI Setup";
/// So long nobody has to look before the program ends by itself: after the window was closed, before the first one
/// came, and where nothing is opened.
const CLOSED: Duration = Duration::from_secs(20);
const NEVER_CAME: Duration = Duration::from_secs(120);
const QUIET: Duration = Duration::from_secs(600);
/// Edge is there within a few seconds, or it does not come.
const EDGE_COMES: Duration = Duration::from_secs(20);
/// A start that finds another one waits so long for its page or for its end. One that was ended while it waited for
/// a computer that is switched off is gone after 21 s.
const TURN: Duration = Duration::from_secs(30);

/// What a thread that broke down left behind is still the best there is.
pub fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What stands behind the program's name when it is started.
#[derive(Debug, Default, PartialEq)]
struct Said {
    /// Opens nothing and prints the address: for tests.
    quiet: bool,
    /// Looks for no iPhone, so that Apple's service on this computer is left alone: for tests.
    no_iphone: bool,
    /// Another folder for its notes.
    own: Option<PathBuf>,
    /// A made-up computer.
    made_up: Option<PathBuf>,
}

impl Said {
    fn read(words: impl Iterator<Item = OsString>) -> Result<Said, String> {
        let mut said = Said::default();
        let mut words = words;
        while let Some(word) = words.next() {
            let mut path = || words.next().map(PathBuf::from);
            match word.to_str() {
                Some("--quiet") => said.quiet = true,
                Some("--no-iphone") => said.no_iphone = true,
                Some("--own") => said.own = path(),
                Some("--made-up") if cfg!(feature = "stand-in") => said.made_up = path(),
                _ => {
                    return Err(format!(
                        "{} is not known.\n--quiet: open nothing and print the address\n--no-iphone: do not look for an iPhone\n--own FOLDER: where its notes go",
                        word.display()
                    ));
                }
            }
        }
        Ok(said)
    }

    fn around(&self) -> Option<Box<dyn Around>> {
        #[cfg(feature = "stand-in")]
        if let Some(file) = &self.made_up {
            return Some(Box::new(around::MadeUp::told_by(file)?));
        }
        Some(Box::new(around::ThisPc::new(self.quiet, !self.no_iphone)))
    }
}

fn main() -> ExitCode {
    system::console();
    system::polite();
    let said = Said::read(std::env::args_os().skip(1));
    let quiet = said.as_ref().map_or(true, |s| s.quiet);
    match said.and_then(|said| run(&said)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(text) if quiet => {
            eprintln!("{text}");
            ExitCode::FAILURE
        }
        Err(text) => {
            system::message(TITLE, &text);
            ExitCode::FAILURE
        }
    }
}

/// The only one of this program that may work in `own`. It is so until it ends, however it ends.
struct Only {
    _held: File,
    address: PathBuf,
}

enum Turn {
    Ours(Only),
    /// Another one runs, and this is its page.
    Theirs(String),
    /// Another one is there and shows no page.
    Stuck,
}

fn turn(own: &Path, patience: Duration) -> std::io::Result<Turn> {
    std::fs::create_dir_all(own)?;
    let address = own.join("address.txt");
    let held = File::create(own.join("running.lock"))?;
    let end = Instant::now() + patience;
    loop {
        match held.try_lock() {
            Ok(()) => {
                _ = std::fs::remove_file(&address);
                return Ok(Turn::Ours(Only {
                    _held: held,
                    address,
                }));
            }
            Err(TryLockError::Error(error)) => return Err(error),
            Err(TryLockError::WouldBlock) => {}
        }
        // It may have been started a moment ago, or be at its end.
        let theirs = std::fs::read_to_string(&address);
        if let Some(address) = theirs.ok().filter(|address| server::answers(address)) {
            return Ok(Turn::Theirs(address));
        }
        if Instant::now() > end {
            return Ok(Turn::Stuck);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

impl Only {
    fn tell(&self, address: &str) -> std::io::Result<()> {
        files::write_whole(&self.address, address)
    }
}

impl Drop for Only {
    fn drop(&mut self) {
        _ = std::fs::remove_file(&self.address);
    }
}

fn print(address: &str) {
    let mut out = std::io::stdout();
    _ = writeln!(out, "{address}");
    _ = out.flush();
}

fn run(said: &Said) -> Result<(), String> {
    let own = said.own.clone().unwrap_or_else(system::own_folder);
    let sorry = |error: std::io::Error| {
        format!(
            "BareMetal VI Setup cannot start.\nIt cannot write its notes into {}.\n{error}",
            own.display()
        )
    };
    let only = match turn(&own, TURN).map_err(sorry)? {
        Turn::Ours(only) => only,
        Turn::Stuck => {
            return Err(
                "BareMetal VI Setup is still closing.\nStart it again in a minute.".to_owned(),
            );
        }
        // One copy at a time: the second start shows the first one.
        Turn::Theirs(address) if said.quiet => {
            print(&address);
            return Ok(());
        }
        Turn::Theirs(address) => {
            if !system::bring_forward(TITLE) && !system::show(&address, &own) {
                return Err(
                    "BareMetal VI Setup is running already, but no browser opens.".to_owned(),
                );
            }
            return Ok(());
        }
    };
    let around = said
        .around()
        .ok_or("The made-up computer cannot be read.")?;
    let app = App::new(&own, around, Sizes::default()).map_err(sorry)?;
    app.log
        .say(&format!("{TITLE} {}", env!("CARGO_PKG_VERSION")));
    let server = Server::start(app.clone()).map_err(|error| {
        app.log.say(&format!("no page: {error}"));
        format!("BareMetal VI Setup cannot show its window.\n{error}")
    })?;
    let address = server.address();
    only.tell(&address).map_err(sorry)?;
    if said.quiet {
        print(&address);
    } else if !system::show(&address, &own) {
        return Err(
            "BareMetal VI Setup needs a browser to show its window, and none opens.".to_owned(),
        );
    }
    stay(said, &app, &server, &own);
    let by_hand = app.is_over();
    app.end();
    // What was begun is brought to a good end: a second at the most, a few at the very most.
    let end = Instant::now() + Duration::from_secs(8);
    while app.is_busy() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    // The page hears that it is over. Then its window goes too, if it is one of its own.
    std::thread::sleep(Duration::from_millis(300));
    if by_hand && !said.quiet {
        system::close_window(TITLE);
    }
    app.log.say("ends");
    Ok(())
}

/// What the program knows of its window.
#[derive(Clone, Copy, Debug)]
struct Seen {
    /// So long none has been there.
    alone: Duration,
    /// So long ago the program opened one.
    shown: Duration,
    /// Whether one ever came.
    ever: bool,
    /// Whether the usual browser was asked for one.
    other: bool,
    /// Something is copied or checked.
    busy: bool,
    /// Something happened that somebody has to know.
    calls: bool,
}

#[derive(Debug, PartialEq)]
enum Next {
    Wait,
    Show,
    OtherBrowser,
    End,
}

fn next(quiet: bool, seen: &Seen) -> Next {
    if quiet {
        return match !seen.busy && seen.alone > QUIET {
            true => Next::End,
            false => Next::Wait,
        };
    }
    if seen.calls {
        return Next::Show;
    }
    if !seen.ever && !seen.other && seen.shown > EDGE_COMES {
        return Next::OtherBrowser;
    }
    let patience = if seen.ever { CLOSED } else { NEVER_CAME };
    // A window that was just opened needs a moment too.
    match !seen.busy && seen.alone.min(seen.shown) > patience {
        true => Next::End,
        false => Next::Wait,
    }
}

/// Stays as long as there is something to do or somebody to look.
fn stay(said: &Said, app: &App, server: &Server, own: &Path) {
    let mut shown = Instant::now();
    let mut other = false;
    while !app.is_over() {
        std::thread::sleep(Duration::from_millis(250));
        let calls = app.calls();
        let Some(alone) = server.alone_for() else {
            continue;
        };
        let seen = Seen {
            alone,
            shown: shown.elapsed(),
            ever: server.was_seen(),
            other,
            busy: app.is_busy(),
            calls,
        };
        match next(said.quiet, &seen) {
            Next::Wait => {}
            Next::Show => {
                app.log.say("shows its window again");
                system::show(&server.address(), own);
                shown = Instant::now();
            }
            Next::OtherBrowser => {
                app.log
                    .say("Edge does not come, asks for the usual browser");
                system::open(&server.address());
                other = true;
            }
            Next::End => return,
        }
    }
}

#[cfg(test)]
mod start {
    use super::*;

    #[test]
    fn it_knows_its_switches_and_no_others() {
        let read = |words: &[&str]| Said::read(words.iter().map(OsString::from));
        assert_eq!(read(&[]), Ok(Said::default()));
        let said = read(&["--quiet", "--own", "D:\\x"]).unwrap();
        assert!(said.quiet && said.own.as_deref() == Some(Path::new("D:\\x")));
        assert!(!said.no_iphone && read(&["--no-iphone"]).unwrap().no_iphone);
        assert!(read(&["--loud"]).is_err());
    }

    /// Its window was open for an hour and is open.
    const OPEN: Seen = Seen {
        alone: Duration::ZERO,
        shown: Duration::from_secs(3600),
        ever: true,
        other: false,
        busy: false,
        calls: false,
    };

    fn seconds(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn it_ends_a_while_after_its_window_was_closed() {
        let closed = |s| Seen {
            alone: seconds(s),
            ..OPEN
        };
        // Long enough for a page that is loaded again.
        assert_eq!(next(false, &closed(5)), Next::Wait);
        assert_eq!(next(false, &closed(21)), Next::End);
    }

    #[test]
    fn a_copy_goes_on_without_a_window_and_shows_it_again_at_the_end() {
        let copying = Seen {
            alone: seconds(3000),
            busy: true,
            ..OPEN
        };
        assert_eq!(next(false, &copying), Next::Wait);
        let done = Seen {
            busy: false,
            calls: true,
            ..copying
        };
        assert_eq!(next(false, &done), Next::Show);
        // Now it waits for the window it has just opened, and not for ever.
        let opened = |s| Seen {
            shown: seconds(s),
            calls: false,
            ..done
        };
        assert_eq!(next(false, &opened(3)), Next::Wait);
        assert_eq!(next(false, &opened(21)), Next::End);
    }

    #[test]
    fn without_edge_the_usual_browser_is_asked_once() {
        let nobody = |s, other| Seen {
            alone: seconds(s),
            shown: seconds(s),
            ever: false,
            other,
            ..OPEN
        };
        assert_eq!(next(false, &nobody(5, false)), Next::Wait);
        assert_eq!(next(false, &nobody(21, false)), Next::OtherBrowser);
        assert_eq!(next(false, &nobody(21, true)), Next::Wait);
        assert_eq!(next(false, &nobody(121, true)), Next::End);
    }

    #[test]
    fn a_quiet_one_opens_nothing_and_ends_after_ten_minutes() {
        let seen = Seen {
            alone: seconds(599),
            calls: true,
            ..OPEN
        };
        assert_eq!(next(true, &seen), Next::Wait);
        assert_eq!(
            next(
                true,
                &Seen {
                    ever: false,
                    ..seen
                }
            ),
            Next::Wait
        );
        let later = Seen {
            alone: seconds(601),
            ..seen
        };
        assert_eq!(next(true, &later), Next::End);
        assert_eq!(
            next(
                true,
                &Seen {
                    busy: true,
                    ..later
                }
            ),
            Next::Wait
        );
    }

    #[test]
    fn the_second_start_finds_the_first_one() {
        let own = tempfile::tempdir().unwrap();
        let turn = |patience| super::turn(own.path(), seconds(patience)).unwrap();
        let Turn::Ours(only) = turn(0) else {
            panic!("nobody else is there");
        };
        let page = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let first = format!("http://{}/x/", page.local_addr().unwrap());
        only.tell(&first).unwrap();
        std::thread::spawn(move || {
            for stream in page.incoming() {
                stream
                    .unwrap()
                    .write_all(b"HTTP/1.1 200 OK\r\n\r\n")
                    .unwrap();
            }
        });
        let Turn::Theirs(address) = turn(10) else {
            panic!("two at the same time");
        };
        assert_eq!(address, first);
        drop(only);
        assert!(matches!(turn(0), Turn::Ours(_)));
    }

    #[test]
    fn a_first_one_that_no_longer_answers_is_not_shown() {
        let own = tempfile::tempdir().unwrap();
        let turn = |patience| super::turn(own.path(), seconds(patience)).unwrap();
        let Turn::Ours(only) = turn(0) else {
            panic!("nobody else is there");
        };
        // It was ended, but the system still holds its port: it takes a request and says nothing.
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        only.tell(&format!("http://{}/x/", port.local_addr().unwrap()))
            .unwrap();
        assert!(matches!(turn(0), Turn::Stuck));
        // As soon as it is gone the new one starts.
        let gone = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(only);
        });
        assert!(matches!(turn(20), Turn::Ours(_)));
        gone.join().unwrap();
    }
}
