//! A whole set, from its folder on the computer to the app that can play it. The first half is what the window's
//! program does, with nothing but this crate; the second half is what the app does then (`baremetal-setup`).

mod common;

use std::fs::File;
use std::path::Path;

use baremetal_cable::made_up::{self, Pace};
use baremetal_cable::{COMING, Digest, Docs, End, Trouble};
use baremetal_setup::{LIST, Phase, Places, Set, dropped, hex, look, sha256, take};
use common::{Bench, bytes};

const MIB: u64 = 1 << 20;

/// The files of a small set: their home, their path in it, and what is in them.
fn files() -> Vec<(&'static str, &'static str, Vec<u8>)> {
    vec![
        ("bootpack", "levels.rpf.gpk", bytes(3 * MIB + 4321, 1)),
        ("bootpack", "levels.rpf.gpk.done", b"1".to_vec()),
        ("bootpack", "pack/one/one.rpf.gpk", bytes(MIB, 2)),
        ("bootpack", "pack/one/one.rpf.gpk.done", Vec::new()),
        ("game", "game.exe", bytes(70_000, 3)),
        ("library-cache", "PREBUILT", b"1".to_vec()),
    ]
}

/// The list the computer writes for them, with a hash for every MiB.
fn list() -> String {
    let files = files();
    let entries = files.iter().map(|(home, path, data)| {
        let one = data.len().min(4096);
        let ends = [&data[..one], &data[data.len() - one..]].concat();
        let parts = data.chunks(MIB as usize).map(|p| hex(&sha256(p)));
        let parts: Vec<_> = parts.map(|sha| format!("\"{sha}\"")).collect();
        let parts = match data.len() as u64 > MIB {
            true => format!(r#", "parts": {{"mib": 1, "sha256": [{}]}}"#, parts.join(", ")),
            false => String::new(),
        };
        format!(
            r#"{{"path": "{path}", "in": "{home}", "bytes": {}, "sha256": "{}", "ends": "{}"{parts}}}"#,
            data.len(),
            hex(&sha256(data)),
            hex(&sha256(&ends)),
        )
    });
    let entries = entries.collect::<Vec<_>>().join(",\n");
    let all: usize = files.iter().map(|(.., data)| data.len()).sum();
    format!(
        "{{\"version\": 1, \"name\": \"Small\", \"made\": \"2026-12-23\", \"bytes\": {all}, \"files\": [\n{entries}\n]}}"
    )
}

/// Sends the set in `folder` as the window's program does: file by file under their flat names, the list last.
fn send(docs: &mut Docs, folder: &Path, tell: &mut dyn FnMut(u64) -> bool) -> Result<End, Trouble> {
    let text = std::fs::read_to_string(folder.join(LIST)).unwrap();
    for file in Set::read(&text).unwrap().files {
        let sums = |part: usize| -> Option<Digest> {
            match file.parts.is_empty() {
                true => Some(file.sha256),
                false => file.parts.get(part).copied(),
            }
        };
        let mut source = File::open(folder.join(file.flat())).unwrap();
        match docs.put(&mut source, file.bytes, &sums, &file.flat(), tell)? {
            End::Done => {}
            stopped => return Ok(stopped),
        }
    }
    let mut source = File::open(folder.join(LIST)).unwrap();
    let sum = sha256(text.as_bytes());
    docs.put(&mut source, text.len() as u64, &|_| Some(sum), LIST, tell)
}

#[test]
fn a_set_that_was_sent_is_found_taken_and_playable() {
    let bench = Bench::new();
    // One hash of the list stands for one part. In a real set both are 64 MiB.
    made_up::pace(Some(Pace {
        part: MIB,
        piece: 128 << 10,
        ..Pace::default()
    }));
    let computer = tempfile::tempdir().unwrap();
    std::fs::write(computer.path().join(LIST), list()).unwrap();
    for file in Set::read(&list()).unwrap().files {
        let (.., data) = files().into_iter().find(|f| f.1 == file.path).unwrap();
        std::fs::write(computer.path().join(file.flat()), data).unwrap();
    }
    // Somebody has played before.
    std::fs::create_dir_all(bench.at("baremetal/data")).unwrap();
    bench.lay("baremetal/data/save", b"mine");
    bench.lay("controls.json", b"{}");
    let places = Places::new(bench.at(""));

    // Stopped in the middle of the largest file: nothing the app would take for a set.
    bench.phone.change(|how| how.speed = Some(4_000_000));
    let mut docs = bench.docs();
    let stopped = send(&mut docs, computer.path(), &mut |done| done < 2 * MIB);
    assert_eq!(stopped, Ok(End::Stopped));
    assert!(dropped(&places).is_none());
    let coming = |name: &String| name.ends_with(COMING);
    assert_eq!(bench.names().iter().filter(|n| coming(n)).count(), 1);

    // The program again, from the beginning. Everything is there, and the app sees all of it.
    bench.phone.change(|how| how.speed = None);
    let mut docs = bench.docs();
    assert_eq!(
        send(&mut docs, computer.path(), &mut |_| true),
        Ok(End::Done)
    );
    assert!(!bench.names().iter().any(coming));
    let found = dropped(&places).unwrap();
    assert!(found.complete());

    // And once more: nothing is sent a second time.
    let before = bench.phone.counts().written;
    assert_eq!(
        send(&mut docs, computer.path(), &mut |_| true),
        Ok(End::Done)
    );
    assert_eq!(bench.phone.counts().written, before);

    // The app is opened.
    assert_eq!(take(&places, &found, &mut |_| true), Ok(End::Done));
    let now = look(&places);
    assert_eq!((now.phase, now.problems.len()), (Phase::Ready, 0));
    for (home, path, data) in files() {
        assert!(bench.has(&format!("{home}/{path}")) == data, "{path}");
    }
    assert_eq!(bench.has("baremetal/data/save"), b"mine");
    assert_eq!(bench.has("controls.json"), b"{}");
    assert!(dropped(&places).is_none());
}
