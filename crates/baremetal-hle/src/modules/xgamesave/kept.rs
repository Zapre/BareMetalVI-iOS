//! Copies of the game's saves, kept on the device (`BAREMETAL_SAVES_KEPT`).
//!
//! The game has one version of each slot. One that it writes over, deletes or cannot load any more is gone,
//! and with it somebody's story. So each start that finds the saves changed since the last copy makes one
//! more, before any of the game's code runs: `saves-kept/<unix time>`, beside `saves` and outside the game's
//! quota. It is made as `<unix time>.new` and renamed when it is whole, so a name that is only a number is
//! always a whole copy. The newest ones stay, and all of the last day.
//!
//! To go back to a copy, its name goes into the file `saves-kept/restore`; the next start does it
//! ([`restore`]). What is replaced is kept as a copy first.

use std::io;
use std::path::{Path, PathBuf};

const DAY: u64 = 24 * 60 * 60;
/// How many of the newest copies stay when the switch does not say it with a number.
const NEWEST: usize = 10;

/// How many of the newest copies the switch asks for; `None` is off.
fn wanted(raw: Option<&str>) -> Option<usize> {
    match raw.map(str::trim) {
        None | Some("" | "0" | "off") => None,
        Some(n) => Some(n.parse().unwrap_or(NEWEST)),
    }
}

/// Where a test ends the operation as a killed process would.
fn step() {
    #[cfg(test)]
    tests::cut_off();
}

fn remove(dir: &Path) -> io::Result<()> {
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Half of something: an update of the game that was cut off (`v<N>.new`), a container or copy on its way out.
fn half(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "new" || e == "gone")
}

/// The files under `root` by their path in it, with their sizes; none when there is no such folder.
fn files(root: &Path) -> io::Result<Vec<(PathBuf, u64)>> {
    let mut out = Vec::new();
    let mut folders = vec![PathBuf::new()];
    while let Some(folder) = folders.pop() {
        let entries = match std::fs::read_dir(root.join(&folder)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound && out.is_empty() => break,
            entries => entries?,
        };
        for entry in entries {
            let entry = entry?;
            let path = folder.join(entry.file_name());
            let kind = entry.file_type()?;
            if kind.is_file() {
                out.push((path, entry.metadata()?.len()));
            } else if kind.is_dir() && !half(&path) {
                folders.push(path);
            }
        }
    }
    out.sort();
    Ok(out)
}

/// Copies `files` from `from` into `to`, which is made anew. On the phone each is a clone of the file, which
/// writes no data; the game never changes a file in place, but a clone would stand even that.
fn copy(from: &Path, files: &[(PathBuf, u64)], to: &Path) -> io::Result<()> {
    remove(to)?;
    std::fs::create_dir_all(to)?;
    for (path, _) in files {
        let target = to.join(path);
        if let Some(folder) = target.parent() {
            std::fs::create_dir_all(folder)?;
        }
        std::fs::copy(from.join(path), target)?;
        step();
    }
    Ok(())
}

/// Whether `other` holds the same files as `saves` (`files`) with the same bytes.
fn same(saves: &Path, files_of: &[(PathBuf, u64)], other: &Path) -> bool {
    files(other).is_ok_and(|theirs| theirs == files_of)
        && files_of.iter().all(|(path, _)| {
            matches!((std::fs::read(saves.join(path)), std::fs::read(other.join(path))), (Ok(a), Ok(b)) if a == b)
        })
}

/// The whole copies by their times, oldest first. What is left of others goes.
fn copies(kept: &Path) -> Vec<u64> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(kept).into_iter().flatten().flatten() {
        let (path, name) = (entry.path(), entry.file_name());
        if !path.is_dir() {
            continue;
        }
        if half(&path) {
            let _ = remove(&path);
        } else if let Some(time) = name.to_str().and_then(|n| n.parse::<u64>().ok().filter(|t| t.to_string() == n)) {
            out.push(time);
        }
    }
    out.sort_unstable();
    out
}

/// Copies `saves` if there are any and the newest copy is not the same already. The name of the new copy.
fn keep(saves: &Path, kept: &Path, now: u64) -> io::Result<Option<u64>> {
    let mine = files(saves)?;
    let last = copies(kept).last().copied();
    if mine.is_empty() || last.is_some_and(|last| same(saves, &mine, &kept.join(last.to_string()))) {
        return Ok(None);
    }
    // A clock that was set back must not make the new copy an old one.
    let time = last.map_or(now, |last| now.max(last + 1));
    let staged = kept.join(format!("{time}.new"));
    copy(saves, &mine, &staged)?;
    std::fs::rename(&staged, kept.join(time.to_string()))?;
    step();
    Ok(Some(time))
}

