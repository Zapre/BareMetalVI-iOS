//! Looks round on this computer for everything a set is made from, so that nobody has to know where it lies.
//!
//! Folders near the top come first, and those where people keep things: Downloads, the desktop, documents. What
//! was recognised is not looked into any further, and neither are the folders of Windows and of programs. After
//! [`LONGEST`] the search ends with what it has: whatever lies deeper can be chosen by hand.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::graphics::Loose;
use crate::make::WORK;
use crate::pieces::{self, Films, Game, Packs};
use crate::{list, lock};

/// No search takes longer.
pub const LONGEST: Duration = Duration::from_secs(25);
/// How deep below a drive's top or a person's folder.
const DEEPEST: usize = 5;
const THREADS: usize = 4;

/// Folders with nothing of ours in them, some of them very large.
const SKIPPED: [&str; 14] = [
    "windows",
    "windows.old",
    "program files",
    "program files (x86)",
    "programdata",
    "appdata",
    "application data",
    "windowsapps",
    "perflogs",
    "recovery",
    "msocache",
    "system volume information",
    "node_modules",
    "__pycache__",
];

/// Something a set can be made from.
#[derive(Clone, Debug, PartialEq)]
pub enum Found {
    Game(Game),
    Packs(Packs),
    Films(PathBuf, Films),
    /// Packed graphics programs: the folder and how many there are.
    Graphics(PathBuf, usize),
    /// Graphics programs as the converter leaves them, a file for each.
    Loose(Loose),
    Set(FoundSet),
}

/// A finished set.
#[derive(Clone, Debug, PartialEq)]
pub struct FoundSet {
    pub folder: PathBuf,
    /// When it was made, as its list says.
    pub made: String,
    /// When its list was written.
    pub changed: u64,
    pub files: usize,
    pub bytes: u64,
}

/// What is known of a folder that may be a set: `None`, it is none, `Some(None)`, one that is not finished.
fn set_in(folder: &Path) -> Option<Option<FoundSet>> {
    let begun = folder.join(WORK).is_file();
    if !begun && !folder.join(list::LIST).is_file() {
        return None;
    }
    Some(finished_set(folder).filter(|_| !begun))
}

/// The finished set in exactly this folder.
pub fn finished_set(folder: &Path) -> Option<FoundSet> {
    let (entries, _) = pieces::from_set(folder)?;
    let (set, _) = list::read(folder)?;
    let list = std::fs::metadata(folder.join(list::LIST)).ok()?;
    Some(FoundSet {
        folder: folder.to_owned(),
        made: set.made,
        changed: crate::files::changed(&list),
        files: entries.len(),
        bytes: entries.iter().map(|e| e.bytes).sum(),
    })
}

/// How a search went.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Searched {
    pub folders: usize,
    pub took: Duration,
    /// Nothing was left out for want of time.
    pub all: bool,
}

#[derive(Default)]
struct Queue {
    /// Depth first in the order, then how it came in.
    open: BinaryHeap<Reverse<(usize, usize, PathBuf)>>,
    came: usize,
    /// Folders that are being looked at.
    busy: usize,
    done: HashSet<PathBuf>,
    /// Folders with packs that were told already.
    roots: HashSet<PathBuf>,
    folders: usize,
}

impl Queue {
    fn add(&mut self, deep: usize, path: PathBuf) {
        self.came += 1;
        self.open.push(Reverse((deep, self.came, path)));
    }
}

/// Looks through `starts` and everything below, and tells what it finds as it goes.
pub fn search(
    starts: &[PathBuf],
    longest: Duration,
    stop: &AtomicBool,
    tell: &(dyn Fn(Found) + Sync),
) -> Searched {
    let began = Instant::now();
    let mut first = Queue::default();
    for start in starts {
        first.add(0, start.clone());
    }
    let queue = Mutex::new(first);
    let more = Condvar::new();
    let over = || stop.load(Relaxed) || began.elapsed() > longest;
    let work = || {
        let mut held = lock(&queue);
        loop {
            if over() {
                break;
            }
            if let Some(Reverse((deep, _, folder))) = held.open.pop() {
                if !held.done.insert(folder.clone()) {
                    continue;
                }
                held.busy += 1;
                held.folders += 1;
                drop(held);
                let inner = look_at(&folder, &queue, tell);
                held = lock(&queue);
                held.busy -= 1;
                if deep < DEEPEST {
                    for path in inner {
                        held.add(deep + 1, path);
                    }
                }
                more.notify_all();
                continue;
            }
            if held.busy == 0 {
                break;
            }
            // Somebody else may still find folders. The wait ends by itself, for the clock.
            let waited = more.wait_timeout(held, Duration::from_millis(200));
            held = waited.unwrap_or_else(std::sync::PoisonError::into_inner).0;
        }
        more.notify_all();
    };
    std::thread::scope(|scope| {
        for _ in 1..THREADS {
            scope.spawn(work);
        }
        work();
    });
    let queue = lock(&queue);
    Searched {
        folders: queue.folders,
        took: began.elapsed(),
        all: queue.open.is_empty() && !over(),
    }
}

