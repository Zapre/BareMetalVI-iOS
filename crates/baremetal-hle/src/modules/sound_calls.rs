//! Sound goes on after iOS took the device away (`BAREMETAL_SOUND_CALLS`): a phone call, an alarm, Siri, another
//! app's sound, an output that comes or goes, the media services starting again, the app put aside.
//!
//! iOS stops the device's queue then and nothing starts it by itself. The title's sound was asked for by the
//! device alone, so its clock stood as well, and whatever in the title waits for its sound stood with it.
//!
//! [`Keeper`] looks at the device's callbacks and is told what iOS says ([`told`]). While there are none it has the
//! title's sound asked for by the clock and thrown away, and it has the device opened again: at once when the
//! interruption is over or the app comes to the front, and every few seconds otherwise, because iOS does not promise
//! to say that an interruption is over. Only what is seen counts: a device that calls back is there, whatever was
//! said, and is left alone.
//
// Ported from nothing: Apple's documentation of AVAudioSession's notifications.

// Outside the phone and the Mac only the tests use what follows.
#![cfg_attr(not(target_vendor = "apple"), allow(dead_code))]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};

/// What iOS told the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Told {
    /// Another sound took the device: a call, an alarm, Siri, another app.
    Interrupted,
    /// That is over.
    Ended,
    /// The output changed: headphones, a controller's or a television's sound came or went.
    Route,
    /// The app is in front (again).
    Front,
    /// It is in the background, where iOS lets it open no device.
    Aside,
    /// The media services ended; nothing opens until they are [`Told::Reset`].
    Lost,
    /// They started again: every queue made before is dead.
    Reset,
    /// The app itself paused its devices, under a menu of its own or in a call: that they do not call back is wanted,
    /// and the title's sound stands with them.
    Rests,
    /// It started them again.
    GoesOn,
}

impl Told {
    /// What `AVAudioSessionInterruptionNotification` says with its type and its reason.
    pub fn of_interruption(kind: Option<usize>, reason: Option<usize>) -> Told {
        /// `AVAudioSessionInterruptionTypeBegan`; 0 is its end.
        const BEGAN: usize = 1;
        /// `AVAudioSessionInterruptionReasonAppWasSuspended`: told when the app is back, of what is over.
        const SUSPENDED: usize = 1;
        /// `AVAudioSessionInterruptionReasonRouteDisconnected`: the output went, nobody took it, and no end of it is
        /// told.
        const OUTPUT_GONE: usize = 4;
        match (kind, reason) {
            (Some(BEGAN), Some(OUTPUT_GONE)) => Told::Route,
            (Some(BEGAN), reason) if reason != Some(SUSPENDED) => Told::Interrupted,
            // A game has nothing to press to go on, so it goes on whether or not iOS adds that it should.
            _ => Told::Ended,
        }
    }
}

/// Time between two looks at a device that plays, less within [`NEAR`] of something told, and at one that does not (a
/// buffer of the title's sound).
const LOOK: Duration = Duration::from_millis(250);
const LOOK_NEAR: Duration = Duration::from_millis(100);
pub(crate) const PASS: Duration = Duration::from_millis(10);
/// Without a callback this long the device is gone.
const QUIET: Duration = Duration::from_secs(1);
const QUIET_NEAR: Duration = Duration::from_millis(400);
const NEAR: Duration = Duration::from_secs(5);
/// A device just opened gets this long to call back, and twice as long each time it did not, up to 16 s: a wireless
/// output may take seconds to start, and to open it anew would begin them again. The app's first device gets
/// [`FIRST`]. One that does not open is tried again after at most [`RARELY`].
const SETTLE: Duration = Duration::from_secs(1);
const FIRST: Duration = Duration::from_secs(4);
const RARELY: Duration = Duration::from_secs(5);
/// Whoever opens a device and is not back after this long hangs in iOS: another one tries, and after twice as long
/// the next.
const HANGS: Duration = Duration::from_secs(20);
/// An interruption nobody said was over: tried this often, if no other app is heard.
const UNSAID: Duration = Duration::from_secs(10);

