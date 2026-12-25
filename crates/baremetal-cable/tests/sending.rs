//! Sending files to a made-up phone: whole or not at all, whatever goes wrong on the way.

mod common;

use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::time::{Duration, Instant};

use baremetal_cable::made_up::{self, Hash, Pace, Several, Who};
use baremetal_cable::{Docs, End, FLOOR, Trouble};
use common::{
    Bench, HANGS, PART, QUIET, bytes, in_time, is_other, list, send, send_until, waiting,
};

/// The file is on the phone, whole, and nothing is left of the way there.
fn there(bench: &Bench, name: &str, bytes: &[u8]) {
    assert!(bench.has(name) == bytes, "{name} is not what was sent");
    assert!(
        !bench.at(&format!("{name}.coming")).exists(),
        "{name} is there twice"
    );
}

#[test]
fn a_file_of_any_size_and_name_arrives() {
    let bench = Bench::new();
    let mut docs = bench.docs();
    let sizes = [0, 1, 4096, PART - 1, PART, PART + 1, 5 * PART + 12_345];
    for (n, count) in sizes.into_iter().enumerate() {
        let name = format!("B\u{fc}cher \u{65e5}\u{672c}+{n}.gpk");
        let file = bytes(count, n as u64 + 1);
        assert_eq!(
            send(&mut docs, &file, &name),
            Ok(End::Done),
            "{count} bytes"
        );
        there(&bench, &name, &file);
        let half = format!("{name}.coming");
        let expected = [format!("write {half}"), format!("rename {half} to {name}")];
        assert_eq!(bench.phone.changes()[2 * n..], expected);
    }
    // Every byte went once, and none came back: the phone said the hashes itself.
    let counts = bench.phone.counts();
    let all: u64 = sizes.iter().sum();
    assert_eq!((counts.written, counts.read, counts.hashed), (all, 0, all));
    // One line for the files and one for comparing, however many files there are.
    assert_eq!(counts.lines, 2);
}

/// Whoever sends new files to a phone for the first time asks for nothing that is not known to work on a real one
/// from daily use. All but the hash: for that there is another way.
#[test]
fn new_files_need_only_what_is_known_to_work() {
    let bench = Bench::new();
    let mut docs = bench.docs();
    for (name, count) in [("a", 3 * PART + 1), ("a.done", 0), ("b", 1)] {
        assert_eq!(send(&mut docs, &bytes(count, 1), name), Ok(End::Done));
    }
    let known = [
        "0x0a",   // about a file
        "0x0b",   // about the phone
        "0x10",   // write
        "0x14",   // close
        "0x18",   // rename
        "0x1f",   // the hash of a piece
        "open 3", // make a file
    ];
    assert_eq!(bench.phone.asked(), known);
    // The other way needs these on top.
    docs.read_back_over_cable(true);
    assert_eq!(send(&mut docs, &bytes(3 * PART, 1), "c"), Ok(End::Done));
    let asked = bench.phone.asked();
    let more: Vec<_> = asked
        .iter()
        .filter(|a| !known.contains(&a.as_str()))
        .collect();
    assert_eq!(more, ["0x0f", "0x11", "open 1"]);
}

#[test]
fn a_file_goes_into_a_folder_too() {
    let bench = Bench::new();
    let mut docs = bench.docs();
    docs.make_folder("bootpack").unwrap();
    let file = bytes(3 * PART, 1);
    assert_eq!(send(&mut docs, &file, "bootpack/a.gpk"), Ok(End::Done));
    there(&bench, "bootpack/a.gpk", &file);
    // Into one that is not there it cannot go, and nobody hangs over it.
    assert!(send(&mut docs, &file, "nowhere/a.gpk").is_err());
}

/// With the size of a part that everybody has.
#[test]
fn a_file_with_parts_of_the_real_size_arrives() {
    let bench = Bench::new();
    made_up::pace(None);
    let mut docs = bench.docs();
    let file = bytes(baremetal_cable::PART + 5_000_000, 3);
    let shas: Vec<_> = file
        .chunks(baremetal_cable::PART as usize)
        .map(common::sha)
        .collect();
    let mut told = Vec::new();
    let end = docs.put(
        &mut Cursor::new(&file),
        file.len() as u64,
        &|part| shas.get(part).copied(),
        "a",
        &mut |done| {
            told.push(done);
            true
        },
    );
    assert_eq!(end, Ok(End::Done));
    there(&bench, "a", &file);
    assert_eq!(told.last(), Some(&(file.len() as u64)));
    assert_eq!(bench.phone.counts().hashed, file.len() as u64);
}

#[test]
fn a_file_that_is_there_and_right_is_not_sent_again() {
    let bench = Bench::new();
    let mut docs = bench.docs();
    let file = bytes(4 * PART + 7, 1);
    bench.lay("a", &file);
    bench.lay("a.coming", &file[..100]);
    for by_cable in [false, true] {
        docs.read_back_over_cable(by_cable);
        assert_eq!(send(&mut docs, &file, "a"), Ok(End::Done));
        there(&bench, "a", &file);
    }
    let counts = bench.phone.counts();
    // Looked at once each time, once by the phone and once by us.
    let all = file.len() as u64;
    assert_eq!((counts.written, counts.hashed, counts.read), (0, all, all));
    assert_eq!(bench.phone.changes(), ["remove a.coming"]);
}

