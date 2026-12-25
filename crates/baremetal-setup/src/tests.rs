//! Made-up sets, and everything that can happen to them: cut and damaged files, a drive that is pulled out,
//! a full phone, an app that is killed in the middle.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use baremetal_json::{Json, object};
use tempfile::TempDir;

use crate::bring::{Source, bring_from};
use crate::work::Reads;
use crate::*;

const MIB: usize = 1 << 20;

/// Bytes nobody would call a pattern.
fn noise(seed: u64, len: usize) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.extend_from_slice(&x.to_le_bytes());
    }
    out.truncate(len);
    out
}

/// A pack of `len` bytes: its head says that its tables lie at the end.
fn pack(seed: u64, len: usize) -> Vec<u8> {
    let mut out = noise(seed, len);
    out[..4].copy_from_slice(b"GPK2");
    out[4..8].copy_from_slice(&2u32.to_le_bytes());
    for at in [24, 32, 40] {
        out[at..at + 8].copy_from_slice(&(len as u64 - 32).to_le_bytes());
    }
    out
}

/// The head of the game's program as it was built at that time, and noise.
fn program(built: u32) -> Vec<u8> {
    let mut out = noise(5, 70_000);
    out[..2].copy_from_slice(b"MZ");
    for (at, value) in [
        (60, 0x78),
        (0x78, u32::from_le_bytes(*b"PE\0\0")),
        (0x80, built),
        (0xC8, 0x0B06_D000),
    ] {
        out[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    out
}

/// The files of the usual made-up set, by their place from `Documents`.
fn usual() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("bootpack/levels.rpf.gpk", pack(1, 5 * MIB + 4321)),
        (
            "bootpack/levels.rpf.gpk.done",
            br#"{"pack": 5247201}"#.to_vec(),
        ),
        ("bootpack/audio.rpf.gpk", pack(2, 2 * MIB)),
        ("bootpack/audio.rpf.gpk.done", b"".to_vec()),
        ("bootpack/pack/story000/story000.rpf.gpk", pack(3, MIB + 1)),
        ("bootpack/pack/story000/story000.rpf.gpk.done", b"".to_vec()),
        ("bootpack/movies.rpf.gpk", pack(4, 3000)),
        ("bootpack/movies.rpf.gpk.done", b"".to_vec()),
        ("game/game.exe", program(0x6AF7_83D4)),
        ("library-cache/PREBUILT", b"1".to_vec()),
    ]
}

fn list(files: &[(&str, Vec<u8>)]) -> String {
    let entries = files.iter().map(|(key, data)| {
        let (home, path) = key.split_once('/').unwrap();
        let mut entry = object([
            ("path", path.into()),
            ("bytes", data.len().into()),
            ("sha256", hex(&sha256(data)).into()),
        ]);
        if home != "bootpack" {
            entry.set("in", home.into());
        }
        let one = data.len().min(4096);
        let ends = [&data[..one], &data[data.len() - one..]].concat();
        entry.set("ends", hex(&sha256(&ends)).into());
        if data.len() > MIB {
            let parts = data
                .chunks(MIB)
                .map(|p| Json::from(hex(&sha256(p))))
                .collect();
            entry.set(
                "parts",
                object([("mib", 1u64.into()), ("sha256", Json::List(parts))]),
            );
        }
        entry
    });
    let bytes: usize = files.iter().map(|(_, d)| d.len()).sum();
    object([
        ("version", 1u64.into()),
        ("name", "Test".into()),
        ("made", "2026-12-23".into()),
        ("bytes", bytes.into()),
        ("files", Json::List(entries.collect())),
    ])
    .pretty()
}

fn write(file: &Path, data: &[u8]) {
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, data).unwrap();
}

/// The name of a file in a set that is one folder.
fn flat(key: &str) -> String {
    key.trim_start_matches("bootpack/").replace('/', "+")
}

/// Puts a set into `folder` as the computer makes it.
fn lay_out(folder: &Path, files: &[(&str, Vec<u8>)]) {
    for (key, data) in files {
        write(&folder.join(flat(key)), data);
    }
    write(&folder.join(LIST), list(files).as_bytes());
}

/// The same set with the folders the app has.
fn lay_out_in_folders(folder: &Path, files: &[(&str, Vec<u8>)]) {
    for (key, data) in files {
        write(&folder.join(key), data);
    }
    write(&folder.join("bootpack").join(LIST), list(files).as_bytes());
}

/// A drive with a set and a phone without one.
struct Desk {
    _folder: TempDir,
    drive: PathBuf,
    places: Places,
}

impl Desk {
    fn new(files: &[(&str, Vec<u8>)]) -> Desk {
        let folder = tempfile::tempdir().unwrap();
        let drive = folder.path().join("drive");
        lay_out(&drive.join("My set"), files);
        let places = Places::new(folder.path().join("phone/Documents"));
        std::fs::create_dir_all(places.documents()).unwrap();
        Desk {
            _folder: folder,
            drive,
            places,
        }
    }

    /// A phone that has the usual set, copied and compared.
    fn ready() -> Desk {
        let desk = Desk::new(&usual());
        assert_eq!(bring(&desk.places, &desk.found(), &mut go), Ok(End::Done));
        assert_eq!(look(&desk.places).phase, Phase::Ready);
        desk
    }

    fn found(&self) -> Found {
        find(&self.drive).unwrap()
    }

    fn at(&self, key: &str) -> PathBuf {
        self.places.documents().join(key)
    }

    /// Every file on the phone that has its own name is the one of the set.
    fn nothing_wrong_with_its_own_name(&self) {
        for (key, data) in usual() {
            if let Ok(here) = std::fs::read(self.at(key)) {
                assert!(here == data, "{key} is not what it looks like");
            }
        }
    }

    fn all_right(&self) {
        let look = look(&self.places);
        assert_eq!(
            (look.phase, look.problems.len(), look.copying),
            (Phase::Ready, 0, false),
            "{look:?}"
        );
        for (key, data) in usual() {
            assert!(std::fs::read(self.at(key)).unwrap() == data, "{key}");
        }
        let left: Vec<String> = all_files(self.places.documents());
        assert!(!left.iter().any(|f| f.ends_with(COMING)), "{left:?}");
        assert!(!self.at("release/setup/copy.log").exists());
    }
}

fn go(_: &Progress) -> bool {
    true
}

fn all_files(folder: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut open = vec![folder.to_owned()];
    while let Some(at) = open.pop() {
        for entry in std::fs::read_dir(at).unwrap().map(Result::unwrap) {
            match entry.path() {
                path if path.is_dir() => open.push(path),
                path => {
                    let name = path.strip_prefix(folder).unwrap().to_string_lossy();
                    out.push(name.replace('\\', "/"));
                }
            }
        }
    }
    out.sort();
    out
}

/// A drive that counts what is read from it, and can fail or lie.
#[derive(Default)]
struct Drive<'a> {
    found: Option<&'a Found>,
    read: &'a [AtomicU64],
    /// Pulled out after this many bytes.
    ends_after: Option<u64>,
    gone: AtomicBool,
    /// This file always gives a wrong byte.
    bad: Option<usize>,
    /// The disk can clone.
    clones: bool,
    slow: Option<Duration>,
    /// After this many bytes it gives nothing more until the flag is set. So a copy is in the middle then,
    /// however busy the computer is.
    waits: Option<(u64, &'static AtomicBool)>,
}

struct Handle<'a> {
    drive: &'a Drive<'a>,
    index: usize,
    inner: Box<dyn Reads>,
}

