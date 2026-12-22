//! Where the title's threads, the thread that submits its work and the presenter's own thread meet.
//!
//! None waits for another here. The lock is held for a few assignments and never while anything is
//! drawn, waited for or asked of the system, and no other lock is taken under it: a title that
//! stands still, or holds the host's lock over a long submission, does not hold the presenter, and
//! the presenter never holds the title.

use super::judge::{Fit, Trust};
use super::pace::{Counts, Pacer, Shown, Timeline};
use super::view::View;
use super::warp::Warp;
use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// While there is nothing to show, the presenter looks again after this long (seconds).
const REST: f64 = 0.25;
/// More presents than this never wait for the GPU: what is older was lost.
const UNDERWAY: usize = 16;

/// What the presenter keeps of a frame: handles, cheap to clone.
pub trait Shot: Clone {
    /// A newer picture came: lets go of what only the newest needs.
    fn age(&mut self);
}

/// What the flow pass of a frame needs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FlowOf {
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
}

struct Inner<S> {
    line: Timeline,
    /// The title recorded the pass its planes are kept at since it last handed a frame over, with
    /// this camera.
    seen: Option<Option<View>>,
    /// The camera of the last frame handed over.
    last: Option<View>,
    /// Frames handed over, with the way their cameras say, and those of them whose present was
    /// accepted: oldest first.
    handed: VecDeque<(u64, Option<Warp>)>,
    underway: VecDeque<u64>,
    /// The newest picture and the one before it.
    newest: Option<(u64, S)>,
    older: Option<(u64, S)>,
    trust: Trust,
    stopped: bool,
}

pub struct Board<S> {
    inner: Mutex<Inner<S>>,
    news: Condvar,
    follow: f32,
}

impl<S: Shot> Board<S> {
    /// `follow`: how far from the eye what the camera follows is (metres).
    pub fn new(per_second: f64, behind: f64, follow: f32) -> Board<S> {
        Board {
            inner: Mutex::new(Inner {
                line: Timeline::new(per_second, behind, follow),
                seen: None,
                last: None,
                handed: VecDeque::new(),
                underway: VecDeque::new(),
                newest: None,
                older: None,
                trust: Trust::default(),
                stopped: false,
            }),
            news: Condvar::new(),
            follow,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner<S>> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The title recorded the pass its planes are kept at, for a picture seen from `view`.
    pub fn recorded(&self, view: Option<View>) {
        self.lock().seen = Some(view);
    }

    /// The title handed a frame over at `now`. Returns its number.
    pub fn handed_over(&self, now: f64) -> u64 {
        let mut inner = self.lock();
        let seen = inner.seen.take();
        let view = seen.flatten();
        let last = std::mem::replace(&mut inner.last, view);
        let judged = view
            .zip(last)
            .map(|(now, was)| Warp::new(&now, &was, -1.0, self.follow));
        let believed = view.filter(|_| inner.trust.believed);
        let number = inner.line.handed_over(now, believed, seen.is_some());
        inner.handed.push_back((number, judged));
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
        while inner.handed.front().is_some_and(|h| h.0 < number) {
            inner.handed.pop_front();
        }
        let judged = inner.handed.front().filter(|h| h.0 == number);
        let judged = judged.and_then(|h| h.1);
        let flow = inner.line.flow_of(number).map(|(before, depth)| FlowOf {
            before,
            depth,
            judged,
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
        if inner.newest.as_ref().is_some_and(|n| number <= n.0) {
            return;
        }
        inner.line.arrived(now, number);
        inner.older = inner.newest.replace((number, shot));
        if let Some((_, older)) = &mut inner.older {
            older.age();
        }
        drop(inner);
        self.news.notify_one();
    }

    /// What the motion vectors of a picture say about the title's camera.
    pub fn judge(&self, fit: Fit) {
        self.lock().trust.judge(fit);
    }

    /// For the log; the counts start again.
    pub fn state(&self) -> State {
        let mut inner = self.lock();
        State {
            counts: inner.line.take_counts(),
            means: inner.line.means(),
            flat: inner.line.is_flat(),
            believed: inner.trust.believed,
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
            let fresh = inner.newest.as_ref().map(|n| n.0) != last;
            let flat = inner.line.is_flat();
            let left = if inner.newest.is_none() || (flat && !fresh) {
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
        let (_, shot) = inner.newest.clone()?;
        if last.replace((shown.number, shown.ahead)) == Some((shown.number, shown.ahead)) {
            return None;
        }
        let older = inner.older.clone();
        let older = older.filter(|o| shown.before.is_some() && o.0 + 1 == shown.number);
        if older.is_none() {
            shown.before = None;
        }
        Some(Next {
            shown,
            shot,
            older: older.map(|o| o.1),
        })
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
    };

    fn board() -> Board<Card> {
        let b = Board::new(30.0, 0.5, 4.0);
        b.judge(GOOD);
        b.judge(GOOD);
        b
    }

    /// A frame from the title's upscaler to its picture, `lead` seconds later.
    fn frame(b: &Board<Card>, at: f64, lead: f64, n: u64) -> Taken {
        b.recorded(Some(turning(n)));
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
        b.recorded(Some(turning(1)));
        let lost = b.handed_over(1.1);
        b.recorded(Some(turning(2)));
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
        assert_eq!(flow.judged, Some(flow.before), "the camera is believed");
        assert_eq!(flow.before.ahead, -1.0);
        // One nobody announced comes after them.
        let test = b.take(1.3);
        assert!(test.number > game && test.flow.is_none());
        // Late or twice, a picture changes nothing.
        b.arrived(1.4, game, Card(game, true));
        b.arrived(1.5, menu, Card(menu, true));
        assert_eq!(b.lock().newest, Some((game, Card(game, true))));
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

    #[test]
    fn the_older_picture_helps_on_the_way_to_the_newer_and_has_no_interface() {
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
            (Card(7, true), Some(Card(6, false)))
        );
        assert!(b.next(1.82, &mut last).is_none(), "there already");
        let next = b.next(1.89, &mut last).expect("moved on");
        assert!(next.shown.ahead > -0.1 && next.shown.before.is_none() == next.older.is_none());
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
                b.recorded(Some(turning(n)));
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
    /// the same, nearly each of another moment.
    #[test]
    fn the_presenter_keeps_its_pace_beside_a_slow_title() {
        let seen = beside_a_title(0.16, 2.0, true);
        let settled: Vec<_> = seen.iter().filter(|s| s.0 > 0.6 && s.0 < 1.9).collect();
        let rate = settled.len() as f64 / 1.3;
        assert!((24.0..=32.0).contains(&rate), "{rate} a second: {seen:?}");
        let pictures = settled.last().expect("some").1 - settled[0].1;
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
        assert!(
            uneven * 4 < moved.len(),
            "{uneven} of {}: {moved:?}",
            moved.len()
        );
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