#[test]
fn another_file_of_that_name_is_left_alone() {
    let bench = Bench::new();
    let mut docs = bench.docs();
    let file = bytes(3 * PART, 1);
    let mut other = file.clone();
    other[2 * PART as usize] ^= 1;
    for other in [&other[..], &other[..500], b""] {
        bench.lay("a", other);
        let taken = Trouble::Taken {
            name: "a".to_owned(),
            bytes: other.len() as u64,
        };
        assert_eq!(send(&mut docs, &file, "a"), Err(taken));
        assert!(bench.has("a") == other);
    }
    std::fs::remove_file(bench.at("a")).unwrap();
    docs.make_folder("a").unwrap();
    assert!(matches!(
        send(&mut docs, &file, "a"),
        Err(Trouble::Taken { bytes: 0, .. })
    ));
    assert_eq!(bench.phone.changes(), ["folder a"]);
    assert_eq!(bench.phone.counts().written, 0);
    // Whoever asked the person takes it away, and then it goes.
    docs.remove("a", true).unwrap();
    assert_eq!(send(&mut docs, &file, "a"), Ok(End::Done));
}

#[test]
fn what_the_app_keeps_for_itself_is_not_sent_over() {
    let bench = Bench::new();
    let mut docs = bench.docs();
    for own in [
        "baremetal/saves/a",
        "baremetal.env",
        "release/prefs.json",
        ".checked-build",
        "",
        "../a",
    ] {
        assert!(send(&mut docs, b"new", own).is_err(), "{own}");
    }
    assert_eq!(bench.phone.changes(), [""; 0]);
}

/// Stopped anywhere, it goes on where it was, with the same `Docs` and with a new one.
#[test]
fn a_stopped_file_goes_on_where_it_was() {
    let bench = Bench::with(|how| how.speed = Some(4_000_000));
    let file = bytes(14 * PART + 99, 1);
    let mut docs = bench.docs();
    // Whoever compares has a moment to finish before the stop.
    let stop_at = |parts: u64| {
        move |done: u64| {
            let stop = done >= parts * PART;
            std::thread::sleep(Duration::from_millis(if stop { 300 } else { 0 }));
            !stop
        }
    };
    let end = send_until(&mut docs, &file, "a", stop_at(5));
    assert_eq!(end, Ok(End::Stopped));
    assert_eq!(bench.names(), ["a.coming"]);
    let half = bench.has("a.coming");
    assert!(half.len() as u64 >= 5 * PART && half[..] == file[..half.len()]);

    // Nothing is sent twice but the part that was on its way, hardly anything is compared twice, and the phone is
    // still asked for its hashes: a stop is no reason to read everything back.
    let end = send_until(&mut docs, &file, "a", stop_at(9));
    assert_eq!(end, Ok(End::Stopped));
    let (now, size) = (bench.phone.counts(), bench.has("a.coming").len() as u64);
    assert!(
        size >= 9 * PART && now.written <= size + PART,
        "{now:?} for {size}"
    );
    assert!(now.hashed <= size + 2 * PART, "{now:?} for {size}");
    assert_eq!(now.read, 0);

    // Somebody new knows nothing: what is there is compared first, and only the rest is sent.
    drop(docs);
    let size = bench.has("a.coming").len() as u64;
    let before = bench.phone.counts();
    let mut told = Vec::new();
    let end = send_until(&mut bench.docs(), &file, "a", |done| {
        told.push(done);
        true
    });
    assert_eq!(end, Ok(End::Done));
    there(&bench, "a", &file);
    let sent = bench.phone.counts().written - before.written;
    assert!(
        sent <= file.len() as u64 - size / PART * PART,
        "{sent} bytes again"
    );
    assert_eq!(
        bench.phone.counts().hashed - before.hashed,
        file.len() as u64
    );
    assert!(
        told[0] >= size / PART * PART || told[1] >= size / PART * PART,
        "{told:?}"
    );
}

/// The set was made anew while the file was paused, with the same names and sizes: what was compared before says
/// nothing about it any more.
#[test]
fn what_was_compared_before_holds_only_for_the_same_file() {
    let bench = Bench::with(|how| how.speed = Some(8_000_000));
    let mut docs = bench.docs();
    let (old, new) = (bytes(8 * PART, 1), bytes(8 * PART, 2));
    let end = send_until(&mut docs, &old, "a", |done| {
        let stop = done >= 4 * PART;
        std::thread::sleep(Duration::from_millis(if stop { 300 } else { 0 }));
        !stop
    });
    assert_eq!(end, Ok(End::Stopped));
    assert_eq!(send(&mut docs, &new, "a"), Ok(End::Done));
    there(&bench, "a", &new);
}