impl Reads for Handle<'_> {
    fn read(&self, buf: &mut [u8], at: u64) -> std::io::Result<()> {
        let drive = self.drive;
        if let Some(slow) = drive.slow {
            std::thread::sleep(slow);
        }
        let before = drive.read[0].fetch_add(buf.len() as u64, Relaxed);
        let begun = Instant::now();
        while drive
            .waits
            .is_some_and(|(end, go_on)| before >= end && !go_on.load(Relaxed))
            && begun.elapsed().as_secs() < 60
        {
            std::thread::sleep(Duration::from_millis(2));
        }
        if drive
            .ends_after
            .is_some_and(|end| before + buf.len() as u64 > end)
        {
            drive.gone.store(true, Relaxed);
            return Err(std::io::Error::other("the device is not configured"));
        }
        self.inner.read(buf, at)?;
        if drive.bad == Some(self.index) && at == 0 {
            buf[100] ^= 1;
        }
        Ok(())
    }
}

/// What a thread keeps of the drive lives as long as the copy, which the trait cannot say.
struct Loan(&'static Drive<'static>);

impl Source for Loan {
    fn size(&self, index: usize) -> Option<u64> {
        self.0.found.unwrap().size(index)
    }
    fn open(&self, index: usize) -> std::io::Result<Box<dyn Reads>> {
        if self.0.gone.load(Relaxed) {
            return Err(std::io::ErrorKind::NotFound.into());
        }
        let inner = self.0.found.unwrap().open(index)?;
        Ok(Box::new(Handle {
            drive: self.0,
            index,
            inner,
        }))
    }
    fn there(&self) -> bool {
        !self.0.gone.load(Relaxed)
    }
    fn clone_to(&self, index: usize, to: &Path) -> bool {
        self.0.clones && std::fs::copy(&self.0.found.unwrap().files[index], to).is_ok()
    }
}

/// Copies from a drive that behaves as `change` says; gives the result and the bytes read from the drive.
fn from_drive(
    desk: &Desk,
    change: impl FnOnce(&mut Drive<'static>),
    free: &dyn Fn() -> Room,
    tell: Tell,
) -> (Result<End, Trouble>, u64) {
    let found: &'static Found = Box::leak(Box::new(desk.found()));
    let read: &'static [AtomicU64] = Box::leak(Box::new([AtomicU64::new(0)]));
    let mut drive = Drive {
        found: Some(found),
        read,
        ..Drive::default()
    };
    change(&mut drive);
    let loan = Loan(Box::leak(Box::new(drive)));
    let end = bring_from(&desk.places, &found.set, &found.text, &loan, free, tell);
    (end, read[0].load(Relaxed))
}

/// A flag that a drive can keep.
fn flag() -> &'static AtomicBool {
    Box::leak(Box::default())
}

/// How many parts of unfinished files are noted as right.
fn noted(desk: &Desk) -> usize {
    let log = std::fs::read_to_string(desk.at("release/setup/copy.log")).unwrap_or_default();
    log.lines().skip(1).count()
}

fn no_limit() -> Room {
    Room::default()
}

/// What the disk says when nobody promises more.
fn empty(bytes: u64) -> Room {
    Room {
        empty: Some(bytes),
        promised: None,
    }
}

fn weight() -> u64 {
    usual().iter().map(|(_, d)| d.len() as u64).sum()
}

fn spoil(file: &Path, at: usize) {
    let mut data = std::fs::read(file).unwrap();
    data[at] ^= 0x40;
    std::fs::write(file, data).unwrap();
}

// ---- The way of a new player

#[test]
fn an_empty_phone_gets_everything_and_every_byte_is_compared() {
    let desk = Desk::new(&usual());
    let before = look(&desk.places);
    assert_eq!(
        (before.phase, before.whole, before.playable()),
        (Phase::None, None, false)
    );
    assert_eq!(before.game().get("needGb"), Some(&Json::Null));

    let found = desk.found();
    assert_eq!(
        (found.name.as_str(), found.complete(), found.here),
        ("Test", true, weight())
    );
    let mut seen = Vec::new();
    let mut tell = |p: &Progress| {
        seen.push(p.clone());
        true
    };
    assert_eq!(bring(&desk.places, &found, &mut tell), Ok(End::Done));
    desk.all_right();
    let (first, last) = (&seen[0], seen.last().unwrap());
    assert_eq!((first.step, first.done, first.of), ("copy", 0, weight()));
    assert_eq!((last.done, last.of, last.bad), (weight(), weight(), 0));

    let look = look(&desk.places);
    // Four packs, the program and the graphics; the markers are not counted.
    assert_eq!(
        (look.have, look.of, look.bytes, look.whole),
        (6, 6, weight(), Some(weight()))
    );
    assert!(look.playable() && files::now() - look.checked_at.unwrap() < 60);
    let json = look.game();
    assert_eq!(json.get("phase").and_then(Json::as_str), Some("ready"));
    assert_eq!(json.get("needGb").and_then(Json::as_f64), Some(4.008));
    let parts = look.parts();
    let parts = parts.as_list().unwrap();
    assert_eq!(
        parts[0].to_string(),
        r#"{"what":"Streets, buildings and land","files":1,"gb":0.005,"state":"ok"}"#
    );
    // The same again finds nothing to do and reads nothing from the drive.
    assert_eq!(
        from_drive(&desk, |_| {}, &no_limit, &mut go),
        (Ok(End::Done), 0)
    );
}

#[test]
fn a_stop_loses_nothing_that_was_finished() {
    let desk = Desk::new(&usual());
    // Stops in the middle: two parts are there, and the drive gives no more than three before.
    let go_on = flag();
    let waits = |d: &mut Drive| d.waits = Some((3 * MIB as u64, go_on));
    let mut stop = |_: &Progress| {
        let middle = noted(&desk) >= 2;
        go_on.store(middle, Relaxed);
        !middle
    };
    let (end, first) = from_drive(&desk, waits, &no_limit, &mut stop);
    assert_eq!(end, Ok(End::Stopped));
    desk.nothing_wrong_with_its_own_name();
    let half = look(&desk.places);
    assert_eq!(
        (half.phase, half.copying, half.playable()),
        (Phase::Incomplete, true, false)
    );
    assert_eq!(
        half.game().get("problems"),
        Some(&Json::List(Vec::new())),
        "it is on its way, not damaged"
    );
    assert!(half.bytes > 0 && half.bytes < weight());

    let mut begins = None;
    let mut tell = |p: &Progress| {
        begins.get_or_insert((p.done, p.of));
        true
    };
    let (end, second) = from_drive(&desk, |_| {}, &no_limit, &mut tell);
    assert_eq!(end, Ok(End::Done));
    desk.all_right();
    let (done, of) = begins.unwrap();
    assert_eq!(of, weight(), "it counts on, not from the start");
    assert_eq!(second, of - done, "exactly the rest was read");
    // What was under way in up to three threads is all that is read twice.
    assert!(
        first + second <= weight() + 3 * MIB as u64,
        "{first} + {second}"
    );
    assert!(done > 0);
}