/// What is to be done after a look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Plan {
    /// The title's sound of one [`PASS`] is to be asked for and thrown away.
    pub(crate) stand_in: bool,
    /// The device is to be opened again. `Some(true)`: iOS or the owner gave the reason. `Some(false)`: it is only a
    /// try, which must not end another app's sound.
    pub(crate) open: Option<bool>,
    /// Until the next look, unless something is told before.
    pub(crate) wait: Duration,
}

/// One device, as seen by its callbacks and by what is told.
#[derive(Debug)]
pub(crate) struct Keeper {
    calls: u64,
    looked: Instant,
    /// When the next look was to be.
    wait: Duration,
    /// How long there was no callback while we looked.
    quiet: Duration,
    /// The device is gone, since then.
    gone: Option<Instant>,
    /// It does not come back by itself: never opened, refused a buffer, or of media services that ended.
    dead: bool,
    /// An interruption is on, since then.
    held: Option<Instant>,
    aside: bool,
    /// The app paused the device itself.
    rests: bool,
    told: Option<Instant>,
    asked: bool,
    /// Somebody opens the device now, seen for so long; so many never came back; the device was lost again meanwhile.
    opening: Option<Duration>,
    hung: u32,
    lost_again: bool,
    /// The device was opened and has until `next` to call back.
    settling: bool,
    tries: u32,
    next: Instant,
}

impl Keeper {
    /// Of a device that was just started, or could not be (`there`).
    pub(crate) fn new(now: Instant, there: bool, aside: bool) -> Keeper {
        Keeper {
            calls: 0,
            looked: now,
            wait: LOOK,
            quiet: Duration::ZERO,
            gone: None,
            dead: !there,
            held: None,
            aside,
            rests: false,
            told: None,
            asked: true,
            opening: None,
            hung: 0,
            lost_again: false,
            settling: there,
            tries: 0,
            next: if there { now + FIRST } else { now },
        }
    }

    pub(crate) fn told(&mut self, now: Instant, what: Told) {
        self.told = Some(now);
        match what {
            Told::Interrupted => {
                self.held = Some(now);
                self.asked = false;
                self.next = now + UNSAID;
                return;
            }
            Told::Aside => {
                self.aside = true;
                return;
            }
            // Not a reason to take the device back from a call.
            Told::Route if self.held.is_some() => return,
            Told::Lost => {
                self.die();
                self.held = Some(now);
                self.asked = false;
                self.next = now + UNSAID;
                return;
            }
            Told::Reset => self.die(),
            Told::Front => self.aside = false,
            // Opening a device can make one of these itself: that must not hurry the next try.
            Told::Route if self.gone.is_some() => {
                self.asked = true;
                if !self.settling {
                    self.next = self.next.min(now + SETTLE);
                }
                return;
            }
            Told::Rests => {
                self.rests = true;
                return;
            }
            // The app asks again and again until each device has started.
            Told::GoesOn if !self.rests => return,
            Told::GoesOn => {
                (self.rests, self.looked) = (false, now);
                // One that was only paused gets its time to call back.
                if self.gone.is_none() && !self.dead {
                    (self.held, self.asked, self.tries) = (None, true, 0);
                    (self.settling, self.next) = (true, now + SETTLE);
                    return;
                }
            }
            Told::Ended | Told::Route => {}
        }
        (self.held, self.asked) = (None, true);
        (self.next, self.tries, self.settling) = (now, 0, false);
    }

    fn die(&mut self) {
        self.dead = true;
        self.lost_again = self.opening.is_some();
    }

    /// The device took no more buffers.
    pub(crate) fn refused(&mut self) {
        if self.opening.is_none() {
            self.dead = true;
            if self.settling {
                (self.settling, self.next) = (false, self.looked + SETTLE);
            }
        }
    }