/// Within a second, also over a slow cable with much on its way, and while the phone says nothing at all.
#[test]
fn a_stop_takes_less_than_a_second() {
    let file = bytes(8 * PART, 1);
    for what in ["slow", "silent", "far"] {
        let bench = Bench::new();
        let mut docs = bench.docs();
        bench.phone.change(|how| match what {
            "slow" => how.speed = Some(400_000),
            "silent" => how.silent = Some(Who::Files),
            _ => how.delay = Duration::from_millis(3000),
        });
        // With what it does before the stop.
        let moment = Duration::from_millis(400);
        in_time(moment + Duration::from_millis(900), || {
            let begun = Instant::now();
            let end = send_until(&mut docs, &file, "a", |_| begun.elapsed() < moment);
            assert_eq!(end, Ok(End::Stopped), "{what}");
        });
        bench.phone.change(|how| *how = made_up::How::default());
        assert_eq!(send(&mut docs, &file, "a"), Ok(End::Done), "{what}");
        there(&bench, "a", &file);
    }
}

/// The cable goes at many places, in the middle of messages and between them. The file never has its name before
/// it is whole, and it goes on when the phone is back.
#[test]
fn a_cable_pulled_out_anywhere_costs_nothing_but_time() {
    let file = bytes(3 * PART + 1000, 1);
    let whole = file.len() as u64;
    for n in 0..24 {
        let bench = Bench::new();
        let mut docs = bench.docs();
        let after = whole * n / 22 + n * n * 7;
        bench.phone.change(|how| how.unplug_after = Some(after));
        let begun = Instant::now();
        let end = send(&mut docs, &file, "a");
        if bench.phone.how().plugged {
            assert_eq!(end, Ok(End::Done), "after {after}");
            continue;
        }
        assert_eq!(end, Err(Trouble::Unplugged), "after {after}");
        assert!(
            begun.elapsed() < HANGS,
            "after {after}: {:?}",
            begun.elapsed()
        );
        if bench.names().contains(&"a".to_owned()) {
            there(&bench, "a", &file);
        }
        bench
            .phone
            .change(|how| (how.plugged, how.unplug_after) = (true, None));
        assert_eq!(send(&mut docs, &file, "a"), Ok(End::Done), "after {after}");
        there(&bench, "a", &file);
        assert!(bench.phone.counts().written < 2 * whole, "after {after}");
    }
}

/// The line breaks, but the phone is there: nobody has to press anything.
#[test]
fn a_line_that_breaks_is_opened_again() {
    for more in [0, 1000, PART / 2] {
        let bench = Bench::with(|how| how.hang_up_after = Some(3 * PART + more));
        let mut docs = bench.docs();
        let file = bytes(12 * PART, 1);
        assert_eq!(send(&mut docs, &file, "a"), Ok(End::Done));
        there(&bench, "a", &file);
        assert!(
            bench.phone.counts().lines >= 5,
            "{:?}",
            bench.phone.counts()
        );
    }
    // The cable itself, for a moment, while something is on its way. The phone's hashes are as good as before.
    let bench = Bench::with(|how| how.speed = Some(8_000_000));
    let mut docs = bench.docs();
    let file = bytes(8 * PART, 1);
    let mut cut = false;
    let end = send_until(&mut docs, &file, "a", |done| {
        if done > 2 * PART && !cut {
            cut = true;
            bench.phone.cut();
        }
        true
    });
    assert_eq!(end, Ok(End::Done));
    there(&bench, "a", &file);
    assert_eq!(bench.phone.counts().read, 0);
}

/// One that breaks again and again without anything getting through is a trouble, soon.
#[test]
fn a_line_that_always_breaks_is_a_trouble() {
    let bench = Bench::with(|how| how.hang_up_after = Some(PART / 2));
    let mut docs = bench.docs();
    let file = bytes(8 * PART, 1);
    let end = in_time(Duration::from_secs(5), || send(&mut docs, &file, "a"));
    assert!(is_other(end.clone(), "breaks off"), "{end:?}");
    assert_eq!(bench.names(), ["a.coming"]);
}

#[test]
fn a_phone_that_is_locked_in_the_middle() {
    let bench = Bench::with(|how| how.speed = Some(8_000_000));
    let mut docs = bench.docs();
    let file = bytes(6 * PART, 1);
    // Its lines stay open, as they do when it only turns its screen off: the file goes on.
    let end = send_until(&mut docs, &file, "a", |done| {
        bench.phone.change(|how| how.locked = done > PART);
        true
    });
    assert_eq!(end, Ok(End::Done));
    bench.phone.change(|how| how.locked = false);
    // Its lines end: now somebody has to unlock it.
    let end = send_until(&mut docs, &file, "b", |done| {
        if done > 2 * PART && !bench.phone.how().locked {
            bench.phone.change(|how| how.locked = true);
            bench.phone.cut();
        }
        true
    });
    assert_eq!(end, Err(Trouble::Locked));
    assert_eq!(send(&mut docs, &file, "b"), Err(Trouble::Locked));
    assert_eq!(bench.names(), ["a", "b.coming"]);
    bench.phone.change(|how| how.locked = false);
    let before = bench.phone.counts().written;
    assert_eq!(send(&mut docs, &file, "b"), Ok(End::Done));
    there(&bench, "b", &file);
    assert!(bench.phone.counts().written - before < 5 * PART);
}

