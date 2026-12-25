//! The way over the cable, into a folder that plays the iPhone.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use super::{MIB, MadeUp, SMALL, noise, pack, put};
use crate::cable::{Cable, PhoneInfo, Seen, stand_in::Folder};
use crate::make::List;
use crate::notes::Notes;
use crate::pieces::{self, Entry};
use crate::send::{Question, Send};
use crate::trouble::{Halt, Kind, Trouble};
use crate::work::{Control, Step};
use crate::{files, lock};

const MADE: &str = "2026-12-23T16:05+01:00";

pub(super) struct Try {
    pub made_up: MadeUp,
    phone: Folder,
    pub entries: Vec<Entry>,
    /// What the person was asked, and what they answer.
    pub asked: Mutex<Vec<Question>>,
    pub answer: bool,
    /// The titles of what was in the way.
    pub waited: Mutex<Vec<String>>,
    /// Called when something is in the way.
    meanwhile: Option<fn(&Folder)>,
}

impl Try {
    pub fn new() -> Try {
        let made_up = MadeUp::new();
        let documents = made_up.path("phone");
        std::fs::create_dir_all(&documents).unwrap();
        let phone = Folder::new(&documents);
        phone.set(|how| how.part = SMALL.part);
        Try {
            entries: made_up.collect().entries,
            phone,
            made_up,
            asked: Mutex::default(),
            answer: true,
            waited: Mutex::default(),
            meanwhile: None,
        }
    }

    pub fn on_phone(&self, name: &str) -> PathBuf {
        self.made_up.path("phone").join(name)
    }

    pub fn bytes(&self) -> u64 {
        self.entries.iter().map(|e| e.bytes).sum()
    }

    /// Sends, and gives the bytes that went over.
    fn send(&self) -> (Result<(), Halt>, u64) {
        self.send_with(&Control::default())
    }

    fn send_with(&self, control: &Control) -> (Result<(), Halt>, u64) {
        let Seen::Ready(whose) = Folder::new(&self.made_up.path("phone")).look() else {
            panic!("a new one is ready");
        };
        let meanwhile = |_: &str| {
            if let Some(meanwhile) = self.meanwhile {
                meanwhile(&self.phone);
            }
        };
        self.send_over(&self.phone, &whose, control, &meanwhile)
    }

    /// Over any cable. `meanwhile` hears the title of what is in the way.
    pub fn send_over(
        &self,
        cable: &dyn Cable,
        whose: &PhoneInfo,
        control: &Control,
        meanwhile: &(dyn Fn(&str) + Sync),
    ) -> (Result<(), Halt>, u64) {
        control.begin(&[(Step::Copy, self.bytes())]);
        let notes = |name: &str| Notes::open(&self.made_up.path("own").join(name)).unwrap();
        let (memory, sent) = (notes("sources.log"), notes("sent.log"));
        let ask = |question| {
            lock(&self.asked).push(question);
            Ok(self.answer)
        };
        let waits = |trouble: Option<&Trouble>| {
            if let Some(trouble) = trouble {
                lock(&self.waited).push(trouble.title.clone());
                meanwhile(&trouble.title);
            }
        };
        let send = Send {
            cable,
            entries: &self.entries,
            list: List::New(MADE),
            sizes: SMALL,
            control,
            memory: &memory,
            sent: &sent,
            whose,
            ask: &ask,
            waits: &waits,
            pause: Duration::from_millis(5),
        };
        (send.send(), control.moved_so_far())
    }

    /// Lets the app take what lies there.
    pub fn app_takes_it(&self) {
        let places = baremetal_setup::Places::new(self.made_up.path("phone"));
        let found = baremetal_setup::dropped(&places).expect("the app finds the set");
        assert!(found.complete());
        let end = baremetal_setup::take(&places, &found, &mut |_| true).unwrap();
        assert_eq!(end, baremetal_setup::End::Done);
        assert!(baremetal_setup::dropped(&places).is_none());
        for entry in &self.entries {
            assert_eq!(files::size(&self.on_phone(&entry.key())), Some(entry.bytes));
        }
    }
}