/// The test itself as another process that copies slowly and is killed at some moment.
#[test]
fn killed_in_the_middle_leaves_nothing_that_looks_whole_and_is_not() {
    const FOLDER: &str = "SETUP_TEST_KILL";
    if let Some(folder) = std::env::var_os(FOLDER) {
        let folder = PathBuf::from(folder);
        let places = Places::new(folder.join("phone/Documents"));
        let desk = Desk {
            _folder: tempfile::tempdir().unwrap(),
            drive: folder.join("drive"),
            places,
        };
        let slow = |d: &mut Drive| d.slow = Some(Duration::from_millis(120));
        _ = from_drive(&desk, slow, &no_limit, &mut go);
        return;
    }
    let mut middles = 0;
    // Killed when the phone has grown by so many parts of 1 MiB.
    for grown in [0, 1, 2, 3, 4] {
        let desk = Desk::new(&usual());
        // One file is here already in another version, one is cut: both are worked on where they lie.
        write(&desk.at("bootpack/audio.rpf.gpk"), &pack(77, 2 * MIB));
        write(
            &desk.at("bootpack/pack/story000/story000.rpf.gpk"),
            &pack(3, MIB + 1)[..MIB / 2],
        );
        let name = "tests::killed_in_the_middle_leaves_nothing_that_looks_whole_and_is_not";
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--test-threads=1"])
            .env(FOLDER, desk.drive.parent().unwrap())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let on_phone = || -> u64 {
            let files = all_files(desk.places.documents());
            let size = |f: &String| std::fs::metadata(desk.at(f)).map_or(0, |m| m.len());
            files.iter().map(size).sum()
        };
        let (before, begun) = (on_phone(), Instant::now());
        let begins = || desk.at("release/setup/copy.log").exists();
        while (!begins() || on_phone() < before + grown * MIB as u64)
            && begun.elapsed().as_secs() < 20
        {
            std::thread::sleep(Duration::from_millis(1));
        }
        child.kill().unwrap();
        child.wait().unwrap();

        let look = look(&desk.places);
        middles += usize::from(look.phase == Phase::Incomplete || look.phase == Phase::Damaged);
        for (key, data) in usual() {
            let Ok(here) = std::fs::read(desk.at(key)) else {
                continue;
            };
            let other = key == "bootpack/audio.rpf.gpk" && here == pack(77, 2 * MIB);
            // The one that is mended where it lies may be half of each: then it is known as damaged.
            let known = look
                .problems
                .iter()
                .any(|p| key.ends_with(&p.file) && p.kind == State::Damaged);
            assert!(
                here == data || other || known,
                "{key} killed after {grown} MiB"
            );
        }
        assert_ne!(
            look.phase,
            if desk.at("release/setup/copy.log").exists() {
                Phase::Ready
            } else {
                Phase::None
            }
        );
        // It goes on where it was: what was noted counts at once. Only a file that had its name already, and no
        // note of being right yet, is read again.
        let log = std::fs::read_to_string(desk.at("release/setup/copy.log")).unwrap_or_default();
        let set = desk.found().set;
        let noted = log.lines().skip(1).filter_map(|line| {
            let (index, part) = line.split_once(' ')?;
            let file = &set.files[index.parse::<usize>().ok()?];
            let part = file.span(part.parse().ok()?).1;
            desk.places.coming(file).exists().then_some(part)
        });
        let noted: u64 = noted.sum();
        let mut begins = None;
        let mut tell = |p: &Progress| {
            begins.get_or_insert(p.done);
            true
        };
        let (end, read) = from_drive(&desk, |_| {}, &no_limit, &mut tell);
        assert_eq!(end, Ok(End::Done), "killed after {grown} MiB");
        assert!(begins.unwrap() >= noted, "{begins:?} {noted}");
        assert!(read <= weight(), "{read}");
        desk.all_right();
    }
    assert!(
        middles >= 3,
        "only {middles} of 5 were killed in the middle"
    );
}

#[test]
fn a_drive_that_is_pulled_out_is_named_and_the_copy_goes_on_later() {
    let desk = Desk::new(&usual());
    let pulled = |d: &mut Drive| d.ends_after = Some(4 * MIB as u64);
    let (end, _) = from_drive(&desk, pulled, &no_limit, &mut go);
    let why = end.unwrap_err();
    assert_eq!(why.kind, Kind::Gone, "{why}");
    assert_eq!(
        why.text,
        "The drive or folder is no longer there. Reconnect it, then resume."
    );
    desk.nothing_wrong_with_its_own_name();
    assert_eq!(look(&desk.places).phase, Phase::Incomplete);
    let (end, read) = from_drive(&desk, |_| {}, &no_limit, &mut go);
    assert_eq!(end, Ok(End::Done));
    assert!(read < weight(), "{read}: some of it was there");
    desk.all_right();
    // The folder itself gone before anything was read.
    let found = desk.found();
    std::fs::remove_file(desk.at("bootpack/movies.rpf.gpk")).unwrap();
    std::fs::remove_dir_all(&desk.drive).unwrap();
    assert_eq!(
        bring(&desk.places, &found, &mut go).unwrap_err().kind,
        Kind::Gone
    );
}

#[test]
fn a_full_phone_is_never_filled() {
    let desk = Desk::new(&usual());
    // Not enough for the start: nothing is written.
    let little = || empty(RESERVE + weight() - 10_000_000);
    let (end, read) = from_drive(&desk, |_| {}, &little, &mut go);
    let why = end.unwrap_err();
    assert_eq!((why.kind, read), (Kind::Full, 0));
    assert_eq!(
        why.text,
        "This iPhone needs 10 MB more free space for the game. Free some up, then resume."
    );
    assert_eq!(all_files(desk.places.documents()), Vec::<String>::new());

    // Enough at first, then somebody else fills it while the copy runs.
    let go_on = flag();
    let shrinks = || {
        let full = noted(&desk) >= 2;
        go_on.store(full, Relaxed);
        empty(if full { FLOOR - 1 } else { 2 * RESERVE })
    };
    let waits = |d: &mut Drive| d.waits = Some((3 * MIB as u64, go_on));
    let (end, _) = from_drive(&desk, waits, &shrinks, &mut go);
    let why = end.unwrap_err();
    assert_eq!(why.kind, Kind::Full);
    assert!(
        why.text
            .starts_with("This iPhone needs 2.0 GB more free space for the game."),
        "{why}"
    );
    assert!(look(&desk.places).copying, "it can go on");
    desk.nothing_wrong_with_its_own_name();
    // With room again only the rest is needed.
    let rest = weight() - look(&desk.places).bytes;
    assert!(rest < weight());
    let just_enough = || empty(RESERVE + rest);
    let (end, _) = from_drive(&desk, |_| {}, &just_enough, &mut go);
    assert_eq!(end, Ok(End::Done));
    desk.all_right();
    // And the disk's own word for it.
    let full = std::io::Error::from(std::io::ErrorKind::StorageFull);
    assert_eq!(
        Trouble::phone("x", &full).text,
        "This iPhone is full. Free up some space, then resume."
    );
}

// ---- Checking and mending

#[test]
fn the_look_sees_what_is_missing_cut_or_ends_wrong() {
    let desk = Desk::ready();
    let file = |key: &str| desk.at(key);
    std::fs::remove_file(file("bootpack/movies.rpf.gpk")).unwrap();
    let audio = file("bootpack/audio.rpf.gpk");
    std::fs::OpenOptions::new()
        .write(true)
        .open(&audio)
        .unwrap()
        .set_len(MIB as u64)
        .unwrap();
    // The right size, but the end was never written.
    let levels = file("bootpack/levels.rpf.gpk");
    let mut data = std::fs::read(&levels).unwrap();
    let from = data.len() - 100_000;
    data[from..].fill(0);
    std::fs::write(&levels, data).unwrap();

    let look = look(&desk.places);
    assert_eq!((look.phase, look.have, look.of), (Phase::Incomplete, 4, 6));
    let seen: Vec<_> = look
        .problems
        .iter()
        .map(|p| (p.file.as_str(), p.what.as_str(), p.kind))
        .collect();
    assert_eq!(
        seen,
        [
            (
                "levels.rpf.gpk",
                "Streets, buildings and land",
                State::Damaged
            ),
            ("audio.rpf.gpk", "Voices, music and sounds", State::Short),
            ("movies.rpf.gpk", "Videos", State::Missing),
        ]
    );
    let json = look.game();
    let problems = json.get("problems").and_then(Json::as_list).unwrap();
    assert_eq!(
        problems[1].to_string(),
        r#"{"file":"audio.rpf.gpk","what":"Voices, music and sounds","kind":"short","gb":0.002}"#
    );
    assert_eq!(bring(&desk.places, &desk.found(), &mut go), Ok(End::Done));
    desk.all_right();
}