/// The phone was full, or trust was taken back, while the cable was out.
#[test]
fn what_the_phone_says_when_it_is_back_counts() {
    let bench = Bench::new();
    let mut docs = bench.docs();
    let file = bytes(4 * PART, 1);
    bench.phone.change(|how| how.unplug_after = Some(2 * PART));
    assert_eq!(send(&mut docs, &file, "a"), Err(Trouble::Unplugged));
    bench.phone.change(|how| {
        (how.plugged, how.unplug_after, how.trust) = (true, None, made_up::Trust::TakenBack);
    });
    assert_eq!(send(&mut docs, &file, "a"), Err(Trouble::NotTrusted));
    bench.phone.change(|how| {
        how.trust = made_up::Trust::Yes;
        how.apps.clear();
    });
    assert_eq!(send(&mut docs, &file, "a"), Err(Trouble::NoApp));
    bench
        .phone
        .change(|how| how.apps = made_up::How::default().apps);
    assert_eq!(send(&mut docs, &file, "a"), Ok(End::Done));
    there(&bench, "a", &file);
}

/// What an earlier try left is worth what it is: right parts stay, others are sent again, too many bytes go.
#[test]
fn what_is_left_of_an_earlier_try_is_mended() {
    let file = bytes(6 * PART + 50, 1);
    let at = |part: u64, byte: u64| (part * PART + byte) as usize;
    let mut wrong = file.clone();
    wrong[at(1, 77)] ^= 1;
    wrong[at(4, 0)] ^= 0x80;
    let mut long = file.clone();
    long.extend(bytes(2 * PART, 9));
    let cases: [(&str, Vec<u8>, u64); 6] = [
        (
            "cut in the middle of a part",
            file[..at(3, 500)].to_vec(),
            3 * PART + 50,
        ),
        ("two wrong parts", wrong, 2 * PART),
        ("too long", long, 0),
        ("whole, only without its name", file.clone(), 0),
        ("empty", Vec::new(), 6 * PART + 50),
        ("something else", bytes(2 * PART, 5), 6 * PART + 50),
    ];
    for by_cable in [false, true] {
        for (what, half, sent) in &cases {
            let bench = Bench::new();
            let mut docs = bench.docs();
            docs.read_back_over_cable(by_cable);
            bench.lay("a.coming", half);
            assert_eq!(send(&mut docs, &file, "a"), Ok(End::Done), "{what}");
            there(&bench, "a", &file);
            assert_eq!(bench.phone.counts().written, *sent, "{what}");
        }
    }
}

#[test]
fn a_file_that_does_not_fit_is_not_begun() {
    let file = bytes(5 * PART, 1);
    let need = file.len() as u64 + FLOOR;
    let bench = Bench::with(|how| how.free = need - 1);
    let mut docs = bench.docs();
    let have = need - 1;
    assert_eq!(
        send(&mut docs, &file, "a"),
        Err(Trouble::Full { need, have })
    );
    assert_eq!(bench.names(), [""; 0]);
    assert_eq!(bench.phone.counts().written, 0);
    bench.phone.change(|how| how.free += 1);
    assert_eq!(send(&mut docs, &file, "a"), Ok(End::Done));
    // The next one has to ask again: what was there is used up.
    let have = FLOOR;
    assert_eq!(
        send(&mut docs, &file, "b"),
        Err(Trouble::Full { need, have })
    );
    // Half of it is there already: then only the rest has to fit.
    bench.lay("b.coming", &file[..3 * PART as usize]);
    bench.phone.change(|how| how.free = 2 * PART + FLOOR);
    assert_eq!(send(&mut docs, &file, "b"), Ok(End::Done));
}

/// Somebody else fills the phone while the file is on its way: it is asked again every sixteen parts.
#[test]
fn a_phone_that_fills_up_on_the_way_is_noticed() {
    let bench = Bench::with(|how| how.speed = Some(40_000_000));
    let mut docs = bench.docs();
    let file = bytes(24 * PART, 1);
    let end = send_until(&mut docs, &file, "a", |done| {
        if done > 4 * PART && bench.phone.how().free > FLOOR {
            bench.phone.change(|how| how.free = FLOOR - 1);
        }
        true
    });
    assert!(
        matches!(end, Err(Trouble::Full { have, .. }) if have < FLOOR),
        "{end:?}"
    );
    let written = bench.phone.counts().written;
    assert!(written <= 16 * PART, "{written} bytes were sent");
    assert_eq!(bench.names(), ["a.coming"]);
}