#[test]
fn a_set_goes_over_and_the_app_takes_it() {
    let mut try_ = Try::new();
    put(&try_.on_phone("baremetal/data/save.bin"), b"a save");
    let (end, moved) = try_.send();
    assert_eq!((end, moved), (Ok(()), try_.bytes()));
    assert_eq!(*lock(&try_.asked), []);
    let list = std::fs::read_to_string(try_.on_phone("set.json")).unwrap();
    // The same list as in a set that lies on a drive.
    let home = try_.made_up.home();
    super::make(&try_.entries, &home);
    assert_eq!(list, super::listed(&home));
    // Once more, before the app has seen it: nothing to do.
    assert_eq!(try_.send(), (Ok(()), 0));
    try_.app_takes_it();
    // And after it: the files are at their places now, and the app says that they are right.
    assert_eq!(try_.send(), (Ok(()), 0));
    assert!(!try_.on_phone("set.json").exists());

    // One pack is new: only that one goes over, and nothing has to be asked for it.
    let packs = try_.made_up.path("packs");
    put(
        &packs.join("levels.rpf.gpk"),
        &pack(777, 3 * MIB + 9, 1 << 18),
    );
    put(&packs.join("levels.rpf.gpk.done"), b"{}");
    try_.entries = try_.made_up.collect().entries;
    let (end, moved) = try_.send();
    assert_eq!((end, moved), (Ok(()), 3 * MIB as u64 + 9 + 2));
    assert_eq!(*lock(&try_.asked), []);
    let places = baremetal_setup::Places::new(try_.made_up.path("phone"));
    let found = baremetal_setup::dropped(&places).unwrap();
    assert!(found.complete() && found.replaces(&places));
    assert_eq!(
        std::fs::read(try_.on_phone("baremetal/data/save.bin")).unwrap(),
        b"a save"
    );
}

#[test]
fn a_cable_that_is_pulled_out_costs_nothing_but_time() {
    let mut try_ = Try::new();
    try_.phone
        .set(|how| how.pulled_after = Some(2 * MIB as u64));
    try_.meanwhile = Some(|phone| phone.set(|how| how.state = "ready".into()));
    let (end, moved) = try_.send();
    assert_eq!(end, Ok(()));
    // The bar never goes back, and at most one part is on the way twice.
    assert_eq!(moved, try_.bytes());
    assert!(lock(&try_.waited).contains(&"iPhone disconnected".to_owned()));
    assert_eq!(*lock(&try_.asked), []);
    try_.app_takes_it();
}

#[test]
fn a_pause_holds_the_cable_and_the_same_file_goes_on() {
    let try_ = Try::new();
    try_.phone.set(|how| how.speed = 4 << 20);
    let control = Control::default();
    let half = try_.on_phone("levels.rpf.gpk.coming");
    std::thread::scope(|scope| {
        let sending = scope.spawn(|| try_.send_with(&control));
        while files::size(&half).unwrap_or(0) < MIB as u64 && !sending.is_finished() {
            std::thread::sleep(Duration::from_millis(1));
        }
        control.pause(true);
        // The piece that is on its way still arrives.
        std::thread::sleep(Duration::from_secs(1));
        let there = files::size(&half);
        std::thread::sleep(Duration::from_millis(300));
        let later = files::size(&half);
        let paused = control.progress().is_some_and(|p| p.paused);
        // Before anything is looked at: nobody else would let it go on.
        control.pause(false);
        assert_eq!(later, there, "nothing moves while it is paused");
        assert!(there.is_some() && paused);
        assert_eq!(sending.join().unwrap(), (Ok(()), try_.bytes()));
    });
    try_.app_takes_it();
}

#[test]
fn a_locked_phone_is_waited_for() {
    let mut try_ = Try::new();
    try_.phone.set(|how| how.state = "locked".into());
    try_.meanwhile = Some(|phone| phone.set(|how| how.state = "ready".into()));
    assert_eq!(try_.send().0, Ok(()));
    assert_eq!(*lock(&try_.waited), ["iPhone locked"]);
    // Without the app there is nothing to wait for.
    try_.phone.set(|how| how.state = "no-app".into());
    let (end, _) = try_.send();
    assert!(
        matches!(&end, Err(Halt::Trouble(t)) if t.kind == Kind::NoApp),
        "{end:?}"
    );
}