#[test]
fn the_check_finds_one_wrong_bit_and_the_repair_fetches_one_part() {
    let desk = Desk::ready();
    let levels = desk.at("bootpack/levels.rpf.gpk");
    spoil(&levels, 3 * MIB + 17);
    // Somebody wrote to the file, so it is no longer known to be right; the quick look cannot know more.
    assert_eq!(look(&desk.places).phase, Phase::Unchecked);
    let mut last = None;
    let mut tell = |p: &Progress| {
        last = Some(p.clone());
        true
    };
    assert_eq!(check(&desk.places, &mut tell), Ok(End::Done));
    let last = last.unwrap();
    assert_eq!(
        (last.step, last.done, last.of, last.bad),
        ("check", weight(), weight(), 1)
    );
    let found = look(&desk.places);
    assert_eq!(
        (found.phase, found.problems.len(), found.playable()),
        (Phase::Damaged, 1, false)
    );
    assert_eq!(
        found.problems[0].bytes, MIB as u64,
        "only the part is to be fetched"
    );

    let mut of = 0;
    let mut tell = |p: &Progress| {
        of = p.of;
        true
    };
    let (end, read) = from_drive(&desk, |_| {}, &no_limit, &mut tell);
    assert_eq!((end, read, of), (Ok(End::Done), MIB as u64, MIB as u64));
    desk.all_right();
}

/// The check was stopped after it had seen one bad part: the rest of that file was not compared yet.
#[test]
fn a_repair_after_half_a_check_does_not_believe_the_rest_of_the_file() {
    let desk = Desk::ready();
    let levels = desk.at("bootpack/levels.rpf.gpk");
    spoil(&levels, 17);
    spoil(&levels, 4 * MIB + 9);
    let found = desk.found();
    let file = found
        .set
        .files
        .iter()
        .find(|f| f.path == "levels.rpf.gpk")
        .unwrap();
    let mut records = crate::record::Records::open(&desk.places.notes());
    records.bad(file, &levels, vec![0], false).unwrap();
    assert_eq!(look(&desk.places).phase, Phase::Damaged);
    let (end, read) = from_drive(&desk, |_| {}, &no_limit, &mut go);
    assert_eq!((end, read), (Ok(End::Done), 2 * MIB as u64));
    desk.all_right();
}

#[test]
fn a_stopped_check_goes_on_and_a_finished_one_starts_anew() {
    let desk = Desk::ready();
    let mut first = 0;
    let mut stop = |p: &Progress| {
        first = p.done;
        false
    };
    // Stopped before the first byte.
    assert_eq!(
        (check(&desk.places, &mut stop), first),
        (Ok(End::Stopped), 0)
    );
    assert_eq!(
        look(&desk.places).phase,
        Phase::Ready,
        "what was known still counts"
    );
    // Put three parts of the largest file into the journal as if the check had come that far.
    let found = desk.found();
    let index = found
        .set
        .files
        .iter()
        .position(|f| f.path == "levels.rpf.gpk")
        .unwrap();
    let meta = std::fs::metadata(desk.at("bootpack/levels.rpf.gpk")).unwrap();
    let was = (meta.len(), files::changed(&meta));
    let mut journal = crate::record::Journal::open(&desk.places.notes(), &found.set).unwrap();
    for part in 0..3 {
        journal.put(index, was, part, true).unwrap();
    }
    drop(journal);
    let mut begins = None;
    let mut tell = |p: &Progress| {
        begins.get_or_insert(p.done);
        true
    };
    assert_eq!(check(&desk.places, &mut tell), Ok(End::Done));
    assert_eq!(begins, Some(3 * MIB as u64));
    let mut begins = None;
    let mut tell = |p: &Progress| {
        begins.get_or_insert(p.done);
        true
    };
    assert_eq!(check(&desk.places, &mut tell), Ok(End::Done));
    assert_eq!(begins, Some(0));
    // A file that changed since is read again, whatever the journal says.
    let mut journal = crate::record::Journal::open(&desk.places.notes(), &found.set).unwrap();
    for part in 0..6 {
        journal.put(index, was, part, true).unwrap();
    }
    drop(journal);
    spoil(&desk.at("bootpack/levels.rpf.gpk"), 2 * MIB);
    assert_eq!(check(&desk.places, &mut go), Ok(End::Done));
    assert_eq!(look(&desk.places).phase, Phase::Damaged);
}

#[test]
fn a_damaged_drive_does_not_hold_up_the_rest() {
    let desk = Desk::new(&usual());
    let index = desk
        .found()
        .set
        .files
        .iter()
        .position(|f| f.path == "audio.rpf.gpk")
        .unwrap();
    let mut bad = 0;
    let mut tell = |p: &Progress| {
        bad = p.bad;
        true
    };
    let (end, _) = from_drive(&desk, |d| d.bad = Some(index), &no_limit, &mut tell);
    let why = end.unwrap_err();
    assert_eq!(
        (why.kind, why.detail.as_str(), bad),
        (Kind::Source, "bootpack/audio.rpf.gpk", 1)
    );
    assert!(
        why.text
            .starts_with("Damaged or missing in this set: Voices, music and sounds. ")
    );
    let left = look(&desk.places);
    assert_eq!(
        (left.phase, left.problems.len(), left.copying),
        (Phase::Incomplete, 1, false)
    );
    // A good drive then gives only the part that was wrong.
    let (end, read) = from_drive(&desk, |_| {}, &no_limit, &mut go);
    assert_eq!((end, read), (Ok(End::Done), MIB as u64));
    desk.all_right();
    // A drive that lacks a file at all, and the phone too.
    std::fs::remove_file(desk.at("bootpack/movies.rpf.gpk")).unwrap();
    std::fs::remove_file(desk.drive.join("My set/movies.rpf.gpk")).unwrap();
    std::fs::remove_file(desk.at("game/game.exe")).unwrap();
    assert!(!desk.found().complete());
    let why = bring(&desk.places, &desk.found(), &mut go).unwrap_err();
    assert_eq!(why.detail, "bootpack/movies.rpf.gpk");
    assert!(
        desk.at("game/game.exe").exists(),
        "what the drive has was brought"
    );
}

#[test]
fn files_that_are_here_already_are_read_and_not_copied() {
    let desk = Desk::new(&usual());
    for (key, data) in usual() {
        write(&desk.at(key), &data);
    }
    // One of them in another version of the same size.
    write(&desk.at("bootpack/audio.rpf.gpk"), &pack(9, 2 * MIB));
    let (end, read) = from_drive(&desk, |_| {}, &no_limit, &mut go);
    assert_eq!((end, read), (Ok(End::Done), 2 * MIB as u64));
    desk.all_right();
}

#[test]
fn a_disk_that_can_clone_needs_no_room_and_is_compared_all_the_same() {
    let desk = Desk::new(&usual());
    let none_free = || empty(RESERVE);
    let (end, read) = from_drive(&desk, |d| d.clones = true, &none_free, &mut go);
    assert_eq!(
        (end, read),
        (Ok(End::Done), 0),
        "nothing was read from the drive, all from the clones"
    );
    desk.all_right();
    // A clone of a damaged file is not taken for right.
    let desk = Desk::new(&usual());
    spoil(&desk.drive.join("My set/levels.rpf.gpk"), 2 * MIB + 5);
    let (end, _) = from_drive(&desk, |d| d.clones = true, &no_limit, &mut go);
    assert_eq!(end.unwrap_err().kind, Kind::Source);
    assert!(!desk.at("bootpack/levels.rpf.gpk").exists());
}

// ---- Finding a set

