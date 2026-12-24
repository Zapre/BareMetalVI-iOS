//! When to show a picture and which moment of the title it shows: no GPU and no clock of its own.
//! Every time is given in seconds, so that tests and recorded runs can drive it.
//!
//! The title hands a frame over (its PresentX) long before the picture of it is there: its camera
//! is known from then on, and that a picture is on its way. [`Timeline`] uses both. It shows the
//! moments of one step for each picture. A whole step behind they all lie between two pictures of
//! the title's, which show what is wrong with either ([`super::warp::shown`]); half a step behind
//! they lie on both sides of the picture, and on average the moment shown is as old as with every
//! picture held until the next. A picture that comes early waits for the moments of the one before
//! it. It never guesses a camera: a moment is shown only between two cameras the title has given.
//!
//! The moment moves on at the title's own mean speed, a step for each of its pictures as they come
//! on average, and a little faster or slower by how far it is from where it should be. It does not
//! run faster towards a picture as the time for it runs out, and with more than a whole step behind
//! a picture that comes late finds it still on its way.

use super::rules::Rules;
use super::view::{View, add_scaled, dot, sub};
use super::warp::Warp;
use std::collections::VecDeque;

/// The title advances its world by at least and at most this much a frame, whatever the frame took
/// (its frame timer; seconds): below 15 frames a second the world runs slower than life.
pub const STEP: [f64; 2] = [1.0 / 30.0, 1.0 / 15.0];
/// A camera that turns (radians) or moves (metres) more than this in one frame, or whose lens
/// widens or narrows by more than this ratio, is another shot. The turn and the way are those of a
/// world that moves on by `STEP[1]` in a frame ([`is_cut`]).
const CUT: [f32; 3] = [0.5, 8.0, 1.2];
/// A film cuts to another camera a few metres away. In play the camera gathers way: it goes no
/// farther in a step than the first of it (metres, in a world that moves on by `STEP[1]`) and the
/// second times the farthest of its last steps, of which `FORGET` is left with each frame.
const LEAP: [f32; 2] = [1.5, 1.5];
const FORGET: f32 = 0.8;
/// How much of what is new each frame adds to the two means below.
const FOLLOW: f64 = 0.25;
/// Without a frame for this long (seconds) the means start again.
const PAUSE: f64 = 2.0;
/// The frames kept: the two before the newest picture, that picture, and those on their way.
const KEPT: usize = 16;
/// Frames that come at less than this many times the presenter's interval are shown as they come;
/// from more than the second on, pictures are shown between them again.
const ENOUGH: [f64; 2] = [1.1, 1.3];
/// But only after so many of them in a row: not the few that catch up after a slow one.
const IN_A_ROW: u32 = 15;
/// How much each new picture adds to the mean time between two that the moment's speed goes by: it
/// is to be even from one picture to the next.
const SLOWLY: f64 = 0.1;
/// But once this many times in a row the title took longer than the first of it times that mean, or
/// less than one over it, it has another pace (a menu closed, a street came after a room), and
/// that is the mean from then on. A picture that comes late alone changes little.
const OTHER_PACE: (usize, f64) = (3, 2.0);
/// The moment shown moves faster or slower than the title's mean speed by the first of it for each
/// step it is from where it should be, and by the second at most.
const TOWARDS: [f64; 2] = [0.6, 0.2];
/// So many steps more than one can be kept behind, for pictures that come late: the picture before
/// the two shown must still be there.
const IN_HAND: f64 = 0.5;

/// Whether `b` is another shot than `a`, not the next frame of it. `stick`: the longest step of the
/// title's world in a frame (seconds), how far from the eye what the camera follows is (metres), and
/// the farthest it went in its last steps ([`way_of`]), if that is known. With them the cut is told
/// by what a stick can do: the camera turns as far as the world's step is long, however long the
/// frame took, and it goes round what it follows, so that its eye moves far in a fast turn while
/// the point it goes round does not. Without them, by the turn and the eye's way alone.
fn is_cut(a: &View, b: &View, stick: Option<(f64, f32, Option<f32>)>) -> bool {
    let lens = (a.tan_y / b.tan_y).max(b.tan_y / a.tan_y);
    let Some((step, follow, farthest)) = stick else {
        return a.turned(b) > CUT[0] || a.moved(b) > CUT[1] || lens > CUT[2];
    };
    let longer = (step / STEP[1]).max(1.0) as f32;
    let leaps = farthest.is_some_and(|f| way_of(a, b, follow) > LEAP[0] * longer + LEAP[1] * f);
    a.turned(b) > CUT[0] * longer
        || pivot_moved(a, b, follow) > CUT[1] * longer
        || lens > CUT[2]
        || leaps
}

/// How far the point that a camera goes round, `follow` before its eye, moved from `a` to `b`.
fn pivot_moved(a: &View, b: &View, follow: f32) -> f32 {
    let about = |v: &View| add_scaled(v.eye, v.back, -follow);
    let way = sub(about(b), about(a));
    dot(way, way).sqrt()
}

/// How far the camera went from `a` to `b` (metres), however it turned: about its eye, or about what
/// it follows.
fn way_of(a: &View, b: &View, follow: f32) -> f32 {
    a.moved(b).min(pivot_moved(a, b, follow))
}

/// How long the world moved on in a frame that came `interval` after the one before.
pub fn step_of(interval: f64) -> f64 {
    interval.clamp(STEP[0], STEP[1])
}

/// A frame as the title handed it over.
#[derive(Clone, Copy, Debug)]
struct Frame {
    number: u64,
    /// When.
    at: f64,
    /// The title's own time in it, and how much of that passed since the frame before.
    title: f64,
    step: f64,
    view: Option<View>,
    /// How far from the eye what the camera follows was taken to be (metres).
    follow: f32,
    /// Whether the picture can be carried to other moments (the planes for it were kept).
    carried: bool,
    /// Whether the moments between the frame before and this one can be shown.
    joined: bool,
}

/// What to show at a moment.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shown {
    /// The picture of this frame.
    pub number: u64,
    /// So many frames of the title after it (before it: negative).
    pub ahead: f32,
    /// What carries the picture there; `None`: it is shown as it is.
    pub warp: Option<Warp>,
    /// On the way to the picture, what carries it to the camera of the one before (`ahead` -1), and
    /// what carries that one to this moment: there it shows the same, and what the picture itself
    /// does not.
    pub before: Option<[Warp; 2]>,
    /// What carries the picture to the camera of the frame before it (`ahead` -1), as its flow was
    /// made with, whether that frame's picture helps or not: what a turn brought in is told by it.
    pub back: Warp,
}

/// Counts since [`Timeline::take_counts`], for the log.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Counts {
    pub frames: u32,
    pub cuts: u32,
    /// Frames whose picture could not be carried.
    pub flat: u32,
}

