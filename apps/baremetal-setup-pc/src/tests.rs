//! A made-up small game with its packs, and the engine tried on it from one end to the other.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use baremetal_setup::{Home, Set, SetFile};

use crate::check::{Bad, changed_since, check};
use crate::look::{self, Found};
use crate::make::{List, Made, Make, Sizes};
use crate::pieces::{self, Collected, Of, Pieces, collect};
use crate::trouble::{Halt, Kind};
use crate::work::{Control, Step};
use crate::{files, list, lock};

mod joined;
mod phone;
mod window;

/// Parts of 1 MiB: the smallest the list can name.
pub const SMALL: Sizes = Sizes {
    part: 1 << 20,
    piece: 256 << 10,
};
const MIB: usize = 1 << 20;

/// Bytes that are nowhere the same.
pub fn noise(seed: u64, len: usize) -> Vec<u8> {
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

/// A folder with everything a set is made from.
pub struct MadeUp {
    at: tempfile::TempDir,
    pub pieces: Pieces,
}

pub fn put(path: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// A program as the one of version 1.0.2.1 begins.
fn program(built: u32) -> Vec<u8> {
    let mut out = vec![0; 4096];
    out[..2].copy_from_slice(b"MZ");
    out[60] = 128;
    out[128..132].copy_from_slice(b"PE\0\0");
    out[136..140].copy_from_slice(&built.to_le_bytes());
    out[208..212].copy_from_slice(&0x0B06_D000u32.to_le_bytes());
    out
}

/// A pack as its reader wants it: a head, rows, one block, and noise.
pub fn pack(seed: u64, len: usize, block: u32) -> Vec<u8> {
    let mut out = noise(seed, len.max(128));
    out[..4].copy_from_slice(b"GPK2");
    out[20..24].copy_from_slice(&1u32.to_le_bytes());
    for at in [24, 32, 40] {
        out[at..at + 8].copy_from_slice(&64u64.to_le_bytes());
    }
    out[76..80].copy_from_slice(&block.to_le_bytes());
    out
}

const LOOSE: [&str; 16] = [
    "Bink2Scarlett.dll",
    "XCurl.dll",
    "XboxBvhBuilder.dll",
    "amd_fidelityfx_loader_xbox.dll",
    "amd_fidelityfx_upscaler_xbox.dll",
    "concrt140.dll",
    "libHttpClient.GDK.dll",
    "msvcp140.dll",
    "msvcp140_1.dll",
    "msvcp140_2.dll",
    "msvcp140_atomic_wait.dll",
    "msvcp140_codecvt_ids.dll",
    "vccorlib140.dll",
    "vcomp140.dll",
    "vcruntime140.dll",
    "vcruntime140_1.dll",
];

impl MadeUp {
    /// Three archives, one of them of 3.5 parts; films; graphics programs.
    pub fn new() -> MadeUp {
        let at = tempfile::tempdir().unwrap();
        let (game, packs) = (at.path().join("game"), at.path().join("packs"));
        put(
            &game.join("game_scarlett_master.exe"),
            &program(0x6AF7_83D4),
        );
        put(
            &game.join("MicrosoftGame.Config"),
            b"<Game><Identity Name=\"x\" Version=\"1.0.2.1\" /></Game>",
        );
        for (i, name) in LOOSE.iter().enumerate() {
            put(&game.join(name), &noise(i as u64, 700 + i));
        }
        let archives = [
            ("levels.rpf", 3 * MIB + MIB / 2),
            ("data/ttdb/ui/ttdb_ui.ttpf", 5000),
            ("pack/story000/story000.rpf", 2 * MIB),
        ];
        for (i, (name, len)) in archives.iter().enumerate() {
            put(&game.join(name), b"the original");
            put(
                &packs.join(format!("{name}.gpk")),
                &pack(100 + i as u64, *len, 256 << 10),
            );
            let note = format!(
                "{{\"original\": {}, \"pack\": {len}, \"n film\": 1}}",
                2 * len
            );
            put(&packs.join(format!("{name}.gpk.done")), note.as_bytes());
        }
        let mut films = vec![0; 64];
        films[..8].copy_from_slice(b"BMFILMS1");
        films[8..12].copy_from_slice(&2u32.to_le_bytes());
        films[12..16].copy_from_slice(&3u32.to_le_bytes());
        films[16..24].copy_from_slice(&40u64.to_le_bytes());
        films[24..32].copy_from_slice(&24u64.to_le_bytes());
        put(&at.path().join("films-final.bin"), &films);
        let library = at.path().join("graphics/library-cache");
        put(&library.join("PREBUILT"), b"v1\n");
        let mut programs = b"BMCACHE1".to_vec();
        programs.extend_from_slice(&7u32.to_le_bytes());
        programs.extend_from_slice(&noise(9, 9000));
        put(&library.join("entries.bmc"), &programs);
        let translated = at
            .path()
            .join("graphics/translations/040ac20800ec8c04/entries.bmc");
        put(&translated, &programs);
        let pieces = Pieces {
            game: Some(game),
            packs: vec![packs],
            films: Some(at.path().join("films-final.bin")),
            graphics: Some(at.path().join("graphics")),
        };
        MadeUp { at, pieces }
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.at.path().join(name)
    }

    pub fn home(&self) -> PathBuf {
        self.path("drive").join(list::NAME)
    }

    pub fn collect(&self) -> Collected {
        let all = collect(&self.pieces);
        assert_eq!(all.wrong, []);
        all
    }
}

/// How a run is ended.
#[derive(Default)]
pub struct Run {
    pub control: Control,
    /// Stops after so many bytes were moved.
    pub stop_after: Option<u64>,
    pub free: Option<u64>,
    /// How often it was asked whether another set may be replaced, and whether the answer is no.
    pub asked: AtomicU64,
    pub no: bool,
}

impl Run {
    pub fn make(&self, entries: &[pieces::Entry], home: &Path) -> Result<Made, Halt> {
        let all: u64 = entries.iter().map(|e| e.bytes).sum();
        self.control.begin(&[(Step::Copy, all)]);
        let asked = AtomicU64::new(0);
        let free = || {
            // Asked before every part, which makes it a good place to stop at.
            let so_far = asked.fetch_add(1, Relaxed);
            if self.stop_after.is_some_and(|after| so_far >= after) {
                self.control.stop();
            }
            self.free
        };
        let make = Make {
            entries,
            home,
            sizes: SMALL,
            lanes: 1,
            control: &self.control,
            free: &free,
            spare: 1000,
            memory: None,
            number: None,
            replaces: &|| {
                self.asked.fetch_add(1, Relaxed);
                if self.no { Err(Halt::Stopped) } else { Ok(()) }
            },
        };
        make.make(&List::New("2026-12-23T16:05+01:00"))
    }
}

fn make(entries: &[pieces::Entry], home: &Path) -> Made {
    Run::default()
        .make(entries, home)
        .unwrap_or_else(|e| panic!("{e:?}"))
}

fn checked(home: &Path, set: &[SetFile]) -> Vec<Bad> {
    check(home, set, SMALL.piece, 3, &Control::default()).unwrap()
}

/// What the app says to a set.
fn taken(set: &Path, phone: &Path) {
    let places = baremetal_setup::Places::new(phone);
    let found = baremetal_setup::find(set).unwrap();
    assert!(found.complete());
    let end = baremetal_setup::bring(&places, &found, &mut |_| true).unwrap();
    assert_eq!(end, baremetal_setup::End::Done);
    assert!(baremetal_setup::look(&places).look_is_ready());
}

trait Ready {
    fn look_is_ready(&self) -> bool;
}

/// The list of a set, as it stands on the drive.
pub fn listed(home: &Path) -> String {
    std::fs::read_to_string(home.join(list::LIST)).unwrap()
}

impl Ready for baremetal_setup::Look {
    fn look_is_ready(&self) -> bool {
        // The made-up game has none of the archives the real one cannot start without; everything of the list is
        // here and right all the same.
        self.whole.is_some() || self.phase == baremetal_setup::Phase::Ready
    }
}

#[test]
fn a_set_is_made_and_the_app_takes_it() {
    let made_up = MadeUp::new();
    let (all, home) = (made_up.collect(), made_up.home());
    assert_eq!((all.archives, all.packed, all.graphics), (3, 3, Some(7)));
    assert!(!all.slow);
    let made = make(&all.entries, &home);
    assert_eq!(made.files.len(), all.entries.len());
    assert_eq!(list::read(&home).unwrap().0.files, made.files);
    // One flat folder with nothing else in it.
    let mut there: Vec<String> = std::fs::read_dir(&home)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    let mut want: Vec<String> = all.entries.iter().map(|e| e.flat()).collect();
    want.push("set.json".to_owned());
    there.sort();
    want.sort();
    assert_eq!(there, want);
    assert!(want.contains(&"pack+story000+story000.rpf.gpk".to_owned()));
    assert!(want.contains(&"films+films.alone".to_owned()));
    // Whatever says that a pack is whole comes last.
    let last = &made.files[made.files.len() - 3..];
    assert!(last.iter().all(|f| f.path.ends_with(".gpk.done")));
    assert_eq!(checked(&home, &made.files), []);
    taken(&home, &made_up.path("phone"));
}

#[test]
fn a_copy_that_was_stopped_goes_on_and_does_nothing_twice() {
    let made_up = MadeUp::new();
    let (all, home) = (made_up.collect(), made_up.home());
    let bytes = all.bytes();
    for after in 1..30 {
        let run = Run {
            stop_after: Some(after),
            ..Run::default()
        };
        match run.make(&all.entries, &home) {
            Err(Halt::Stopped) => {
                assert!(list::read(&home).is_none(), "no list before all is there")
            }
            Ok(_) => break,
            Err(e) => panic!("{e:?}"),
        }
        assert!(after < 29, "it never ends");
    }
    let whole = made_up.path("other").join(list::NAME);
    let made = make(&all.entries, &whole);
    assert_eq!(listed(&home), listed(&whole));
    assert_eq!(checked(&home, &made.files), []);

    // The last start before the end had at most one part and the small files left to do.
    let again = made_up.path("third").join(list::NAME);
    let run = Run {
        stop_after: Some(3),
        ..Run::default()
    };
    assert!(run.make(&all.entries, &again).is_err());
    let run = Run::default();
    run.make(&all.entries, &again).unwrap();
    let moved = run.control.moved_so_far();
    assert!(
        moved + 2 * MIB as u64 <= bytes,
        "{moved} of {bytes} once more"
    );
}

#[test]
fn a_part_that_only_make_set_noted_is_not_written_again() {
    let made_up = MadeUp::new();
    let (all, home) = (made_up.collect(), made_up.home());
    let run = Run {
        stop_after: Some(3),
        ..Run::default()
    };
    assert!(run.make(&all.entries, &home).is_err());
    // As make_set.py writes them: without what the hash of the whole had come to.
    let work = home.join(crate::make::WORK);
    let text = std::fs::read_to_string(&work).unwrap();
    let short: Vec<String> = text
        .lines()
        .map(|l| match l.find(", \"state\"") {
            Some(at) => format!("{}}}", &l[..at]),
            None => l.to_owned(),
        })
        .collect();
    assert!(short.iter().any(|l| l.contains("\"part\": 1")), "{text}");
    std::fs::write(&work, short.join("\n") + "\n").unwrap();
    // A mark in a finished part: it is still there if the part was not written again.
    let coming = home.join("levels.rpf.gpk.coming");
    let mut bytes = std::fs::read(&coming).unwrap();
    bytes[100] ^= 1;
    std::fs::write(&coming, &bytes).unwrap();
    let made = make(&all.entries, &home);
    let levels = made.files.iter().position(|f| f.path == "levels.rpf.gpk");
    let bad = checked(&home, &made.files);
    assert_eq!(
        bad,
        [Bad {
            file: levels.unwrap(),
            parts: vec![0]
        }]
    );
}

#[test]
fn a_finished_set_gets_only_what_is_new() {
    let made_up = MadeUp::new();
    let home = made_up.home();
    let count = make(&made_up.collect().entries, &home).files.len();
    let first = listed(&home);
    // Nothing is different: nothing is written, and the list stays the same to the letter.
    let run = Run::default();
    run.make(&made_up.collect().entries, &home).unwrap();
    assert_eq!(listed(&home), first);
    // One pack is another one of the same size, one is new.
    let packs = made_up.path("packs");
    std::thread::sleep(std::time::Duration::from_millis(20));
    put(
        &packs.join("levels.rpf.gpk"),
        &pack(777, 3 * MIB + MIB / 2, 1 << 18),
    );
    put(&made_up.path("game/extra.rpf"), b"x");
    put(&packs.join("extra.rpf.gpk"), &pack(778, 3000, 1 << 18));
    put(&packs.join("extra.rpf.gpk.done"), b"{}");
    let all = made_up.collect();
    let untouched = home.join("pack+story000+story000.rpf.gpk");
    let before = std::fs::metadata(&untouched).unwrap().modified().unwrap();
    let made = make(&all.entries, &home);
    assert_eq!(
        std::fs::metadata(&untouched).unwrap().modified().unwrap(),
        before
    );
    assert_eq!(made.files.len(), count + 2);
    assert_eq!(checked(&home, &made.files), []);
    assert_eq!(
        std::fs::read(home.join("levels.rpf.gpk")).unwrap(),
        std::fs::read(packs.join("levels.rpf.gpk")).unwrap()
    );
}

#[test]
fn what_is_damaged_is_found_and_written_again() {
    let made_up = MadeUp::new();
    let (all, home) = (made_up.collect(), made_up.home());
    let made = make(&all.entries, &home);
    let at = |name: &str| made.files.iter().position(|f| f.flat() == name).unwrap();
    // One letter in the third part of a file, a file that is gone, one that is cut short.
    let levels = home.join("levels.rpf.gpk");
    let mut bytes = std::fs::read(&levels).unwrap();
    bytes[2 * MIB + 77] ^= 0x10;
    std::fs::write(&levels, &bytes).unwrap();
    std::fs::remove_file(home.join("game+XCurl.dll")).unwrap();
    std::fs::write(home.join("pack+story000+story000.rpf.gpk"), b"short").unwrap();
    let bad = checked(&home, &made.files);
    let mut want = vec![
        Bad {
            file: at("levels.rpf.gpk"),
            parts: vec![2],
        },
        Bad {
            file: at("game+XCurl.dll"),
            parts: vec![],
        },
        Bad {
            file: at("pack+story000+story000.rpf.gpk"),
            parts: vec![],
        },
    ];
    want.sort_by_key(|b| b.file);
    assert_eq!(bad, want);
    let control = Control::default();
    let make = Make {
        entries: &all.entries,
        home: &home,
        sizes: SMALL,
        lanes: 1,
        control: &control,
        free: &|| None,
        spare: 0,
        memory: None,
        number: None,
        replaces: &|| Ok(()),
    };
    make.mend(&made.files, &bad, &changed_since).unwrap();
    assert_eq!(checked(&home, &made.files), []);
    taken(&home, &made_up.path("phone"));

    // With nothing to mend it from, it is named.
    std::fs::remove_file(home.join("game+XCurl.dll")).unwrap();
    let halt = crate::check::only_check(&home, &made.files, SMALL, 2, &control);
    let Err(Halt::Trouble(trouble)) = halt else {
        panic!("{halt:?}");
    };
    assert_eq!(trouble.kind, Kind::Damaged);
    assert!(trouble.text.contains("XCurl.dll"), "{}", trouble.text);
}

/// A set is never mended with something else than what it was made of.
#[test]
fn a_changed_pack_does_not_go_into_a_finished_set() {
    let made_up = MadeUp::new();
    let (all, home) = (made_up.collect(), made_up.home());
    let made = make(&all.entries, &home);
    let packs = made_up.path("packs");
    put(
        &packs.join("levels.rpf.gpk"),
        &pack(777, 3 * MIB + MIB / 2, 1 << 18),
    );
    let control = Control::default();
    let make = Make {
        entries: &all.entries,
        home: &home,
        sizes: SMALL,
        lanes: 1,
        control: &control,
        free: &|| None,
        spare: 0,
        memory: None,
        number: None,
        replaces: &|| Ok(()),
    };
    let file = made.files.iter().position(|f| f.path == "levels.rpf.gpk");
    let bad = [Bad {
        file: file.unwrap(),
        parts: vec![1],
    }];
    let halt = make.mend(&made.files, &bad, &changed_since);
    assert!(
        matches!(&halt, Err(Halt::Trouble(t)) if t.kind == Kind::Source),
        "{halt:?}"
    );
    assert_eq!(checked(&home, &made.files), [], "the set was left alone");
}

#[test]
fn a_finished_set_can_be_copied_without_the_packs() {
    let made_up = MadeUp::new();
    let home = made_up.home();
    let made = make(&made_up.collect().entries, &home);
    let (entries, text) = pieces::from_set(&home).unwrap();
    let other = made_up.path("other").join(list::NAME);
    let run = Run::default();
    let control = &run.control;
    control.begin(&[(Step::Copy, 1)]);
    let make = Make {
        entries: &entries,
        home: &other,
        sizes: SMALL,
        lanes: 2,
        control,
        free: &|| None,
        spare: 0,
        memory: None,
        number: None,
        replaces: &|| Ok(()),
    };
    let copy = make.make(&List::Copy(&text)).unwrap();
    assert_eq!((copy.files, listed(&other)), (made.files.clone(), text));
    assert_eq!(checked(&other, &made.files), []);

    // One that is damaged is not handed on.
    let levels = home.join("levels.rpf.gpk");
    let mut bytes = std::fs::read(&levels).unwrap();
    bytes[5] ^= 1;
    std::fs::write(&levels, &bytes).unwrap();
    let (entries, text) = pieces::from_set(&home).unwrap();
    let third = made_up.path("third").join(list::NAME);
    let make = Make {
        entries: &entries,
        home: &third,
        ..make
    };
    let halt = make.make(&List::Copy(&text)).err();
    assert!(
        matches!(&halt, Some(Halt::Trouble(t)) if t.title == "File damaged"),
        "{halt:?}"
    );
    assert!(list::read(&third).is_none());
}

#[test]
fn a_drive_that_fills_up_stops_the_copy_in_good_order() {
    let made_up = MadeUp::new();
    let (all, home) = (made_up.collect(), made_up.home());
    // Too little from the start: nothing is begun.
    let run = Run {
        free: Some(all.bytes()),
        ..Run::default()
    };
    let halt = run.make(&all.entries, &home).err();
    assert!(
        matches!(&halt, Some(Halt::Trouble(t)) if t.kind == Kind::Full),
        "{halt:?}"
    );
    assert!(!home.join("levels.rpf.gpk.coming").exists());
    // Somebody else fills it while we copy.
    let asked = Mutex::new(0);
    let control = Control::default();
    control.begin(&[(Step::Copy, all.bytes())]);
    let free = || {
        *lock(&asked) += 1;
        Some(if *lock(&asked) > 3 { 500 } else { 1 << 40 })
    };
    let make = Make {
        entries: &all.entries,
        home: &home,
        sizes: SMALL,
        lanes: 1,
        control: &control,
        free: &free,
        spare: 1000,
        memory: None,
        number: None,
        replaces: &|| Ok(()),
    };
    let halt = make.make(&List::New("")).err();
    assert!(
        matches!(&halt, Some(Halt::Trouble(t)) if t.kind == Kind::Full),
        "{halt:?}"
    );
    let run = Run {
        free: Some(1 << 40),
        ..Run::default()
    };
    let made = run.make(&all.entries, &home).unwrap();
    assert_eq!(checked(&home, &made.files), []);
}

#[test]
fn a_file_that_changes_while_it_is_read_is_no_part_of_a_set() {
    let made_up = MadeUp::new();
    let (all, home) = (made_up.collect(), made_up.home());
    put(
        &made_up.path("packs/levels.rpf.gpk"),
        &pack(5, 3 * MIB + 5, 1 << 18),
    );
    let halt = Run::default().make(&all.entries, &home).err();
    assert!(
        matches!(&halt, Some(Halt::Trouble(t)) if t.kind == Kind::Source),
        "{halt:?}"
    );
    assert!(!home.join("levels.rpf.gpk").exists());
}

#[test]
fn a_set_never_lies_on_top_of_its_own_packs() {
    let made_up = MadeUp::new();
    let all = made_up.collect();
    let round = made_up.path("game").join("..").join("packs");
    let mut spellings = vec![made_up.path("packs"), round];
    if cfg!(windows) {
        spellings.push(made_up.path("PACKS"));
    }
    for home in spellings {
        let halt = Run::default().make(&all.entries, &home).err();
        assert!(
            matches!(&halt, Some(Halt::Trouble(t)) if t.kind == Kind::Other),
            "{halt:?}"
        );
        // Nothing got another name, and nothing was written.
        assert_eq!(made_up.collect().entries.len(), all.entries.len());
        assert!(!home.join(crate::make::WORK).exists());
    }
}

/// Makes the largest pack another one of the same size.
fn another_pack(made_up: &MadeUp) {
    std::thread::sleep(std::time::Duration::from_millis(20));
    let levels = made_up.path("packs/levels.rpf.gpk");
    put(&levels, &pack(777, 3 * MIB + MIB / 2, 1 << 18));
}

#[test]
fn another_finished_set_is_only_replaced_after_a_question() {
    let made_up = MadeUp::new();
    let home = made_up.home();
    let first = make(&made_up.collect().entries, &home);
    let list = listed(&home);
    let same = Run::default();
    same.make(&made_up.collect().entries, &home).unwrap();
    assert_eq!(same.asked.load(Relaxed), 0, "it is the same set");
    // The same names and sizes: that it is another one only shows on the way.
    another_pack(&made_up);
    let no = Run {
        no: true,
        ..Run::default()
    };
    let entries = made_up.collect().entries;
    assert!(matches!(no.make(&entries, &home), Err(Halt::Stopped)));
    assert_eq!(no.asked.load(Relaxed), 1);
    // Still as finished as before.
    assert_eq!(listed(&home), list);
    assert_eq!(checked(&home, &first.files), []);
    assert!(!home.join(crate::make::WORK).exists());
    let yes = Run::default();
    let second = yes.make(&entries, &home).unwrap();
    assert_eq!(yes.asked.load(Relaxed), 1);
    assert_eq!(checked(&home, &second.files), []);
    assert_ne!(listed(&home), list);

    // Other files: that shows at once. What only the old set has goes with it, and nothing else.
    std::fs::remove_file(made_up.path("game/pack/story000/story000.rpf")).unwrap();
    let packs = made_up.path("packs/pack/story000");
    std::fs::remove_dir_all(packs).unwrap();
    put(&home.join("notes of somebody.txt"), b"mine");
    let entries = made_up.collect().entries;
    assert!(matches!(no.make(&entries, &home), Err(Halt::Stopped)));
    assert!(home.join("pack+story000+story000.rpf.gpk").exists());
    assert!(!home.join(crate::make::WORK).exists());
    // While the new one is written nobody takes the old list for it.
    let half = Run {
        stop_after: Some(1),
        ..Run::default()
    };
    put(
        &made_up.path("packs/levels.rpf.gpk"),
        &pack(5, MIB, 1 << 18),
    );
    put(&made_up.path("packs/levels.rpf.gpk.done"), b"{}");
    let entries = made_up.collect().entries;
    assert!(matches!(half.make(&entries, &home), Err(Halt::Stopped)));
    assert!(!home.join(list::LIST).exists());
    let third = Run::default();
    let made = third.make(&entries, &home).unwrap();
    assert_eq!(third.asked.load(Relaxed), 0, "that was answered");
    assert_eq!(checked(&home, &made.files), []);
    assert!(!home.join("pack+story000+story000.rpf.gpk").exists());
    assert!(home.join("notes of somebody.txt").exists());
}

/// The list of somebody else, or one nobody can read, is never written over without a word.
#[test]
fn a_foreign_list_is_a_question_too() {
    let made_up = MadeUp::new();
    let home = made_up.home();
    put(&home.join(list::LIST), b"{\"name\": \"a set of cards\"}");
    let no = Run {
        no: true,
        ..Run::default()
    };
    let entries = made_up.collect().entries;
    assert!(matches!(no.make(&entries, &home), Err(Halt::Stopped)));
    assert_eq!(no.asked.load(Relaxed), 1);
    assert_eq!(listed(&home), "{\"name\": \"a set of cards\"}");
}

#[test]
fn a_set_is_known_by_its_number() {
    let made_up = MadeUp::new();
    let home = made_up.home();
    drop(crate::make::begin(&home, Some("12ab")).unwrap());
    drop(crate::make::begin(&home, None).unwrap());
    let notes = crate::make::begin(&home, Some("12ab")).unwrap();
    assert_eq!(notes.number().as_deref(), Some("12ab"));
    drop(notes);
    let halt = crate::make::begin(&home, Some("34cd")).err();
    assert!(
        matches!(&halt, Some(Halt::Trouble(t)) if t.title == "Another drive"),
        "{halt:?}"
    );
}

// ---- What a set is made from

fn wrong(all: &Collected, of: Of) -> Vec<&str> {
    let of = all.wrong.iter().filter(|w| w.of == of);
    of.map(|w| w.text.as_str()).collect()
}

#[test]
fn everything_that_is_missing_is_said_at_once() {
    let mut made_up = MadeUp::new();
    let packs = made_up.path("packs");
    // Not finished; only a part; the note of another run; a new archive without a pack; no films; no library.
    std::fs::remove_file(packs.join("levels.rpf.gpk.done")).unwrap();
    put(
        &packs.join("data/ttdb/ui/ttdb_ui.ttpf.gpk.done"),
        b"{\"pack\": 5000, \"kept\": 3000000000, \"original\": 9000000000}",
    );
    put(
        &packs.join("pack/story000/story000.rpf.gpk.done"),
        b"{\"pack\": 77}",
    );
    put(&made_up.path("game/extra.rpf"), b"x");
    std::fs::remove_file(made_up.path("game/XCurl.dll")).unwrap();
    std::fs::remove_file(made_up.path("graphics/library-cache/entries.bmc")).unwrap();
    let all = collect(&made_up.pieces);
    let said = wrong(&all, Of::Packs);
    assert!(
        said.iter()
            .any(|s| s.contains("levels.rpf.gpk is not finished")),
        "{said:?}"
    );
    assert!(
        said.iter()
            .any(|s| s.contains("only a part of its archive, 3.0 GB of 9.0 GB")),
        "{said:?}"
    );
    assert!(
        said.iter().any(|s| s.contains("its note says 77")),
        "{said:?}"
    );
    assert!(
        said.iter()
            .any(|s| s.contains("1 of 4 archives") && s.contains("extra.rpf")),
        "{said:?}"
    );
    assert_eq!(wrong(&all, Of::Game).len(), 1);
    assert!(wrong(&all, Of::Game)[0].contains("XCurl.dll is missing"));
    assert_eq!(wrong(&all, Of::Graphics).len(), 1);
    assert!(!all.is_whole());

    let whole = MadeUp::new();
    made_up.pieces = Pieces {
        films: None,
        ..whole.pieces.clone()
    };
    let all = collect(&made_up.pieces);
    assert_eq!(wrong(&all, Of::Films).len(), 1, "{:?}", all.wrong);
    assert!(wrong(&all, Of::Films)[0].starts_with("The file with the films is missing."));
}

#[test]
fn another_version_of_the_game_is_called_by_its_name() {
    let made_up = MadeUp::new();
    let game = made_up.path("game");
    let other = program(0x6A00_0000);
    put(&game.join("game_scarlett_master.exe"), &other);
    let all = collect(&made_up.pieces);
    assert!(wrong(&all, Of::Game)[0].contains("not the program of version 1.0.2.1"));
    put(
        &game.join("MicrosoftGame.Config"),
        b"<Identity Name=\"x\" Version=\"1.0.3.0\" />",
    );
    let all = collect(&made_up.pieces);
    assert!(wrong(&all, Of::Game)[0].starts_with("This is version 1.0.3.0 of the game."));
}

#[test]
fn packs_in_several_folders_count_as_one() {
    let mut made_up = MadeUp::new();
    let (one, two) = (made_up.path("packs"), made_up.path("more"));
    std::fs::create_dir_all(&two).unwrap();
    for name in ["levels.rpf.gpk", "levels.rpf.gpk.done"] {
        std::fs::rename(one.join(name), two.join(name)).unwrap();
    }
    assert!(!collect(&made_up.pieces).is_whole());
    made_up.pieces.packs.push(two.clone());
    assert!(made_up.collect().is_whole());
    // The same pack in both, one of them another one: nobody can say which is meant.
    put(&one.join("levels.rpf.gpk"), &pack(1, 3000, 1 << 18));
    let all = collect(&made_up.pieces);
    let said = wrong(&all, Of::Packs);
    assert!(
        said.iter().any(|s| s.contains("is there twice")),
        "{said:?}"
    );
}

#[test]
fn packs_of_the_older_form_are_known_by_their_blocks() {
    let made_up = MadeUp::new();
    let packs = made_up.path("packs");
    put(
        &packs.join("levels.rpf.gpk"),
        &pack(1, 3 * MIB + MIB / 2, 2 << 20),
    );
    assert!(made_up.collect().slow);
    // Rows laid over it stand in front of its own.
    put(&packs.join("levels.rpf.gpk.add"), b"x");
    assert!(!made_up.collect().slow);
}

#[test]
fn packs_are_found_wherever_the_person_points() {
    let made_up = MadeUp::new();
    let packs = made_up.path("packs");
    let below = |folder: &Path| {
        let found = Mutex::new(Vec::new());
        let stop = std::sync::atomic::AtomicBool::new(false);
        let tell = |f| {
            if let Found::Packs(packs) = f {
                lock(&found).push(packs.folder);
            }
        };
        look::search(&[folder.to_owned()], look::LONGEST, &stop, &tell);
        found.into_inner().unwrap()
    };
    let add = |path: PathBuf| {
        put(&path, &pack(1, 3000, 1 << 18));
        put(&files::with_ending(&path, ".done"), b"{}");
    };
    assert_eq!(below(&made_up.path("")), std::slice::from_ref(&packs));
    assert_eq!(below(&packs), std::slice::from_ref(&packs));
    assert_eq!(below(&packs.join("data")), [packs]);
    // One pack of a story mission alone begins above its folders.
    let story = made_up.path("story");
    add(story.join("pack/story000/story000.rpf.gpk"));
    assert_eq!(below(&story), std::slice::from_ref(&story));
    let texture = made_up.path("texture");
    add(texture.join("pack/story000/data/ttdb/maps/a.ttpf.gpk"));
    assert_eq!(below(&texture), std::slice::from_ref(&texture));
    add(texture.join("data/ttdb/maps/a.ttpf.gpk"));
    assert_eq!(below(&texture), [texture]);
}

/// The stand-in keeps the contract that the program is written against.
#[test]
fn the_folder_that_plays_the_iphone_keeps_its_word() {
    use crate::cable::{Cable as _, Trouble, stand_in::Folder};
    let made_up = MadeUp::new();
    let phone = Folder::new(&made_up.path("phone"));
    std::fs::create_dir_all(made_up.path("phone")).unwrap();
    let data = noise(4, 3 * MIB);
    let sha = crate::sha::sha256(&data);
    let mut line = phone.open().unwrap_or_else(|e| panic!("{e:?}"));
    let told = Cell::new(0);
    let mut source = std::io::Cursor::new(&data);
    let half = |done: u64| {
        told.set(done);
        done < 2 * MIB as u64
    };
    let bytes = data.len() as u64;
    let end = line.put(&mut source, bytes, &|_| Some(sha), "x.gpk", &mut { half });
    assert_eq!(end, Ok(baremetal_setup::End::Stopped));
    assert_eq!(
        files::size(&made_up.path("phone/x.gpk.coming")),
        Some(2 * MIB as u64)
    );
    phone.set(|how| how.wrong = Some(("x.gpk".to_owned(), 1)));
    let end = line.put(&mut source, bytes, &|_| Some(sha), "x.gpk", &mut |_| true);
    assert_eq!(end, Ok(baremetal_setup::End::Done));
    assert_eq!(std::fs::read(made_up.path("phone/x.gpk")).unwrap(), data);
    let again = line.put(&mut source, bytes, &|_| Some(sha), "x.gpk", &mut |_| true);
    assert_eq!(again, Ok(baremetal_setup::End::Done));
    put(&made_up.path("phone/x.gpk"), b"x");
    let again = line.put(&mut source, bytes, &|_| Some(sha), "x.gpk", &mut |_| true);
    assert!(matches!(again, Err(Trouble::Taken { bytes: 1, .. })));
    phone.set(|how| how.pulled_after = Some(MIB as u64));
    let end = line.put(&mut source, bytes, &|_| None, "y.gpk", &mut |_| true);
    assert_eq!(end, Err(Trouble::Unplugged));
    assert!(phone.open().is_err());
}

#[test]
fn rows_and_homes_are_what_the_app_knows() {
    let made_up = MadeUp::new();
    let home = made_up.home();
    make(&made_up.collect().entries, &home);
    let set = Set::read(&listed(&home)).unwrap();
    for home in Home::ALL {
        assert!(set.files.iter().any(|f| f.home == home), "{home:?}");
    }
}
