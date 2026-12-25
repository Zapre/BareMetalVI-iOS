//! What is on the cable, by a made-up phone: every answer of `look`, and the same for whoever opens the folder.

mod common;

use std::net::TcpListener;
use std::time::{Duration, Instant};

use baremetal_cable::made_up::{APP, App, Trust, Who};
use baremetal_cable::{Docs, PhoneInfo, Seen, Service, Trouble, look, notes};
use common::{Bench, HANGS, QUIET, in_time, is_other, waiting};

/// What `look` says when it has the time it needs.
fn seen(bench: &Bench) -> Seen {
    look(&bench.phone.service(), &[APP])
}

/// The same with the time it has for everybody: it is there within two seconds.
fn quickly(service: &Service) -> Seen {
    waiting(None, || {
        in_time(Duration::from_secs(2), || look(service, &[APP]))
    })
}

fn ready(seen: Seen) -> PhoneInfo {
    match seen {
        Seen::Ready(info) => info,
        other => panic!("{other:?}"),
    }
}

/// An address where nobody listens.
fn nowhere() -> Service {
    let door = TcpListener::bind("127.0.0.1:0").unwrap();
    Service {
        address: door.local_addr().unwrap(),
    }
}

#[test]
fn a_phone_that_is_ready_says_what_it_is() {
    let bench = Bench::with(|how| {
        how.name = "B\u{fc}cher & Co \u{65e5}\u{672c}".to_owned();
        how.free = 12_345_678_901;
    });
    let info = ready(seen(&bench));
    assert_eq!(info.name, "B\u{fc}cher & Co \u{65e5}\u{672c}");
    assert_eq!(info.ios, "26.2");
    assert_eq!((info.total, info.free), (256_000_000_000, 12_345_678_901));
    assert_eq!(info.app_build.as_deref(), Some("202612231200"));
    assert_eq!(info.bundle.as_deref(), Some(APP));
    // The name and the id are for the screen, not for a log.
    let said = format!("{info:?}");
    assert!(
        !said.contains("Co") && !said.contains("baremetalvi"),
        "{said}"
    );
    assert!(bench.open().is_ok());
}

#[test]
fn without_apples_service_it_says_so() {
    assert_eq!(quickly(&nowhere()), Seen::NoService);
    assert_eq!(
        Docs::open(&nowhere(), &[APP]).err(),
        Some(Trouble::NoService)
    );
}

#[test]
fn only_a_phone_on_the_cable_counts() {
    let bench = Bench::with(|how| how.plugged = false);
    assert_eq!(seen(&bench), Seen::NoPhone);
    assert_eq!(bench.open().err(), Some(Trouble::Unplugged));
    bench.phone.change(|how| how.over_network = true);
    assert_eq!(seen(&bench), Seen::NoPhone);
    assert_eq!(bench.open().err(), Some(Trouble::Unplugged));
    // On the cable and in the network at once: the cable is taken, and once it is out nothing goes on without it.
    bench.phone.change(|how| how.plugged = true);
    ready(seen(&bench));
    let mut docs = bench.docs();
    assert!(docs.list("").is_ok());
    bench.phone.change(|how| how.plugged = false);
    assert_eq!(docs.list("").err(), Some(Trouble::Unplugged));
}

/// Whether a locked phone starts anything for us nobody has seen yet. Either way the person hears that it is locked
/// before anything begins; and if it lets us in, a copy that is asked for all the same begins.
#[test]
fn a_locked_phone_is_locked() {
    for lets_in in [false, true] {
        let bench = Bench::with(|how| (how.locked, how.locked_lets_in) = (true, lets_in));
        assert_eq!(seen(&bench), Seen::Locked);
        let expected = (!lets_in).then_some(Trouble::Locked);
        assert_eq!(bench.open().err(), expected);
        bench.phone.change(|how| how.locked = false);
        ready(seen(&bench));
        assert!(bench.open().is_ok());
    }
}

#[test]
fn a_phone_that_does_not_trust_this_computer_says_so() {
    for trust in [Trust::Never, Trust::TakenBack, Trust::HangsUp] {
        let bench = Bench::with(|how| how.trust = trust);
        assert_eq!(seen(&bench), Seen::NotTrusted, "{trust:?}");
        assert_eq!(bench.open().err(), Some(Trouble::NotTrusted), "{trust:?}");
        // Locked beside it: trust comes first, there is no other way to ask.
        bench.phone.change(|how| how.locked = true);
        assert_eq!(seen(&bench), Seen::NotTrusted, "{trust:?}");
    }
}

