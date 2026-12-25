//! A phone that does not exist, for tests.
//!
//! A small server on this computer that speaks like Apple's service and, behind it, like a phone with our app on
//! it: the list of phones, the pairing, the doorkeeper with TLS, the list of apps, the app's folder and the file
//! service. What would lie in the app's `Documents` lies in a folder of this computer. Everything that can go
//! wrong with a real phone can be made to go wrong here, while it runs:
//!
//! ```no_run
//! use baremetal_cable::{Seen, look, made_up};
//!
//! let phone = made_up::Phone::start("C:/somewhere/documents".as_ref()).unwrap();
//! assert!(matches!(look(&phone.service(), &[made_up::APP]), Seen::Ready(_)));
//! phone.change(|how| how.locked = true);
//! assert_eq!(look(&phone.service(), &[made_up::APP]), Seen::Locked);
//! phone.order("unplug-after 5000000").unwrap();
//! ```
//!
//! It is written from the same public descriptions as the rest of this crate, so it cannot show where those are
//! wrong. What it was held against is said in the tests.

mod cable;
mod files;
pub(crate) mod keys;
mod server;

use std::cell::Cell;
use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::Service;
pub use crate::put::Pace;
use cable::{Shared, lock};

/// The id the app has here unless somebody changes it.
pub const APP: &str = "org.baremetalvi.ios";

/// An app on the made-up phone.
#[derive(Clone, Debug, PartialEq)]
pub struct App {
    pub id: String,
    /// The name under its icon.
    pub name: String,
    pub build: String,
}

/// Whether the phone lets this computer in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trust {
    Yes,
    /// Nobody has tapped "Trust" yet: there is no pairing.
    Never,
    /// The phone has forgotten this computer and says so.
    TakenBack,
    /// It has forgotten it and hangs up in the middle of the handshake.
    HangsUp,
    /// Another phone answers, with a certificate of its own that the same root has signed.
    Stranger,
    /// The right key in another certificate.
    OtherCertificate,
}

/// Who does not answer, or too much.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Who {
    /// Apple's service on the computer.
    Computer,
    Door,
    Apps,
    House,
    Files,
}

/// What the phone does when it is asked for the hash of a piece of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hash {
    Right,
    /// It does not know how.
    Refused,
    HangsUp,
    Silent,
    Wrong,
}

/// What the file service does when a message comes before the last one was answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Several {
    /// Takes them one after the other.
    Fine,
    HangsUp,
    Refused,
    /// Says nothing any more on this line.
    Silent,
}

/// How the made-up phone is and what goes wrong with it.
#[derive(Clone, Debug)]
pub struct How {
    pub plugged: bool,
    /// It is the phone of somebody else, who trusts this computer as well: everything is the same but the number
    /// Apple's service knows it by.
    pub other_serial: bool,
    /// The same phone is also known over the network, as after "Sync over Wi-Fi", and answers there too.
    pub over_network: bool,
    /// There is a second phone on another cable that nobody has ever trusted.
    pub another: bool,
    pub locked: bool,
    /// Starts its services for this computer even while it is locked. Nobody has seen yet what a real one does.
    pub locked_lets_in: bool,
    pub trust: Trust,
    /// Both sides show certificates of the old form, version 1.
    pub old_certificates: bool,
    /// Talks TLS 1.2 only, like older versions of iOS.
    pub old_tls: bool,
    pub apps: Vec<App>,
    pub name: String,
    pub ios: String,
    pub total: u64,
    /// Really empty. Goes down with what is written.
    pub free: u64,
    /// Added to what the file service says about it, which nobody has compared with the truth yet.
    pub free_by_files: i64,
    /// Full after so many more bytes, whatever `free` says.
    pub full_after: Option<u64>,
    /// The cable is pulled out after so many more bytes, wherever that is in a message. Both directions count.
    pub unplug_after: Option<u64>,
    /// So many answers to a reading have one wrong byte.
    pub wrong_reads: u32,
    /// So many pieces are stored with one wrong byte.
    pub wrong_writes: u32,
    pub hash: Hash,
    /// How many lines to the app's folder there may be at the same time.
    pub lines: usize,
    /// How long one that is over still counts.
    pub lingers: Duration,
    /// The file service hangs up whenever a line has brought so many bytes.
    pub hang_up_after: Option<u64>,
    pub several: Several,
    /// Brings only half of what is asked for, whenever something is read.
    pub short_reads: bool,
    pub silent: Option<Who>,
    pub too_long: Option<Who>,
    /// Bytes a second, for both directions together, as with USB 2.
    pub speed: Option<u64>,
    /// What an answer of the phone needs until it is at the computer, beside the time of its bytes.
    pub delay: Duration,
    /// What the file service needs for one message, in which it does nothing else.
    pub work: Duration,
}