/// Over the cable a computer can only send files: they lie at the top of `Documents`, between the app's own.
#[test]
fn files_sent_over_the_cable_move_to_their_places() {
    let desk = Desk::new(&usual());
    let documents = desk.places.documents().to_owned();
    write(&documents.join("controls.json"), b"{}");
    write(&documents.join("baremetal/data/save"), b"mine");
    assert!(dropped(&desk.places).is_none());
    // The largest one is still on its way.
    let mut files = usual();
    lay_out(&documents, &files);
    let late = files.remove(0);
    write(&documents.join(flat(late.0)), &late.1[..MIB]);
    let half = dropped(&desk.places).unwrap();
    assert!(!half.complete());
    assert_eq!(half.here, weight() - (late.1.len() - MIB) as u64);
    write(&documents.join(flat(late.0)), &late.1);
    let found = dropped(&desk.places).unwrap();
    assert!(found.complete() && !found.replaces(&desk.places));
    let mut steps = Vec::new();
    let mut tell = |p: &Progress| {
        steps.push((p.step, p.of));
        true
    };
    assert_eq!(take(&desk.places, &found, &mut tell), Ok(End::Done));
    assert_eq!(steps[0], ("check", weight()));
    desk.all_right();
    assert!(dropped(&desk.places).is_none());
    // Nothing of it is left at the top, and what was there before still is.
    let mut top: Vec<String> = all_files(&documents);
    top.retain(|f| !f.contains('/'));
    assert_eq!(top, ["controls.json"]);
    assert_eq!(
        std::fs::read(documents.join("baremetal/data/save")).unwrap(),
        b"mine"
    );
}

/// The Files app can move a whole folder there.
#[test]
fn a_set_folder_dropped_into_the_app_moves_to_its_place() {
    type LayOut = fn(&Path, &[(&str, Vec<u8>)]);
    for how in [lay_out as LayOut, lay_out_in_folders] {
        let desk = Desk::new(&usual());
        let documents = desk.places.documents().to_owned();
        std::fs::create_dir_all(documents.join("baremetal/data")).unwrap();
        how(&documents.join("My set"), &usual());
        let found = dropped(&desk.places).unwrap();
        assert!(found.complete());
        assert_eq!(take(&desk.places, &found, &mut go), Ok(End::Done));
        desk.all_right();
        assert!(
            !documents.join("My set").exists(),
            "the empty folders are gone"
        );
        assert!(documents.join("baremetal/data").exists());
        assert!(dropped(&desk.places).is_none());
    }
}

#[test]
fn the_right_folder_is_found_and_a_wrong_one_is_explained() {
    let desk = Desk::new(&usual());
    // The set itself, and the drive it is on.
    assert_eq!(find(&desk.drive.join("My set")).unwrap().name, "Test");
    assert_eq!(find(&desk.drive).unwrap().folder, desk.drive.join("My set"));
    // A set with folders, and one folder too deep in it: the game itself lies beside it.
    let folders = desk.drive.join("Folders");
    lay_out_in_folders(&folders, &usual());
    assert!(find(&folders).unwrap().complete());
    let why = find(&folders.join("bootpack")).unwrap_err();
    assert_eq!(
        why.text,
        "This is only part of the game set. Go back and choose the folder that contains it."
    );
    std::fs::remove_dir_all(&folders).unwrap();
    let empty = tempfile::tempdir().unwrap();
    let why = find(empty.path()).unwrap_err();
    assert_eq!(
        why.text,
        "There is no game set in this folder. Choose the folder created on the computer."
    );
    write(&empty.path().join("a.rpf.gpk"), b"GPK2");
    assert!(find(empty.path()).unwrap_err().text.contains("set.json"));
    write(&empty.path().join(LIST), b"{\"version\": 1, \"files\": [");
    assert_eq!(find(empty.path()).unwrap_err().kind, Kind::List);
    // Of two sets on a drive the complete one counts, then the newer.
    let newer = list(&usual()).replace("2026-12-23", "2027-01-05");
    write(&desk.drive.join("Half").join(LIST), newer.as_bytes());
    assert_eq!(desk.found().folder, desk.drive.join("My set"));
    lay_out(&desk.drive.join("New"), &usual());
    write(&desk.drive.join("New").join(LIST), newer.as_bytes());
    assert_eq!(desk.found().folder, desk.drive.join("New"));
}

/// Somebody chooses a larger set, and there is no room for it: the game that is here can still be played.
#[test]
fn without_room_for_another_set_the_old_one_stays() {
    let desk = Desk::ready();
    let mut files = usual();
    files[2] = ("bootpack/audio.rpf.gpk", pack(20, 3 * MIB));
    lay_out(&desk.drive.join("New"), &files);
    let found = find(&desk.drive.join("New")).unwrap();
    let before = all_files(desk.places.documents());
    let little = || empty(RESERVE + MIB as u64 - 1);
    let end = bring_from(
        &desk.places,
        &found.set,
        &found.text,
        &found,
        &little,
        &mut go,
    );
    assert_eq!(end.unwrap_err().kind, Kind::Full);
    assert_eq!(all_files(desk.places.documents()), before);
    desk.all_right();
    let enough = || empty(RESERVE + MIB as u64);
    let end = bring_from(
        &desk.places,
        &found.set,
        &found.text,
        &found,
        &enough,
        &mut go,
    );
    assert_eq!(end, Ok(End::Done));
}

/// iOS counts what it could clear as free. On that word a copy may begin, after the player heard it once;
/// it goes on only on what is really empty.
#[test]
fn what_ios_could_clear_starts_a_copy_and_never_fills_the_phone() {
    let desk = Desk::new(&usual());
    let room = |empty: u64| Room {
        empty: Some(empty),
        promised: Some(1 << 40),
    };
    // Said once, before anything is copied.
    let little = || room(3_000_000_000);
    let (end, read) = from_drive(&desk, |_| {}, &little, &mut go);
    let why = end.unwrap_err();
    assert_eq!((why.kind, read), (Kind::Full, 0));
    assert_eq!(
        why.text,
        "This iPhone has only 3.0 GB of free space and the game needs 4.0 GB. Free up more, or choose the folder again to try anyway."
    );
    // The player tries it, and iOS clears nothing. The drive gives more only when the writers were told to wait.
    let (go_on, low) = (flag(), AtomicU64::new(0));
    let shrinks = || {
        if noted(&desk) < 2 {
            return room(3_000_000_000);
        }
        go_on.store(low.fetch_add(1, Relaxed) > 0, Relaxed);
        room(FLOOR - 1)
    };
    let waits = |d: &mut Drive| d.waits = Some((3 * MIB as u64, go_on));
    let (end, read) = from_drive(&desk, waits, &shrinks, &mut go);
    let why = end.unwrap_err();
    assert_eq!(why.kind, Kind::Full);
    assert!(
        why.text
            .starts_with("This iPhone needs 2.0 GB more free space. What iOS"),
        "{why}"
    );
    assert!(read < weight(), "it waited instead of writing");
    assert!(look(&desk.places).copying, "it can go on");
    desk.nothing_wrong_with_its_own_name();
    // The next time iOS does make room while the copy waits: it goes on by itself, and nobody is asked again.
    let (go_on, asked) = (flag(), AtomicU64::new(0));
    let clears = || match asked.fetch_add(1, Relaxed) {
        1 => room(FLOOR - 1),
        n => {
            go_on.store(n > 1, Relaxed);
            room(3_000_000_000)
        }
    };
    let waits = |d: &mut Drive| d.waits = Some((MIB as u64, go_on));
    let (end, _) = from_drive(&desk, waits, &clears, &mut go);
    assert_eq!(end, Ok(End::Done));
    desk.all_right();
    let told = desk.places.notes().join("little-room");
    assert!(!told.exists(), "a later set is another matter");
}

#[test]
fn the_app_says_what_ios_could_clear() {
    let desk = Desk::new(&usual());
    let places = desk.places.clone().free_by(|| Some(7));
    assert_eq!(places.room().promised, Some(7));
    let room = |empty, promised| Room { empty, promised };
    for (room, most, least, more) in [
        (room(None, None), None, None, false),
        (room(Some(5), None), Some(5), Some(5), false),
        (room(None, Some(7)), Some(7), Some(7), false),
        (room(Some(5), Some(7)), Some(7), Some(5), false),
        (
            room(Some(5), Some(6 + FLOOR)),
            Some(6 + FLOOR),
            Some(5),
            true,
        ),
        (room(Some(9), Some(7)), Some(9), Some(9), false),
    ] {
        assert_eq!(
            (room.most(), room.least(), room.more_is_promised()),
            (most, least, more),
            "{room:?}"
        );
    }
    let plenty = desk.places.clone().free_by(|| Some(1 << 40));
    if plenty.room().empty.is_none_or(|e| e > RESERVE + weight()) {
        assert_eq!(bring(&plenty, &desk.found(), &mut go), Ok(End::Done));
    }
}

