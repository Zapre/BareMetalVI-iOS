//! The same way over the real cable code, to the made-up iPhone of the crate `baremetal-cable`: it speaks what a real
//! one speaks, with TLS and everything. What it holds lies in a folder, where the app then takes it.

use std::time::Duration;

use baremetal_cable::made_up::{self, How, Pace, Phone, Trust};

use super::phone::Try;
use super::{MIB, SMALL, put};
use crate::cable::{Cable, PhoneInfo, Real, Seen};
use crate::send::Question;
use crate::trouble::{Halt, Kind};
use crate::work::Control;
use crate::{files, lock};

/// So many bytes go in one message here, and so many messages before the first is answered.
const PIECE: usize = 64 << 10;
const AHEAD: usize = 8;

struct Joined {
    /// First, so that it is gone before its folder is.
    phone: Phone,
    cable: Real,
    whose: PhoneInfo,
    try_: Try,
}

impl Joined {
    fn new() -> Joined {
        // The work goes on in threads of its own. A phone on a busy computer may take its time.
        let pace = Pace {
            part: SMALL.part,
            piece: PIECE,
            ahead: AHEAD,
            ..Pace::default()
        };
        made_up::everywhere(Some(pace), Some(Duration::from_secs(60)));
        let try_ = Try::new();
        let phone = Phone::start(&try_.made_up.path("phone")).unwrap();
        let cable = Real::at(phone.address());
        let Seen::Ready(whose) = cable.look() else {
            panic!("a new one is ready");
        };
        Joined {
            phone,
            cable,
            whose,
            try_,
        }
    }

    fn send(&self) -> (Result<(), Halt>, u64) {
        self.send_with(&Control::default(), &|_| {})
    }

    fn send_with(
        &self,
        control: &Control,
        meanwhile: &(dyn Fn(&str) + Sync),
    ) -> (Result<(), Halt>, u64) {
        self.try_
            .send_over(&self.cable, &self.whose, control, meanwhile)
    }

    /// Everything arrived, and the speed was measured by what went over. Pieces that the iPhone had already when a
    /// line broke off, and whose answer never came, count as there, not as sent.
    fn all_of_it(&self, moved: u64, breaks: u64) {
        let all = self.try_.bytes();
        let unanswered = breaks * (PIECE * AHEAD) as u64;
        assert!(
            moved <= all && moved + unanswered >= all,
            "{moved} of {all}"
        );
        self.try_.app_takes_it();
    }
}

#[test]
fn a_set_goes_over_the_real_cable_and_nothing_twice() {
    let joined = Joined::new();
    let save = joined.try_.on_phone("baremetal/data/save.bin");
    put(&save, b"a save");
    assert_eq!(joined.send(), (Ok(()), joined.try_.bytes()));
    let written = joined.phone.counts().written;
    assert_eq!(joined.send(), (Ok(()), 0));
    joined.try_.app_takes_it();
    // Now the files lie where the app uses them, and its own notes say that they are right.
    assert_eq!(joined.send(), (Ok(()), 0));
    assert_eq!(joined.phone.counts().written, written);
    assert_eq!(std::fs::read(save).unwrap(), b"a save");
    assert_eq!(*lock(&joined.try_.asked), []);
    // Nothing had its name before it was whole, and the list came last.
    let changes = joined.phone.changes();
    assert_eq!(
        changes.last().unwrap(),
        "rename set.json.coming to set.json"
    );
    assert!(
        changes
            .iter()
            .filter_map(|c| c.strip_prefix("write "))
            .all(|name| name.ends_with(".coming")),
        "{changes:?}"
    );
}

#[test]
fn a_real_cable_that_is_pulled_out_goes_on_by_itself() {
    let joined = Joined::new();
    joined
        .phone
        .change(|how| how.unplug_after = Some(2 * MIB as u64));
    let plug = |_: &str| joined.phone.change(|how| how.plugged = true);
    let (end, moved) = joined.send_with(&Control::default(), &plug);
    assert_eq!(end, Ok(()));
    assert_eq!(*lock(&joined.try_.waited), ["iPhone disconnected"]);
    joined.all_of_it(moved, 1);
}

#[test]
fn a_pause_keeps_the_line_of_the_real_cable() {
    let joined = Joined::new();
    joined.phone.change(|how| how.speed = Some(4 << 20));
    let control = Control::default();
    let half = joined.try_.on_phone("levels.rpf.gpk.coming");
    let moved = std::thread::scope(|scope| {
        let sending = scope.spawn(|| joined.send_with(&control, &|_| {}));
        while files::size(&half).unwrap_or(0) < MIB as u64 && !sending.is_finished() {
            std::thread::sleep(Duration::from_millis(1));
        }
        control.pause(true);
        // What was on its way when somebody pressed Pause still arrives.
        std::thread::sleep(Duration::from_millis(1200));
        let (there, lines) = (files::size(&half), joined.phone.counts().lines);
        std::thread::sleep(Duration::from_millis(300));
        let later = files::size(&half);
        // Before anything is looked at: nobody else would let it go on.
        control.pause(false);
        assert!(there.is_some(), "it was paused in the middle");
        assert_eq!(later, there, "nothing moves while paused");
        let (end, moved) = sending.join().unwrap();
        assert_eq!(end, Ok(()));
        // The one that compares may have been in the middle of an answer; then it is opened anew. A whole new
        // connection would be two.
        let more = joined.phone.counts().lines - lines;
        assert!(more <= 1, "the line that sends goes on: {more} new ones");
        moved
    });
    joined.all_of_it(moved, 1);
}