impl Default for How {
    fn default() -> How {
        How {
            plugged: true,
            other_serial: false,
            over_network: false,
            another: false,
            locked: false,
            locked_lets_in: false,
            trust: Trust::Yes,
            old_certificates: false,
            old_tls: false,
            apps: vec![App {
                id: APP.to_owned(),
                name: "BareMetal VI".to_owned(),
                build: "202612231200".to_owned(),
            }],
            name: "Made-up iPhone".to_owned(),
            ios: "26.2".to_owned(),
            total: 256_000_000_000,
            free: 200_000_000_000,
            free_by_files: 0,
            full_after: None,
            unplug_after: None,
            wrong_reads: 0,
            wrong_writes: 0,
            hash: Hash::Right,
            lines: usize::MAX,
            lingers: Duration::ZERO,
            hang_up_after: None,
            several: Several::Fine,
            short_reads: false,
            silent: None,
            too_long: None,
            speed: None,
            delay: Duration::ZERO,
            work: Duration::ZERO,
        }
    }
}

/// What the phone has seen since it was started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Bytes over the cable, to the phone and back, with everything around them.
    pub to_phone: u64,
    pub from_phone: u64,
    /// Bytes written to files, and read from them over the cable.
    pub written: u64,
    pub read: u64,
    /// Bytes it has read itself to say their hash.
    pub hashed: u64,
    /// Lines to the app's folder, all in all.
    pub lines: u64,
}

/// The made-up phone. It is gone when this is dropped; the folder stays.
pub struct Phone {
    shared: Arc<Shared>,
    address: SocketAddr,
    door: Option<JoinHandle<()>>,
}

impl Phone {
    /// Starts one on a free port of this computer. `documents` is the app's folder; it is made if it is not there.
    pub fn start(documents: &Path) -> io::Result<Phone> {
        Phone::start_at(documents, 0)
    }

    pub fn start_at(documents: &Path, port: u16) -> io::Result<Phone> {
        std::fs::create_dir_all(documents)?;
        let door = TcpListener::bind(("127.0.0.1", port))?;
        let address = door.local_addr()?;
        let shared = Arc::new(Shared::new(documents));
        let inside = shared.clone();
        let door = std::thread::spawn(move || {
            for caller in door.incoming() {
                if inside.over.load(Relaxed) {
                    return;
                }
                if let Ok(caller) = caller {
                    let inside = inside.clone();
                    std::thread::spawn(move || server::answer(&inside, caller));
                }
            }
        });
        Ok(Phone {
            shared,
            address,
            door: Some(door),
        })
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }

    pub fn service(&self) -> Service {
        Service {
            address: self.address,
        }
    }

    /// Changes how the phone is from now on. Taking the cable away ends every line at once.
    pub fn change(&self, change: impl FnOnce(&mut How)) {
        let (before, after) = {
            let mut how = lock(&self.shared.how);
            let before = how.plugged;
            change(&mut how);
            (before, how.plugged)
        };
        if after && !before {
            // A phone that is plugged in again has another number.
            self.shared.device.fetch_add(10, Relaxed);
        }
        if !after {
            self.shared.cut();
        }
    }

    pub fn how(&self) -> How {
        lock(&self.shared.how).clone()
    }

    /// Ends every line to the phone but leaves it on the cable.
    pub fn cut(&self) {
        self.shared.cut();
    }

    pub fn counts(&self) -> Counts {
        *lock(&self.shared.counts)
    }

    /// Everything that was changed in the folder over the cable, one after the other: `write a.coming`,
    /// `rename a.coming to a`, `remove b`, `cut c`, `folder d`. Several writes in a row to one file are one line.
    pub fn changes(&self) -> Vec<String> {
        lock(&self.shared.changes).clone()
    }

    /// Every kind of message the file service has heard, by its number; `open <n>`: the way a file was opened.
    pub fn asked(&self) -> Vec<String> {
        lock(&self.shared.asked).iter().cloned().collect()
    }