/// Somebody else at the other end of the cable, or of the service: nothing is said to it.
#[test]
fn only_the_very_certificate_of_the_pairing_is_taken() {
    for trust in [Trust::Stranger, Trust::OtherCertificate] {
        let bench = Bench::with(|how| how.trust = trust);
        assert_eq!(seen(&bench), Seen::NotTrusted, "{trust:?}");
        assert_eq!(bench.open().err(), Some(Trouble::NotTrusted), "{trust:?}");
        assert_eq!(bench.phone.counts().lines, 0);
    }
    let said = notes().join("\n");
    assert!(
        said.contains("with another key") && said.contains("with the same key"),
        "{said}"
    );
}

#[test]
fn older_certificates_and_older_tls_work_too() {
    for (old_certificates, old_tls) in [(true, false), (false, true), (true, true)] {
        let bench = Bench::with(|how| {
            (how.old_certificates, how.old_tls) = (old_certificates, old_tls);
        });
        ready(seen(&bench));
        assert!(bench.open().is_ok());
    }
}

#[test]
fn a_phone_without_the_app_says_so() {
    let bench = Bench::with(|how| {
        how.apps = vec![App {
            id: "com.example.mail".to_owned(),
            name: "Mail".to_owned(),
            build: "1".to_owned(),
        }];
    });
    let Seen::NoApp(info) = seen(&bench) else {
        panic!("it has the app");
    };
    assert_eq!((info.app_build, info.bundle), (None, None));
    assert_eq!(info.name, "Made-up iPhone");
    assert_eq!(bench.open().err(), Some(Trouble::NoApp));
    bench.phone.change(|how| how.apps.clear());
    assert!(matches!(seen(&bench), Seen::NoApp(_)));
}

/// A signing service gave the app another id. It is found by its name, and the folder opens with the id we know.
#[test]
fn an_app_under_another_id_is_found_by_its_name() {
    let bench = Bench::with(|how| {
        let mut other = how.apps[0].clone();
        (other.id, other.name) = ("com.example.mail".to_owned(), "Mail".to_owned());
        how.apps[0].id = "com.signer.a1b2c3".to_owned();
        how.apps.insert(0, other);
    });
    let info = ready(seen(&bench));
    assert_eq!(info.bundle.as_deref(), Some("com.signer.a1b2c3"));
    assert!(bench.open().unwrap().list("").unwrap().is_empty());
    let known = Docs::open(&bench.phone.service(), &["com.signer.a1b2c3"]);
    assert!(known.is_ok());
    // The one that has our id goes before one that only has the name.
    bench.phone.change(|how| {
        let mut ours = how.apps[1].clone();
        (ours.id, ours.build) = (APP.to_owned(), "9".to_owned());
        how.apps.push(ours);
    });
    let info = ready(seen(&bench));
    assert_eq!(
        (info.bundle.as_deref(), info.app_build.as_deref()),
        (Some(APP), Some("9"))
    );
}

/// Both of our apps are on the phone: the set belongs to the new one, wherever it stands in the phone's list.
#[test]
fn the_new_app_goes_before_the_old_one() {
    const NEW: &str = "org.baremetalvi.app";
    let bench = Bench::with(|_| {});
    let seen = |bench: &Bench| ready(look(&bench.phone.service(), &[NEW, APP]));
    assert_eq!(seen(&bench).bundle.as_deref(), Some(APP));
    bench.phone.order(&format!("add-app {NEW}")).unwrap();
    assert_eq!(seen(&bench).bundle.as_deref(), Some(NEW));
    bench.phone.change(|how| how.apps.reverse());
    assert_eq!(seen(&bench).bundle.as_deref(), Some(NEW));
    // Signed by a service that puts something behind the id.
    bench.phone.change(|how| how.apps[0].id += ".X1Y2");
    let known = seen(&bench).bundle;
    assert_eq!(known.as_deref(), Some("org.baremetalvi.app.X1Y2"));
    assert!(Docs::open(&bench.phone.service(), &[NEW, APP]).is_ok());
}