#[test]
fn another_set_replaces_the_one_that_is_here() {
    let desk = Desk::ready();
    let mut files = usual();
    files[2] = ("bootpack/audio.rpf.gpk", pack(20, 3 * MIB));
    files[6] = ("bootpack/movies.rpf.gpk", pack(21, 3000));
    let new = desk.drive.join("New");
    lay_out(&new, &files);
    let found = find(&new).unwrap();
    let same = find(&desk.drive.join("My set")).unwrap();
    assert!(found.replaces(&desk.places) && !same.replaces(&desk.places));
    let mut of = 0;
    let mut tell = |p: &Progress| {
        of = p.of;
        true
    };
    assert_eq!(bring(&desk.places, &found, &mut tell), Ok(End::Done));
    assert_eq!(of, 3 * MIB as u64 + 3000, "only what differs");
    assert_eq!(look(&desk.places).phase, Phase::Ready);
    assert!(std::fs::read(desk.at("bootpack/audio.rpf.gpk")).unwrap() == files[2].1);
}

#[test]
fn nothing_half_done_of_another_set_stays() {
    let desk = Desk::ready();
    // A stopped copy of this set left two files half done; the next set has only the first of them.
    let (both, former) = ("bootpack/audio.rpf.gpk", "bootpack/movies.rpf.gpk");
    for key in [both, former] {
        std::fs::remove_file(desk.at(key)).unwrap();
        write(&desk.at(&format!("{key}{COMING}")), b"half");
    }
    let mut files = usual();
    files.retain(|(key, _)| !key.starts_with(former));
    let new = desk.drive.join("New");
    lay_out(&new, &files);
    let found = find(&new).unwrap();
    // Not before the set is taken: a phone without room for it keeps what it has.
    assert!(desk.at(&format!("{former}{COMING}")).exists());
    assert_eq!(bring(&desk.places, &found, &mut go), Ok(End::Done));
    let left = all_files(desk.places.documents());
    assert!(!left.iter().any(|f| f.ends_with(COMING)), "{left:?}");
    assert_eq!(look(&desk.places).phase, Phase::Ready);
}

// ---- Without a list, and lists that are none

/// A phone whose files came by other means: no list, but all that the game does not start without.
fn without_a_list() -> Desk {
    let desk = Desk::ready();
    std::fs::remove_file(desk.places.list()).unwrap();
    for name in needs::PACKS {
        write(&desk.at("bootpack").join(name), &pack(30, 5000));
        write(&desk.at("bootpack").join(format!("{name}.done")), b"");
    }
    for name in needs::BESIDE {
        write(&desk.at("game").join(name.to_uppercase()), b"library");
    }
    desk
}

