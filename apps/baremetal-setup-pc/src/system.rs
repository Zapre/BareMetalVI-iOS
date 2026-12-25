//! What only the system can do: drives, the window, chance, staying awake. All of it is for Windows, where this
//! program runs. The rest exists so that the tests and the checks of the repository run elsewhere too.

#[cfg_attr(windows, path = "system/windows.rs")]
#[cfg_attr(not(windows), path = "system/other.rs")]
mod here;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub use here::{
    Awake, bring_forward, clock_is_ahead_by, close_window, console, drives, free, message, open,
    polite, random, setting_of_app, start,
};

/// How a drive is connected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plugged {
    /// Built in.
    Inside,
    /// On a USB port, or a card or stick: something that can be put into an iPhone.
    Usb,
    /// A folder of another computer.
    Network,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Drive {
    /// `E:\`
    pub root: PathBuf,
    /// What its owner called it. Shown, never written down.
    pub label: String,
    /// `exFAT`, `NTFS`, `FAT32` and so on, as the system calls it.
    pub format: String,
    pub total: u64,
    pub free: u64,
    pub plugged: Plugged,
    /// It has a head that moves: two files at the same time are slower than one after the other.
    pub turns: bool,
}

impl Drive {
    /// `E:`
    pub fn name(&self) -> String {
        crate::trouble::root_of(&self.root)
    }
}

/// The drives of other computers, by letter, and what each said last.
///
/// Such a computer may be switched off. Then Windows waits for it, 21 s on the PC this was measured on, and nothing
/// ends that, not even the end of the program. So a thread of its own asks, and nobody waits for the answer.
#[cfg_attr(not(windows), allow(dead_code))]
pub struct Far(Mutex<BTreeMap<char, Answer>>);

struct Answer {
    /// `None`: the question is still open.
    came: Option<Instant>,
    drive: Option<Drive>,
}

/// So long an answer of another computer is good enough.
const AGAIN: Duration = Duration::from_secs(30);

#[cfg_attr(not(windows), allow(dead_code))]
impl Far {
    pub const fn new() -> Far {
        Far(Mutex::new(BTreeMap::new()))
    }

    /// What is known of a drive at this moment. `None`: it has not answered, or never does.
    pub fn drive(
        &'static self,
        letter: char,
        ask: impl FnOnce() -> Option<Drive> + Send + 'static,
    ) -> Option<Drive> {
        let mut all = crate::lock(&self.0);
        let known = all.remove(&letter);
        let due = known
            .as_ref()
            .is_none_or(|a| a.came.is_some_and(|came| came.elapsed() >= AGAIN));
        let came = known.as_ref().and_then(|a| a.came).filter(|_| !due);
        let drive = known.and_then(|a| a.drive);
        let answer = Answer {
            came,
            drive: drive.clone(),
        };
        all.insert(letter, answer);
        if due {
            std::thread::spawn(move || {
                let drive = ask();
                let came = Some(Instant::now());
                crate::lock(&self.0).insert(letter, Answer { came, drive });
            });
        }
        drive
    }
}

/// Folders that play drives, for the pictures of the pages: the folder and the letter it stands for.
#[cfg(any(test, feature = "stand-in"))]
pub static MADE_UP: std::sync::RwLock<Vec<(PathBuf, String)>> = std::sync::RwLock::new(Vec::new());

/// The folder and the name of the made-up drive a path is on.
#[cfg(any(test, feature = "stand-in"))]
pub fn made_up_drive(path: &Path) -> Option<(PathBuf, String)> {
    let all = MADE_UP
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    all.iter().find(|(root, _)| path.starts_with(root)).cloned()
}

/// The drive a path is on.
pub fn drive_of<'a>(drives: &'a [Drive], path: &Path) -> Option<&'a Drive> {
    let same = |d: &&Drive| {
        let (a, b) = (d.root.to_string_lossy(), path.to_string_lossy());
        b.get(..a.len()).is_some_and(|b| b.eq_ignore_ascii_case(&a))
    };
    drives
        .iter()
        .filter(same)
        .max_by_key(|d| d.root.as_os_str().len())
}