/// The title's frames in order, and the moment shown.
#[derive(Debug)]
pub struct Timeline {
    /// Oldest first.
    frames: VecDeque<Frame>,
    next: u64,
    /// The newest picture there is, and when it came.
    picture: Option<(u64, f64)>,
    /// The picture that came before it, if it is that of the frame before.
    older: Option<u64>,
    /// Means: from one picture to the next, and from a frame handed over to its picture.
    interval: Option<f64>,
    lead: Option<f64>,
    /// The first of them once more, of more pictures ([`SLOWLY`]), and the last times it is the
    /// mean of.
    slow: Option<f64>,
    lately: VecDeque<f64>,
    /// The farthest the camera went in a whole step of the last ones ([`LEAP`]); not known after a
    /// cut.
    farthest: Option<f32>,
    /// When, and which moment of the title, was shown last; and the title's seconds a second.
    shown: Option<(f64, f64)>,
    rate: f64,
    /// How many steps behind the moment shown is when a picture comes, at least; and how many more
    /// are kept in hand for one that comes late.
    behind: f64,
    in_hand: f64,
    /// Which of the rules for fast turns apply, and the longest step of the title's world in a frame
    /// (seconds).
    rules: Rules,
    world: f64,
    /// How far from the eye what the camera follows is (metres).
    pub follow: f32,
    /// The presenter's interval, whether the title keeps up with it by itself, and for how many
    /// pictures in a row it has come that quickly.
    wanted: f64,
    enough: bool,
    quick: u32,
    counts: Counts,
}

impl Timeline {
    /// `per_second`: how many pictures the presenter shows. `behind`: how many steps before a new
    /// picture's own moment the moment shown is when it comes: 0 shows what is newest and carries
    /// pictures farthest, 1 never carries one on, however late the next is. What is more than 1 is
    /// kept in hand: so many steps before the picture's own moment the moment shown is when the
    /// next picture is expected, and it goes on from there while that one is late.
    pub fn new(per_second: f64, behind: f64, follow: f32) -> Timeline {
        Timeline {
            frames: VecDeque::new(),
            next: 0,
            picture: None,
            older: None,
            interval: None,
            lead: None,
            slow: None,
            lately: VecDeque::new(),
            farthest: None,
            shown: None,
            rate: 0.0,
            behind: behind.clamp(0.0, 1.0),
            in_hand: (behind - 1.0).clamp(0.0, IN_HAND),
            rules: Rules::ALL,
            world: STEP[1],
            follow,
            wanted: 1.0 / per_second,
            enough: false,
            quick: 0,
            counts: Counts::default(),
        }
    }

    /// From now on with `rules` of those for fast turns, for a title whose world moves on by
    /// `world` seconds in a frame at most.
    pub fn rule(&mut self, rules: Rules, world: f64) {
        (self.rules, self.world) = (rules, world.clamp(STEP[0], 1.0));
    }

    /// The title handed a frame over at `now`, drawn with the camera `view` (`None`: not known).
    /// `carried`: the planes to carry its picture with were kept. Returns its number.
    pub fn handed_over(&mut self, now: f64, view: Option<View>, carried: bool) -> u64 {
        let last = self.frames.back().copied();
        let step = last.map_or(STEP[1], |l| step_of(now - l.at));
        let stick = (self.world, self.follow, self.farthest);
        let stick = self.rules.rate.then_some(stick);
        let views = last.and_then(|l| l.view).zip(view);
        let cut = match views {
            Some((a, b)) => is_cut(&a, &b, stick),
            // Known on one side only: nothing to go along.
            None => last.is_some_and(|l| l.view.is_some()) != view.is_some(),
        };
        // Of a frame that came soon, as far as it would have gone in a whole step.
        let part = last.map_or(1.0, |l| {
            (now - l.at).clamp(STEP[0], self.world) / self.world
        });
        self.farthest = views.filter(|_| !cut).map(|(a, b)| {
            let way = way_of(&a, &b, self.follow) / part as f32;
            way.max(self.farthest.unwrap_or(0.0) * FORGET)
        });
        let joined = carried && !cut && last.is_some_and(|l| now - l.at < PAUSE);
        let number = self.next;
        self.next += 1;
        self.counts.frames += 1;
        self.counts.cuts += u32::from(cut && last.is_some());
        self.counts.flat += u32::from(!carried);
        let title = last.map_or(0.0, |l| l.title) + step;
        self.frames.push_back(Frame {
            number,
            at: now,
            title,
            step,
            view,
            follow: self.follow,
            carried,
            joined,
        });
        while self.frames.len() > KEPT {
            self.frames.pop_front();
        }
        number
    }

    fn frame(&self, number: u64) -> Option<&Frame> {
        self.frames.iter().find(|f| f.number == number)
    }

    /// The planes of frame `number` were not kept after all.
    pub fn not_carried(&mut self, number: u64) {
        if let Some(f) = self
            .frames
            .iter_mut()
            .find(|f| f.number == number && f.carried)
        {
            (f.carried, f.joined) = (false, false);
            self.counts.flat += 1;
        }
    }

    /// Whether the picture of frame `number` can be carried, and then what its flow pass needs: the
    /// way to the camera of the frame before (`ahead` -1), which its motion vectors are measured
    /// against, and one over the distance of a depth of 0 and what a depth of 1 adds to it.
    pub fn flow_of(&self, number: u64) -> Option<(Warp, [f32; 2])> {
        let frame = self.frame(number).filter(|f| f.carried)?;
        // Without a camera only the order of the distances counts.
        let depth = frame.view.map_or([0.0, 10.0], |v| {
            let far = v.inverse_distance(0.0);
            [far, v.inverse_distance(1.0) - far]
        });
        Some((self.before(number), depth))
    }

    /// The picture of frame `number` can be shown from `now` on.
    pub fn arrived(&mut self, now: f64, number: u64) {
        if self.picture.is_some_and(|p| number <= p.0) {
            return;
        }
        let mean =
            |old: Option<f64>, new: f64| Some(old.map_or(new, |old| old + FOLLOW * (new - old)));
        match self.picture {
            Some((_, last)) if now - last < PAUSE => {
                self.interval = mean(self.interval, now - last);
                self.slow = Some(self.slowly(now - last));
            }
            _ => {
                (self.interval, self.slow) = (None, None);
                self.lately.clear();
            }
        }
        let bound = self.wanted * ENOUGH[usize::from(self.enough)];
        let quick = self.interval.is_some_and(|i| i < bound);
        self.quick = if quick { self.quick + 1 } else { 0 };
        self.enough = quick && (self.enough || self.quick >= IN_A_ROW);
        if let Some(at) = self.frame(number).map(|f| f.at) {
            self.lead = mean(self.lead, now - at);
        }
        let before = self.picture.replace((number, now)).map(|p| p.0);
        self.older = before.filter(|b| b + 1 == number);
        // The frame before the older picture is still needed, for the way back to its camera.
        while self.frames.front().is_some_and(|f| f.number + 2 < number) {
            self.frames.pop_front();
        }
    }