/// Looks at one folder, tells what it is, and gives the folders in it that are worth a look.
fn look_at(folder: &Path, queue: &Mutex<Queue>, tell: &(dyn Fn(Found) + Sync)) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let (mut inner, mut packs, mut films) = (Vec::new(), Vec::new(), Vec::new());
    let (mut program, mut archive, mut set, mut prebuilt, mut keys) =
        (false, false, false, false, false);
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let small = name.to_lowercase();
        // A link into another place is no folder here: its target is found where it is.
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            let hidden = small.starts_with(['.', '$']);
            if !hidden && !SKIPPED.contains(&small.as_str()) {
                inner.push(entry.path());
            }
            continue;
        }
        match small.rsplit_once('.').map_or("", |(_, end)| end) {
            "gpk" => packs.push(name.into_owned()),
            "exe" => program = true,
            "rpf" => archive = true,
            "bin" if small.contains("film") => films.push(entry.path()),
            // Whoever builds programs marks the folders whose content can be made again.
            "tag" if small == "cachedir.tag" => return Vec::new(),
            _ => {
                set |= small == list::LIST || small == WORK;
                prebuilt |= name == "PREBUILT";
                keys |= is_key(&name);
            }
        }
    }
    if set && let Some(set) = set_in(folder) {
        if let Some(set) = set {
            tell(Found::Set(set));
        }
        return Vec::new();
    }
    if program
        && archive
        && let Some(game) = Game::at(folder)
    {
        tell(Found::Game(game));
        return Vec::new();
    }
    if !packs.is_empty() {
        let root = pieces::packs_begin_at(folder, &packs);
        if lock(queue).roots.insert(root.clone()) {
            let packs = Packs::read(&root);
            if packs.packs.iter().any(|p| p.wrong.is_none()) {
                tell(Found::Packs(packs));
            }
        }
        return Vec::new();
    }
    if prebuilt {
        match pieces::graphics_in(folder) {
            Some(root) => {
                let count = root.join("library-cache/entries.bmc");
                tell(Found::Graphics(
                    root,
                    pieces::count_of_programs(&count).unwrap_or(0),
                ));
            }
            None if keys => {
                if let Some(loose) = Loose::read(folder) {
                    tell(Found::Loose(loose));
                }
            }
            None => {}
        }
        return Vec::new();
    }
    for path in films {
        if let Some(read) = Films::read(&path) {
            tell(Found::Films(path, read));
        }
    }
    inner
}

/// The name of a graphics program: 64 letters and digits.
pub fn is_key(name: &str) -> bool {
    let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    name.len() == 64 && name.bytes().all(hex)
}

/// Where a search begins: beside the program, where people keep things, then the top of every drive.
pub fn starts(drives: &[crate::system::Drive]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let beside = std::env::current_exe().ok();
    out.extend(beside.and_then(|exe| exe.parent().map(Path::to_owned)));
    if let Some(home) = crate::system::home() {
        out.extend(["Downloads", "Desktop", "Documents"].map(|name| home.join(name)));
    }
    // Folders of other computers can take minutes. They are chosen by hand.
    let near = drives
        .iter()
        .filter(|d| d.plugged != crate::system::Plugged::Network);
    out.extend(near.map(|d| d.root.clone()));
    out.retain(|p| p.is_dir());
    out
}

// ---- Which of several