#[test]
fn a_program_that_was_ended_goes_on_with_the_half_file() {
    let try_ = Try::new();
    let first = {
        let control = Control::default();
        let half = try_.on_phone("levels.rpf.gpk.coming");
        std::thread::scope(|scope| {
            let sending = scope.spawn(|| try_.send_with(&control));
            // The largest file is on its way: stop in the middle of it.
            try_.phone.set(|how| how.speed = 20 << 20);
            while files::size(&half).unwrap_or(0) < 2 * MIB as u64 && !sending.is_finished() {
                std::thread::sleep(Duration::from_millis(1));
            }
            control.stop();
            sending.join().unwrap()
        })
    };
    assert_eq!(first.0, Err(Halt::Stopped));
    try_.phone.set(|how| how.speed = 0);
    let (end, moved) = try_.send();
    assert_eq!(end, Ok(()));
    assert!(
        first.1 + moved <= try_.bytes() + MIB as u64,
        "{} and {moved} of {}",
        first.1,
        try_.bytes()
    );
    assert_eq!(*lock(&try_.asked), []);
    try_.app_takes_it();
}

#[test]
fn a_file_in_the_way_is_only_replaced_after_a_question() {
    let mut try_ = Try::new();
    let there = try_.on_phone("levels.rpf.gpk");
    put(&there, b"something of somebody");
    put(&try_.on_phone("set.json"), b"{}");
    try_.answer = false;
    let (end, moved) = try_.send();
    assert_eq!((end, moved), (Err(Halt::Stopped), 0));
    let question = Question::Replace(vec![
        ("levels.rpf.gpk".to_owned(), 21),
        ("set.json".to_owned(), 2),
    ]);
    assert_eq!(*lock(&try_.asked), std::slice::from_ref(&question));
    assert_eq!(std::fs::read(&there).unwrap(), b"something of somebody");
    try_.answer = true;
    assert_eq!(try_.send().0, Ok(()));
    assert_eq!(*lock(&try_.asked), [question.clone(), question]);
    try_.app_takes_it();
}

/// The same name and size, and nobody knows what is in it: read back once.
#[test]
fn a_file_that_is_there_already_is_compared_and_not_sent() {
    let mut try_ = Try::new();
    let levels = std::fs::read(try_.made_up.path("packs/levels.rpf.gpk")).unwrap();
    put(&try_.on_phone("levels.rpf.gpk"), &levels);
    assert_eq!(try_.send().0, Ok(()));
    assert_eq!(*lock(&try_.asked), []);
    try_.app_takes_it();

    let mut other = Try::new();
    let mut wrong = levels.clone();
    wrong[MIB + 5] ^= 1;
    put(&other.on_phone("levels.rpf.gpk"), &wrong);
    other.answer = false;
    assert_eq!(other.send().0, Err(Halt::Stopped));
    let asked = Question::Replace(vec![("levels.rpf.gpk".to_owned(), levels.len() as u64)]);
    assert_eq!(*lock(&other.asked), [asked]);
    assert!(std::fs::read(other.on_phone("levels.rpf.gpk")).unwrap() == wrong);
    try_ = other;
    try_.answer = true;
    assert_eq!(try_.send().0, Ok(()));
    try_.app_takes_it();
}

#[test]
fn a_phone_without_the_room_keeps_everything_it_has() {
    let try_ = Try::new();
    let have = 4_000_000_000 + try_.bytes() - 1;
    try_.phone.set(|how| how.room = have);
    let (end, moved) = try_.send();
    let Err(Halt::Trouble(trouble)) = end else {
        panic!("{end:?}");
    };
    assert_eq!((trouble.kind, moved), (Kind::PhoneFull, 0));
    assert_eq!(std::fs::read_dir(try_.on_phone("")).unwrap().count(), 0);
}