    /// The mean the moment's speed goes by, with a picture that came `after` the one before.
    fn slowly(&mut self, after: f64) -> f64 {
        let Some(slow) = self.slow else {
            return after;
        };
        let (many, times) = OTHER_PACE;
        self.lately.push_back(after);
        while self.lately.len() > many {
            self.lately.pop_front();
        }
        let all = |other: &dyn Fn(f64) -> bool| {
            self.lately.len() == many && self.lately.iter().all(|&t| other(t))
        };
        if all(&|t| t > slow * times) || all(&|t| t * times < slow) {
            return self.lately.iter().sum::<f64>() / many as f64;
        }
        slow + SLOWLY * (after - slow)
    }

    /// The mean time from one picture to the next, and from a frame handed over to its picture.
    pub fn means(&self) -> Option<(f64, f64)> {
        Some((self.interval?, self.lead?))
    }

    pub fn take_counts(&mut self) -> Counts {
        std::mem::take(&mut self.counts)
    }

    /// Whether the newest picture is shown as it comes: it cannot be carried to other moments, or
    /// the title shows enough by itself.
    pub fn is_flat(&self) -> bool {
        let Some((number, _)) = self.picture else {
            return false;
        };
        self.enough || self.frame(number).is_none_or(|f| !f.carried)
    }

    /// What to show at `now`; `None` while there is no picture. That is the newest picture, or the
    /// one before it while the moment shown has not come to its end.
    pub fn show(&mut self, now: f64) -> Option<Shown> {
        let (newest, came) = self.picture?;
        let flat = |number| {
            Some(Shown {
                number,
                ahead: 0.0,
                warp: None,
                before: None,
                back: Warp::straight(-1.0),
            })
        };
        let Some(&picture) = self.frame(newest) else {
            return flat(newest);
        };
        if self.enough || !picture.carried {
            self.shown = Some((now, picture.title));
            return flat(newest);
        }
        // The moments the picture can show: to the camera before it, and to the next one if the
        // title has handed that frame over already. The older one shows what lies before them: a
        // picture that comes early does not make the moment jump to where its own begin.
        let next = self.frame(newest + 1).filter(|f| f.joined).copied();
        let older = self.older.filter(|_| picture.joined);
        let older = older.and_then(|n| self.frame(n)).filter(|f| f.carried);
        let older = older.copied();
        let from = |f: &Frame| if f.joined { f.title - f.step } else { f.title };
        let first = from(older.as_ref().unwrap_or(&picture));
        // Beyond the picture by twice what was asked for while the next one is late, and by no
        // more than a step.
        let beyond = (2.0 - 2.0 * self.behind).min(1.0);
        let last = picture.title + beyond * next.map_or(0.0, |f| f.step);
        let to = match (self.shown, self.means()) {
            (Some((then, shown)), Some((interval, lead))) => {
                let passed = (now - then).max(0.0);
                // The later a frame is handed over before its picture comes, the more must stay
                // behind: beyond the picture there is no camera until then.
                let behind = (1.0 - lead / interval).clamp(self.behind, 1.0);
                let comes = match next {
                    Some(f) => f.at + lead,
                    None => (came + interval).max(now + lead),
                };
                let goal = picture.title + (1.0 - behind) * next.map_or(picture.step, |f| f.step);
                if self.rules.steady {
                    // A step of the title for each of its pictures, as they come on average: where
                    // the moment is on that way if it is what was kept in hand short of the goal
                    // when the next picture is expected. Whatever is left to there, the speed stays
                    // near the title's: nothing is made up for as the time runs out. A picture that
                    // is not even on its way when it should be there is expected an interval late
                    // at most: the moment comes to the newest picture when the title stands.
                    let speed = picture.step / self.slow.unwrap_or(interval);
                    let comes = comes.min(came + 2.0 * interval);
                    let due = goal - self.in_hand * picture.step - (comes - now) * speed;
                    // After a pause it begins where it should be.
                    if passed > interval {
                        self.rate = speed;
                        due
                    } else {
                        let off = (due - shown - speed * passed) / picture.step;
                        let nearer = (TOWARDS[0] * off).clamp(-TOWARDS[1], TOWARDS[1]);
                        self.rate = speed * (1.0 + nearer);
                        shown + self.rate * passed
                    }
                } else {
                    let left = (goal - shown).max(0.0);
                    let wanted = left / (comes - then).max(passed).max(1.0 / 60.0);
                    self.rate += (wanted - self.rate) * (1.0 - (-passed / interval).exp());
                    shown + self.rate * passed
                }
            }
            _ => picture.title,
        };
        // Never backwards, but never what the picture cannot show either.
        let to = to
            .max(self.shown.map_or(f64::MIN, |s| s.1))
            .clamp(first, last);
        self.shown = Some((now, to));
        let (picture, next) = match older.filter(|f| to <= f.title) {
            Some(older) => (older, Some(picture)),
            None => (picture, next),
        };
        let number = picture.number;
        let since = to - picture.title;
        let ahead = (since / picture.step) as f32;
        // At its own moment the picture is as the title drew it.
        if ahead.abs() < 1.0e-3 {
            return flat(number);
        }
        let last = number.checked_sub(1).and_then(|n| self.frame(n));
        let camera = if since < 0.0 {
            let last = last.and_then(|f| f.view);
            last.zip(picture.view)
                .map(|(a, b)| a.toward(&b, 1.0 + ahead))
        } else {
            let step = next.map_or(picture.step, |f| f.step);
            let next = next.and_then(|f| f.view);
            picture
                .view
                .zip(next)
                .map(|(a, b)| a.toward(&b, (since / step) as f32))
        };
        let warp = |from: &Frame, ahead: f32| match (from.view, camera) {
            (Some(view), Some(to)) => Warp::new(&view, &to, ahead, from.follow),
            _ => Warp::straight(ahead),
        };
        let back = self.before(number);
        let before = last.filter(|f| since < 0.0 && f.carried);
        let before = before.map(|f| [back, warp(f, 1.0 + ahead)]);
        Some(Shown {
            number,
            ahead,
            warp: Some(warp(&picture, ahead)),
            before,
            back,
        })
    }

    /// What carries the picture of frame `number` to the camera of the frame before (`ahead` -1),
    /// which its motion vectors are measured against.
    fn before(&self, number: u64) -> Warp {
        let seen = |n: u64| self.frame(n).and_then(|f| Some((f.view?, f.follow)));
        match (seen(number), number.checked_sub(1).and_then(seen)) {
            (Some((now, follow)), Some((was, _))) => Warp::new(&now, &was, -1.0, follow),
            _ => Warp::straight(-1.0),
        }
    }
}