/// Lets go of what is neither one of the `newest` copies nor younger than a day.
fn prune(kept: &Path, now: u64, newest: usize) -> io::Result<()> {
    for time in copies(kept).into_iter().rev().skip(newest) {
        if now.saturating_sub(time) >= DAY {
            // Off its name first: what is half gone is no copy.
            let gone = kept.join(format!("{time}.gone"));
            std::fs::rename(kept.join(time.to_string()), &gone)?;
            step();
            remove(&gone)?;
        }
    }
    Ok(())
}

/// Puts the copy `time` in the place of `saves`. Only before the game has opened its saves.
fn restore(saves: &Path, kept: &Path, time: u64, now: u64) -> io::Result<()> {
    let from = kept.join(time.to_string());
    let theirs = files(&from)?;
    if theirs.is_empty() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "there is no such copy"));
    }
    let staged = saves.with_file_name("saves.new");
    copy(&from, &theirs, &staged)?;
    std::fs::rename(&staged, saves.with_file_name("saves.whole"))?;
    step();
    finish(saves, kept, now)
}

/// The last part of a restore: the whole copy beside `saves` takes its place, once the state it replaces is
/// a copy too. Also at each start, for a restore that was cut off here.
fn finish(saves: &Path, kept: &Path, now: u64) -> io::Result<()> {
    let (whole, old) = (saves.with_file_name("saves.whole"), saves.with_file_name("saves.old"));
    if whole.is_dir() {
        if saves.is_dir() {
            keep(saves, kept, now)?;
            remove(&old)?;
            std::fs::rename(saves, &old)?;
            step();
        }
        std::fs::rename(&whole, saves)?;
        step();
    }
    remove(&old)?;
    remove(&saves.with_file_name("saves.new"))
}

/// A restore that went wrong is over: the saves are what they were, and the copy does not come back at some
/// later start.
fn give_up(saves: &Path) {
    if !saves.is_dir() {
        let _ = std::fs::rename(saves.with_file_name("saves.old"), saves);
    }
    let _ = remove(&saves.with_file_name("saves.whole"));
}

/// All of it, at one start: a restore that is asked for, then the copy.
fn at_start(saves: &Path, now: u64, newest: usize) -> io::Result<()> {
    let kept = saves.with_file_name("saves-kept");
    let mut restored = finish(saves, &kept, now);
    let ask = kept.join("restore");
    if let Ok(name) = std::fs::read_to_string(&ask) {
        // Taken away first: a restore that goes wrong must not come again with every start.
        std::fs::remove_file(&ask)?;
        restored = match name.trim().parse() {
            Ok(time) => restore(saves, &kept, time, now),
            Err(_) => Err(io::Error::new(io::ErrorKind::InvalidInput, "saves-kept/restore names no copy")),
        };
        if restored.is_ok() {
            tracing::info!(copy = name.trim(), "saves: the copy is back in place; what was there before is a copy now");
        }
    }
    if let Err(e) = restored {
        give_up(saves);
        tracing::warn!(%e, "saves: the copy could not be put back; the saves stay as they are");
    }
    match keep(saves, &kept, now)? {
        Some(time) => {
            prune(&kept, now, newest)?;
            tracing::info!(copy = time, copies = copies(&kept).len(), "saves: changed since the last start, a copy is kept");
        }
        None => tracing::info!(copies = copies(&kept).len(), "saves: nothing new to keep"),
    }
    Ok(())
}

