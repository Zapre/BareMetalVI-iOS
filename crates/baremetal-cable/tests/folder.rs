//! The app's folder on a made-up phone: looking into it, reading, and the few things that may be changed.

mod common;

use std::time::Instant;

use baremetal_cable::made_up::Who;
use baremetal_cable::{Docs, Entry, Trouble};
use common::{Bench, HANGS, QUIET, bytes, in_time, is_other, waiting};

/// Whoever has the folder may do so on another thread than the one with the window.
#[test]
fn the_folder_may_be_used_on_any_thread() {
    fn sent<T: Send>() {}
    sent::<Docs>();
}

fn short(all: Vec<Entry>) -> Vec<(String, u64, bool)> {
    all.into_iter()
        .map(|e| (e.name, e.bytes, e.folder))
        .collect()
}

#[test]
fn a_folder_is_listed_with_every_kind_of_name() {
    let bench = Bench::new();
    let mut docs = bench.docs();
    assert_eq!(docs.list("").unwrap(), []);
    docs.make_folder("bootpack/deep/er").unwrap();
    for (name, count) in [
        ("a b+c.gpk", 5),
        ("B\u{fc}cher \u{65e5}\u{672c}.gpk", 0),
        ("z", 70_000),
    ] {
        bench.lay(name, &bytes(count, 1));
    }
    let expected = [
        ("B\u{fc}cher \u{65e5}\u{672c}.gpk", 0, false),
        ("a b+c.gpk", 5, false),
        ("bootpack", 0, true),
        ("z", 70_000, false),
    ];
    let expected = expected.map(|(name, count, folder)| (name.to_owned(), count, folder));
    assert_eq!(short(docs.list("").unwrap()), expected);
    assert_eq!(
        short(docs.list("bootpack").unwrap()),
        [("deep".to_owned(), 0, true)]
    );
    assert_eq!(docs.list("bootpack/deep/er").unwrap(), []);
    assert_eq!(docs.list("not there").unwrap(), []);

    let one = docs.stat("a b+c.gpk").unwrap().unwrap();
    assert_eq!(
        (one.name.as_str(), one.bytes, one.folder),
        ("a b+c.gpk", 5, false)
    );
    let written = std::fs::metadata(bench.at("a b+c.gpk"))
        .unwrap()
        .modified()
        .unwrap();
    let written = written
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    assert_eq!(u128::from(one.changed), written);
    assert!(docs.stat("bootpack/deep").unwrap().unwrap().folder);
    assert_eq!(docs.stat("not there").unwrap(), None);
    assert!(docs.list("../elsewhere").is_err() && docs.stat("/etc").is_err());
}

/// More files than questions are ever on their way at once.
#[test]
fn a_long_list_is_whole() {
    let bench = Bench::new();
    for n in 0..150u64 {
        bench.lay(&format!("file {n:03}"), &bytes(n, n));
    }
    let all = short(bench.docs().list("").unwrap());
    let expected = (0..150).map(|n| (format!("file {n:03}"), n, false));
    assert!(all.into_iter().eq(expected));
}

#[test]
fn any_piece_of_a_file_can_be_read() {
    let bench = Bench::new();
    let whole = bytes(18 << 20, 7);
    bench.lay("whole", &whole);
    let mut docs = bench.docs();
    for short_reads in [false, true] {
        bench.phone.change(|how| how.short_reads = short_reads);
        for (from, count) in [
            (0, 10),
            (3 << 20, 5 << 20),
            (whole.len() - 7, 100),
            (whole.len(), 9),
        ] {
            let mut into = vec![0; count];
            let got = docs.read("whole", from as u64, &mut into).unwrap();
            assert_eq!(got, count.min(whole.len() - from));
            assert!(
                into[..got] == whole[from..from + got],
                "{count} from {from}"
            );
        }
    }
    // Not more than 16 MiB in one call, so that none takes for ever.
    let mut into = vec![0; whole.len()];
    assert_eq!(docs.read("whole", 0, &mut into).unwrap(), 16 << 20);
    assert!(into[..16 << 20] == whole[..16 << 20]);
    assert_eq!(docs.read("whole", 0, &mut []).unwrap(), 0);
    assert!(is_other(
        docs.read("not there", 0, &mut into),
        "There is no not there"
    ));
}