#[test]
fn files_without_a_list_can_be_played_and_not_checked() {
    let desk = without_a_list();
    let here = look(&desk.places);
    assert_eq!(
        (here.phase, here.have, here.of, here.whole),
        (Phase::Unchecked, 7, 7, None)
    );
    assert!(here.playable() && here.checked_at.is_none());
    assert_eq!(here.game().get("list"), Some(&Json::Bool(false)));
    assert_eq!(check(&desk.places, &mut go).unwrap_err().kind, Kind::NoList);
    // A cut pack, one without its marker, a marker without its pack, no program.
    let audio = desk.at("bootpack/audio.rpf.gpk");
    std::fs::OpenOptions::new()
        .write(true)
        .open(audio)
        .unwrap()
        .set_len(MIB as u64)
        .unwrap();
    std::fs::remove_file(desk.at("bootpack/levels.rpf.gpk.done")).unwrap();
    std::fs::remove_file(desk.at("bootpack/movies.rpf.gpk")).unwrap();
    std::fs::remove_file(desk.at("game/game.exe")).unwrap();
    let here = look(&desk.places);
    let kinds: Vec<_> = here
        .problems
        .iter()
        .map(|p| (p.file.as_str(), p.kind))
        .collect();
    assert_eq!(here.phase, Phase::Incomplete);
    assert_eq!(
        kinds,
        [
            ("audio.rpf.gpk", State::Short),
            ("levels.rpf.gpk", State::Short),
            ("movies.rpf.gpk", State::Missing),
            ("game", State::Missing)
        ]
    );
    // What the game never starts without is missed even though no list names it.
    let desk = without_a_list();
    std::fs::remove_file(desk.at("bootpack/appdata0.rpf.gpk")).unwrap();
    std::fs::remove_file(desk.at("bootpack/appdata0.rpf.gpk.done")).unwrap();
    std::fs::remove_file(desk.at("game/MICROSOFTGAME.CONFIG")).unwrap();
    std::fs::remove_file(desk.at("library-cache/PREBUILT")).unwrap();
    let here = look(&desk.places);
    assert_eq!((here.phase, here.playable()), (Phase::Incomplete, false));
    let lacks: Vec<_> = here.problems.iter().map(|p| p.file.as_str()).collect();
    assert_eq!(
        lacks,
        ["appdata0.rpf.gpk", "microsoftgame.config", "PREBUILT"]
    );
    // A pack of another size than its marker names is not used by the game either.
    let desk = without_a_list();
    write(&desk.at("bootpack/levels.rpf.gpk.done"), br#"{"pack": 5}"#);
    assert_eq!(look(&desk.places).problems[0].kind, State::Short);
    // A damaged list is as good as none, and says so.
    let desk = without_a_list();
    write(&desk.places.list(), b"{");
    let here = look(&desk.places);
    assert_eq!(
        (here.phase, here.list.unwrap().kind),
        (Phase::Unchecked, Kind::List)
    );
    assert_eq!(check(&desk.places, &mut go).unwrap_err().kind, Kind::List);
    assert_eq!(bring(&desk.places, &desk.found(), &mut go), Ok(End::Done));
    desk.all_right();
}

/// What lies on a phone that the test build filled over the cable until 24 December 2026, made up and small: every
/// archive whole in its new form, the map as one pack without side files whose marker names no size (it came in
/// portions), the films in a file of their own, saves, settings, logs, and what older copies left behind.
fn filled_by_the_test_app() -> Vec<(String, Vec<u8>)> {
    let mut out: Vec<(String, Vec<u8>)> = Vec::new();
    let mut put = |key: &str, data: Vec<u8>| out.push((key.to_owned(), data));
    // Its tables lie at the front: it grew behind them.
    let mut map = pack(40, 5 * MIB + 77);
    for at in [24, 32, 40] {
        map[at..at + 8].copy_from_slice(&(2 * MIB as u64).to_le_bytes());
    }
    put("bootpack/levels.rpf.gpk", map);
    put(
        "bootpack/levels.rpf.gpk.done",
        br#"{"grows": "in portions: this marker names no size", "original": 9000000, "entries": 21}"#.to_vec(),
    );
    let others = [
        "anim.rpf",
        "audio.rpf",
        "pack/story000/story000.rpf",
        "data/ttdb/peds/people_0.ttpf",
    ];
    for (i, name) in needs::PACKS.into_iter().chain(others).enumerate() {
        let (name, len) = (name.trim_end_matches(".gpk"), 4000 + 1000 * i);
        put(&format!("bootpack/{name}.gpk"), pack(41 + i as u64, len));
        put(
            &format!("bootpack/{name}.gpk.done"),
            format!(r#"{{"original": 9000, "pack": {len}, "entries": 3, "n zstd": 2}}"#).into(),
        );
    }
    put(
        "bootpack/audio.rpf.gpk.extra.prior-029cd04c",
        noise(50, 300),
    );
    put("bootpack/films/films.bin", noise(51, 9000));
    put("bootpack/films/films.alone", Vec::new());
    put("bootpack/boot_manifest.json", b"{}".to_vec());
    put("bootpack/gpk-misses.txt", b"none".to_vec());
    put("game/game_master.exe", program(0x6AF7_83D4));
    for (i, name) in needs::BESIDE.into_iter().enumerate() {
        put(
            &format!("game/{}", name.to_uppercase()),
            noise(60 + i as u64, 200),
        );
    }
    for name in [
        "PREBUILT",
        "render-used.bin",
        "compile-once/progress",
        "0a1b2c3d",
    ] {
        put(&format!("library-cache/{name}"), noise(70, 85));
    }
    put("translations/0011223344556677/0a1b.bin", noise(71, 400));
    put(
        "baremetal/data/0009/scid/Player/v3/manifest",
        noise(72, 400),
    );
    put("images/game_master.img", noise(73, 400));
    put("baremetal.env", b"BAREMETAL_KEYS=86400:Enter\n".to_vec());
    put(
        "phone-defaults.txt",
        b"BAREMETAL_COLD_HEAP_EVICT=1\n".to_vec(),
    );
    put("logs/baremetal.log", b"a line\n".to_vec());
    out
}

/// The release goes over the test app and finds the same folder: nothing is asked for, copied, moved or deleted, and
/// the look writes nothing. The map counts as whole with nothing beside it, and also while old side files still are.
#[test]
fn what_the_test_app_left_is_found_whole_and_not_touched() {
    let folder = tempfile::tempdir().unwrap();
    let places = Places::new(folder.path());
    let mut files = filled_by_the_test_app();
    for (key, data) in &files {
        write(&folder.path().join(key), data);
    }
    let untouched = |files: &[(String, Vec<u8>)]| {
        for (key, data) in files {
            assert!(
                std::fs::read(folder.path().join(key)).unwrap() == *data,
                "{key}"
            );
        }
        assert_eq!(all_files(folder.path()).len(), files.len());
    };
    let whole = |here: &Look| {
        assert_eq!(
            (here.phase, here.playable()),
            (Phase::Unchecked, true),
            "{here:?}"
        );
        assert_eq!((here.problems.len(), here.copying), (0, false), "{here:?}");
        // 7 packs, the program, the 8 files beside it do not count when they are there.
        assert_eq!((here.have, here.of, here.whole), (8, 8, None));
        let map = here
            .kinds
            .iter()
            .find(|p| p.what == words("bootpack/levels.rpf.gpk"));
        assert_eq!(map.unwrap().state, State::Unchecked);
    };
    whole(&look(&places));
    assert!(dropped(&places).is_none(), "nothing was brought in by hand");
    untouched(&files);
    for side in ["add", "more", "extra"] {
        files.push((format!("bootpack/levels.rpf.gpk.{side}"), noise(80, 500)));
        write(
            &folder.path().join(&files.last().unwrap().0),
            &files.last().unwrap().1,
        );
    }
    whole(&look(&places));
    untouched(&files);
    // Cut inside its tables it is no whole one. A cut behind them only a list could tell: the marker names no size.
    let map = folder.path().join("bootpack/levels.rpf.gpk");
    let cut = std::fs::OpenOptions::new().write(true).open(map).unwrap();
    cut.set_len(MIB as u64).unwrap();
    let wrong: Vec<_> = look(&places)
        .problems
        .iter()
        .map(|p| (p.file.clone(), p.kind))
        .collect();
    assert_eq!(wrong, [("levels.rpf.gpk".to_owned(), State::Short)]);
}

/// The list alone, without a file beside it, is enough for a phone that has them all already.
#[test]
fn a_list_alone_makes_files_that_are_here_checkable() {
    let desk = without_a_list();
    let only = desk.drive.join("Only the list");
    write(&only.join(LIST), list(&usual()).as_bytes());
    let found = find(&only).unwrap();
    assert!(!found.complete());
    assert_eq!(bring(&desk.places, &found, &mut go), Ok(End::Done));
    desk.all_right();
    // One of them is wrong: it is named, the rest is known to be right.
    let desk = without_a_list();
    spoil(&desk.at("bootpack/audio.rpf.gpk"), MIB + 9);
    let why = bring(&desk.places, &found, &mut go).unwrap_err();
    assert_eq!(why.kind, Kind::Source);
    assert!(why.text.contains("Voices, music and sounds"), "{why}");
    let here = look(&desk.places);
    let wrong: Vec<_> = here
        .problems
        .iter()
        .map(|p| (p.file.as_str(), p.kind))
        .collect();
    assert_eq!(
        (here.phase, wrong),
        (Phase::Damaged, vec![("audio.rpf.gpk", State::Damaged)])
    );
}

/// The app is made for one version of the game: said before anything is copied.
#[test]
fn a_set_of_another_version_or_without_graphics_is_refused_at_once() {
    let another = |files: &mut Vec<(&'static str, Vec<u8>)>| files[8].1 = program(0x7000_0000);
    let mut files = usual();
    another(&mut files);
    let desk = Desk::new(&files);
    let why = bring(&desk.places, &desk.found(), &mut go).unwrap_err();
    assert_eq!(
        (why.kind, why.text.as_str()),
        (
            Kind::Unfit,
            "This game set was made from a different version of the game. The app needs version 1.0.2.1."
        )
    );
    assert!(all_files(desk.places.documents()).is_empty());
    lay_out(desk.places.documents(), &files);
    let there = all_files(desk.places.documents());
    let found = dropped(&desk.places).unwrap();
    assert_eq!(
        take(&desk.places, &found, &mut go).unwrap_err().kind,
        Kind::Unfit
    );
    assert_eq!(all_files(desk.places.documents()), there, "nothing moved");

    // The app became newer than the files on the phone, with a list and without.
    let desk = without_a_list();
    write(&desk.at("game/game.exe"), &files[8].1);
    let here = look(&desk.places);
    assert_eq!((here.phase, here.playable()), (Phase::Incomplete, false));
    assert_eq!(here.problems[0].what, "Game program (another version)");
    write(&desk.places.list(), list(&files).as_bytes());
    let here = look(&desk.places);
    assert_eq!((here.phase, here.playable()), (Phase::Damaged, false));
    assert_eq!(here.problems[0].what, "Game program (another version)");

    // A phone cannot make the graphics programs itself, but it may have them already.
    let mut files = usual();
    files.pop();
    let desk = Desk::new(&files);
    let why = bring(&desk.places, &desk.found(), &mut go).unwrap_err();
    assert_eq!(why.kind, Kind::Unfit);
    assert!(why.text.contains("no graphics programs"));
    write(&desk.at("library-cache/PREBUILT"), b"1");
    assert_eq!(bring(&desk.places, &desk.found(), &mut go), Ok(End::Done));
    assert_eq!(look(&desk.places).phase, Phase::Ready);
    std::fs::remove_file(desk.at("library-cache/PREBUILT")).unwrap();
    let here = look(&desk.places);
    assert_eq!(
        (here.phase, here.problems[0].what.as_str()),
        (Phase::Incomplete, "Prepared graphics")
    );
}

/// The same file is written again, letter by letter, by the test of the tool (tools/ios/test_make_set.py).
#[test]
fn the_list_of_the_computer_is_read() {
    let text = include_str!("example-set.json");
    let set = Set::read(text).unwrap();
    assert_eq!(
        (set.name.as_str(), set.files.len(), set.counted()),
        ("Example", 4, 3)
    );
    let levels = set
        .files
        .iter()
        .find(|f| f.path == "levels.rpf.gpk")
        .unwrap();
    assert_eq!(
        (levels.bytes, levels.parts.len(), levels.part),
        (2 * MIB as u64 + 3, 3, MIB as u64)
    );
    let whole = [vec![0; MIB], vec![1; MIB], b"end".to_vec()].concat();
    assert_eq!(levels.sha256, sha256(&whole));
    assert_eq!(levels.parts[2], sha256(b"end"));
    assert_eq!(
        levels.ends,
        Some(sha256(
            &[&whole[..4096], &whole[whole.len() - 4096..]].concat()
        ))
    );
    // A different byte in the text is noticed by the list's own sum.
    assert!(
        Set::read(
            &text
                .replace("2097155", "2097156")
                .replace("2097164", "2097165")
        )
        .is_err()
    );
    assert!(Set::read(&text.replacen("films/films.bin", "films/filmz.bin", 1)).is_err());
}

#[test]
fn a_damaged_or_dangerous_list_is_refused() {
    let good = list(&usual());
    let set = Set::read(&good).unwrap();
    assert_eq!(
        (set.files.len(), set.counted(), set.bytes),
        (10, 6, weight())
    );
    assert!(set.files.last().unwrap().is_marker(), "markers come last");
    assert_eq!(set.files[1].what, "Voices, music and sounds");
    let with = |from: &str, to: &str| {
        assert!(good.contains(from), "{from}");
        Set::read(&good.replacen(from, to, 1))
    };
    for bad in [
        "../levels.rpf.gpk",
        "/levels.rpf.gpk",
        "a/../../b.gpk",
        "c:/a.gpk",
        "a\\\\b.gpk",
        "a//b.gpk",
        "",
        ".",
        "a/./b",
        "set.json",
        "a.gpk.coming",
        "a\\u0000b",
        "a.",
        "a ",
    ] {
        let why = with("\"levels.rpf.gpk\"", &format!("\"{bad}\"")).unwrap_err();
        assert_eq!(why.kind, Kind::List, "{bad}");
    }
    for (from, to) in [
        ("\"game\"", "\"baremetal\""),
        ("\"audio.rpf.gpk\"", "\"LEVELS.rpf.gpk\""),
        ("\"bytes\": 2097152", "\"bytes\": 2097153"),
        ("\"bytes\": 3000", "\"bytes\": -1"),
        ("\"mib\": 1", "\"mib\": 0"),
        ("\"mib\": 1", "\"mib\": 2"),
        ("\"version\": 1", "\"version\": \"x\""),
    ] {
        assert_eq!(
            with(from, to).unwrap_err().kind,
            Kind::List,
            "{from} -> {to}"
        );
    }
    assert!(
        with("\"version\": 1", "\"version\": 2")
            .unwrap_err()
            .text
            .contains("newer version")
    );
    // The list's own sum: one letter of one hash is enough.
    let line = |f: &SetFile| {
        let parts: Vec<String> = f.parts.iter().map(|p| hex(p)).collect();
        let (mib, parts) = if parts.len() < 2 {
            (0, String::new())
        } else {
            (1, parts.join(","))
        };
        format!("{} {} {} {mib} {parts}\n", f.key(), f.bytes, hex(&f.sha256))
    };
    let order = usual();
    let lines: String = order
        .iter()
        .map(|(key, _)| line(set.files.iter().find(|f| f.key() == *key).unwrap()))
        .collect();
    let mut json = Json::parse(&good).unwrap();
    json.set("sum", hex(&sha256(lines.as_bytes())).into());
    let summed = json.pretty();
    assert!(Set::read(&summed).is_ok());
    let hash = hex(&sha256(&order[8].1));
    let other = format!(
        "{}{}",
        if hash.starts_with('0') { '1' } else { '0' },
        &hash[1..]
    );
    let why = Set::read(&summed.replacen(&hash, &other, 1)).unwrap_err();
    assert_eq!(why.detail, "its own sum does not fit");
}

// ---- Notes, speed, words

#[test]
fn damaged_notes_only_mean_another_look() {
    let desk = Desk::ready();
    let log = desk.at("release/setup/checked.log");
    let text = std::fs::read_to_string(&log).unwrap();
    // The last line was cut in the middle.
    std::fs::write(&log, &text[..text.len() - 30]).unwrap();
    assert_eq!(look(&desk.places).phase, Phase::Unchecked);
    assert_eq!(check(&desk.places, &mut go), Ok(End::Done));
    desk.all_right();
    for rubbish in [
        "",
        "\n\n\n",
        "x y z\n",
        "\u{0}\u{0}",
        &"right ".repeat(1000),
    ] {
        std::fs::write(&log, rubbish).unwrap();
        std::fs::write(desk.at("release/setup/copy.log"), rubbish).unwrap();
        std::fs::write(desk.at("release/setup/check.log"), rubbish).unwrap();
        assert_eq!(look(&desk.places).phase, Phase::Unchecked);
    }
    assert_eq!(
        from_drive(&desk, |_| {}, &no_limit, &mut go),
        (Ok(End::Done), 0)
    );
    desk.all_right();
    // The notes do not grow for ever.
    for _ in 0..40 {
        assert_eq!(check(&desk.places, &mut go), Ok(End::Done));
    }
    assert!(std::fs::read_to_string(&log).unwrap().lines().count() < 240);
}

#[test]
fn the_look_at_200_files_takes_a_blink() {
    let files: Vec<(String, Vec<u8>)> = (0..200)
        .map(|i| {
            (
                format!("bootpack/part{}/file{i}.rpf.gpk", i % 7),
                pack(i, 10_000 + i as usize),
            )
        })
        .collect();
    let mut files: Vec<(&str, Vec<u8>)> =
        files.iter().map(|(k, d)| (k.as_str(), d.clone())).collect();
    files.push(("library-cache/PREBUILT", b"1".to_vec()));
    let desk = Desk::new(&files);
    assert_eq!(bring(&desk.places, &desk.found(), &mut go), Ok(End::Done));
    let begun = Instant::now();
    let look = look(&desk.places);
    let took = begun.elapsed();
    assert_eq!((look.phase, look.of), (Phase::Ready, 201));
    println!("200 files: {took:?}");
    assert!(took < Duration::from_millis(500), "{took:?}");
}

#[test]
fn what_a_job_says_is_what_the_page_reads() {
    let progress = Progress {
        step: "copy",
        done: 12_400_000_000,
        of: 68_100_000_000,
        per_second: Some(910_000_000.4),
        left_s: Some(61),
        file: "Streets, buildings and land".into(),
        bad: 0,
    };
    assert_eq!(
        progress.json().to_string(),
        r#"{"step":"copy","run":"on","done":12400000000,"of":68100000000,"perSecond":910000000,"leftS":61,"file":"Streets, buildings and land","bad":0}"#
    );
}

#[test]
fn every_sentence_is_short_and_plain() {
    let error = std::io::Error::other("x");
    for why in [
        Trouble::list("x"),
        Trouble::newer(2),
        Trouble::no_set("x"),
        Trouble::no_list(),
        Trouble::another_version(),
        Trouble::no_graphics(),
        Trouble::gone("x"),
        Trouble::full(12_400_000_000, "x"),
        Trouble::little_room(60_100_000_000, 119_000_000_000, "x"),
        Trouble::not_cleared(108_440_000_000, "x"),
        Trouble::phone("x", &error),
    ] {
        assert!(
            why.text.len() <= 130 && why.text.ends_with('.') && !why.text.contains('!'),
            "{}",
            why.text
        );
    }
    assert_eq!(
        [
            size(12_400_000_000),
            size(108_440_000_000),
            size(340_000_000),
            size(5)
        ],
        ["12.4 GB", "108 GB", "340 MB", "1 MB"]
    );
    assert_eq!(
        words("bootpack/data/ttdb/terrain/ttdb_terrain_0_7.ttpf.gpk"),
        "Ground and landscape"
    );
    assert_eq!(words("game/game.exe"), "Game program");
    assert_eq!(words("elsewhere/x"), "Other files");
}