/// When to show the next picture: `per_second`, whatever the title does. A picture that cannot be
/// carried on (menus, movies) is shown as soon as it comes instead, as the title's present does.
#[derive(Debug)]
pub struct Pacer {
    interval: f64,
    next: f64,
    last: f64,
}

/// A picture that came this much before its time may go at once.
const EARLY: f64 = 0.004;

impl Pacer {
    pub fn new(per_second: f64) -> Pacer {
        Pacer {
            interval: 1.0 / per_second,
            next: 0.0,
            last: f64::MIN,
        }
    }

    pub fn interval(&self) -> f64 {
        self.interval
    }

    /// When the next picture is due; `waiting`: a new picture that cannot be carried on waits.
    pub fn due(&self, waiting: bool) -> f64 {
        if waiting {
            (self.last + self.interval - EARLY).min(self.next)
        } else {
            self.next
        }
    }

    /// A picture went at `now`: the time it stands for (even steps apart), and the next one is due
    /// a step after. After a long wait the steps start again from now.
    pub fn went(&mut self, now: f64) -> f64 {
        let at = if (now - self.next).abs() < self.interval * 0.75 {
            self.next
        } else {
            now
        };
        self.last = now;
        self.next = at + self.interval;
        at
    }
}

#[cfg(test)]
mod tests {
    use super::super::view::add_scaled;
    use super::super::view::tests::camera;
    use super::*;

    /// A camera that turns at a steady rate as the title's time passes.
    fn turning(title: f64) -> View {
        camera([0.0, 0.0, 2.0], 0.8 * title as f32, 0.0)
    }

    struct Run {
        /// How much of the title's time each picture shown moved on.
        moved: Vec<f64>,
        /// How far ahead of its picture each was (steps).
        ahead: Vec<f64>,
    }

    /// Runs a timeline over frames that come `intervals` apart, each handed over `lead` seconds
    /// before its picture is there, shown 30 times a second.
    fn run(intervals: &[f64], lead: f64, behind: f64) -> Run {
        run_as(intervals, &|_| lead, behind, Rules::ALL)
    }

    /// The same with the rules `rules`, the frame `n` handed over `lead(n)` seconds before its
    /// picture is there.
    fn run_as(intervals: &[f64], lead: &dyn Fn(usize) -> f64, behind: f64, rules: Rules) -> Run {
        let (mut line, mut pacer) = (Timeline::new(30.0, behind, 4.0), Pacer::new(30.0));
        line.rule(rules, STEP[1]);
        let (mut at, mut title) = (1.0, 0.0);
        let frames: Vec<(f64, f64)> = intervals
            .iter()
            .map(|&i| {
                at += i;
                title += step_of(i);
                (at, title)
            })
            .collect();
        // In the order of the frames, whatever their leads.
        let mut handed = vec![];
        for (n, frame) in frames.iter().enumerate() {
            let last = handed.last().map_or(0.0, |h| h + 0.02);
            handed.push((frame.0 - lead(n)).max(last).min(frame.0));
        }
        let (mut over, mut there) = (0, 0);
        let (mut run, mut before) = (
            Run {
                moved: vec![],
                ahead: vec![],
            },
            None::<f64>,
        );
        let mut now = handed[0];
        while now < at {
            now = pacer.due(false).max(now);
            while over < frames.len() && handed[over] <= now {
                line.handed_over(handed[over], Some(turning(frames[over].1)), true);
                over += 1;
            }
            while there < frames.len() && frames[there].0 <= now {
                line.arrived(frames[there].0, there as u64);
                there += 1;
            }
            let Some(shown) = line.show(pacer.went(now)) else {
                continue;
            };
            let moment = line.shown.expect("just shown").1;
            if let Some(b) = before.replace(moment) {
                run.moved.push(moment - b);
            }
            run.ahead.push(f64::from(shown.ahead));
        }
        run
    }

    fn mean(v: &[f64]) -> f64 {
        v.iter().sum::<f64>() / v.len() as f64
    }

    /// The share of pictures that moved less than half or more than one and a half times the mean.
    fn uneven(moved: &[f64]) -> f64 {
        moved
            .iter()
            .filter(|&&m| (m - mean(moved)).abs() > 0.5 * mean(moved))
            .count() as f64
            / moved.len() as f64
    }

    /// Whatever the title does (frames in any rhythm, pictures and planes that never come, cuts, a
    /// stop): the moment shown never goes back, is one the pictures can show, and once the title
    /// stops its last picture is shown as it is.
    #[test]
    fn whatever_the_title_does_the_moment_shown_is_a_possible_one() {
        // With more than a step behind the moments lie before the pictures all the same.
        let all = [1.0, 0.8, 0.5, 0.0];
        for (rules, behinds) in [
            (Rules::ALL, all),
            (Rules::OLD, all),
            (Rules::ALL, [1.35; 4]),
        ] {
            whatever_it_does(rules, behinds);
        }
    }