    /// A look: `calls` counts the device's callbacks, and `silence` is how long it may be busy with a buffer of ours
    /// without one.
    pub(crate) fn look(&mut self, now: Instant, calls: u64, silence: Duration) -> Plan {
        let since = now.saturating_duration_since(self.looked);
        self.looked = now;
        if self.rests {
            (self.calls, self.quiet, self.wait) = (calls, Duration::ZERO, LOOK);
            return Plan { stand_in: false, open: None, wait: LOOK };
        }
        let near = self
            .told
            .is_some_and(|t| now.saturating_duration_since(t) < NEAR);
        let look = if near { LOOK_NEAR } else { LOOK };
        if calls != self.calls {
            self.calls = calls;
            self.quiet = Duration::ZERO;
            if !self.dead {
                self.gone = None;
                (self.tries, self.hung) = (0, 0);
                if std::mem::take(&mut self.settling) {
                    self.next = self.next.min(now + SETTLE);
                }
                // It plays: the interruption is over, or was one before the app came back.
                if self
                    .held
                    .is_some_and(|h| now.saturating_duration_since(h) > SETTLE)
                {
                    self.held = None;
                }
            }
        } else {
            // A look that comes late did not see it: the whole app was held up, and its device with it.
            self.quiet += since.min(self.wait).min(look);
        }
        if self.dead || self.quiet >= silence + if near { QUIET_NEAR } else { QUIET } {
            self.gone.get_or_insert(now);
        }
        self.wait = if self.gone.is_some() { PASS } else { look };
        let mut plan = Plan {
            stand_in: self.gone.is_some(),
            open: None,
            wait: self.wait,
        };
        if let Some(so_long) = &mut self.opening {
            *so_long += since.min(look);
            if *so_long >= HANGS * (1 << self.hung.min(4)) {
                self.hung += 1;
                (self.opening, self.lost_again) = (None, false);
            }
        }
        if self.gone.is_some() && !self.aside && self.opening.is_none() && now >= self.next {
            self.opening = Some(Duration::ZERO);
            self.settling = false;
            plan.open = Some(self.asked);
        }
        plan
    }

    /// The device was opened again, or could not be.
    pub(crate) fn opened(&mut self, now: Instant, there: bool) {
        self.opening = None;
        let lost_again = std::mem::take(&mut self.lost_again);
        if there && !lost_again {
            self.dead = false;
        }
        if !lost_again {
            self.settling = there;
            self.next = now
                + if self.held.is_some() {
                    UNSAID
                } else if there {
                    SETTLE * (1 << self.tries.min(4))
                } else {
                    (LOOK * (1 << self.tries.min(5))).min(RARELY)
                };
        }
        self.tries += 1;
        self.quiet = Duration::ZERO;
    }

    /// Since when the device is gone.
    pub(crate) fn gone(&self) -> Option<Instant> {
        self.gone
    }
}

/// Where a device's keeper hears what iOS says.
pub(crate) struct Desk {
    mail: Mutex<Vec<Told>>,
    bell: Condvar,
}

static DESKS: Mutex<Vec<Weak<Desk>>> = Mutex::new(Vec::new());
static ASIDE: AtomicBool = AtomicBool::new(false);
static RESTS: AtomicBool = AtomicBool::new(false);
static SESSION: OnceLock<fn(bool) -> bool> = OnceLock::new();

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Desk {
    pub(crate) fn new() -> Arc<Desk> {
        Arc::new(Desk {
            mail: Mutex::new(Vec::new()),
            bell: Condvar::new(),
        })
    }

    /// One that hears [`told`].
    pub(crate) fn listed() -> Arc<Desk> {
        let desk = Desk::new();
        lock(&DESKS).push(Arc::downgrade(&desk));
        desk
    }

    pub(crate) fn put(&self, what: Told) {
        lock(&self.mail).push(what);
        self.bell.notify_all();
    }

    /// What was told, waiting for it until `until`.
    pub(crate) fn wait(&self, until: Instant) -> Vec<Told> {
        let left = until.saturating_duration_since(Instant::now());
        let (mut mail, _) = self
            .bell
            .wait_timeout_while(lock(&self.mail), left, |m| m.is_empty())
            .unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *mail)
    }
}