/// It says there is room, and then there is none.
#[test]
fn a_phone_that_is_full_in_the_middle_says_so() {
    let bench = Bench::new();
    let mut docs = bench.docs();
    let file = bytes(6 * PART, 1);
    bench
        .phone
        .change(|how| how.full_after = Some(3 * PART + 10_000));
    let end = send(&mut docs, &file, "a");
    let Err(Trouble::Full { need, have }) = end else {
        panic!("{end:?}");
    };
    // What it says is really empty now, asked after it had refused.
    assert_eq!(have, bench.phone.how().free);
    assert!(need > FLOOR && need <= FLOOR + 6 * PART, "{need}");
    assert_eq!(bench.names(), ["a.coming"]);
    let before = bench.phone.counts().written;
    bench.phone.change(|how| how.full_after = None);
    assert_eq!(send(&mut docs, &file, "a"), Ok(End::Done));
    there(&bench, "a", &file);
    assert!(bench.phone.counts().written - before <= 4 * PART);
}

/// A byte that the phone stores wrong is found, whichever way is compared, and the part goes again.
#[test]
fn a_part_that_is_stored_wrong_is_sent_again() {
    let file = bytes(5 * PART, 1);
    for by_cable in [false, true] {
        for lines in [2, 1] {
            let bench = Bench::with(|how| how.lines = lines);
            let mut docs = bench.docs();
            docs.read_back_over_cable(by_cable);
            bench.phone.change(|how| how.wrong_writes = 1);
            assert_eq!(send(&mut docs, &file, "a"), Ok(End::Done));
            there(&bench, "a", &file);
            assert_eq!(bench.phone.counts().written, file.len() as u64 + PART);
        }
    }
}

#[test]
fn a_file_that_never_arrives_right_is_a_trouble() {
    let bench = Bench::new();
    let mut docs = bench.docs();
    let file = bytes(3 * PART, 1);
    bench.phone.change(|how| how.wrong_writes = u32::MAX);
    assert_eq!(
        send(&mut docs, &file, "a"),
        Err(Trouble::Damaged("a".to_owned()))
    );
    assert_eq!(bench.names(), ["a.coming"]);
    // Another cable, and it goes on.
    bench.phone.change(|how| how.wrong_writes = 0);
    assert_eq!(send(&mut docs, &file, "a"), Ok(End::Done));
    there(&bench, "a", &file);
}

/// A byte that is only read wrong does not send anything again.
#[test]
fn a_byte_that_comes_back_wrong_once_is_read_again() {
    let file = bytes(4 * PART, 1);
    for lines in [2, 1] {
        let bench = Bench::with(|how| (how.wrong_reads, how.lines) = (1, lines));
        let mut docs = bench.docs();
        docs.read_back_over_cable(true);
        assert_eq!(send(&mut docs, &file, "a"), Ok(End::Done));
        there(&bench, "a", &file);
        let counts = bench.phone.counts();
        assert_eq!((counts.written, counts.read), (4 * PART, 5 * PART));
        assert_eq!(bench.phone.how().wrong_reads, 0);
    }
}

/// The phone's own hash is a favour: without it, or with a wrong one, everything is read back over the cable.
#[test]
fn a_phone_that_cannot_say_hashes_is_read_from() {
    let file = bytes(5 * PART + 1, 1);
    for hash in [Hash::Refused, Hash::HangsUp, Hash::Wrong] {
        for lines in [2, 1] {
            let bench = Bench::with(|how| (how.hash, how.lines) = (hash, lines));
            let mut docs = bench.docs();
            assert_eq!(
                send(&mut docs, &file, "a"),
                Ok(End::Done),
                "{hash:?}, {lines}"
            );
            there(&bench, "a", &file);
            let counts = bench.phone.counts();
            assert_eq!(counts.read, file.len() as u64, "{hash:?}, {lines}");
            assert!(
                counts.written <= file.len() as u64 + 3 * PART,
                "{hash:?}, {lines}"
            );
            // It is asked for that once and not again.
            assert!(
                counts.hashed <= 3 * PART,
                "{hash:?}, {lines}: {}",
                counts.hashed
            );
            assert_eq!(
                send(&mut docs, &file, "b"),
                Ok(End::Done),
                "{hash:?}, {lines}"
            );
            assert_eq!(bench.phone.counts().hashed, counts.hashed);
        }
    }
}

/// A question that is never answered is not asked again, and the file still arrives.
#[test]
fn a_phone_that_goes_silent_over_a_hash_is_read_from() {
    let file = bytes(3 * PART, 1);
    for lines in [2, 1] {
        let bench = Bench::with(|how| (how.hash, how.lines) = (Hash::Silent, lines));
        let mut docs = bench.docs();
        // Only this one question is waited for, so a busy computer has its time.
        let end = waiting(2 * QUIET, || send(&mut docs, &file, "a"));
        assert_eq!(end, Ok(End::Done), "{lines}");
        there(&bench, "a", &file);
    }
}