/// Two phones of one family have the same name and the same storage.
#[test]
fn two_phones_that_say_the_same_of_themselves_are_told_apart() {
    let bench = Bench::with(|_| {});
    let first = ready(seen(&bench));
    bench.phone.change(|how| how.plugged = false);
    bench.phone.change(|how| how.plugged = true);
    assert_eq!(ready(seen(&bench)).mark, first.mark);
    assert_eq!(bench.open().unwrap().mark(), first.mark);
    bench.phone.order("other-phone").unwrap();
    let second = ready(seen(&bench));
    assert_eq!((&second.name, second.total), (&first.name, first.total));
    assert_ne!(second.mark, first.mark);
    assert_eq!(bench.open().unwrap().mark(), second.mark);
    // Nothing of the number itself is in it.
    assert!(!first.mark.contains("MADEUP") && !format!("{first:?}").contains(&first.mark));
}

#[test]
fn of_two_phones_the_one_that_is_ready_is_taken() {
    let bench = Bench::with(|how| how.another = true);
    ready(seen(&bench));
    assert!(bench.open().is_ok());
    bench.phone.change(|how| how.locked = true);
    assert_eq!(seen(&bench), Seen::Locked);
    bench.phone.change(|how| how.plugged = false);
    assert_eq!(seen(&bench), Seen::NotTrusted);
}

/// Whoever says nothing, nobody hangs: `look` has its two seconds, `open` its ten (here less).
#[test]
fn a_service_that_never_answers_holds_nobody_up() {
    for who in [Who::Computer, Who::Door, Who::Apps, Who::House] {
        let bench = Bench::with(|how| how.silent = Some(who));
        match who {
            Who::Computer => assert_eq!(quickly(&bench.phone.service()), Seen::NoService),
            // `look` asks nothing there.
            Who::House => assert!(matches!(seen(&bench), Seen::Ready(_))),
            _ => assert_eq!(quickly(&bench.phone.service()), Seen::NoPhone, "{who:?}"),
        }
        // A busy computer can stand still for as long as a phone may be silent, and then somebody else is to blame.
        let told = (0..6).any(|_| {
            let begun = Instant::now();
            let end = waiting(QUIET, || bench.open());
            assert!(begun.elapsed() < HANGS, "{who:?}: {:?}", begun.elapsed());
            match who {
                Who::Computer => end.err() == Some(Trouble::NoService),
                _ => is_other(end, "does not answer"),
            }
        });
        assert!(told, "{who:?}");
    }
}

/// The same without the hurry of the tests.
#[test]
fn ten_seconds_are_the_most_for_whoever_waits() {
    let bench = Bench::with(|how| how.silent = Some(Who::House));
    let open = || {
        let begun = Instant::now();
        assert!(is_other(bench.open(), "does not answer"));
        assert!(
            begun.elapsed() > Duration::from_secs(7),
            "it gave up too soon"
        );
    };
    waiting(None, || in_time(Duration::from_secs(10), open));
}

#[test]
fn an_answer_that_is_too_long_is_none() {
    for who in [Who::Computer, Who::Door, Who::Apps, Who::House] {
        let bench = Bench::with(|how| how.too_long = Some(who));
        let begun = Instant::now();
        let seen = seen(&bench);
        match who {
            Who::Computer => assert_eq!(seen, Seen::NoService),
            Who::House => assert!(matches!(seen, Seen::Ready(_))),
            _ => assert_eq!(seen, Seen::NoPhone, "{who:?}"),
        }
        assert!(is_other(bench.open(), "does not understand"), "{who:?}");
        assert!(begun.elapsed() < HANGS, "{who:?} was waited for");
    }
}

/// Everything above has written its notes. Nothing in them tells whose phone it was.
#[test]
fn notes_name_nobody() {
    let bench = Bench::with(|how| how.apps[0].id = "com.signer.a1b2c3".to_owned());
    ready(seen(&bench));
    bench.phone.change(|how| how.apps.clear());
    let _ = (seen(&bench), bench.open());
    let said = notes().join("\n").to_lowercase();
    assert!(said.contains("the app has another id") && said.contains("not on this phone"));
    for private in [
        "made-up iphone",
        "madeup",
        "a1b2c3",
        "org.baremetalvi",
        "00000000-1111",
    ] {
        assert!(!said.contains(private), "{private} in\n{said}");
    }
}