#[test]
fn a_locked_iphone_and_one_that_does_not_trust_are_waited_for() {
    let joined = Joined::new();
    joined.phone.change(|how| how.locked = true);
    // First the code, then the tap on "Trust".
    let person = |title: &str| {
        joined.phone.change(|how| match title {
            "iPhone locked" => (how.locked, how.trust) = (false, Trust::Never),
            _ => how.trust = Trust::Yes,
        });
    };
    let (end, moved) = joined.send_with(&Control::default(), &person);
    assert_eq!(end, Ok(()));
    let waited = lock(&joined.try_.waited).clone();
    assert_eq!(waited, ["iPhone locked", "Trust this PC"]);
    joined.all_of_it(moved, 0);

    joined.phone.change(|how| how.apps.clear());
    let (end, _) = joined.send();
    let Err(Halt::Trouble(trouble)) = end else {
        panic!("{end:?}");
    };
    assert_eq!(trouble.kind, Kind::NoApp);
}

#[test]
fn bytes_that_arrive_wrong_over_the_real_cable_are_sent_again() {
    let joined = Joined::new();
    joined.phone.change(|how| how.wrong_writes = 1);
    let (end, _) = joined.send();
    assert_eq!(end, Ok(()));
    assert!(joined.phone.counts().written > joined.try_.bytes());
    joined.try_.app_takes_it();
}

#[test]
fn an_iphone_that_gets_full_on_the_way_says_so_and_goes_on_later() {
    let joined = Joined::new();
    joined
        .phone
        .change(|how| how.full_after = Some(2 * MIB as u64));
    let (end, _) = joined.send();
    let Err(Halt::Trouble(trouble)) = end else {
        panic!("{end:?}");
    };
    assert_eq!(
        (trouble.kind, trouble.text.as_str()),
        (Kind::PhoneFull, "The iPhone is full.")
    );
    assert!(!joined.try_.on_phone("set.json").exists());
    joined.phone.change(|how| how.full_after = None);
    assert_eq!(joined.send().0, Ok(()));
    // What was over stays over: only the part that was on its way comes again.
    let written = joined.phone.counts().written;
    let list = 64 << 10;
    let most = joined.try_.bytes() + list + SMALL.part + (PIECE * AHEAD) as u64;
    assert!(written <= most, "{written} of {most}");
    joined.try_.app_takes_it();
}

#[test]
fn another_file_on_the_iphone_is_only_replaced_after_a_question() {
    let mut joined = Joined::new();
    let there = joined.try_.on_phone("levels.rpf.gpk");
    put(&there, b"something of somebody");
    joined.try_.answer = false;
    assert_eq!(joined.send(), (Err(Halt::Stopped), 0));
    let question = Question::Replace(vec![("levels.rpf.gpk".to_owned(), 21)]);
    assert_eq!(*lock(&joined.try_.asked), [question]);
    assert_eq!(std::fs::read(&there).unwrap(), b"something of somebody");
    joined.try_.answer = true;
    assert_eq!(joined.send().0, Ok(()));
    joined.try_.app_takes_it();
}

/// Somebody still has the app from before beside the new one. The set belongs to the new one.
#[test]
fn the_new_app_is_asked_for_first() {
    let joined = Joined::new();
    let old = joined.phone.how().apps[0].id.clone();
    joined.phone.order("add-app org.baremetalvi.app").unwrap();
    let Seen::Ready(phone) = joined.cable.look() else {
        panic!("it is ready");
    };
    assert_eq!(
        (old.as_str(), phone.bundle.as_deref()),
        ("org.baremetalvi.ios", Some("org.baremetalvi.app"))
    );
}

/// Two iPhones of one family can have the same name and the same storage.
#[test]
fn another_iphone_of_the_same_name_gets_nothing() {
    let joined = Joined::new();
    joined
        .phone
        .change(|how| how.unplug_after = Some(2 * MIB as u64));
    let list = joined.try_.on_phone("set.json");
    let plug = |title: &str| {
        joined.phone.change(|how| {
            (how.plugged, how.other_serial) = (true, title == "iPhone disconnected");
        });
        assert!(!list.exists());
    };
    let (end, _) = joined.send_with(&Control::default(), &plug);
    assert_eq!(end, Ok(()));
    let waited = lock(&joined.try_.waited).clone();
    assert_eq!(waited, ["iPhone disconnected", "Another iPhone"]);
    joined.try_.app_takes_it();
}

/// No code and no guess: the words of the cable.
#[test]
fn a_line_that_always_breaks_off_is_said_in_plain_words() {
    let joined = Joined::new();
    let hang_up = |how: &mut How| how.hang_up_after = Some(3000);
    joined.phone.change(hang_up);
    let (end, _) = joined.send();
    let Err(Halt::Trouble(trouble)) = end else {
        panic!("{end:?}");
    };
    assert_eq!(trouble.kind, Kind::Other);
    assert!(trouble.text.starts_with("The connection to the iPhone"));
    assert!(trouble.way.contains("cable"), "{trouble}");
}