#[test]
fn a_phone_with_one_line_only_is_enough() {
    let bench = Bench::with(|how| how.lines = 1);
    let mut docs = bench.docs();
    let file = bytes(5 * PART, 1);
    for by_cable in [false, true] {
        docs.read_back_over_cable(by_cable);
        let name = format!("{by_cable}");
        assert_eq!(send(&mut docs, &file, &name), Ok(End::Done));
        there(&bench, &name, &file);
    }
    assert_eq!(bench.phone.counts().lines, 1);
}

/// Nobody has seen yet whether a real phone takes a question before it has answered the last one. One that does not
/// is given its way in everything, whatever it does until then: that is how the daily tools talk with it.
#[test]
fn a_phone_that_wants_one_question_at_a_time_gets_it() {
    let all = [Several::HangsUp, Several::Refused, Several::Silent];
    for (several, first) in all
        .iter()
        .flat_map(|s| [(*s, "list"), (*s, "read"), (*s, "put")])
    {
        for (lines, hash) in [(2, Hash::Right), (1, Hash::Right), (2, Hash::Refused)] {
            if lines == 1 && first != "put" {
                continue;
            }
            let what = format!("{several:?}, {first} first, {lines} lines, hash {hash:?}");
            let bench = Bench::with(|how| (how.several, how.lines) = (several, lines));
            let lingers = Duration::from_millis(200);
            (bench.phone).change(|how| (how.hash, how.lingers) = (hash, lingers));
            let mut docs = bench.docs();
            let large = bytes(3 << 20, 2);
            bench.lay("large", &large);
            // So many that some of the questions about them arrive together, however busy the computer is.
            for n in 0..40 {
                bench.lay(&format!("small-{n}"), b"123");
            }
            let list = |docs: &mut Docs| {
                let all = docs.list("").unwrap_or_else(|e| panic!("{what}: {e:?}"));
                let all: Vec<_> = all.into_iter().map(|e| (e.name, e.bytes)).collect();
                assert_eq!(all.len(), bench.names().len(), "{what}");
                assert!(all.contains(&("large".to_owned(), 3 << 20)), "{what}");
            };
            let read = |docs: &mut Docs| {
                let mut back = vec![0; 3 << 20];
                assert_eq!(docs.read("large", 0, &mut back), Ok(3 << 20), "{what}");
                assert!(back == large, "{what}");
            };
            // Two tries have to fit in, on a busy computer too.
            waiting(4 * QUIET, || match first {
                "list" => list(&mut docs),
                "read" => read(&mut docs),
                _ => {}
            });
            let known = bench.phone.counts().lines;
            let file = bytes(3 * PART, 1);
            let end = waiting(2 * QUIET, || send(&mut docs, &file, "a"));
            assert_eq!(end, Ok(End::Done), "{what}");
            waiting(4 * QUIET, || {
                there(&bench, "a", &file);
                if first != "put" {
                    // Only the second line is new.
                    assert!(bench.phone.counts().lines <= known + 1, "{what}");
                }
                // From here on it is known, and nothing breaks over it any more.
                let before = bench.phone.counts().lines;
                list(&mut docs);
                read(&mut docs);
                assert_eq!(bench.phone.counts().lines, before, "{what}");
                let stop = |done| done < PART;
                assert_eq!(
                    send_until(&mut docs, &file, "b", stop),
                    Ok(End::Stopped),
                    "{what}"
                );
                assert_eq!(send(&mut docs, &file, "b"), Ok(End::Done), "{what}");
                there(&bench, "b", &file);
                // A stop in the middle of an answer costs the second line, nothing else.
                assert!(bench.phone.counts().lines <= before + 1, "{what}");
            });
        }
    }
}

/// Mending jumps back in the file while pieces of a later part are still on their way.
#[test]
fn a_part_is_mended_with_one_question_at_a_time() {
    for several in [Several::HangsUp, Several::Refused] {
        let bench = Bench::with(|how| how.several = several);
        let mut docs = bench.docs();
        let file = bytes(6 * PART, 1);
        assert_eq!(send(&mut docs, &file, "a"), Ok(End::Done), "{several:?}");
        let before = bench.phone.counts();
        bench.phone.change(|how| how.wrong_writes = 1);
        assert_eq!(send(&mut docs, &file, "b"), Ok(End::Done), "{several:?}");
        there(&bench, "b", &file);
        let after = bench.phone.counts();
        assert_eq!(after.lines, before.lines, "{several:?}");
        assert_eq!(after.written - before.written, 7 * PART, "{several:?}");
    }
}

/// Nothing is sent here, so only the comparing can find out what this phone wants.
#[test]
fn what_comparing_finds_out_about_a_phone_counts() {
    for several in [Several::HangsUp, Several::Refused] {
        let bench = Bench::with(|how| (how.several, how.hash) = (several, Hash::Refused));
        let mut docs = bench.docs();
        let file = bytes(3 * PART, 1);
        bench.lay("a.coming", &file);
        assert_eq!(send(&mut docs, &file, "a"), Ok(End::Done), "{several:?}");
        there(&bench, "a", &file);
        // Two to begin with, and at most two lost before it was clear.
        let lines = bench.phone.counts().lines;
        assert!(lines <= 4, "{several:?}: {lines}");
    }
}