#[test]
fn nothing_but_our_own_unfinished_files_goes_without_being_asked_for() {
    let bench = Bench::new();
    let mut docs = bench.docs();
    for name in [
        "levels.gpk",
        "levels.gpk.coming",
        "other.coming",
        "baremetal.env",
    ] {
        bench.lay(name, name.as_bytes());
    }
    std::fs::create_dir_all(bench.at("baremetal/saves")).unwrap();
    bench.lay("baremetal/saves/one.coming", b"mine");

    assert!(is_other(
        docs.remove("levels.gpk", false),
        "Nothing was changed"
    ));
    assert!(is_other(
        docs.rename("levels.gpk", "a", false),
        "Nothing was changed"
    ));
    // What the app keeps for itself: not even when somebody asks.
    for own in [
        "baremetal.env",
        "baremetal/saves/one.coming",
        "baremetal",
        "",
    ] {
        assert!(docs.remove(own, true).is_err(), "{own}");
        assert!(docs.rename(own, "a", true).is_err(), "{own}");
        assert!(docs.rename("other.coming", own, true).is_err(), "{own}");
        assert!(docs.make_folder(own).is_err(), "{own}");
    }
    // Our own takes the place of nothing.
    let taken = Trouble::Taken {
        name: "levels.gpk".to_owned(),
        bytes: 10,
    };
    assert_eq!(
        docs.rename("levels.gpk.coming", "levels.gpk", false),
        Err(taken)
    );
    assert_eq!(bench.phone.changes(), [""; 0]);
    assert_eq!(bench.has("levels.gpk"), b"levels.gpk");

    docs.rename("other.coming", "other", false).unwrap();
    docs.remove("levels.gpk.coming", false).unwrap();
    docs.remove("levels.gpk.coming", false).unwrap();
    assert_eq!(
        bench.names(),
        ["baremetal", "baremetal.env", "levels.gpk", "other"]
    );
    // Asked for, it goes.
    docs.rename("other", "levels.gpk", true).unwrap();
    assert_eq!(bench.has("levels.gpk"), b"other.coming");
    docs.remove("levels.gpk", true).unwrap();
    assert!(is_other(
        docs.rename("levels.gpk", "a", true),
        "There is no levels.gpk"
    ));
    assert_eq!(bench.names(), ["baremetal", "baremetal.env"]);
    assert_eq!(bench.has("baremetal/saves/one.coming"), b"mine");
}

#[test]
fn folders_are_made_where_nothing_is_in_their_way() {
    let bench = Bench::new();
    let mut docs = bench.docs();
    docs.make_folder("bootpack").unwrap();
    docs.make_folder("bootpack").unwrap();
    bench.lay("file", b"123");
    let taken = Trouble::Taken {
        name: "file".to_owned(),
        bytes: 3,
    };
    assert_eq!(docs.make_folder("file"), Err(taken));
    bench.lay("bootpack/inside", b"");
    assert!(is_other(docs.remove("bootpack", true), "not empty"));
    // A file never takes the place of a folder, and a folder never that of a file.
    assert!(docs.rename("file", "bootpack", true).is_err());
    docs.remove("bootpack/inside", true).unwrap();
    docs.remove("bootpack", true).unwrap();
    assert_eq!(bench.names(), ["file"]);
}

/// The lower of the two figures counts, and the phone is asked every time.
#[test]
fn the_room_is_asked_for_anew() {
    let bench = Bench::with(|how| how.free = 9_000_000_000);
    let mut docs = bench.docs();
    assert_eq!(docs.free(), Ok(9_000_000_000));
    bench
        .phone
        .change(|how| (how.free, how.free_by_files) = (8_000_000_000, 5_000_000_000));
    assert_eq!(docs.free(), Ok(8_000_000_000));
    bench.phone.change(|how| how.free_by_files = -1_000_000_000);
    assert_eq!(docs.free(), Ok(7_000_000_000));
    // The doorkeeper says nothing any more: then the file service alone has to do.
    bench.phone.change(|how| how.silent = Some(Who::Door));
    assert_eq!(waiting(4 * QUIET, || docs.free()), Ok(7_000_000_000));
    // It is not asked a second time: that would take as long again.
    assert_eq!(in_time(QUIET, || docs.free()), Ok(7_000_000_000));
}