/// At the start of the title, before its first instruction.
pub(crate) fn start(saves: &Path) {
    let raw = baremetal_core::switches::SAVES_KEPT.var().ok();
    let Some(newest) = wanted(raw.as_deref()) else {
        return;
    };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let _saves = super::saves_lock();
    if let Err(e) = at_start(saves, now, newest) {
        tracing::warn!(%e, "saves: no copy was made (BAREMETAL_SAVES_KEPT)");
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::super::{Update, container_dir, current_named};
    use super::*;

    thread_local! {
        /// Steps left before the operation is cut off.
        static LEFT: Cell<Option<u32>> = const { Cell::new(None) };
    }

    pub(super) fn cut_off() {
        match LEFT.get() {
            Some(0) => std::panic::panic_any("cut off"),
            Some(n) => LEFT.set(Some(n - 1)),
            None => {}
        }
    }

    /// Runs `what` and ends it after `steps`, with nothing of it running after that; whether it was ended.
    fn cut(steps: u32, what: impl FnOnce() -> io::Result<()>) -> bool {
        LEFT.set(Some(steps));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(what));
        LEFT.set(None);
        match result {
            Ok(done) => {
                done.unwrap();
                false
            }
            Err(why) => {
                assert_eq!(why.downcast_ref(), Some(&"cut off"));
                true
            }
        }
    }

    const SLOTS: [&str; 3] = ["Player", "SARC0015", "Settings"];

    struct Phone(tempfile::TempDir);

    impl Phone {
        fn new() -> Phone {
            Phone(tempfile::tempdir().unwrap())
        }

        fn saves(&self) -> PathBuf {
            self.0.path().join("saves")
        }

        fn kept(&self) -> PathBuf {
            self.0.path().join("saves-kept")
        }

        /// The game saves `text` in every slot, by its own way.
        fn play(&self, text: &str) {
            for name in SLOTS {
                let update = Update {
                    name: name.into(),
                    dir: container_dir(&self.saves().join("0009").join("scid"), name),
                    display: Some(text.into()),
                    changes: vec![("world".into(), Some(format!("{name} {text}").into_bytes())), ("head".into(), Some(b"h".to_vec()))],
                };
                assert_eq!(update.submit(), 0);
            }
        }

        fn start(&self, now: u64) -> io::Result<()> {
            at_start(&self.saves(), now, 10)
        }

        fn names_beside(&self) -> Vec<String> {
            names(self.0.path())
        }

        fn names(&self) -> Vec<String> {
            [self.names_beside(), names(&self.kept())].concat()
        }

        fn copy(&self, time: u64) -> Option<String> {
            story(&self.kept().join(time.to_string()))
        }
    }

    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }

    /// The state every slot under `saves` is in; `None` when one is missing, damaged or in another.
    fn story(saves: &Path) -> Option<String> {
        let mut told = None;
        for name in SLOTS {
            let version = current_named(&container_dir(&saves.join("0009").join("scid"), name), name).ok()??;
            let world = version.blobs.iter().position(|n| n == "world")?;
            let text = String::from_utf8(std::fs::read(version.blob(world)).ok()?).ok()?;
            let text = text.strip_prefix(name)?.trim().to_owned();
            if version.display != text || told.as_ref().is_some_and(|t| *t != text) {
                return None;
            }
            told = Some(text);
        }
        told
    }

    #[test]
    fn a_slot_that_is_written_over_or_deleted_stays_in_the_copy() {
        let phone = Phone::new();
        phone.start(90).unwrap();
        assert!(copies(&phone.kept()).is_empty(), "there is nothing to keep yet");
        phone.play("one");
        phone.start(100).unwrap();
        phone.play("two");
        std::fs::remove_dir_all(phone.saves().join("0009")).unwrap();
        assert_eq!(phone.copy(100).as_deref(), Some("one"));
        // No saves left at all: that is no state to keep, and nothing of the copies goes.
        phone.start(200).unwrap();
        assert_eq!(copies(&phone.kept()), [100]);
    }

    #[test]
    fn a_start_without_a_change_makes_no_copy() {
        let phone = Phone::new();
        phone.play("one");
        for now in [100, 200, 300] {
            phone.start(now).unwrap();
        }
        assert_eq!(copies(&phone.kept()), [100]);
        // What a killed update left is no change.
        std::fs::create_dir_all(phone.saves().join("0009").join("scid").join("x~1").join("v9.new")).unwrap();
        phone.start(400).unwrap();
        assert_eq!(copies(&phone.kept()), [100]);
        phone.play("two");
        phone.start(500).unwrap();
        assert_eq!(copies(&phone.kept()), [100, 500]);
        // The same files with other bytes.
        phone.play("one");
        phone.start(600).unwrap();
        assert_eq!((phone.copy(100), phone.copy(600)), (Some("one".into()), Some("one".into())));
        // The clock was set back.
        phone.play("two");
        phone.start(50).unwrap();
        assert_eq!(copies(&phone.kept()), [100, 500, 600, 601]);
    }

    #[test]
    fn a_copy_that_was_cut_off_does_not_count() {
        for steps in 0.. {
            let phone = Phone::new();
            phone.play("one");
            phone.start(100).unwrap();
            phone.play("two");
            let was_cut = cut(steps, || phone.start(200));
            for time in std::fs::read_dir(phone.kept()).unwrap().filter_map(|e| e.unwrap().file_name().to_str()?.parse().ok()) {
                assert_eq!(phone.copy(time).as_deref(), Some(if time == 100 { "one" } else { "two" }), "after {steps} steps");
            }
            phone.start(300).unwrap();
            assert_eq!(story(&phone.saves()).as_deref(), Some("two"));
            let all = copies(&phone.kept());
            assert_eq!((all.len(), phone.copy(all[1]).as_deref()), (2, Some("two")), "after {steps} steps");
            assert!(!phone.names().iter().any(|n| n.contains(".new")), "{:?}", phone.names());
            if !was_cut {
                assert!(steps >= 10, "{steps} steps");
                return;
            }
        }
    }

    #[test]
    fn a_restore_brings_the_old_state_back_and_keeps_the_one_it_replaces() {
        for steps in 0.. {
            let phone = Phone::new();
            phone.play("one");
            phone.start(100).unwrap();
            phone.play("two");
            std::fs::write(phone.kept().join("restore"), "100\n").unwrap();
            // Cut off anywhere: the next start has one of the two states, whole, and the copies have both.
            let was_cut = cut(steps, || phone.start(200));
            phone.start(300).unwrap();
            let state = story(&phone.saves());
            assert!(matches!(state.as_deref(), Some("one" | "two")), "after {steps} steps: {state:?}");
            let kept: Vec<_> = copies(&phone.kept()).into_iter().map(|t| phone.copy(t).expect("a whole copy")).collect();
            assert!(kept.contains(&"one".into()) && kept.contains(&"two".into()), "after {steps} steps: {kept:?}");
            assert!(!phone.names().iter().any(|n| n.contains('.') || n == "restore"), "{:?}", phone.names());
            if !was_cut {
                assert_eq!(state.as_deref(), Some("one"));
                assert!(steps >= 20, "{steps} steps");
                return;
            }
        }
    }

    /// The game was started once more between the two halves of a restore, or its state cannot be kept: what
    /// was played is never replaced without being in a copy.
    #[test]
    fn a_restore_that_cannot_keep_what_it_replaces_is_given_up() {
        let phone = Phone::new();
        phone.play("one");
        phone.start(100).unwrap();
        std::fs::rename(phone.kept().join("100"), phone.0.path().join("saves.whole")).unwrap();
        phone.play("two");
        std::fs::remove_dir(phone.kept()).unwrap();
        // No room for copies.
        std::fs::write(phone.kept(), "").unwrap();
        assert!(phone.start(200).is_err());
        assert_eq!(story(&phone.saves()).as_deref(), Some("two"));
        std::fs::remove_file(phone.kept()).unwrap();
        assert_eq!(phone.names_beside(), ["saves"]);
    }

    #[test]
    fn a_restore_of_what_is_not_there_changes_nothing() {
        let phone = Phone::new();
        phone.play("one");
        phone.start(100).unwrap();
        for name in ["77", "", "../saves"] {
            std::fs::write(phone.kept().join("restore"), name).unwrap();
            phone.start(200).unwrap();
            assert_eq!(story(&phone.saves()).as_deref(), Some("one"), "{name}");
            assert_eq!(phone.names(), ["saves", "saves-kept", "100"]);
        }
    }

    #[test]
    fn the_newest_copies_and_the_last_day_stay() {
        let phone = Phone::new();
        let hour = 60 * 60;
        for n in 1..=40 {
            phone.play(&n.to_string());
            phone.start(n * hour).unwrap();
        }
        // The last day: from hour 17 on; hour 16 is a day old.
        assert_eq!(copies(&phone.kept()), (17..=40).map(|n| n * hour).collect::<Vec<_>>());
        for n in 1..=4 {
            phone.play(&format!("later {n}"));
            phone.start((40 + 100 * n) * hour).unwrap();
        }
        let all = copies(&phone.kept());
        assert_eq!((all.len(), all[0], all[9]), (10, 35 * hour, 440 * hour));
        assert_eq!(phone.copy(35 * hour).as_deref(), Some("35"));
    }

    #[test]
    fn the_switch_says_how_many_of_the_newest_stay() {
        assert_eq!([None, Some(""), Some("0"), Some("off")].map(wanted), [None; 4]);
        assert_eq!([Some("10"), Some(" 3 "), Some("on")].map(wanted), [Some(10), Some(3), Some(NEWEST)]);
    }
}