    /// The same as [`Phone::change`] in words, for a program of its own. See [`ORDERS`].
    pub fn order(&self, order: &str) -> Result<(), String> {
        let mut words = order.trim().splitn(2, ' ');
        let what = words.next().unwrap_or_default();
        let rest = words.next().unwrap_or_default().trim();
        let mut how = self.how();
        let number = || {
            rest.parse::<u64>()
                .map_err(|_| format!("{what}: a number is missing"))
        };
        let some = |n: u64| (n > 0).then_some(n);
        match what {
            "plug" => how.plugged = true,
            "unplug" => how.plugged = false,
            "lock" => how.locked = true,
            "unlock" => how.locked = false,
            "trust" => how.trust = Trust::Yes,
            "never-trusted" => how.trust = Trust::Never,
            "trust-taken-back" => how.trust = Trust::TakenBack,
            "app" if rest.is_empty() => how.apps = How::default().apps,
            "app" => {
                how.apps = vec![App {
                    id: rest.to_owned(),
                    ..how_app()
                }]
            }
            "add-app" if rest.is_empty() => return Err("add-app: an id is missing".to_owned()),
            "add-app" => how.apps.push(App {
                id: rest.to_owned(),
                ..how_app()
            }),
            "no-app" => how.apps.clear(),
            "other-phone" => how.other_serial = true,
            "first-phone" => how.other_serial = false,
            "name" => how.name = rest.to_owned(),
            "total" => how.total = number()?,
            "free" => how.free = number()?,
            "full-after" => how.full_after = Some(number()?),
            "not-full" => how.full_after = None,
            "unplug-after" => how.unplug_after = Some(number()?),
            "hang-up-after" => how.hang_up_after = some(number()?),
            "wrong-reads" => how.wrong_reads = number()? as u32,
            "wrong-writes" => how.wrong_writes = number()? as u32,
            "hash" => how.hash = Hash::Right,
            "no-hash" => how.hash = Hash::Refused,
            "silent" => how.silent = Some(who(rest)?),
            "too-long" => how.too_long = Some(who(rest)?),
            "answers" => (how.silent, how.too_long) = (None, None),
            "speed" => how.speed = some(number()? * 1_000_000),
            "delay" => how.delay = Duration::from_millis(number()?),
            "work" => how.work = Duration::from_millis(number()?),
            _ => return Err(format!("{what}: no such order")),
        }
        self.change(|old| *old = how);
        Ok(())
    }
}

fn how_app() -> App {
    How::default().apps.remove(0)
}

fn who(word: &str) -> Result<Who, String> {
    Ok(match word {
        "computer" => Who::Computer,
        "door" => Who::Door,
        "apps" => Who::Apps,
        "house" => Who::House,
        "files" => Who::Files,
        _ => return Err("computer, door, apps, house or files".to_owned()),
    })
}

/// What [`Phone::order`] understands.
pub const ORDERS: &str = "\
plug, unplug, unplug-after <bytes>     the cable
hang-up-after <bytes>                  every line breaks after so many bytes; 0: none does
lock, unlock                           the phone
trust, never-trusted, trust-taken-back this computer
app [<id>], add-app <id>, no-app       the app, under an id; one more beside it
other-phone, first-phone               somebody else's, with everything the same but its number
name <text>, total <bytes>, free <bytes>
full-after <bytes>, not-full           no room after so many bytes, whatever it says before
wrong-reads <n>, wrong-writes <n>      so many answers or pieces with one wrong byte
hash, no-hash                          whether it says the hash of a piece of a file
silent <who>, too-long <who>, answers  who: computer, door, apps, house, files
speed <MB a second>, delay <ms>, work <ms>   0: as fast as it goes";

impl Drop for Phone {
    fn drop(&mut self) {
        self.shared.over.store(true, Relaxed);
        self.shared.cut();
        // So that it stops waiting for the next caller.
        let _ = TcpStream::connect(self.address);
        if let Some(door) = self.door.take() {
            let _ = door.join();
        }
        self.shared.cut();
    }
}

thread_local! {
    static HURRY: Cell<Option<Duration>> = const { Cell::new(None) };
    static PACE: Cell<Option<Pace>> = const { Cell::new(None) };
}

/// What [`everywhere`] was told.
static EVERYWHERE: Mutex<(Option<Pace>, Option<Duration>)> = Mutex::new((None, None));

/// For tests: a phone that says nothing for so long counts as silent, for whatever is begun on this thread, and
/// [`crate::look()`] takes as long at the most. `None`: as for everybody.
///
/// Much time where nobody is silent makes a test hold on a busy computer, and little time makes one short that
/// waits for silence.
pub fn hurry(quiet: Option<Duration>) {
    HURRY.set(quiet);
}

pub(crate) fn hurried() -> Option<Duration> {
    HURRY.get().or_else(|| lock(&EVERYWHERE).1)
}

/// For tests and measurements: a [`crate::Docs`] opened on this thread cuts files up like this. `None`: as for
/// everybody. With a shorter part everything is shorter that goes by parts.
pub fn pace(pace: Option<Pace>) {
    PACE.set(pace);
}

pub(crate) fn paced() -> Option<Pace> {
    PACE.get().or_else(|| lock(&EVERYWHERE).0)
}

/// [`pace`] and [`hurry`] for every thread that has not said anything itself: for the tests of a program that works
/// on threads of its own.
pub fn everywhere(pace: Option<Pace>, quiet: Option<Duration>) {
    *lock(&EVERYWHERE) = (pace, quiet);
}