    fn whatever_it_does(rules: Rules, behinds: [f64; 4]) {
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 40) as f64 / (1u64 << 24) as f64
        };
        for round in 0..300 {
            let behind = behinds[round % 4];
            let (mut line, mut pacer) = (Timeline::new(30.0, behind, 4.0), Pacer::new(30.0));
            line.rule(rules, STEP[1]);
            let (typical, lead) = (0.03 + 0.4 * next(), 0.7 * next());
            let mut at = 1.0;
            let mut turned = 0.0;
            let mut frames = vec![];
            for number in 0..60u64 {
                at += typical * (0.2 + 2.0 * next()) + if next() < 0.03 { 3.0 } else { 0.0 };
                turned += if next() < 0.05 { 2.0 } else { 0.05 };
                let (planes, lost, late) = (next() > 0.05, next() < 0.07, 0.3 * lead * next());
                frames.push((
                    number,
                    at,
                    at + lead + late,
                    turned,
                    planes,
                    lost && number < 59,
                ));
            }
            let end = frames.last().map_or(0.0, |f| f.2) + 4.0;
            let (mut over, mut now, mut before) = (0, 1.0, f64::MIN);
            let mut came = vec![false; frames.len()];
            let mut last = None;
            while now < end {
                now = pacer.due(false).max(now);
                while over < frames.len() && frames[over].1 <= now {
                    let (number, at, _, turned, planes, _) = frames[over];
                    let view = camera([0.0, 0.0, 2.0], turned, 0.0);
                    assert_eq!(line.handed_over(at, Some(view), planes), number);
                    over += 1;
                }
                for f in &frames[..over] {
                    if f.2 <= now && !f.5 && !came[f.0 as usize] {
                        came[f.0 as usize] = true;
                        line.arrived(f.2, f.0);
                    }
                }
                let Some(shown) = line.show(pacer.went(now)) else {
                    continue;
                };
                let moment = line.shown.expect("just shown").1;
                // The next step may be twice as long as the last.
                let most = if behind >= 1.0 { 0.0 } else { 2.0 };
                let what =
                    format!("{rules:?}, round {round}, behind {behind}, at {now:.3}: {shown:?}");
                assert!(shown.ahead.is_finite(), "{what}");
                assert!((-1.001..=most + 0.001).contains(&shown.ahead), "{what}");
                assert!(shown.before.is_none() || shown.ahead < 0.0, "{what}");
                assert!(
                    moment >= before - 1e-9,
                    "back by {}: {what}",
                    before - moment
                );
                before = moment;
                last = Some((shown.number, shown.ahead));
            }
            // It comes to rest there ever more slowly.
            let (number, ahead) = last.expect("something was shown");
            assert_eq!(number, 59, "{rules:?}, round {round}, behind {behind}");
            assert!(
                ahead.abs() < 0.05,
                "round {round}, behind {behind}: {ahead}"
            );
        }
    }

    #[test]
    fn even_frames_are_shown_evenly_half_a_step_around_each_picture() {
        for per_second in [6.0, 10.0, 15.0] {
            for lead in [1.0, 1.5] {
                let run = run(&vec![1.0 / per_second; 60], lead / per_second, 0.5);
                let settled = &run.moved[run.moved.len() / 3..];
                assert!(uneven(settled) < 0.02, "{per_second}: {}", uneven(settled));
                let want = (per_second / 15.0) / 30.0;
                assert!(
                    (mean(settled) / want - 1.0).abs() < 0.03,
                    "{per_second}: {}",
                    mean(settled)
                );
                let ahead = &run.ahead[run.ahead.len() / 3..];
                assert!(
                    ahead.iter().all(|a| (-0.65..=0.65).contains(a)),
                    "{per_second}: {ahead:?}"
                );
            }
        }
    }

    /// Frames that come 60 to 140 ms apart in turn: held, every picture would move 0 or a whole step.
    #[test]
    fn uneven_frames_are_shown_nearly_evenly() {
        let intervals: Vec<f64> = (0..120).map(|i| [0.06, 0.14, 0.09, 0.11][i % 4]).collect();
        let run = run(&intervals, 0.1, 0.5);
        assert!(
            uneven(&run.moved[60..]) < 0.05,
            "{}",
            uneven(&run.moved[60..])
        );
        assert!(run.moved.iter().all(|&m| m >= 0.0), "never backwards");
    }

    /// A frame handed over only just before its picture comes: no camera beyond the picture is
    /// known, so none is shown, and the moments stay on the way to it.
    #[test]
    fn without_the_next_camera_nothing_is_carried_on() {
        let run = run(&[0.1; 80], 0.004, 0.5);
        let ahead = &run.ahead[run.ahead.len() / 3..];
        assert!(
            ahead.iter().all(|&a| (-1.0..=0.0).contains(&a)),
            "{ahead:?}"
        );
        let settled = &run.moved[run.moved.len() / 3..];
        assert!(uneven(settled) < 0.05, "{}", uneven(settled));
    }

    /// A frame that takes half a second: the picture goes on slower, stands, and moves on from there.
    #[test]
    fn a_hitch_slows_the_picture_down_without_a_jump() {
        let mut intervals = vec![0.1; 40];
        intervals[20] = 0.5;
        let run = run(&intervals, 0.1, 0.5);
        assert!(
            run.moved.iter().all(|&m| (0.0..0.05).contains(&m)),
            "no jump of a step (0.067)"
        );
        assert!(run.ahead.iter().all(|a| (-1.0..=1.0).contains(a)));
    }

    /// A picture that comes early: what lies between the two before it is still shown to its end,
    /// only faster. Shown by the newest alone, the moment would jump to where that begins.
    #[test]
    fn an_early_picture_does_not_make_the_moment_jump() {
        for behind in [1.0, 0.8] {
            for early in [0.05, 0.1, 0.2] {
                let mut intervals = vec![0.4; 24];
                intervals[15] = early;
                let run = run(&intervals, 0.4, behind);
                let settled = &run.moved[90..];
                let most = settled.iter().fold(0.0f64, |most, &m| most.max(m)) / mean(settled);
                assert!(most < 3.0, "{behind}, {early} s: {most:.1} times the mean");
            }
        }
    }

    /// Pictures that take about as long as a phone does for them, in milliseconds: half a second for
    /// most, and now and then a second.
    #[test]
    fn frames_as_uneven_as_a_phones_are_shown_without_jumps() {
        let took = [
            468, 451, 709, 482, 455, 433, 811, 442, 462, 517, 398, 466, 1204, 402, 377, 541, 463,
            480, 316, 902, 385, 474, 449, 610, 391, 455, 472, 538, 344, 760, 418, 467,
        ];
        let intervals: Vec<f64> = (0..5)
            .flat_map(|_| took)
            .map(|ms: u32| f64::from(ms) / 1000.0)
            .collect();
        let run = run(&intervals, mean(&intervals), 1.0);
        let settled = &run.moved[60..];
        let jumps = settled.iter().filter(|&&m| m > 3.0 * mean(settled));
        let share = jumps.count() as f64 / settled.len() as f64;
        assert!(share < 0.002, "{:.2} % are jumps", 100.0 * share);
    }

    /// A whole step behind, every moment lies between two pictures, though some come late: there
    /// the last one stands until the next is there. Most of the time it moves all the same.
    #[test]
    fn a_whole_step_behind_nothing_is_carried_on() {
        let intervals: Vec<f64> = (0..200)
            .map(|i| [0.2, 0.31, 0.17, 0.2, 0.24, 0.15][i % 6])
            .collect();
        for lead in [0.05, 0.2, 0.3] {
            let run = run(&intervals, lead, 1.0);
            let ahead = &run.ahead[30..];
            assert!(ahead.iter().all(|a| (-1.0..=0.0).contains(a)), "{ahead:?}");
            let moved = &run.moved[30..];
            let stands = moved.iter().filter(|&&m| m == 0.0).count();
            assert!(stands * 5 < moved.len(), "{stands} of {}", moved.len());
            assert!(moved.iter().all(|&m| (0.0..0.04).contains(&m)), "no jump");
        }
    }

    #[test]
    fn the_camera_shown_is_on_the_way_between_the_titles() {
        let mut line = Timeline::new(30.0, 0.5, 4.0);
        for i in 0..12 {
            let at = 1.0 + f64::from(i) * 0.1;
            line.handed_over(at, Some(turning(f64::from(i) * STEP[1])), true);
            if i > 0 {
                line.arrived(at, i as u64 - 1);
            }
            for k in 0..3 {
                line.show(at + 0.01 + f64::from(k) * 0.033);
            }
        }
        let shown = line.show(2.2).expect("a picture");
        let (warp, ahead) = (shown.warp.expect("carried"), shown.ahead);
        assert_eq!(shown.number, 10);
        assert!(ahead.abs() > 0.05 && ahead.abs() < 1.0, "{ahead}");
        let (from, to) = (
            turning(10.0 * STEP[1]),
            turning((10.0 + f64::from(ahead)) * STEP[1]),
        );
        let want = Warp::new(&from, &to, ahead, 4.0);
        for (got, want) in warp.rows.iter().flatten().zip(want.rows.iter().flatten()) {
            assert!((got - want).abs() < 1e-3, "{got}, not {want}");
        }
        // On the way to the picture, the one before is found by the way its motion vectors go, one
        // step back, and goes on from there itself.
        let (at, k) = (2.2 + 1.0 / 30.0, 11);
        line.handed_over(at, Some(turning(12.0 * STEP[1])), true);
        line.arrived(at, k);
        let shown = line.show(at + 0.001).expect("a picture");
        assert!(shown.number == k && shown.ahead < 0.0, "{shown:?}");
        let (before, depth) = line.flow_of(k).expect("carried");
        let [back, on] = shown.before.expect("the one before helps");
        assert_eq!(back, before);
        assert!((on.ahead - 1.0 - shown.ahead).abs() < 1e-6, "{on:?}");
        assert_eq!(before.ahead, -1.0);
        assert!(
            (depth[0] - 1.0 / 5000.0).abs() < 1e-6 && (depth[0] + depth[1] - 10.0).abs() < 1e-4
        );
        let (at, _) = before.camera(
            [0.5, 0.5],
            super::super::warp::Flow {
                near: 0.1,
                ..Default::default()
            },
        );
        assert!(
            at[0] < 0.5,
            "turning left, the picture's middle was farther left before: {at:?}"
        );
    }

    /// A title that shows as many frames as the presenter wants is left alone; one that falls behind
    /// is helped again only when it is clearly slower.
    #[test]
    fn a_title_that_keeps_up_is_shown_as_it_is() {
        let mut line = Timeline::new(30.0, 0.5, 4.0);
        let (mut at, mut number, mut title) = (1.0, 0u64, 0.0);
        for (interval, flat, times) in [
            (0.033, true, 30),
            (0.040, true, 30),
            (0.050, false, 30),
            (0.040, false, 30),
            // A few that catch up after a slow one are not many.
            (0.400, false, 1),
            (0.010, false, 10),
        ] {
            let mut carried = 0;
            for n in 0..times {
                at += interval;
                title += step_of(interval);
                line.handed_over(at, Some(turning(title)), true);
                line.arrived(at + 0.01, number);
                number += 1;
                let shown = line.show(at + 0.02).expect("a picture");
                carried += u32::from(n + 5 >= times && shown.warp.is_some());
            }
            assert_eq!(line.is_flat(), flat, "{interval} s a frame");
            // Of the last five, each as it comes, or most at another moment than their own.
            let fits = if flat {
                carried == 0
            } else {
                carried * 2 > times.min(5)
            };
            assert!(fits, "{interval} s a frame: {carried} carried");
        }
        assert_eq!(line.take_counts().flat, 0, "they could all be carried");
    }

    /// Nothing leads over a cut: the picture before it stays as it is, and the one after starts
    /// at its own moment.
    #[test]
    fn nothing_is_shown_between_two_shots() {
        let mut line = Timeline::new(30.0, 0.5, 4.0);
        // A lens that jumps is a cut too.
        let a = turning(0.0);
        for stick in [None, Some((STEP[1], 4.0, None))] {
            assert!(is_cut(
                &a,
                &View {
                    tan_y: a.tan_y * 0.8,
                    ..a
                },
                stick
            ));
            assert!(!is_cut(
                &a,
                &View {
                    tan_y: a.tan_y * 0.95,
                    ..turning(0.066)
                },
                stick
            ));
        }
        let elsewhere = View {
            eye: add_scaled(turning(0.0).eye, [1.0, 0.0, 0.0], 50.0),
            ..turning(0.0)
        };
        for i in 0..8u64 {
            let at = 1.0 + i as f64 * 0.1;
            let view = if i < 6 {
                turning(i as f64 * STEP[1])
            } else {
                elsewhere
            };
            line.handed_over(at, Some(view), true);
            if i > 0 {
                line.arrived(at + 0.05, i - 1);
                for k in 0..3 {
                    let shown = line
                        .show(at + 0.05 + f64::from(k) * 0.03)
                        .expect("a picture");
                    match shown.number {
                        5 => assert!(shown.ahead <= 0.0, "the next camera is of another shot"),
                        6 => assert!(shown.ahead >= 0.0, "so is the one before"),
                        _ => {}
                    }
                }
            }
        }
        assert_eq!(
            line.take_counts(),
            Counts {
                frames: 8,
                cuts: 1,
                flat: 0
            }
        );
    }

    #[test]
    fn a_picture_without_planes_is_shown_as_it_is() {
        let mut line = Timeline::new(30.0, 0.5, 4.0);
        assert_eq!(line.show(0.5), None);
        for i in 0..5u64 {
            line.handed_over(1.0 + i as f64 * 0.033, None, false);
            line.arrived(1.02 + i as f64 * 0.033, i);
            assert!(line.is_flat());
            let shown = line.show(1.021 + i as f64 * 0.033);
            assert_eq!(
                shown,
                Some(Shown {
                    number: i,
                    ahead: 0.0,
                    warp: None,
                    before: None,
                    back: Warp::straight(-1.0),
                })
            );
        }
        // Planes but no camera: carried in a straight line.
        for i in 5..12u64 {
            line.handed_over(1.0 + i as f64 * 0.1, None, true);
            line.arrived(1.05 + i as f64 * 0.1, i);
        }
        let shown = line.show(2.17).expect("a picture");
        assert!(shown.warp.is_none_or(|w| w.rows == Warp::STILL.rows));
        assert!(!line.is_flat());
    }

    /// The planes of a frame were announced and then not kept.
    #[test]
    fn a_frame_whose_planes_were_lost_is_shown_as_it_is() {
        let mut line = Timeline::new(30.0, 0.5, 4.0);
        for i in 0..6u64 {
            let at = 1.0 + i as f64 * 0.1;
            line.handed_over(at, Some(turning(i as f64 * STEP[1])), true);
            if i == 4 {
                line.not_carried(4);
                line.not_carried(4);
            }
            assert_eq!(line.flow_of(i).is_some(), i != 4);
            line.arrived(at + 0.05, i);
            assert_eq!(line.is_flat(), i == 4);
            line.show(at + 0.051);
        }
        assert_eq!(line.take_counts().flat, 1);
        // Nothing of it helps the one after.
        assert!(
            line.show(1.56)
                .is_some_and(|s| s.number == 5 && s.before.is_none())
        );
    }

    /// A picture that never comes (no room for it) does not hold up the ones after it.
    #[test]
    fn a_picture_left_out_is_passed_over() {
        let mut line = Timeline::new(30.0, 0.5, 4.0);
        for i in 0..20u64 {
            let at = 1.0 + i as f64 * 0.1;
            line.handed_over(at, Some(turning(i as f64 * STEP[1])), true);
            if i > 1 && i % 5 != 0 {
                line.arrived(at + 0.02, i - 1);
            }
            if let Some(shown) = line.show(at + 0.03) {
                assert!(shown.number + 3 > i, "{} at {i}", shown.number);
            }
        }
    }

    /// The times between the title's pictures while its camera turns and new scenery is loaded, as
    /// uneven as on the phone (ms).
    const TURNING: [u32; 19] = [
        300, 333, 267, 433, 367, 300, 633, 267, 333, 467, 300, 367, 267, 533, 333, 300, 433, 267,
        367,
    ];

    /// A minute of such pictures, each handed over about 400 ms before it is there, give or take 90.
    fn while_turning(behind: f64, rules: Rules) -> Run {
        let intervals: Vec<f64> = (0..9)
            .flat_map(|_| TURNING)
            .map(|ms| f64::from(ms) / 1000.0)
            .collect();
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let leads: Vec<f64> = (intervals.iter())
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                0.31 + 0.18 * ((seed >> 40) as f64 / (1u64 << 24) as f64)
            })
            .collect();
        run_as(&intervals, &|n| leads[n], behind, rules)
    }

    /// How often the view stood for 100 ms and more: three pictures shown in a row or more that
    /// moved nothing.
    fn stands(moved: &[f64]) -> usize {
        let runs = moved.split(|&m| m > 0.0);
        runs.filter(|still| still.len() >= 3).count()
    }

    /// The longest steps of the view over its shortest: those only one in twenty is longer than, over
    /// those only one in twenty is shorter than, of the pictures that moved.
    fn swell(moved: &[f64]) -> f64 {
        let mut steps: Vec<f64> = moved.iter().copied().filter(|&m| m > 0.0).collect();
        steps.sort_by(f64::total_cmp);
        steps[steps.len() * 19 / 20] / steps[steps.len() / 20]
    }

    /// Pictures that come unevenly, as they do while the camera turns: the view goes on at one
    /// speed. It neither runs faster and faster towards each picture, to fall back at the next, nor
    /// stands when one is late; with something kept in hand it never stands at all. Before, it
    /// stood at every other picture.
    #[test]
    fn late_pictures_do_not_stop_the_view() {
        let old = while_turning(1.0, Rules::OLD);
        let (old_stands, old_swell) = (stands(&old.moved[60..]), swell(&old.moved[60..]));
        println!("as before: {old_stands} stands, steps swell {old_swell:.2} times");
        assert!(
            old_stands > 15 && old_swell > 2.5,
            "{old_stands}, {old_swell}"
        );
        for (behind, most) in [(1.0, old_stands / 2), (1.25, 4), (1.35, 1)] {
            let run = while_turning(behind, Rules::ALL);
            let (stands, swell) = (stands(&run.moved[60..]), swell(&run.moved[60..]));
            println!("{behind} behind: {stands} stands, steps swell {swell:.2} times");
            assert!(
                stands <= most,
                "{behind} behind: the view stood {stands} times"
            );
            assert!(swell < 1.6, "{behind} behind: steps swell {swell} times");
            assert!(
                run.ahead.iter().all(|a| (-1.0..=0.0).contains(a)),
                "between two pictures"
            );
        }
    }

    /// One picture among even ones takes 150 ms longer than the others, and nothing tells before it
    /// is there. With something kept in hand the view is still on its way when it comes. Before, the
    /// view had reached the picture before and stood there, as it does with nothing in hand.
    #[test]
    fn a_picture_that_comes_late_finds_the_view_on_its_way() {
        let mut intervals = vec![0.3; 60];
        (intervals[40], intervals[41]) = (0.45, 0.15);
        let lead = |n: usize| if n == 40 { 0.55 } else { 0.4 };
        for rules in [Rules::OLD, Rules::ALL] {
            let run = run_as(&intervals, &lead, 1.0, rules);
            assert_eq!(stands(&run.moved[150..]), 1, "{rules:?}: it stands");
        }
        let run = run_as(&intervals, &lead, 1.35, Rules::ALL);
        let settled = &run.moved[150..];
        assert_eq!(stands(settled), 0);
        // Nor does it make up for it in a hurry.
        let most = settled.iter().fold(0.0f64, |most, &m| most.max(m));
        assert!(
            most < 1.3 * mean(settled),
            "{} times the mean",
            most / mean(settled)
        );
    }

    /// The title stands (it loads): the view comes to its newest picture and rests there, also with
    /// something kept in hand; and it goes on from there without a jump.
    #[test]
    fn a_title_that_stands_is_shown_to_its_newest_picture() {
        let mut intervals = vec![0.3; 50];
        intervals[30] = 1.6;
        for behind in [1.0, 1.35] {
            let run = run_as(&intervals, &|_| 0.4, behind, Rules::ALL);
            let step = STEP[1];
            let at_rest = run
                .ahead
                .windows(30)
                .any(|w| w.iter().all(|a| a.abs() < 0.02));
            assert!(
                at_rest,
                "{behind} behind: it never came to the newest picture"
            );
            let most = run.moved.iter().fold(0.0f64, |most, &m| most.max(m));
            assert!(
                most < 0.3 * step,
                "{behind} behind: a jump of {} steps",
                most / step
            );
        }
    }

    /// A camera `far` behind what it follows at `about`, turned by `yaw`.
    fn following(about: [f32; 3], yaw: f32, far: f32) -> View {
        let v = camera([0.0; 3], yaw, -0.1);
        View {
            eye: add_scaled(about, v.back, far),
            ..v
        }
    }

    /// At three pictures a second the title turns its camera in one frame as far as the stick does
    /// in a whole step of its world, and the camera goes round what it follows: its eye moves metres
    /// in a fast turn while the boat it follows hardly does. Neither is another shot.
    #[test]
    fn a_turn_of_the_stick_is_no_cut() {
        let world = 0.1;
        let boat = |n: f32| [0.0, 4.0 * n, 1.5];
        // The fastest the stick turns: 6 radians a second, round a boat 9.5 m ahead at 40 m/s.
        let (a, b) = (
            following(boat(0.0), 0.2, 9.5),
            following(boat(1.0), 0.8, 9.5),
        );
        assert!(a.turned(&b) > 0.59 && a.moved(&b) > 8.0);
        assert!(is_cut(&a, &b, None), "it was one before");
        // Whatever distance the timeline takes the boat to be at.
        for follow in [4.0, 9.5, 12.0] {
            assert!(!is_cut(&a, &b, Some((world, follow, None))), "{follow} m");
        }
        // A world that moves on by less in a frame turns the camera by less.
        assert!(is_cut(&a, &b, Some((STEP[1], 9.5, None))));
        // Another place, another way to look or another lens is a cut as before.
        let elsewhere = following([30.0, 0.0, 1.5], 0.25, 9.5);
        let round = following(boat(0.0), 1.2, 9.5);
        let narrow = View {
            tan_y: a.tan_y * 0.7,
            ..a
        };
        for other in [elsewhere, round, narrow] {
            assert!(is_cut(&a, &other, None) && is_cut(&a, &other, Some((world, 9.5, None))));
        }
        // And so the timeline joins the two frames, or does not.
        for (rules, cuts) in [(Rules::ALL, 0), (Rules::OLD, 1)] {
            let mut line = Timeline::new(30.0, 1.0, 9.5);
            line.rule(rules, world);
            line.handed_over(1.0, Some(a), true);
            line.handed_over(1.3, Some(b), true);
            assert_eq!(line.take_counts().cuts, cuts, "{rules:?}");
        }
    }

    /// How many cuts the timeline finds between frames `apart` seconds from each other, seen by
    /// `views`.
    fn cuts(views: &[View], apart: &[f64], (rules, world): (Rules, f64)) -> u32 {
        let mut line = Timeline::new(30.0, 1.0, 4.0);
        line.rule(rules, world);
        let mut at = 1.0;
        for (n, view) in views.iter().enumerate() {
            at += apart[n % apart.len()];
            line.handed_over(at, Some(*view), true);
        }
        line.take_counts().cuts
    }

    /// A film cuts to a camera three metres on and a third of a right angle round: less than a car
    /// goes and a stick turns in a step, so it was joined, and the view slid from one shot into the
    /// other. But the camera before it hardly moved.
    #[test]
    fn a_film_cuts_to_a_camera_near_by() {
        for (rules, world, found) in [
            (Rules::ALL, 0.1, 1),
            (Rules::ALL, STEP[1], 1),
            (Rules::of(11), 0.1, 0),
        ] {
            let shot = |n: usize| {
                let on = 0.05 * n as f32;
                match n < 5 {
                    true => camera([on, 0.0, 1.6], 0.01 * n as f32, 0.0),
                    false => camera([2.5 + on, 2.5, 1.6], 0.45, 0.0),
                }
            };
            let views: Vec<View> = (0..10).map(shot).collect();
            let got = cuts(&views, &[0.3], (rules, world));
            assert_eq!(got, found, "{rules:?}, a world of {world}");
        }
    }

    /// What a camera does in play is no leap: a car sets off as hard as one can and brakes at once,
    /// frames of a fast one come unevenly, the stick turns the camera round it or about its eye,
    /// and a wall behind the player pushes the eye metres on.
    #[test]
    fn a_camera_in_play_does_not_leap() {
        for world in [STEP[1], 0.1, 0.25] {
            // 15 m/s more each second up to 60 m/s, then a wall.
            let (mut along, mut speed, mut views) = (0.0f32, 0.0f32, vec![]);
            for n in 0..80 {
                speed = if n < 70 {
                    (speed + 15.0 * world as f32).min(60.0)
                } else {
                    0.0
                };
                along += speed * world as f32;
                let turn = 1.2 * world as f32 * (n % 7) as f32;
                views.push(following([0.0, along, 1.5], turn, 8.0));
            }
            // The world's step is as long as the frame took, or as it may be at most.
            assert_eq!(cuts(&views, &[0.3], (Rules::ALL, world)), 0, "{world}");
        }
        // Each frame as far as its own time goes, 60 m/s, some of them soon after the one before.
        let apart = [0.25f64, 0.06, 0.22, 0.09, 0.31, 0.12];
        let mut along = 0.0f64;
        let views: Vec<View> = (0..60)
            .map(|n| {
                along += 60.0 * apart[n % apart.len()].min(0.25);
                following([0.0, along as f32, 1.5], 0.0, 8.0)
            })
            .collect();
        assert_eq!(cuts(&views, &apart, (Rules::ALL, 0.25)), 0);
        // The eye 4 m nearer from one frame to the next, and back.
        let pushed = |n: usize| {
            let far = if n % 6 < 3 { 5.0 } else { 1.0 };
            View {
                eye: [0.0, 4.0 - far, 1.6],
                ..camera([0.0; 3], 0.0, 0.0)
            }
        };
        let views: Vec<View> = (0..12).map(pushed).collect();
        let at_player = cuts_at(&views, 0.25);
        assert_eq!(at_player, 0);
    }

    fn cuts_at(views: &[View], world: f64) -> u32 {
        cuts(views, &[0.3], (Rules::ALL, world))
    }

    /// The title comes out of a menu, or of a room, into a street: pictures 40 ms apart, then 300
    /// ms. After four of those the moment goes at their pace. With the slow mean alone it ran to
    /// each picture and stood there, for ten of them and more.
    #[test]
    fn another_pace_is_taken_up_after_a_few_pictures() {
        let quick = 60;
        let intervals: Vec<f64> = (0..quick + 20)
            .map(|n| if n < quick { 0.04 } else { 0.3 })
            .collect();
        let run = run_as(&intervals, &|_| 0.35, 1.0, Rules::ALL);
        // From the fifth slow picture on, thirty a second.
        let after = run.moved.len() - (15.0 * 0.3 * 30.0) as usize;
        let settled = &run.moved[after..run.moved.len() - 8];
        let stands = settled.windows(3).filter(|w| w.iter().all(|&m| m < 1e-6));
        assert_eq!(stands.count(), 0, "{settled:?}");
        // One picture that comes very late alone is not another pace.
        let mut line = Timeline::new(30.0, 1.0, 4.0);
        let mut at = 1.0;
        for n in 0..30u64 {
            line.handed_over(at, Some(turning(0.0)), true);
            at += if n == 20 { 0.9 } else { 0.25 };
            line.arrived(at, n);
            let slow = line.slow.unwrap_or(0.25);
            assert!((0.249..0.32).contains(&slow), "{n}: {slow}");
        }
    }

    #[test]
    fn pictures_are_due_at_even_times_and_start_again_after_a_wait() {
        let mut p = Pacer::new(30.0);
        let first = p.went(10.0);
        assert_eq!(first, 10.0);
        // Woken a little late: the time it stands for stays even.
        let second = p.went(p.due(false) + 0.003);
        assert!((second - (10.0 + 1.0 / 30.0)).abs() < 1e-9);
        assert!((p.due(false) - (10.0 + 2.0 / 30.0)).abs() < 1e-9);
        // The display gave no picture for a while: no burst afterwards.
        assert_eq!(p.went(10.5), 10.5);
        assert!((p.due(false) - (10.5 + 1.0 / 30.0)).abs() < 1e-9);
        // A picture that is shown as it is may go as soon as the last one was up long enough.
        assert!(p.due(true) < p.due(false));
        assert!(p.due(true) >= 10.5 + 1.0 / 30.0 - EARLY - 1e-9);
    }
}