#[test]
fn older_game_files_make_room_only_after_a_question_and_only_as_many_as_needed() {
    let mut try_ = Try::new();
    // The app uses files of another set, as large as ours together.
    let older = ["levels.rpf.gpk", "pack/story000/story000.rpf.gpk"];
    for (i, name) in older.iter().enumerate() {
        put(
            &try_.on_phone("bootpack").join(name),
            &noise(i as u64, 3 * MIB),
        );
    }
    let room = 4_000_000_000 + try_.bytes() + 5 * MIB as u64;
    try_.phone.set(|how| how.room = room);
    try_.answer = false;
    assert_eq!(try_.send().0, Err(Halt::Stopped));
    let names: Vec<(String, u64)> = older
        .iter()
        .map(|n| (format!("bootpack/{n}"), 3 * MIB as u64))
        .collect();
    assert_eq!(*lock(&try_.asked), [Question::Older(names)]);
    assert!(try_.on_phone("bootpack/levels.rpf.gpk").exists());
    try_.answer = true;
    assert_eq!(try_.send().0, Ok(()));
    // One was enough.
    let left = older
        .iter()
        .filter(|n| try_.on_phone("bootpack").join(n).exists());
    assert_eq!(left.count(), 1);
}

#[test]
fn a_byte_that_arrives_wrong_is_sent_again_and_one_that_stays_wrong_is_said() {
    let try_ = Try::new();
    try_.phone
        .set(|how| how.wrong = Some(("levels.rpf.gpk".into(), 1)));
    assert_eq!(try_.send().0, Ok(()));
    try_.app_takes_it();
    let try_ = Try::new();
    try_.phone
        .set(|how| how.wrong = Some(("levels.rpf.gpk".into(), 99)));
    let (end, _) = try_.send();
    assert!(
        matches!(&end, Err(Halt::Trouble(t)) if t.kind == Kind::PhoneDamaged),
        "{end:?}"
    );
}

#[test]
fn a_finished_set_goes_over_as_it_is_unless_it_is_damaged() {
    let mut try_ = Try::new();
    let home = try_.made_up.home();
    super::make(&try_.entries, &home);
    let (entries, text) = pieces::from_set(&home).unwrap();
    try_.entries = entries;
    assert_eq!(try_.send().0, Ok(()));
    assert_eq!(
        std::fs::read_to_string(try_.on_phone("set.json")).unwrap(),
        text
    );
    assert_eq!(text, super::listed(&home));

    let mut other = Try::new();
    other.entries = try_.entries.clone();
    let levels = home.join("levels.rpf.gpk");
    let mut bytes = std::fs::read(&levels).unwrap();
    bytes[3 * MIB] ^= 1;
    std::fs::write(&levels, &bytes).unwrap();
    other.entries = pieces::from_set(&home).unwrap().0;
    let (end, _) = other.send();
    assert!(
        matches!(&end, Err(Halt::Trouble(t)) if t.title == "File damaged"),
        "{end:?}"
    );
    assert!(!other.on_phone("set.json").exists());
}

/// Only those this program began itself, and not before every question is answered.
#[test]
fn halves_of_files_that_are_in_no_set_any_more_are_removed() {
    let mut try_ = Try::new();
    let sent = Notes::open(&try_.made_up.path("own/sent.log")).unwrap();
    sent.put_begun("older.rpf.gpk").unwrap();
    drop(sent);
    let (ours, foreign) = (
        try_.on_phone("older.rpf.gpk.coming"),
        try_.on_phone("somebody.zip.coming"),
    );
    put(&ours, b"half");
    put(&foreign, b"half of something else");
    put(&try_.on_phone("levels.rpf.gpk"), b"in the way");
    try_.answer = false;
    assert_eq!(try_.send().0, Err(Halt::Stopped));
    assert!(ours.exists() && foreign.exists());
    try_.answer = true;
    assert_eq!(try_.send().0, Ok(()));
    assert!(!ours.exists() && foreign.exists());
}