#[test]
fn short_answers_are_put_together() {
    let bench = Bench::with(|how| how.short_reads = true);
    let mut docs = bench.docs();
    docs.read_back_over_cable(true);
    let file = bytes(3 * PART + 1, 1);
    assert_eq!(send(&mut docs, &file, "a"), Ok(End::Done));
    assert_eq!(bench.phone.counts().read, file.len() as u64);
}

/// The phone says nothing any more in the middle. The person hears that it is waited for, then why it ended.
#[test]
fn a_phone_that_goes_silent_in_the_middle() {
    let bench = Bench::with(|how| how.speed = Some(8_000_000));
    let mut docs = bench.docs();
    let file = bytes(8 * PART, 1);
    // Three tries, each with the time a phone has to say something.
    let begun = Instant::now();
    let end = waiting(QUIET, || {
        send_until(&mut docs, &file, "a", |done| {
            if done > 3 * PART {
                bench.phone.change(|how| how.silent = Some(Who::Files));
            }
            true
        })
    });
    assert!(is_other(end, "does not answer"));
    assert!(begun.elapsed() < 3 * QUIET + HANGS, "{:?}", begun.elapsed());
    bench.phone.change(|how| how.silent = None);
    assert_eq!(send(&mut docs, &file, "a"), Ok(End::Done));
    there(&bench, "a", &file);
}

#[test]
fn an_answer_that_makes_no_sense_ends_it() {
    let bench = Bench::new();
    let mut docs = bench.docs();
    let file = bytes(4 * PART, 1);
    bench.phone.change(|how| how.too_long = Some(Who::Files));
    assert!(is_other(send(&mut docs, &file, "a"), "does not understand"));
    bench.phone.change(|how| how.too_long = None);
    assert_eq!(send(&mut docs, &file, "a"), Ok(End::Done));
    there(&bench, "a", &file);
}

/// A file on this computer that ends too early or cannot be read any more.
struct Torn {
    whole: Cursor<Vec<u8>>,
    until: u64,
}

impl Read for Torn {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        if self.whole.position() >= self.until {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.whole.read(into)
    }
}

impl Seek for Torn {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.whole.seek(to)
    }
}

#[test]
fn a_file_that_is_damaged_on_this_computer_does_not_get_its_name() {
    let bench = Bench::new();
    let mut docs = bench.docs();
    let file = bytes(4 * PART, 1);
    let mut damaged = file.clone();
    damaged[(2 * PART) as usize + 5] ^= 1;
    let mut go_on = |_| true;
    let all = file.len() as u64;
    let end = docs.put(
        &mut Cursor::new(&damaged),
        all,
        &list(&file),
        "a",
        &mut go_on,
    );
    assert!(is_other(end, "a is damaged on this PC"));
    assert_eq!(bench.names(), ["a.coming"]);
    // One that cannot be read, or that has become shorter.
    let mut torn = Torn {
        whole: Cursor::new(file.clone()),
        until: 3 * PART,
    };
    let end = docs.put(&mut torn, all, &list(&file), "b", &mut go_on);
    assert!(is_other(end, "b cannot be read on this PC"));
    let end = docs.put(
        &mut Cursor::new(&file[1..]),
        all,
        &|_| None,
        "c",
        &mut go_on,
    );
    assert!(is_other(end, "c cannot be read on this PC"));
    // The right one goes on with what is there.
    for name in ["a", "b", "c"] {
        assert_eq!(send(&mut docs, &file, name), Ok(End::Done));
        there(&bench, name, &file);
    }
}

/// Sending ahead is worth it: with an answer that takes its time the cable does not wait for it.
#[test]
fn the_cable_does_not_wait_for_answers() {
    let delay = Duration::from_millis(40);
    let bench = Bench::with(|how| how.delay = delay);
    let mut docs = bench.docs();
    // Eight pieces each: waiting for every answer would take this long.
    let file = bytes(8 * PART, 1);
    let waiting = delay * 64;
    let mut n = 0;
    in_time(waiting / 2, || {
        n += 1;
        assert_eq!(send(&mut docs, &file, &format!("a{n}")), Ok(End::Done));
    });
}

/// While the phone still makes up its mind about one part, the next one is on its way.
#[test]
fn sending_goes_on_while_a_part_is_compared() {
    // A part takes a quarter of a second, and ten times in a second somebody looks.
    let bench = Bench::with(|how| (how.hash, how.speed) = (Hash::Silent, Some(1_000_000)));
    let mut docs = bench.docs();
    let file = bytes(6 * PART, 1);
    let mut then = None;
    let end = send_until(&mut docs, &file, "a", |_| {
        if bench.phone.asked().iter().any(|what| what == "0x1f") {
            // Whoever had one line only would wait for the answer now, and nothing would move.
            let written = bench.phone.counts().written;
            if written > *then.get_or_insert(written) {
                bench.phone.change(|how| how.hash = Hash::Right);
            }
        }
        true
    });
    assert_eq!(end, Ok(End::Done));
    let counts = bench.phone.counts();
    assert_eq!(
        (counts.written, counts.hashed, counts.read),
        (6 * PART, 6 * PART, 0)
    );
}

