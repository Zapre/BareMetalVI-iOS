//! Where the title's threads, the thread that submits its work and the presenter's own thread meet.
//!
//! None waits for another here. The lock is held for a few assignments and never while anything is
//! drawn, waited for or asked of the system, and no other lock is taken under it but the late turn's
//! (`turn.rs`), which is held as briefly and takes none: a title that stands still, or holds the
//! host's lock over a long submission, does not hold the presenter, and the presenter never holds
//! the title.

use super::judge::{Fit, Trust};
use super::pace::{Counts, Pacer, Shown, Timeline};
use super::rules::Rules;
use super::view::View;
use super::warp::Warp;
use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// While there is nothing to show, the presenter looks again after this long (seconds).
const REST: f64 = 0.25;
/// More presents than this never wait for the GPU: what is older was lost.
const UNDERWAY: usize = 16;
/// So many pictures are kept: the two that may be shown, and the one before them.
pub const PICTURES: usize = 3;
/// How much a new measure of what the camera follows counts against the old one.
const NEWER: f32 = 0.5;

/// What the presenter keeps of a frame: handles, cheap to clone.
pub trait Shot: Clone {
    /// It is not shown itself any more, but may still help the picture after it: lets go of what
    /// only a picture shown needs.
    fn age(&mut self);
}

/// What the flow pass of a frame needs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FlowOf {
    /// The number of its planes ([`Board::recorded`]).
    pub planes: u64,
    /// The way to the camera of the frame before, and one over the distance of a depth of 0 and
    /// what a depth of 1 adds.
    pub before: Warp,
    pub depth: [f32; 2],
    /// The same way as the title's camera has it, believed or not: `before` is judged by it.
    pub judged: Option<Warp>,
}

/// A frame whose picture is being taken.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Taken {
    pub number: u64,
    /// `None`: its planes were not kept; the picture can only be shown as it is.
    pub flow: Option<FlowOf>,
}

/// A picture to draw.
#[derive(Debug)]
pub struct Next<S> {
    pub shown: Shown,
    pub shot: S,
    /// The picture before it, if `shown.before` uses it.
    pub older: Option<S>,
}

/// For the log.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct State {
    pub counts: Counts,
    /// The title's mean interval and lead (seconds).
    pub means: Option<(f64, f64)>,
    pub flat: bool,
    pub believed: bool,
    /// How far away what the camera follows is taken to be (metres).
    pub follow: f32,
}

/// A frame handed over: its planes, and the way to the camera before as the title's cameras have it.
#[derive(Clone, Copy)]
struct Handed {
    number: u64,
    planes: Option<u64>,
    judged: Option<Warp>,
}

struct Inner<S> {
    line: Timeline,
    /// How often the title recorded the pass its planes are kept at, and the camera of those times
    /// it has not submitted yet.
    records: u64,
    recorded: VecDeque<(u64, Option<View>)>,
    /// The one it submitted since it last handed a frame over.
    seen: Option<(u64, Option<View>)>,
    /// The camera of the last frame handed over.
    last: Option<View>,
    /// Frames handed over, and those of them whose present was accepted: oldest first.
    handed: VecDeque<Handed>,
    underway: VecDeque<u64>,
    /// The newest picture and the two before it, oldest first. The last two may be shown, each with
    /// the help of the one before it.
    pictures: VecDeque<(u64, S)>,
    trust: Trust,
    stopped: bool,
}

pub struct Board<S> {
    inner: Mutex<Inner<S>>,
    news: Condvar,
}