/// Half of the processor's cores, as far as this program goes.
pub fn half_of_the_cores() -> usize {
    // The system counts two threads for a core; a quarter of them is half of the cores at the least.
    let threads = std::thread::available_parallelism().map_or(2, std::num::NonZero::get);
    (threads / 4).max(1)
}

/// The person's own folder, for a log without a name in it.
pub fn home() -> Option<PathBuf> {
    let name = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(name).map(PathBuf::from)
}

/// Where the program keeps its notes.
pub fn own_folder() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    base.or_else(home)
        .unwrap_or_else(std::env::temp_dir)
        .join("BareMetal VI Setup")
}

/// Shows an address in a window of its own: Edge without its bars, else whatever browser there is.
pub fn show(address: &str, own_folder: &Path) -> bool {
    let edge = edge().is_some_and(|edge| {
        let mut command = Command::new(edge);
        command
            .arg(format!("--app={address}"))
            // A profile of its own: no accounts, no extensions, and a window that ends with its process.
            .arg(format!(
                "--user-data-dir={}",
                own_folder.join("window").display()
            ))
            .args([
                "--window-size=1280,800",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-extensions",
                "--disable-sync",
                "--disable-background-mode",
                "--disable-features=Translate,msEdgeSidebarV2,msHubApps,msUndersideButton",
            ]);
        start(&mut command)
    });
    edge || open(address)
}

fn edge() -> Option<PathBuf> {
    let said = setting_of_app("msedge.exe").map(PathBuf::from);
    let usual = ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(|base| PathBuf::from(base).join("Microsoft/Edge/Application/msedge.exe"));
    said.into_iter().chain(usual).find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_drive_of_a_path_is_the_one_it_begins_with() {
        let drive = |root: &str| Drive {
            root: root.into(),
            label: String::new(),
            format: "NTFS".into(),
            total: 1,
            free: 1,
            plugged: Plugged::Inside,
            turns: false,
        };
        let drives = [drive("C:\\"), drive("E:\\")];
        let of = |path: &str| drive_of(&drives, Path::new(path)).map(Drive::name);
        assert_eq!(of("e:\\x\\y"), Some("E:".to_owned()));
        assert_eq!(of("F:\\x"), None);
    }

    #[test]
    fn nobody_waits_for_a_computer_that_is_switched_off() {
        static FAR: Far = Far::new();
        let there = Drive {
            root: "Z:\\".into(),
            label: "Films".into(),
            format: "NTFS".into(),
            total: 2,
            free: 1,
            plugged: Plugged::Network,
            turns: false,
        };
        let (switch_on, off) = std::sync::mpsc::channel::<Drive>();
        // The question stays open as long as nothing is sent.
        assert_eq!(FAR.drive('Z', move || off.recv().ok()), None);
        // It is not asked twice at the same time.
        assert_eq!(FAR.drive('Z', || panic!("asked again")), None);
        switch_on.send(there.clone()).unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        while FAR.drive('Z', || panic!("asked again")).is_none() {
            assert!(Instant::now() < end, "the answer never came");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(FAR.drive('Z', || None), Some(there));
    }

    #[test]
    fn chance_is_never_the_same_twice() {
        assert_ne!(random(), random());
        assert_ne!(random(), [0; 16]);
    }

    #[test]
    fn this_computer_has_a_drive_with_room() {
        let here = std::env::temp_dir();
        assert!(free(&here).is_some_and(|f| f > 0));
        if cfg!(windows) {
            let drives = drives();
            let drive = drive_of(&drives, &here).expect("the drive the tests run on");
            assert!(drive.total >= drive.free && !drive.format.is_empty());
        }
    }
}