/// A program that works on threads of its own, as the window does, gets small parts there too.
#[test]
fn small_parts_can_be_had_on_every_thread() {
    let bench = Bench::new();
    let file = bytes(3 * PART, 1);
    let small = Pace {
        part: PART,
        piece: PART as usize / 8,
        ..Pace::default()
    };
    // With large parts the hash of the first small one would not fit.
    for (pace, end) in [(Some(small), Ok(End::Done)), (None, Err(()))] {
        made_up::everywhere(pace, Some(HANGS));
        let its_own = std::thread::scope(|threads| {
            let work = threads.spawn(|| {
                let name = format!("{}", pace.is_some());
                bench.docs().put(
                    &mut Cursor::new(&file),
                    file.len() as u64,
                    &list(&file),
                    &name,
                    &mut |_| true,
                )
            });
            work.join().unwrap()
        });
        assert_eq!(its_own.map_err(drop), end);
    }
    made_up::everywhere(None, None);
}

/// Everything at once, again and again, by dice. However it goes: what has its name is whole, the trouble that is
/// told is one that was made, and in the end the file is there.
#[test]
fn whatever_happens_in_whatever_order_the_file_is_right_in_the_end() {
    for seed in 1..=30u64 {
        let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mut dice = move |sides: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % sides
        };
        let bench = Bench::new();
        let file = bytes(dice(9) * PART + dice(PART), seed);
        let all = file.len() as u64;
        let mut docs = bench.docs();
        docs.read_back_over_cable(dice(2) == 0);
        for round in 0.. {
            assert!(round < 40, "seed {seed} never ends");
            let calm = round > 8;
            let place = Some(dice(all * 2) + dice(3000));
            let what = if calm { 99 } else { dice(9) };
            bench.phone.change(|how| {
                *how = made_up::How::default();
                match what {
                    0 | 1 => how.unplug_after = place,
                    2 => how.full_after = place,
                    3 => how.wrong_writes = 1 + dice(3) as u32,
                    4 => how.wrong_reads = 1 + dice(3) as u32,
                    5 => how.lines = 1,
                    6 => how.hash = [Hash::Refused, Hash::Wrong, Hash::HangsUp][dice(3) as usize],
                    _ => {}
                }
            });
            let stop = if what == 7 { dice(all + 1) } else { u64::MAX };
            let mut cut = what == 8;
            let end = send_until(&mut docs, &file, "a", |done| {
                if cut && done > all / 3 {
                    cut = false;
                    bench.phone.cut();
                }
                done < stop
            });
            let named = bench.names().contains(&"a".to_owned());
            assert!(
                !named || bench.has("a") == file,
                "seed {seed}, round {round}: {what}"
            );
            match end {
                Ok(End::Done) => break,
                Ok(End::Stopped) => assert_eq!(what, 7, "seed {seed}, round {round}"),
                Err(Trouble::Unplugged) => assert!(what < 2, "seed {seed}, round {round}"),
                Err(Trouble::Full { .. }) => assert_eq!(what, 2, "seed {seed}, round {round}"),
                Err(Trouble::Damaged(_)) => assert!(matches!(what, 3 | 4), "seed {seed}"),
                Err(other) => panic!("seed {seed}, round {round}: {what} ended with {other:?}"),
            }
            if dice(3) == 0 {
                bench.phone.change(|how| how.plugged = true);
                docs = bench.docs();
            }
        }
        there(&bench, "a", &file);
    }
}

/// Nothing on the phone but what was sent is ever touched, whatever goes wrong meanwhile.
#[test]
fn files_of_the_app_stay_as_they_are() {
    let bench = Bench::new();
    std::fs::create_dir_all(bench.at("baremetal/saves")).unwrap();
    let own = [
        "baremetal/saves/one",
        "baremetal.env",
        "other.gpk",
        "other.gpk.coming",
    ];
    for name in own {
        bench.lay(name, name.as_bytes());
    }
    let mut docs = bench.docs();
    let file = bytes(3 * PART, 1);
    bench.phone.change(|how| how.wrong_writes = 2);
    assert_eq!(send(&mut docs, &file, "a"), Ok(End::Done));
    bench.phone.change(|how| how.unplug_after = Some(PART));
    assert_eq!(send(&mut docs, &file, "b"), Err(Trouble::Unplugged));
    for name in own {
        assert_eq!(bench.has(name), name.as_bytes());
    }
    let changes = bench.phone.changes();
    let ours = |line: &&String| !line.contains("other") && !line.contains("baremetal");
    assert!(changes.iter().all(|line| ours(&line)), "{changes:?}");
}