/// iOS told the app something about its sound, or the app came to the front or left it. On any thread; returns at
/// once.
pub fn told(what: Told) {
    match what {
        Told::Aside => ASIDE.store(true, Ordering::Release),
        Told::Front => ASIDE.store(false, Ordering::Release),
        Told::Rests => RESTS.store(true, Ordering::Release),
        Told::GoesOn => RESTS.store(false, Ordering::Release),
        _ => {}
    }
    let mut desks = lock(&DESKS);
    desks.retain(|d| {
        d.upgrade().is_some_and(|d| {
            d.put(what);
            true
        })
    });
}

pub(crate) fn aside() -> bool {
    ASIDE.load(Ordering::Acquire)
}

/// Whether the app paused its devices itself: one opened now is not to be heard.
pub(crate) fn rests() -> bool {
    RESTS.load(Ordering::Acquire)
}

/// How the app makes its audio session active again before a device is opened: called with `false` for a mere try,
/// which it is to refuse while another app is heard. Returns whether the session is active.
pub fn set_session(activate: fn(bool) -> bool) {
    let _ = SESSION.set(activate);
}

pub(crate) fn session(asked: bool) -> bool {
    SESSION.get().is_none_or(|activate| activate(asked))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A device and its keeper, looked at as the thread does.
    struct Bench {
        start: Instant,
        now: Duration,
        keeper: Keeper,
        calls: u64,
        /// The device plays; a device opened now would.
        plays: bool,
        opens: bool,
        /// Milliseconds from opening it to its first callback, when it has them, and whether that brings a route change.
        starts: u64,
        ready: Option<Duration>,
        route: bool,
        /// Whoever opens it now hangs.
        hangs: bool,
        /// When it was to be opened, and whether for a reason.
        tried: Vec<(u64, bool)>,
        /// Milliseconds of the title's sound asked for by the device and by the clock.
        heard: u64,
        thrown: u64,
    }

    impl Bench {
        fn new() -> Bench {
            let start = Instant::now();
            Bench {
                start,
                now: Duration::ZERO,
                keeper: Keeper::new(start, true, false),
                calls: 0,
                plays: true,
                opens: true,
                starts: 0,
                ready: None,
                route: false,
                hangs: false,
                tried: Vec::new(),
                heard: 0,
                thrown: 0,
            }
        }

        fn at(&self) -> Instant {
            self.start + self.now
        }

        fn tell(&mut self, what: Told) {
            self.keeper.told(self.at(), what);
        }

        fn run(&mut self, ms: u64) {
            let end = self.now + Duration::from_millis(ms);
            while self.now < end {
                let plan = self.keeper.look(self.at(), self.calls, Duration::ZERO);
                if let Some(asked) = plan.open {
                    self.tried.push((self.now.as_millis() as u64, asked));
                    if !self.hangs {
                        self.plays = self.opens && self.starts == 0;
                        self.ready = (self.opens && !self.plays)
                            .then(|| self.now + Duration::from_millis(self.starts));
                        self.keeper.opened(self.at(), self.opens);
                    }
                    if self.route {
                        self.tell(Told::Route);
                    }
                }
                if self.ready.is_some_and(|r| self.now >= r) {
                    (self.plays, self.ready) = (true, None);
                }
                let wait = plan.wait.min(end - self.now);
                self.now += wait;
                if plan.stand_in {
                    self.thrown += wait.as_millis() as u64;
                }
                if self.plays {
                    self.calls += 1;
                    self.heard += wait.as_millis() as u64;
                }
            }
        }

        /// iOS takes the device.
        fn stop(&mut self) {
            (self.plays, self.opens) = (false, false);
        }
    }

    #[test]
    fn a_call_ends_and_the_sound_is_back() {
        let mut b = Bench::new();
        b.run(3_000);
        assert_eq!((b.thrown, b.tried.len()), (0, 0));
        b.stop();
        b.tell(Told::Interrupted);
        b.run(9_000);
        assert!(
            b.tried.is_empty(),
            "the device was taken back from a call: {:?}",
            b.tried
        );
        assert!(
            b.thrown >= 8_400,
            "the title's sound stood: {} ms of 9,000",
            b.thrown
        );
        b.opens = true;
        b.tell(Told::Ended);
        b.run(100);
        assert_eq!(b.tried, [(12_000, true)]);
        let (heard, thrown) = (b.heard, b.thrown);
        b.run(20_000);
        assert!(
            b.heard - heard >= 19_900 && b.thrown == thrown,
            "{} ms thrown away with the device there",
            b.thrown - thrown
        );
        assert_eq!(b.tried.len(), 1);
    }

    /// iOS does not promise the end of an interruption.
    #[test]
    fn an_interruption_nobody_ends_is_over_in_front_or_after_a_while() {
        let mut b = Bench::new();
        b.run(1_000);
        b.stop();
        b.tell(Told::Interrupted);
        b.tell(Told::Aside);
        b.run(60_000);
        assert!(
            b.tried.is_empty(),
            "opened in the background: {:?}",
            b.tried
        );
        b.opens = true;
        b.tell(Told::Front);
        b.run(100);
        assert_eq!(b.tried, [(61_000, true)]);

        let mut b = Bench::new();
        b.stop();
        b.tell(Told::Interrupted);
        b.run(35_000);
        // Tries only, which the app refuses while another app is heard.
        assert_eq!(b.tried.len(), 3, "{:?}", b.tried);
        assert!(b.tried.iter().all(|t| !t.1));
        b.opens = true;
        b.run(10_000);
        assert!(b.plays && b.tried.len() == 4);
    }

    /// The app's own menu, and a call that begins under it.
    #[test]
    fn an_app_that_rests_asks_for_no_sound_and_no_device() {
        let mut b = Bench::new();
        b.run(2_000);
        for call in [false, true] {
            b.tell(Told::Rests);
            b.plays = false;
            b.run(500);
            if call {
                b.opens = false;
                b.tell(Told::Interrupted);
                b.run(30_000);
                b.tell(Told::Ended);
                b.opens = true;
            }
            b.run(30_000);
            assert_eq!((b.thrown, b.tried.len()), (0, 0), "call: {call}");
            b.tell(Told::GoesOn);
            // Paused, it starts a little later; after a call it is gone for good.
            b.ready = (!call).then(|| b.now + Duration::from_millis(300));
            b.run(5_000);
            assert!(b.plays && b.tried.len() == usize::from(call), "call: {call}, {:?}", b.tried);
        }
        assert!(b.tried[0].1 && b.thrown <= 700, "{:?}, {} ms thrown away", b.tried, b.thrown);
        // Asked again while it plays, it says nothing new.
        b.tell(Told::GoesOn);
        b.run(5_000);
        assert_eq!(b.tried.len(), 1);
    }

    /// The app comes back and its device does not, and nobody says anything about its sound.
    #[test]
    fn the_app_comes_back_without_a_word_about_its_sound() {
        let mut b = Bench::new();
        b.run(1_000);
        b.tell(Told::Aside);
        b.stop();
        // Frozen by iOS: no look for ten minutes.
        b.now += Duration::from_secs(600);
        b.opens = true;
        b.tell(Told::Front);
        b.run(1_000);
        assert!(
            b.plays && b.tried.len() == 1 && b.tried[0].1,
            "{:?}",
            b.tried
        );
        assert!(b.tried[0].0 <= 601_000 + 500);
    }

    /// Only what is seen counts: iOS starts the device again itself, or tells of an interruption that is over.
    #[test]
    fn a_device_that_plays_is_left_alone() {
        let mut b = Bench::new();
        for what in [
            Told::Route,
            Told::Ended,
            Told::Front,
            Told::Interrupted,
            Told::Route,
        ] {
            b.tell(what);
            b.run(15_000);
        }
        assert_eq!((b.thrown, b.tried.len()), (0, 0));
        // The late word was forgotten: a device that goes now is opened as any other.
        b.plays = false;
        b.run(2_000);
        assert!(b.plays && b.tried.len() == 1);
    }

    #[test]
    fn an_output_pulled_out_and_a_device_that_just_ends() {
        let mut b = Bench::new();
        b.run(1_000);
        b.plays = false;
        b.tell(Told::Route);
        b.run(600);
        assert!(
            b.plays && b.tried.len() == 1 && b.thrown < 100,
            "{:?} {}",
            b.tried,
            b.thrown
        );
        b.run(20_000);
        b.plays = false;
        b.run(1_600);
        assert!(b.plays && b.tried.len() == 2, "{:?}", b.tried);
        // During a call a route change is no reason: the call's own sound makes one.
        b.run(20_000);
        b.stop();
        b.tell(Told::Interrupted);
        b.tell(Told::Route);
        b.run(5_000);
        assert_eq!(b.tried.len(), 2);
    }

    /// After the media services started again the old queue is dead, also when it still seems to play, and also when
    /// they end while the device is being opened.
    #[test]
    fn the_media_services_start_again() {
        let mut b = Bench::new();
        b.run(1_000);
        b.tell(Told::Lost);
        b.run(3_000);
        assert!(b.tried.is_empty() && b.thrown >= 2_900);
        b.tell(Told::Reset);
        b.run(300);
        assert_eq!(b.tried, [(4_000, true)]);
        let thrown = b.thrown;
        b.run(5_000);
        assert_eq!((b.thrown, b.tried.len()), (thrown, 1));

        b.keeper.told(b.at(), Told::Reset);
        assert!(
            b.keeper
                .look(b.at(), b.calls, Duration::ZERO)
                .open
                .is_some()
        );
        b.keeper.told(b.at(), Told::Reset);
        b.keeper.opened(b.at(), true);
        assert!(
            b.keeper
                .look(b.at(), b.calls + 1, Duration::ZERO)
                .open
                .is_some(),
            "a queue of services that ended was kept"
        );
    }

    /// The app was held up, not its device: no title sound is thrown away and nothing is opened.
    #[test]
    fn a_halt_of_the_app_is_not_a_device_gone() {
        let mut b = Bench::new();
        for i in 0..40 {
            if i % 4 == 0 {
                b.tell(Told::Route);
            }
            b.run(730);
            // Right behind a look, and the next one comes before the device's callback.
            for _ in 0..2 {
                assert!(!b.keeper.look(b.at(), b.calls, Duration::ZERO).stand_in);
                b.now += Duration::from_millis(560 + 40 * i);
            }
        }
        assert_eq!((b.thrown, b.tried.len()), (0, 0));
        // Nor is a long silence of ours that the device plays.
        b.run(6_000);
        for _ in 0..12 {
            b.now += LOOK;
            assert!(
                !b.keeper
                    .look(b.at(), b.calls, Duration::from_millis(2_100))
                    .stand_in
            );
        }
    }

    /// A device that does not open is tried less and less often, and never given up.
    #[test]
    fn a_device_that_does_not_open_is_tried_again() {
        let mut b = Bench::new();
        b.stop();
        b.run(60_000);
        let gaps: Vec<u64> = b.tried.windows(2).map(|w| w[1].0 - w[0].0).collect();
        assert!((12..=20).contains(&b.tried.len()), "{:?}", b.tried);
        assert!(gaps[0] <= 500 && gaps.iter().all(|&g| g <= 5_100));
        assert!(b.thrown >= 58_500);
        b.opens = true;
        b.run(5_100);
        assert!(b.plays);
    }

    /// Making the session active can bring a route change with it.
    #[test]
    fn a_route_change_of_our_own_does_not_hurry_the_tries() {
        let mut b = Bench::new();
        b.stop();
        b.run(1_100);
        for _ in 0..2_000 {
            b.run(10);
            b.tell(Told::Route);
        }
        assert!(
            (15..=22).contains(&b.tried.len()),
            "{} tries in 20 s",
            b.tried.len()
        );
    }

    /// A wireless output takes its time, and its start is a route change again: it is not opened anew over and over.
    #[test]
    fn a_device_that_starts_slowly_is_waited_for() {
        for (starts, route, within) in [
            (900, true, 2_000),
            (2_500, true, 6_000),
            (2_500, false, 6_000),
            (7_000, true, 23_000),
            (12_000, true, 45_000),
        ] {
            let mut b = Bench::new();
            b.run(1_000);
            (b.starts, b.route, b.plays) = (starts, route, false);
            b.tell(Told::Route);
            b.run(within);
            assert!(b.plays, "{starts} ms, {route}: {:?}", b.tried);
            let tried = b.tried.len();
            b.run(20_000);
            assert_eq!(b.tried.len(), tried);
            // What was learned about it does not hold up the next time.
            (b.starts, b.route, b.plays) = (0, false, false);
            b.run(1_500);
            assert!(b.plays && b.tried.len() == tried + 1);
        }
        // The first device of all is left to start as before, too.
        let mut b = Bench::new();
        (b.plays, b.ready) = (false, Some(Duration::from_millis(3_500)));
        b.run(10_000);
        assert!(b.plays && b.tried.is_empty(), "{:?}", b.tried);
    }

    /// iOS may never give back the thread that opens the device: another one tries, but not many of them.
    #[test]
    fn whoever_opens_the_device_may_hang() {
        let mut b = Bench::new();
        b.run(1_000);
        (b.plays, b.hangs) = (false, true);
        b.tell(Told::Reset);
        b.run(500);
        b.tell(Told::Reset);
        b.run(21_000);
        assert_eq!(b.tried.len(), 2, "{:?}", b.tried);
        b.hangs = false;
        b.run(41_000);
        assert!(b.plays && b.tried.len() == 3, "{:?}", b.tried);
        // The first one comes back after all: nothing more is opened.
        b.keeper.opened(b.at(), true);
        b.run(10_000);
        assert_eq!((b.plays, b.tried.len()), (true, 3));

        let mut b = Bench::new();
        (b.plays, b.hangs) = (false, true);
        b.run(3_600_000);
        assert!((8..=16).contains(&b.tried.len()), "{} threads hang", b.tried.len());
    }

    #[test]
    fn what_an_interruption_says() {
        for (kind, reason, what) in [
            (Some(1), Some(0), Told::Interrupted),
            (Some(1), None, Told::Interrupted),
            (Some(1), Some(1), Told::Ended),
            (Some(1), Some(4), Told::Route),
            (Some(0), None, Told::Ended),
            (Some(0), Some(4), Told::Ended),
            (None, None, Told::Ended),
        ] {
            assert_eq!(Told::of_interruption(kind, reason), what);
        }
        // An output that went is replaced at once, not after the ten seconds of an interruption nobody ends.
        let mut b = Bench::new();
        b.run(1_000);
        b.plays = false;
        b.tell(Told::of_interruption(Some(1), Some(4)));
        b.run(600);
        assert!(b.plays);
    }

    #[test]
    fn what_is_told_reaches_every_keeper_that_is_left() {
        let (one, two) = (Desk::listed(), Desk::listed());
        told(Told::Route);
        assert_eq!(one.wait(Instant::now()), [Told::Route]);
        drop(one);
        told(Told::Ended);
        assert_eq!(
            two.wait(Instant::now() + Duration::from_secs(5)),
            [Told::Route, Told::Ended]
        );
        assert!(two.wait(Instant::now()).is_empty());
    }
}