/// A line that ended while nobody used it is opened again without a word; a phone that is gone is not there.
#[test]
fn a_line_that_ended_comes_back_by_itself() {
    let bench = Bench::new();
    bench.lay("a", b"123");
    let mut docs = bench.docs();
    for _ in 0..3 {
        bench.phone.cut();
        assert_eq!(docs.stat("a").unwrap().unwrap().bytes, 3);
    }
    bench.phone.change(|how| how.plugged = false);
    assert_eq!(docs.stat("a"), Err(Trouble::Unplugged));
    assert_eq!(docs.free(), Err(Trouble::Unplugged));
    bench.phone.change(|how| how.plugged = true);
    assert_eq!(docs.list("").unwrap().len(), 1);
    assert!(docs.free().is_ok());

    bench.phone.change(|how| how.locked = true);
    // The line that is open goes on, but there is no new one.
    assert!(docs.stat("a").is_ok());
    bench.phone.cut();
    assert_eq!(docs.stat("a"), Err(Trouble::Locked));
    bench.phone.change(|how| how.locked = false);
    assert!(docs.stat("a").is_ok());
}

#[test]
fn a_file_service_that_goes_silent_holds_nobody_up() {
    let bench = Bench::new();
    bench.lay("a", &bytes(1000, 1));
    let mut docs = bench.docs();
    bench.phone.change(|how| how.silent = Some(Who::Files));
    type Way<'a> = &'a dyn Fn(&mut Docs) -> Option<Trouble>;
    let ways: [Way; 6] = [
        &|docs| docs.free().err(),
        &|docs| docs.list("").err(),
        &|docs| docs.stat("a").err(),
        &|docs| docs.read("a", 0, &mut [0; 1000]).err(),
        &|docs| docs.remove("not there", true).err(),
        &|docs| docs.make_folder("b").err(),
    ];
    for (n, way) in ways.into_iter().enumerate() {
        let begun = Instant::now();
        let end = waiting(QUIET, || way(&mut docs)).unwrap();
        assert!(begun.elapsed() < HANGS, "{n}: {:?}", begun.elapsed());
        assert!(end.sentence().contains("does not answer"), "{n}: {end:?}");
    }
    bench.phone.change(|how| how.silent = None);
    assert!(docs.stat("a").unwrap().is_some());

    bench.phone.change(|how| how.too_long = Some(Who::Files));
    for (n, way) in ways.into_iter().enumerate() {
        let begun = Instant::now();
        let end = way(&mut docs).unwrap();
        assert!(end.sentence().contains("does not understand"), "{end:?}");
        assert!(begun.elapsed() < HANGS, "{n} was waited for");
    }
    bench.phone.change(|how| how.too_long = None);
    assert_eq!(docs.read("a", 0, &mut [0; 1000]), Ok(1000));
}

/// The cable goes at every single place of a conversation, one after the other: always the right word, never a wait.
#[test]
fn wherever_the_cable_goes_the_answer_is_the_same() {
    let bench = Bench::new();
    bench.lay("a", &bytes(1000, 1));
    let mut after = 0;
    let mut gone = 0;
    loop {
        let mut docs = bench.docs();
        bench.phone.change(|how| how.unplug_after = Some(after));
        let begun = Instant::now();
        let end = docs.read("a", 0, &mut [0; 1000]);
        assert!(begun.elapsed() < HANGS, "{after}: {:?}", begun.elapsed());
        let there = bench.phone.how().plugged;
        bench
            .phone
            .change(|how| (how.plugged, how.unplug_after) = (true, None));
        if there {
            assert_eq!(end, Ok(1000));
            break;
        }
        assert_eq!(end, Err(Trouble::Unplugged), "after {after}");
        gone += 1;
        after += 127;
    }
    assert!(gone > 9, "only {gone} places");
}