/// Gives the name of a file that has arrived whole, and removes it.
fn one_goes_away(on_phone: &std::path::Path) -> Option<String> {
    let all = std::fs::read_dir(on_phone).ok()?.flatten();
    let mut names = all.map(|e| e.file_name().to_string_lossy().into_owned());
    let name = names.find(|n| !n.ends_with(".coming") && n != "set.json")?;
    std::fs::remove_file(on_phone.join(&name)).ok()?;
    Some(name)
}

#[test]
fn what_goes_away_while_the_cable_is_out_is_sent_again() {
    let try_ = Try::new();
    let most = try_.bytes() - MIB as u64;
    try_.phone.set(|how| how.pulled_after = Some(most));
    let Seen::Ready(whose) = try_.phone.look() else {
        panic!("a new one is ready");
    };
    let gone = Mutex::new(Vec::new());
    let meanwhile = |title: &str| {
        assert_eq!(title, "iPhone disconnected");
        for _ in 0..3 {
            lock(&gone).extend(one_goes_away(&try_.on_phone("")));
        }
        try_.phone.set(|how| how.state = "ready".to_owned());
    };
    let control = Control::default();
    let (end, _) = try_.send_over(&try_.phone, &whose, &control, &meanwhile);
    assert_eq!(end, Ok(()));
    assert_eq!(lock(&gone).len(), 3);
    try_.app_takes_it();
}

/// The list of an earlier copy does not stay beside files that are missing: the app would believe it.
#[test]
fn a_list_goes_before_a_missing_file_comes_again() {
    let try_ = Try::new();
    assert_eq!(try_.send().0, Ok(()));
    let list = try_.on_phone("set.json");
    std::fs::remove_file(try_.on_phone("levels.rpf.gpk")).unwrap();
    try_.phone.set(|how| how.pulled_after = Some(MIB as u64));
    let Seen::Ready(whose) = try_.phone.look() else {
        panic!("it is ready");
    };
    let meanwhile = |_: &str| {
        assert!(!list.exists());
        try_.phone.set(|how| how.state = "ready".to_owned());
    };
    let control = Control::default();
    let (end, _) = try_.send_over(&try_.phone, &whose, &control, &meanwhile);
    assert_eq!(end, Ok(()));
    assert_eq!(*lock(&try_.waited), ["iPhone disconnected"]);
    assert_eq!(*lock(&try_.asked), []);
    try_.app_takes_it();
}

/// The connection never breaks off, and still a file is not there any more at the end.
#[test]
fn what_goes_away_unseen_is_missed_before_the_list_is_sent() {
    let try_ = Try::new();
    let Seen::Ready(whose) = try_.phone.look() else {
        panic!("a new one is ready");
    };
    try_.phone.set(|how| how.speed = 20 << 20);
    let control = Control::default();
    let (end, gone) = std::thread::scope(|scope| {
        let send = || {
            try_.send_over(&try_.phone, &whose, &control, &|title| panic!("{title}"))
                .0
        };
        let sending = scope.spawn(send);
        let mut gone = None;
        while gone.is_none() && !sending.is_finished() {
            gone = one_goes_away(&try_.on_phone(""));
            std::thread::sleep(Duration::from_millis(1));
        }
        (sending.join().unwrap(), gone)
    });
    assert!(end == Ok(()) && gone.is_some(), "{end:?} {gone:?}");
    try_.app_takes_it();
}

/// Half of a set on one iPhone and half on another one is of no use to either.
#[test]
fn another_iphone_gets_nothing_of_a_copy_that_began_with_the_first() {
    let mut try_ = Try::new();
    try_.phone
        .set(|how| how.pulled_after = Some(2 * MIB as u64));
    // First nobody is there, then another one is plugged in, then the first one again.
    try_.meanwhile = Some(|phone| {
        phone.set(|how| {
            how.other = how.state == "no-phone";
            how.state = "ready".to_owned();
        });
    });
    assert_eq!(try_.send().0, Ok(()));
    let waited = lock(&try_.waited).clone();
    assert_eq!(waited, ["iPhone disconnected", "Another iPhone"]);
    try_.app_takes_it();
}