impl<S: Shot> Board<S> {
    /// `follow`: how far from the eye what the camera follows is (metres), until a picture tells.
    pub fn new(per_second: f64, behind: f64, follow: f32) -> Board<S> {
        Board {
            inner: Mutex::new(Inner {
                line: Timeline::new(per_second, behind, follow),
                records: 0,
                recorded: VecDeque::new(),
                seen: None,
                last: None,
                handed: VecDeque::new(),
                underway: VecDeque::new(),
                pictures: VecDeque::new(),
                trust: Trust::default(),
                stopped: false,
            }),
            news: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner<S>> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// From now on with `rules` of those for fast turns, for a title whose world moves on by `world`
    /// seconds in a frame at most ([`Timeline::rule`]).
    pub fn rule(&self, rules: Rules, world: f64) {
        self.lock().line.rule(rules, world);
    }

    /// The title recorded the pass its planes are kept at, for a picture seen from `view`. Returns
    /// the number the planes go by.
    pub fn recorded(&self, view: Option<View>) -> u64 {
        let mut inner = self.lock();
        inner.records += 1;
        let number = inner.records;
        inner.recorded.push_back((number, view));
        while inner.recorded.len() > UNDERWAY {
            inner.recorded.pop_front();
        }
        number
    }

    /// The title submitted the recording that keeps the planes `number`: they belong to the next
    /// frame it hands over. (It records on one thread and submits and presents on another, which
    /// may lag behind.)
    pub fn submitted(&self, number: u64) {
        let mut inner = self.lock();
        if let Some(at) = inner.recorded.iter().position(|r| r.0 == number) {
            inner.seen = inner.recorded.remove(at);
        }
    }

    /// The title handed a frame over at `now`. Returns its number.
    pub fn handed_over(&self, now: f64) -> u64 {
        let mut inner = self.lock();
        let seen = inner.seen.take();
        let view = seen.and_then(|s| s.1);
        let last = std::mem::replace(&mut inner.last, view);
        let follow = inner.line.follow;
        let judged = view
            .zip(last)
            .map(|(now, was)| Warp::new(&now, &was, -1.0, follow));
        let believed = view.filter(|_| inner.trust.believed);
        let number = inner.line.handed_over(now, believed, seen.is_some());
        // The late turn learns from the cameras the pictures agree with (`turn.rs`).
        super::turn::frame(number, believed);
        inner.handed.push_back(Handed {
            number,
            planes: seen.map(|s| s.0),
            judged,
        });
        while inner.handed.len() > UNDERWAY {
            inner.handed.pop_front();
        }
        number
    }

    /// The present of frame `number` goes to the GPU after what is underway already.
    pub fn accept(&self, number: u64) {
        let mut inner = self.lock();
        inner.underway.push_back(number);
        while inner.underway.len() > UNDERWAY {
            inner.underway.pop_front();
        }
    }

    /// It did not after all.
    pub fn refuse(&self, number: u64) {
        self.lock().underway.retain(|&n| n != number);
    }

    /// The picture taken now, at `now`, is that of the oldest frame accepted (without one, of a
    /// frame nobody announced).
    pub fn take(&self, now: f64) -> Taken {
        let mut inner = self.lock();
        let Some(number) = inner.underway.pop_front() else {
            let number = inner.line.handed_over(now, None, false);
            return Taken { number, flow: None };
        };
        while inner.handed.front().is_some_and(|h| h.number < number) {
            inner.handed.pop_front();
        }
        let handed = inner.handed.front().filter(|h| h.number == number);
        let flow = handed.and_then(|h| {
            let (before, depth) = inner.line.flow_of(number)?;
            Some(FlowOf {
                planes: h.planes?,
                before,
                depth,
                judged: h.judged,
            })
        });
        Taken { number, flow }
    }

    /// The planes of frame `number` were not kept after all.
    pub fn not_carried(&self, number: u64) {
        self.lock().line.not_carried(number);
    }

    /// The GPU finished the picture of frame `number`.
    pub fn arrived(&self, now: f64, number: u64, shot: S) {
        let mut inner = self.lock();
        if inner.pictures.back().is_some_and(|n| number <= n.0) {
            return;
        }
        inner.line.arrived(now, number);
        inner.pictures.push_back((number, shot));
        while inner.pictures.len() > PICTURES {
            inner.pictures.pop_front();
        }
        if inner.pictures.len() == PICTURES {
            inner.pictures[0].1.age();
        }
        drop(inner);
        self.news.notify_one();
    }

    /// What the motion vectors of a picture say about the title's camera.
    pub fn judge(&self, fit: Fit) {
        let mut inner = self.lock();
        inner.trust.judge(fit);
        if let Some(follow) = fit.follow.filter(|_| inner.trust.believed) {
            // For the frames handed over from now on.
            inner.line.follow += (follow - inner.line.follow) * NEWER;
        }
    }

    /// For the log; the counts start again.
    pub fn state(&self) -> State {
        let mut inner = self.lock();
        State {
            counts: inner.line.take_counts(),
            means: inner.line.means(),
            flat: inner.line.is_flat(),
            believed: inner.trust.believed,
            follow: inner.line.follow,
        }
    }

    /// Ends [`present`].
    pub fn stop(&self) {
        self.lock().stopped = true;
        self.news.notify_all();
    }

    /// Waits for the time of the next picture; `false` when it is over. `last`: the picture shown
    /// last.
    fn wait(&self, clock: impl Fn() -> f64, pacer: &Pacer, last: Option<u64>) -> bool {
        let mut inner = self.lock();
        while !inner.stopped {
            let fresh = inner.pictures.back().map(|n| n.0) != last;
            let flat = inner.line.is_flat();
            let left = if inner.pictures.is_empty() || (flat && !fresh) {
                REST
            } else {
                pacer.due(flat) - clock()
            };
            if left <= 0.0 {
                return true;
            }
            let wait = Duration::from_secs_f64(left.min(REST));
            let woken = self.news.wait_timeout(inner, wait);
            inner = woken.unwrap_or_else(PoisonError::into_inner).0;
        }
        false
    }

    /// Sleeps until a picture comes, or a while.
    fn rest(&self) {
        let inner = self.lock();
        if !inner.stopped {
            let _ = self.news.wait_timeout(inner, Duration::from_secs_f64(REST));
        }
    }

    /// What to draw for `now`; `None`: what `last` says is there already.
    fn next(&self, now: f64, last: &mut Option<(u64, f32)>) -> Option<Next<S>> {
        let mut inner = self.lock();
        let mut shown = inner.line.show(now)?;
        let at = inner.pictures.iter().position(|p| p.0 == shown.number)?;
        let same = last.replace((shown.number, shown.ahead)) == Some((shown.number, shown.ahead));
        // A picture that stands is drawn again only while the stick turns it (`turn.rs`).
        if same && !super::turn::busy() {
            return None;
        }
        let shot = inner.pictures[at].1.clone();
        let older = at.checked_sub(1).map(|before| &inner.pictures[before]);
        let older = older.filter(|o| shown.before.is_some() && o.0 + 1 == shown.number);
        let older = older.map(|o| o.1.clone());
        if older.is_none() {
            shown.before = None;
        }
        Some(Next { shown, shot, older })
    }
}

/// The planes of frames whose picture is not taken yet, by their number ([`Board::recorded`]).
#[derive(Debug)]
pub struct Kept<T>(Vec<(u64, T)>);

impl<T> Default for Kept<T> {
    fn default() -> Kept<T> {
        Kept(Vec::new())
    }
}

impl<T> Kept<T> {
    /// The frame whose picture is taken next, and the one after it.
    const MOST: usize = 2;

    pub fn keep(&mut self, number: u64, planes: T) {
        self.0.retain(|p| p.0 != number);
        self.0.push((number, planes));
        // Those of a picture that is never taken go.
        if self.0.len() > Kept::<T>::MOST {
            self.0.remove(0);
        }
    }

    /// The planes `number`, if they were kept; older ones are not wanted any more.
    pub fn take(&mut self, number: u64) -> Option<T> {
        self.0.retain(|p| p.0 >= number);
        let at = self.0.iter().position(|p| p.0 == number)?;
        Some(self.0.remove(at).1)
    }
}

/// Who draws the pictures.
pub trait Stage {
    type Shot: Shot;
    /// Seconds, on the clock the board is given its times in.
    fn now(&self) -> f64;
    /// Gets something to draw the next picture on, which may take a while; `false`: not now.
    fn ready(&mut self) -> bool;
    fn draw(&mut self, next: Next<Self::Shot>);
}

/// The presenter: shows a picture every step of `pacer`, whatever the title does, until the board
/// stops. For a thread of its own.
pub fn present<S: Stage>(board: &Board<S::Shot>, mut pacer: Pacer, stage: &mut S) {
    let mut last = None;
    while board.wait(|| stage.now(), &pacer, last.map(|l: (u64, f32)| l.0)) {
        if !stage.ready() {
            board.rest();
            continue;
        }
        if let Some(next) = board.next(pacer.went(stage.now()), &mut last) {
            stage.draw(next);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::pace::STEP;
    use super::super::view::tests::camera;
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    /// A picture by its frame's number, and whether it still has its interface.
    #[derive(Clone, Debug, PartialEq)]
    struct Card(u64, bool);

    impl Shot for Card {
        fn age(&mut self) {
            self.1 = false;
        }
    }

    fn turning(frame: u64) -> View {
        camera([0.0, 0.0, 2.0], 0.05 * frame as f32, 0.0)
    }

    const GOOD: Fit = Fit {
        moved: 30.0,
        left: 0.1,
        follow: None,
    };

    fn board() -> Board<Card> {
        let b = Board::new(30.0, 0.5, 4.0);
        b.judge(GOOD);
        b.judge(GOOD);
        b
    }

    /// A frame from the title's upscaler to its picture, `lead` seconds later.
    fn frame(b: &Board<Card>, at: f64, lead: f64, n: u64) -> Taken {
        b.submitted(b.recorded(Some(turning(n))));
        let number = b.handed_over(at);
        b.accept(number);
        let taken = b.take(at + lead * 0.5);
        b.arrived(at + lead, number, Card(number, true));
        taken
    }

    #[test]
    fn each_picture_is_known_by_the_frame_it_was_handed_over_as() {
        let b = board();
        // A menu's frame: nothing was recorded.
        let menu = b.handed_over(1.0);
        b.accept(menu);
        b.submitted(b.recorded(Some(turning(1))));
        let lost = b.handed_over(1.1);
        let planes = b.recorded(Some(turning(2)));
        b.submitted(planes);
        let game = b.handed_over(1.2);
        b.accept(lost);
        b.accept(game);
        b.refuse(lost);
        assert_eq!(
            b.take(1.2),
            Taken {
                number: menu,
                flow: None
            }
        );
        let taken = b.take(1.21);
        assert_eq!(taken.number, game);
        let flow = taken.flow.expect("its planes were kept");
        assert_eq!(flow.planes, planes);
        assert_eq!(flow.judged, Some(flow.before), "the camera is believed");
        assert_eq!(flow.before.ahead, -1.0);
        // One nobody announced comes after them.
        let test = b.take(1.3);
        assert!(test.number > game && test.flow.is_none());
        // Late or twice, a picture changes nothing.
        b.arrived(1.4, game, Card(game, true));
        b.arrived(1.5, menu, Card(menu, true));
        assert_eq!(b.lock().pictures.back(), Some(&(game, Card(game, true))));
    }

    /// The title's own submitting thread lags: the next frame is recorded already when it hands
    /// this one over.
    #[test]
    fn a_frame_gets_the_planes_that_were_submitted_before_it() {
        let b = board();
        let planes: Vec<u64> = (0..3).map(|n| b.recorded(Some(turning(n)))).collect();
        for (n, &p) in planes.iter().enumerate() {
            b.submitted(p);
            b.accept(b.handed_over(1.0 + n as f64 * 0.1));
        }
        // Its recording was never submitted, and a menu has none.
        b.recorded(Some(turning(3)));
        b.accept(b.handed_over(1.3));
        let taken: Vec<Taken> = (0..4).map(|_| b.take(1.4)).collect();
        assert!(taken[0].flow.is_some_and(|f| f.judged.is_none()));
        for n in 0..3 {
            let flow = taken[n].flow.expect("its planes were kept");
            assert_eq!(flow.planes, planes[n]);
        }
        let step = Warp::new(&turning(2), &turning(1), -1.0, 4.0);
        assert_eq!(taken[2].flow.and_then(|f| f.judged), Some(step));
        assert!(taken[3].flow.is_none());
    }

    #[test]
    fn planes_go_with_their_own_picture_whatever_comes_first() {
        let mut kept = Kept::default();
        kept.keep(1, "one");
        kept.keep(2, "two");
        assert_eq!((kept.take(1), kept.take(1)), (Some("one"), None));
        // The list was submitted again, and the next frame's came before this one's picture.
        kept.keep(2, "two again");
        kept.keep(3, "three");
        assert_eq!(kept.take(2), Some("two again"));
        kept.keep(4, "four");
        kept.keep(5, "five");
        assert_eq!(kept.take(3), None, "too many were waiting");
        assert_eq!(kept.take(5), Some("five"));
        assert_eq!(kept.take(4), None, "its picture was passed over");
    }

    /// Only a camera that explained two pictures carries them; the way it says is given all along.
    #[test]
    fn the_camera_is_used_once_it_is_believed() {
        let b: Board<Card> = Board::new(30.0, 0.5, 4.0);
        let carried = |b: &Board<Card>, n: u64| {
            let flow = frame(b, 1.0 + n as f64 * 0.1, 0.05, n).flow.expect("kept");
            assert_eq!(flow.judged.is_some(), n > 0);
            flow.before != Warp::straight(-1.0)
        };
        assert!(!carried(&b, 0) && !carried(&b, 1));
        b.judge(GOOD);
        b.judge(GOOD);
        // The first with a camera has none before it.
        assert!(!carried(&b, 2) && carried(&b, 3));
        assert!(b.state().believed);
    }

    /// How far away the followed thing is comes from the pictures, and a frame keeps what it was
    /// handed over with: its flow and the ways it is carried must agree.
    #[test]
    fn a_frame_keeps_the_distance_it_was_handed_over_with() {
        let b = board();
        for n in 0..3 {
            frame(&b, 1.0 + n as f64 * 0.1, 0.1, n);
        }
        b.judge(Fit {
            follow: Some(2.0),
            ..GOOD
        });
        assert_eq!(b.state().follow, 3.0, "half way from 4");
        let mut last = None;
        let next = b.next(1.31, &mut last).expect("a picture");
        assert_eq!(next.shown.number, 2);
        let told = |n: u64, follow| Warp::new(&turning(n), &turning(n - 1), -1.0, follow);
        assert_eq!(b.lock().line.flow_of(2).expect("carried").0, told(2, 4.0));
        let later = frame(&b, 1.4, 0.1, 3).flow.expect("carried");
        assert_eq!(
            (later.before, later.judged),
            (told(3, 3.0), Some(told(3, 3.0)))
        );
        // Pictures that do not fit the camera say nothing about it.
        let bad = Fit {
            left: 20.0,
            follow: Some(9.0),
            ..GOOD
        };
        b.judge(bad);
        b.judge(bad);
        assert!(!b.state().believed && b.state().follow < 9.0);
    }

    #[test]
    fn the_older_picture_helps_on_the_way_to_the_newer() {
        let b = board();
        let mut last = None;
        for n in 0..8 {
            frame(&b, 1.0 + n as f64 * 0.1, 0.1, n);
            b.next(1.101 + n as f64 * 0.1, &mut last);
        }
        let next = b.next(1.82, &mut last).expect("moved on");
        assert!(next.shown.ahead < 0.0, "{:?}", next.shown);
        assert_eq!(
            (next.shot, next.older),
            (Card(7, true), Some(Card(6, true)))
        );
        assert!(b.next(1.82, &mut last).is_none(), "there already");
        let next = b.next(1.89, &mut last).expect("moved on");
        assert!(next.shown.ahead > -0.1 && next.shown.before.is_none() == next.older.is_none());
    }

    /// A picture that comes early waits until what lies between the two before it was shown: the
    /// older of the two shown has its interface still, and the one that helps it needs none.
    #[test]
    fn the_older_picture_is_shown_to_its_end() {
        let b = Board::new(30.0, 1.0, 4.0);
        b.judge(GOOD);
        b.judge(GOOD);
        let at = |n: u64| 1.0 + 0.4 * n as f64 - if n == 7 { 0.3 } else { 0.0 };
        let (mut last, mut n, mut seen) = (None, 0, vec![]);
        for i in 0..160 {
            let now = 1.0 + f64::from(i) / 30.0;
            while n < 8 && at(n) + 0.4 <= now {
                frame(&b, at(n), 0.4, n);
                n += 1;
            }
            if let Some(next) = b.next(now, &mut last).filter(|_| n == 8) {
                let older = next.older.map(|o| (o.0, o.1));
                assert_eq!(next.shot, Card(next.shown.number, true));
                assert!(
                    older.is_none_or(|o| o.0 + 1 == next.shown.number),
                    "{older:?}"
                );
                seen.push((next.shown.number, next.shown.ahead, older.map(|o| o.1)));
            }
        }
        // First the way to 6, with the help of 5, and then the way to 7, with the help of 6.
        assert!(seen[0].0 == 6 && seen[0].1 < -0.5, "{seen:?}");
        assert_eq!(seen[0].2, Some(false), "5 is not shown itself any more");
        let then = seen.iter().find(|s| s.0 == 7).expect("7 is shown");
        assert!(then.1 < -0.5 && then.2 == Some(true), "{seen:?}");
        assert!(seen.is_sorted_by_key(|s| s.0), "{seen:?}");
        assert_eq!(seen.last().map(|s| (s.0, s.1)), Some((7, 0.0)));
    }

    /// Draws nothing, and notes when and what.
    struct Easel {
        clock: Instant,
        seen: Vec<(f64, u64, f32)>,
        hidden: Arc<AtomicBool>,
        stop_after: f64,
        board: Arc<Board<Card>>,
    }

    impl Stage for Easel {
        type Shot = Card;
        fn now(&self) -> f64 {
            self.clock.elapsed().as_secs_f64()
        }
        fn ready(&mut self) -> bool {
            if self.now() > self.stop_after {
                self.board.stop();
            }
            !self.hidden.load(Ordering::Relaxed)
        }
        fn draw(&mut self, next: Next<Card>) {
            self.seen
                .push((self.now(), next.shown.number, next.shown.ahead));
            // Drawing takes a while.
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Runs a title that hands over a frame every `every` seconds from a thread that holds "the
    /// title's lock" all the while, and the presenter beside it on its own thread.
    fn beside_a_title(every: f64, seconds: f64, carried: bool) -> Vec<(f64, u64, f32)> {
        let b = Arc::new(board());
        let clock = Instant::now();
        let title_lock = Arc::new(Mutex::new(()));
        let mut easel = Easel {
            clock,
            seen: vec![],
            hidden: Arc::default(),
            stop_after: seconds,
            board: b.clone(),
        };
        let presenter = {
            let b = b.clone();
            std::thread::spawn(move || {
                present(&b, Pacer::new(30.0), &mut easel);
                easel.seen
            })
        };
        let held = title_lock.lock().expect("ours");
        let mut n = 0;
        while clock.elapsed().as_secs_f64() < seconds {
            if carried {
                b.submitted(b.recorded(Some(turning(n))));
            }
            let number = b.handed_over(clock.elapsed().as_secs_f64());
            b.accept(number);
            std::thread::sleep(Duration::from_secs_f64(every));
            let taken = b.take(clock.elapsed().as_secs_f64());
            b.arrived(
                clock.elapsed().as_secs_f64(),
                taken.number,
                Card(taken.number, true),
            );
            n += 1;
        }
        drop(held);
        presenter.join().expect("the presenter")
    }

    /// A title of about 6 frames a second that holds its lock all the time: 30 pictures a second all
    /// the same, nearly each of another moment. A machine with other work wakes a thread late: one
    /// good run of three will do, for a presenter that waits for the title has none.
    #[test]
    fn the_presenter_keeps_its_pace_beside_a_slow_title() {
        let mut said = vec![];
        for _ in 0..3 {
            match pace_of(&beside_a_title(0.16, 2.0, true)) {
                Ok(()) => return,
                Err(what) => said.push(what),
            }
        }
        panic!("three times: {said:#?}");
    }

    /// Whether these are pictures that keep their pace.
    fn pace_of(seen: &[(f64, u64, f32)]) -> Result<(), String> {
        let settled: Vec<_> = seen.iter().filter(|s| s.0 > 0.6 && s.0 < 1.9).collect();
        let rate = settled.len() as f64 / 1.3;
        // Far from the title's own 6 all the same.
        if !(18.0..=32.0).contains(&rate) {
            return Err(format!("{rate} a second: {seen:?}"));
        }
        let pictures = settled[settled.len() - 1].1 - settled[0].1;
        assert!(pictures < 12, "the title made only {pictures} of them");
        let step = STEP[1] / 0.16 / 30.0 / STEP[1];
        let moment = |s: &(f64, u64, f32)| s.1 as f64 + f64::from(s.2);
        let moved: Vec<f64> = settled
            .windows(2)
            .map(|w| moment(w[1]) - moment(w[0]))
            .collect();
        let uneven = moved
            .iter()
            .filter(|&&m| (m - step).abs() > 0.6 * step)
            .count();
        match uneven * 4 < moved.len() {
            true => Ok(()),
            false => Err(format!("{uneven} of {}: {moved:?}", moved.len())),
        }
    }

    /// What cannot be carried is shown once each, soon after it comes, and nothing is drawn between.
    #[test]
    fn a_flat_picture_is_drawn_once() {
        let seen = beside_a_title(0.1, 1.0, false);
        let numbers: Vec<u64> = seen.iter().map(|s| s.1).collect();
        assert!(numbers.windows(2).all(|w| w[0] < w[1]), "{numbers:?}");
        assert!((6..=11).contains(&numbers.len()), "{numbers:?}");
    }

    /// Hidden, nothing is drawn; stopped, the thread ends.
    #[test]
    fn a_hidden_presenter_rests() {
        let b = Arc::new(board());
        frame(&b, 0.0, 0.0, 0);
        let hidden = Arc::new(AtomicBool::new(true));
        let mut easel = Easel {
            clock: Instant::now(),
            seen: vec![],
            hidden: hidden.clone(),
            stop_after: 0.3,
            board: b.clone(),
        };
        present(&b, Pacer::new(30.0), &mut easel);
        assert!(easel.seen.is_empty());
    }
}