/// The packs to begin with: one folder, or several of the same name on different drives, that have a pack for
/// every archive; of these the newer form, then the newest. Without such a folder the one with the most.
pub fn best_packs(found: &[Packs], archives: &[String]) -> Vec<PathBuf> {
    let covers = |of: &[&Packs]| {
        let whole = |archive: &String| {
            let mut all = of.iter().flat_map(|p| &p.packs);
            all.any(|p| p.archive == *archive && p.wrong.is_none())
        };
        archives.iter().filter(|a| whole(a)).count()
    };
    let name = |p: &Packs| {
        let name = p.folder.file_name().unwrap_or_default();
        name.to_string_lossy().to_lowercase()
    };
    let mut choices: Vec<Vec<&Packs>> = found.iter().map(|p| vec![p]).collect();
    for (i, one) in found.iter().enumerate() {
        if found[..i].iter().any(|p| name(p) == name(one)) {
            continue;
        }
        let same: Vec<&Packs> = found.iter().filter(|p| name(p) == name(one)).collect();
        // Folders that hold the same pack are two versions of the same thing, not two halves.
        let mut seen = HashSet::new();
        let mut all = same.iter().flat_map(|p| &p.packs);
        if same.len() > 1 && all.all(|p| seen.insert(&p.archive)) {
            choices.push(same);
        }
    }
    let best = choices.into_iter().max_by_key(|of| {
        let count = covers(of);
        let whole = !archives.is_empty() && count == archives.len();
        let slow = of.iter().any(|p| p.is_slow());
        let newest = of.iter().map(|p| p.finished()).max().unwrap_or(0);
        let packs: usize = of.iter().map(|p| p.packs.len()).sum();
        (
            whole,
            whole && !slow,
            if whole { 0 } else { count.max(packs) },
            newest,
        )
    });
    best.unwrap_or_default()
        .iter()
        .map(|p| p.folder.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{MadeUp, pack, put};

    fn all(starts: &[PathBuf]) -> Vec<Found> {
        let found = Mutex::new(Vec::new());
        let stop = AtomicBool::new(false);
        let how = search(starts, LONGEST, &stop, &|f| lock(&found).push(f));
        assert!(how.all);
        found.into_inner().unwrap()
    }

    #[test]
    fn everything_is_found_and_nothing_twice() {
        let made_up = MadeUp::new();
        // Inside the game and the packs nothing else is looked for; copies in hidden places do not count.
        for skipped in ["AppData/x", "$Recycle.Bin", ".hidden", "target"] {
            put(
                &made_up.path(skipped).join("levels.rpf.gpk"),
                &pack(1, 500, 1),
            );
            put(&made_up.path(skipped).join("levels.rpf.gpk.done"), b"{}");
        }
        put(&made_up.path("target/CACHEDIR.TAG"), b"");
        let found = all(&[made_up.path("packs"), made_up.path("")]);
        let count = |f: fn(&Found) -> bool| found.iter().filter(|x| f(x)).count();
        assert_eq!(count(|f| matches!(f, Found::Game(_))), 1, "{found:?}");
        assert_eq!(count(|f| matches!(f, Found::Packs(_))), 1, "{found:?}");
        assert_eq!(count(|f| matches!(f, Found::Films(..))), 1);
        assert_eq!(count(|f| matches!(f, Found::Graphics(_, 7))), 1);
        assert_eq!(found.len(), 4);
    }

    #[test]
    fn a_set_is_a_set_and_not_a_folder_with_packs() {
        let made_up = MadeUp::new();
        let home = made_up.home();
        crate::tests::Run::default()
            .make(&made_up.collect().entries, &home)
            .unwrap_or_else(|e| panic!("{e:?}"));
        let found = all(&[made_up.path("drive")]);
        let [Found::Set(set)] = &found[..] else {
            panic!("{found:?}");
        };
        assert_eq!(
            (&set.folder, set.made.as_str()),
            (&home, "2026-12-23T16:05+01:00")
        );
        // One that lost a file is not offered, and its packs are not either.
        std::fs::remove_file(home.join("game+XCurl.dll")).unwrap();
        assert_eq!(all(&[made_up.path("drive")]), []);
        // One that is not finished neither.
        std::fs::remove_file(home.join(list::LIST)).unwrap();
        put(&home.join(WORK), b"");
        assert_eq!(all(&[made_up.path("drive")]), []);
    }

    #[test]
    fn loose_graphics_programs_are_told_apart_from_packed_ones() {
        let made_up = MadeUp::new();
        let loose = made_up.path("metal-cache");
        put(&loose.join("PREBUILT"), b"v1\n");
        for i in 0..3 {
            put(&loose.join(format!("{i:064x}")), b"x");
        }
        let found = all(&[made_up.path("metal-cache")]);
        assert_eq!(found, [Found::Loose(Loose::read(&loose).unwrap())]);
        assert!(matches!(&found[0], Found::Loose(l) if l.count == 3));
    }

    #[test]
    fn of_several_packs_the_whole_ones_win_then_the_newer_form() {
        let archives = ["a.rpf".to_owned(), "b.rpf".to_owned()];
        let at = tempfile::tempdir().unwrap();
        let folder = |name: &str, packs: &[&str], block: u32| {
            for pack_of in packs {
                put(
                    &at.path().join(name).join(format!("{pack_of}.gpk")),
                    &pack(1, 500, block),
                );
                put(
                    &at.path().join(name).join(format!("{pack_of}.gpk.done")),
                    b"{}",
                );
                std::thread::sleep(Duration::from_millis(15));
            }
            Packs::read(&at.path().join(name))
        };
        let new = folder("new", &["a.rpf", "b.rpf"], 1 << 18);
        let old = folder("old", &["a.rpf", "b.rpf"], 1 << 21);
        let part = folder("part", &["a.rpf"], 1 << 18);
        let halves = [
            folder("c/set", &["a.rpf"], 1 << 18),
            folder("d/set", &["b.rpf"], 1 << 18),
        ];
        let best = |of: &[&Packs]| {
            let of: Vec<Packs> = of.iter().map(|p| (*p).clone()).collect();
            best_packs(&of, &archives)
        };
        assert_eq!(best(&[&part, &old]), std::slice::from_ref(&old.folder));
        assert_eq!(
            best(&[&new, &part, &old]),
            std::slice::from_ref(&new.folder)
        );
        assert_eq!(
            best(&[&old, &halves[0], &part, &halves[1]]),
            [halves[0].folder.clone(), halves[1].folder.clone()]
        );
        assert_eq!(best(&[&part]), std::slice::from_ref(&part.folder));
        assert!(best(&[]).is_empty());
    }

    #[test]
    fn a_search_ends_when_its_time_is_over() {
        let made_up = MadeUp::new();
        let stop = AtomicBool::new(false);
        let how = search(&[made_up.path("")], Duration::ZERO, &stop, &|_| {});
        assert!(!how.all);
    }
}
