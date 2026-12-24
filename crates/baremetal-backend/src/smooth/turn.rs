//! `BAREMETAL_SMOOTH=<rate>:<behind>:turn`: the picture shown is turned, just before it goes to the
//! screen, to where the title's camera will point once it has taken in the stick as it stands now.
//!
//! Why. A turn of the stick is in a picture of the title's only after its frame was simulated, drawn
//! and shown: more than half a second at five frames a second. Nothing done to the title's frames
//! shortens that; turning the finished picture does, as a headset does with the turn of a head.
//!
//! How. Each frame handed over has a camera ([`Turn::frame`]) and the stick has a history
//! ([`Turn::stick`]). A rule is learned from the two: what a frame's camera turned by, against what
//! the stick held while the frame was made ([`Rule`]). Until that rule explains the cameras, and
//! whenever it stops doing so (a film, a menu, a mode of the title that steers the camera itself),
//! nothing is turned. With it, the turn the title has not shown yet is known: the part its newer
//! cameras already hold, and the part the stick will still make ([`Turn::lead`]). The picture is
//! turned by that, about the eye and as a whole, and by no more than a share of its width
//! ([`Late::Turn`]): what it cannot show beyond its edge is filled with itself, mirrored and blurred
//! ([`taps`]).
//!
//! What it never does: move the eye, move anything in the picture against anything else, or turn the
//! interface. Times are seconds on one clock, given by the caller, so that tests and made-up runs
//! can drive it.

use super::view::{View, dot};
use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Instant;

/// What the third word of `BAREMETAL_SMOOTH` asks for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Late {
    Off,
    /// Learns and says what it would do, and turns nothing.
    Watch,
    /// Turns the picture by at most this share of its field of view.
    Turn {
        share: f32,
    },
}

/// The share of the field of view a picture is turned by at most, unless the switch says another.
pub const SHARE: f32 = 0.10;
/// And what the switch may say (percent).
pub const SHARES: [f32; 2] = [2.0, 25.0];

impl Late {
    /// `None`: not a word this knows.
    pub fn parse(word: &str) -> Option<Late> {
        match word {
            "watch" => return Some(Late::Watch),
            "turn" => return Some(Late::Turn { share: SHARE }),
            _ => {}
        }
        let percent = word.strip_prefix("turn")?.parse::<f32>().ok()?;
        let share = percent / 100.0;
        (SHARES[0]..=SHARES[1])
            .contains(&percent)
            .then_some(Late::Turn { share })
    }
}

/// The stick is kept for this long (seconds).
const STICKS: f64 = 4.0;
/// So many frames are kept.
const FRAMES: usize = 32;
/// How long before a frame is handed over the title may have read the stick for it (seconds): the
/// rule is learned for each, and the one that explains the cameras best is used.
const READ_BEFORE: [f64; 13] = [
    0.0, 0.05, 0.1, 0.15, 0.2, 0.25, 0.3, 0.35, 0.4, 0.45, 0.5, 0.55, 0.6,
];
/// A stick farther out than this, at its mean over a frame, was moved; below, a frame says nothing
/// about the rule.
const MOVED: f32 = 0.05;
/// And one farther out than this at any moment of the time not shown yet is in use.
const IN_USE: f32 = 0.12;
/// How much of what was learned stays with each frame the stick was moved in.
const KEEP: f64 = 0.92;
/// So many such frames (counted with [`KEEP`]) before the rule is believed.
const ENOUGH: f64 = 6.0;
/// The share of the cameras' turns the rule must explain to be believed, and below which it is not
/// any more.
const EXPLAINS: [f64; 2] = [0.5, 0.7];
/// The same over the last two or three such frames ([`KEEP_LATELY`]): below it the rule is not
/// believed at once, whatever it explained before. A camera that stops listening is known by this.
const EXPLAINS_LATELY: f64 = 0.3;
const KEEP_LATELY: f64 = 0.6;
/// A turn smaller than this (radians) that is on its way to none is none.
const NONE: f64 = 1.0e-4;
/// What the rule did not foresee is taken back over about this long (seconds), never in one step.
const EASE: f64 = 0.15;
/// Without a frame for this many mean intervals the title stands still: nothing more is foreseen.
const STALLED: f64 = 3.0;
/// A camera that turns (radians) or moves (metres) by more than this in a frame is another shot: a
/// film's cut, the look behind. No rule is in that, and no picture is turned towards it.
const CUT: [f32; 2] = [0.5, 8.0];

/// A camera's heading and pitch (radians), with z up as the title has it: counter-clockwise from x,
/// and up from level.
pub fn angles(v: &View) -> [f32; 2] {
    let forward = v.back.map(|x| -x);
    [
        forward[1].atan2(forward[0]),
        forward[2].clamp(-1.0, 1.0).asin(),
    ]
}

/// `a - b` for headings: the short way round.
fn around(a: f32) -> f32 {
    use std::f32::consts::{PI, TAU};
    (a + PI).rem_euclid(TAU) - PI
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// `v` turned about the unit `axis` by `angle`.
fn about(axis: [f32; 3], angle: f32, v: [f32; 3]) -> [f32; 3] {
    let (sin, cos) = angle.sin_cos();
    let c = cross(axis, v);
    let along = dot(axis, v);
    std::array::from_fn(|i| v[i] * cos + c[i] * sin + axis[i] * along * (1.0 - cos))
}

/// The camera `v` with its heading and pitch changed by `by`, the eye where it is.
pub fn turned(v: &View, by: [f32; 2]) -> View {
    let z = [0.0, 0.0, 1.0];
    let [right, up, back] = [v.right, v.up, v.back].map(|a| about(z, by[0], a));
    // About `right`, forward goes towards `up`.
    let [up, back] = [up, back].map(|a| about(right, by[1], a));
    View {
        right,
        up,
        back,
        ..*v
    }
}

/// The rows that give, for a point `(u, v, 1)` of the picture shown, where in the title's picture
/// it is to be read, as `(row 0, row 1) / row 2`: the picture of `seen` shown as a camera turned by
/// `by` sees it.
pub fn rows(seen: &View, by: [f32; 2]) -> [[f32; 3]; 3] {
    turned(seen, by).rows_to(seen).map(|r| [r[0], r[1], r[2]])
}

/// Where `rows` reads the point `uv`; `None` behind the camera.
pub fn read_at(rows: &[[f32; 3]; 3], uv: [f32; 2]) -> Option<[f32; 2]> {
    let of = |r: &[f32; 3]| r[0] * uv[0] + r[1] * uv[1] + r[2];
    let w = of(&rows[2]);
    (w > 1.0e-4).then(|| [of(&rows[0]) / w, of(&rows[1]) / w])
}

/// [`rows`] for a camera that goes round what it follows, `follow` ahead of it, as the title's does
/// on foot and in a car: with a fourth number in each row for one over a point's distance
/// ([`super::view::Rows`]). What stands where the camera looks stays where it is in the picture;
/// what is far turns as in [`rows`].
pub fn rows_round(seen: &View, by: [f32; 2], follow: f32) -> [[f32; 4]; 3] {
    let to = turned(seen, by);
    let pivot: [f32; 3] = std::array::from_fn(|i| seen.eye[i] - seen.back[i] * follow);
    let eye = std::array::from_fn(|i| pivot[i] + to.back[i] * follow);
    View { eye, ..to }.rows_to(seen)
}

/// How often [`read_round`] asks for a distance.
pub const ROUNDS: usize = 2;

/// Where [`rows_round`] reads the point `uv`. That depends on how far away the point is, which is
/// known only where it is read: `near` gives one over the distance at a place of the title's
/// picture, and the place is sought in [`ROUNDS`] rounds from the point itself, so that what is near
/// keeps its shape.
///
/// A trial, measured by `examples/smooth_turn.rs` and not drawn by the GPU: it is 3 to 5 dB nearer
/// to the title's own picture than [`rows`], but beside a near thing, where the picture holds
/// nothing of what comes into view, it bends and smears what is there.
pub fn read_round(
    rows: &[[f32; 4]; 3],
    uv: [f32; 2],
    near: impl Fn([f32; 2]) -> f32,
) -> Option<[f32; 2]> {
    let read = |near: f32| {
        let of = |r: &[f32; 4]| r[0] * uv[0] + r[1] * uv[1] + r[2] + r[3] * near;
        let w = of(&rows[2]);
        (w > 1.0e-4).then(|| [of(&rows[0]) / w, of(&rows[1]) / w])
    };
    let mut q = read(near(uv))?;
    for _ in 0..ROUNDS {
        q = read(near(q))?;
    }
    Some(q)
}

/// So many readings make a point beyond the picture's edge.
pub const TAPS: usize = 5;
/// How far apart they lie, in units of how far beyond the edge the point is.
const SPREAD: f32 = 0.35;

/// A coordinate beyond the picture, folded back into it at the edge.
fn fold(x: f32) -> f32 {
    let x = if x < 0.0 { -x } else { x };
    let x = if x > 1.0 { 2.0 - x } else { x };
    x.clamp(0.0, 1.0)
}

/// Where the picture is read for a point `q` ([`read_at`]), and how many of the places count: one
/// inside it; beyond an edge [`TAPS`], the picture mirrored there and spread the more the farther
/// out, so that the strip is soft, joins the picture without a line, and shows no thing twice
/// sharply.
pub fn taps(q: [f32; 2]) -> ([[f32; 2]; TAPS], usize) {
    let beyond = q.map(|x| (-x).max(x - 1.0).max(0.0));
    if beyond[0] + beyond[1] <= 0.0 {
        return ([q; TAPS], 1);
    }
    let at = |i: usize| {
        let step = (i as f32 - (TAPS / 2) as f32) * SPREAD;
        [0, 1].map(|k| fold(q[k] + step * beyond[k]))
    };
    (std::array::from_fn(at), TAPS)
}

/// The share of the picture shown that lies beyond the title's picture with `rows`.
pub fn beyond(rows: &[[f32; 3]; 3]) -> f32 {
    const GRID: usize = 24;
    let mut out = 0;
    for y in 0..GRID {
        for x in 0..GRID {
            let uv = [x, y].map(|i| (i as f32 + 0.5) / GRID as f32);
            let inside = read_at(rows, uv).is_some_and(|q| taps(q).1 == 1);
            out += usize::from(!inside);
        }
    }
    out as f32 / (GRID * GRID) as f32
}

/// The stick's two ways of counting, of which the title's answer is taken to be a sum: as it
/// stands, and squared with its sign (most titles turn slowly near the middle).
fn counted(s: f32) -> [f64; 2] {
    let s = f64::from(s);
    [s, s * s.abs()]
}

/// The sums of a least-squares fit of one axis: a frame's turn against the stick's two countings.
#[derive(Clone, Copy, Debug, Default)]
struct Sums {
    /// `[11, 12, 22]` of the countings, and each with the turn.
    of: [f64; 3],
    with: [f64; 2],
}

impl Sums {
    fn add(&mut self, f: [f64; 2], turn: f64) {
        for (sum, new) in self
            .of
            .iter_mut()
            .zip([f[0] * f[0], f[0] * f[1], f[1] * f[1]])
        {
            *sum = *sum * KEEP + new;
        }
        for (sum, new) in self.with.iter_mut().zip(f) {
            *sum = *sum * KEEP + new * turn;
        }
    }

    /// What each counting is worth. Near a stick that was only ever held at one place the two
    /// cannot be told apart: the smallest pair that fits is taken.
    fn worth(&self) -> [f64; 2] {
        let [a, b, c] = self.of;
        let ridge = 1.0e-4 * (a + c) + 1.0e-12;
        let (a, c) = (a + ridge, c + ridge);
        let det = a * c - b * b;
        if det.abs() < 1.0e-18 {
            return [0.0; 2];
        }
        let [p, q] = self.with;
        [(p * c - q * b) / det, (q * a - p * b) / det]
    }
}

/// The rule for one guess of when the title reads the stick.
#[derive(Clone, Copy, Debug, Default)]
struct Guess {
    /// Heading against the stick's x, pitch against its y.
    axes: [Sums; 2],
    /// What its forecasts missed and what there was to forecast (squares), and for how many frames.
    missed: f64,
    there: f64,
    frames: f64,
    /// The same two over the last few frames only.
    lately: [f64; 2],
}

impl Guess {
    fn foresees(&self, f: &[[f64; 2]; 2]) -> [f64; 2] {
        [0, 1].map(|axis| {
            let w = self.axes[axis].worth();
            w[0] * f[axis][0] + w[1] * f[axis][1]
        })
    }

    /// A frame turned by `turn` while the stick counted `f`: first judged by what was learned
    /// before it, then learned from.
    fn learn(&mut self, f: &[[f64; 2]; 2], turn: [f64; 2]) {
        let foreseen = self.foresees(f);
        let (mut missed, mut there) = (0.0, 0.0);
        for axis in 0..2 {
            missed += (turn[axis] - foreseen[axis]).powi(2);
            there += turn[axis].powi(2).max(foreseen[axis].powi(2));
        }
        self.missed = self.missed * KEEP + missed;
        self.there = self.there * KEEP + there;
        self.frames = self.frames * KEEP + 1.0;
        self.lately = [
            self.lately[0] * KEEP_LATELY + missed,
            self.lately[1] * KEEP_LATELY + there,
        ];
        for axis in 0..2 {
            self.axes[axis].add(f[axis], turn[axis]);
        }
    }

    /// The share of the turns it explained; `None` before it saw enough.
    fn explains(&self) -> Option<f64> {
        (self.frames >= ENOUGH && self.there > 0.0).then(|| 1.0 - self.missed / self.there)
    }

    /// Whether it explained the last few frames too.
    fn holds(&self) -> bool {
        self.lately[1] <= 0.0 || 1.0 - self.lately[0] / self.lately[1] >= EXPLAINS_LATELY
    }
}

/// What the stick does to the camera, learned from the title's own frames.
#[derive(Clone, Debug, Default)]
pub struct Rule {
    guesses: [Guess; READ_BEFORE.len()],
    believed: bool,
}

impl Rule {
    /// The guess that explains most, and how much.
    fn best(&self) -> Option<(usize, f64)> {
        let known = self.guesses.iter().enumerate();
        let known = known.filter_map(|(i, g)| Some((i, g.explains()?)));
        known.max_by(|a, b| a.1.total_cmp(&b.1))
    }

    fn judge(&mut self) {
        let Some((best, explains)) = self.best() else {
            self.believed = false;
            return;
        };
        self.believed =
            explains >= EXPLAINS[usize::from(!self.believed)] && self.guesses[best].holds();
    }
}

/// A frame handed over.
#[derive(Clone, Copy, Debug)]
struct Frame {
    number: u64,
    at: f64,
    view: Option<View>,
    /// Whether it is of one shot with the frame before, both cameras known.
    joined: bool,
}

/// What [`Turn::lead`] gives.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lead {
    /// For the picture's draw ([`rows`]).
    pub rows: [[f32; 3]; 3],
    /// The turn it shows: heading and pitch (radians).
    pub by: [f32; 2],
}

/// For the log: what happened since the last [`Turn::said`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Said {
    pub believed: bool,
    /// The share of the cameras' turns the rule explains; 0 before it saw enough.
    pub explains: f32,
    /// How long before a frame is handed over the title reads the stick, as learned (ms).
    pub read_before_ms: f32,
    /// What a full stick to the side turns the camera by in a second of play (degrees).
    pub full_deg_s: f32,
    /// Pictures asked for, and those turned.
    pub pictures: u32,
    pub turned: u32,
    /// The mean and the most a picture was turned by, or would have been (degrees), and the most
    /// the title was ahead of its pictures (degrees).
    pub mean_deg: f32,
    pub most_deg: f32,
    pub ahead_deg: f32,
    /// The mean miss of the rule's forecast for a frame the stick was moved in (degrees).
    pub off_deg: f32,
    /// The largest share of a picture that lay beyond the title's.
    pub beyond: f32,
}

#[derive(Clone, Copy, Debug, Default)]
struct Tally {
    pictures: u32,
    turned: u32,
    sum: f32,
    most: f32,
    ahead: f32,
    off: f64,
    judged: u32,
    beyond: f32,
}

/// The late turn of the pictures shown.
#[derive(Clone, Debug)]
pub struct Turn {
    late: Late,
    /// The longest step of the title's world in a frame (seconds).
    world_step: f64,
    /// When the stick changed, and to what: it holds until the next. Oldest first.
    sticks: VecDeque<(f64, [f32; 2])>,
    frames: VecDeque<Frame>,
    rule: Rule,
    /// The mean time from one frame to the next.
    interval: Option<f64>,
    /// The turn the pictures are shown with, before its limit, and when it was last asked for.
    lead: [f64; 2],
    asked: Option<f64>,
    tally: Tally,
}

impl Turn {
    /// `world_step`: the longest step of the title's world in a frame (seconds), which is what a
    /// slow frame turns the camera for.
    pub fn new(late: Late, world_step: f64) -> Turn {
        Turn {
            late,
            world_step: world_step.clamp(1.0 / 30.0, 0.5),
            sticks: VecDeque::new(),
            frames: VecDeque::new(),
            rule: Rule::default(),
            interval: None,
            lead: [0.0; 2],
            asked: None,
            tally: Tally::default(),
        }
    }

    /// The right stick stands at `xy` (-1 to 1, up positive) from `now` on.
    pub fn stick(&mut self, now: f64, xy: [f32; 2]) {
        let xy = xy.map(|v| {
            if v.is_finite() {
                v.clamp(-1.0, 1.0)
            } else {
                0.0
            }
        });
        if self.sticks.back().is_some_and(|s| s.1 == xy) {
            return;
        }
        self.sticks.push_back((now, xy));
        // The last one before what is kept says where the stick stood at its beginning.
        while self.sticks.len() > 1 && self.sticks[1].0 < now - STICKS {
            self.sticks.pop_front();
        }
    }

    /// The stick over `from..to`: the integral of its two countings on each axis, and the farthest
    /// it stood out.
    fn over(&self, from: f64, to: f64) -> ([[f64; 2]; 2], f32) {
        let (mut sums, mut most) = ([[0.0; 2]; 2], 0.0f32);
        let mut held = [0.0f32; 2];
        let mut since = f64::MIN;
        let mut add = |held: [f32; 2], a: f64, b: f64| {
            let (a, b) = (a.max(from), b.min(to));
            if b > a {
                for axis in 0..2 {
                    let c = counted(held[axis]);
                    sums[axis][0] += c[0] * (b - a);
                    sums[axis][1] += c[1] * (b - a);
                }
                most = most.max(held[0].abs()).max(held[1].abs());
            }
        };
        for &(at, xy) in &self.sticks {
            add(held, since, at);
            (held, since) = (xy, at);
        }
        add(held, since, f64::MAX);
        (sums, most)
    }

    fn step_of(&self, interval: f64) -> f64 {
        interval.clamp(1.0 / 30.0, self.world_step)
    }

    /// The title handed the frame `number` over at `now`, drawn with the camera `view` (`None`:
    /// not known, or not one to turn: a menu, a film without the title's own camera).
    pub fn frame(&mut self, now: f64, number: u64, view: Option<View>) {
        let last = self.frames.back().copied();
        let last = last.filter(|l| l.number + 1 == number && now > l.at);
        let cameras = last.and_then(|l| l.view).zip(view);
        let joined = cameras
            .is_some_and(|(a, b)| dot(a.back, b.back) >= CUT[0].cos() && a.moved(&b) <= CUT[1]);
        self.frames.push_back(Frame {
            number,
            at: now,
            view,
            joined,
        });
        while self.frames.len() > FRAMES {
            self.frames.pop_front();
        }
        let Some(last) = last else {
            return;
        };
        let interval = now - last.at;
        if interval < 2.0 {
            let mean = self.interval.get_or_insert(interval);
            *mean += (interval - *mean) * 0.25;
        }
        let Some((was, is)) = cameras.filter(|_| joined && interval < 2.0) else {
            return;
        };
        let (a, b) = (angles(&was), angles(&is));
        let turn = [around(b[0] - a[0]), b[1] - a[1]].map(f64::from);
        let step = self.step_of(interval);
        let mut learned = false;
        for (i, before) in READ_BEFORE.iter().enumerate() {
            let (sums, _) = self.over(last.at - before, now - before);
            let mean = sums.map(|axis| axis.map(|s| s / interval));
            // A stick that rests says nothing: the camera's own swing is not the rule's to explain.
            if mean.iter().all(|axis| axis[0].abs() < f64::from(MOVED)) {
                continue;
            }
            let f = mean.map(|axis| axis.map(|m| m * step));
            if i == self.rule.best().map_or(0, |b| b.0) && self.rule.believed {
                let foreseen = self.rule.guesses[i].foresees(&f);
                let miss = (turn[0] - foreseen[0]).hypot(turn[1] - foreseen[1]);
                self.tally.off += miss.to_degrees();
                self.tally.judged += 1;
            }
            self.rule.guesses[i].learn(&f, turn);
            learned = true;
        }
        if learned {
            self.rule.judge();
        }
    }

    fn of(&self, number: u64) -> Option<&Frame> {
        self.frames.iter().find(|f| f.number == number)
    }

    /// The camera of the moment `ahead` frames after the picture of frame `number`, and when the
    /// frame of that moment was (or would have been) handed over.
    fn shown(&self, number: u64, ahead: f32) -> Option<(View, f64)> {
        let picture = self.of(number)?;
        let view = picture.view?;
        let other = if ahead < 0.0 {
            number.checked_sub(1)
        } else {
            number.checked_add(1)
        };
        let other = other.and_then(|n| self.of(n));
        let Some((other, its)) = other.and_then(|f| Some((f, f.view?))) else {
            // Without the camera on that side the moment is the picture's own.
            return Some((view, picture.at));
        };
        if ahead.abs() < 1.0e-3 {
            return Some((view, picture.at));
        }
        let at = picture.at + f64::from(ahead.abs()) * (other.at - picture.at);
        let camera = if ahead < 0.0 {
            its.toward(&view, 1.0 + ahead)
        } else {
            view.toward(&its, ahead)
        };
        Some((camera, at))
    }

    /// What a second with the stick at its countings `f` (integrals over that time) will turn the
    /// camera by, with the guess `g`, at the rate the title's frames come.
    fn foreseen(&self, g: usize, f: &[[f64; 2]; 2]) -> [f64; 2] {
        let Some(interval) = self.interval else {
            return [0.0; 2];
        };
        let per = self.step_of(interval) / interval;
        self.rule.guesses[g].foresees(f).map(|t| t * per)
    }

    /// The turn for the picture of frame `number` shown `ahead` frames from it, asked for at `now`,
    /// when it goes to the screen. `None`: shown as it is.
    pub fn lead(&mut self, now: f64, number: u64, ahead: f32) -> Option<Lead> {
        if self.late == Late::Off {
            return None;
        }
        self.tally.pictures += 1;
        let passed = self.asked.replace(now).map_or(f64::MAX, |then| now - then);
        let seen = self.shown(number, ahead);
        let newest = self.frames.back().copied();
        let best = self.rule.best().filter(|_| self.rule.believed);
        let wanted = (|| {
            let (camera, at) = seen?;
            let (g, _) = best?;
            let newest = newest?;
            let interval = self.interval?;
            let before = READ_BEFORE[g];
            // What is in use: the stick anywhere from where the title read it for the moment shown.
            let (_, most) = self.over(at - before, now);
            // Between the picture and the newest frame another shot began, or the title draws
            // without its own camera: where that one looks is no turn of this picture's.
            let mut newer = self.frames.iter().filter(|f| f.number > number);
            let one_shot = newer.all(|f| f.joined);
            if most < IN_USE || !one_shot || now - newest.at > STALLED * interval {
                return Some(([0.0; 2], [0.0; 2], camera));
            }
            // What the title's newer cameras already hold of the turn...
            let held = newest.view.map_or([0.0; 2], |v| {
                let (a, b) = (angles(&camera), angles(&v));
                [around(b[0] - a[0]), b[1] - a[1]].map(f64::from)
            });
            // ...and what the stick has done since the newest of them, which no frame holds yet.
            let (since, _) = self.over(newest.at - before, now);
            let coming = self.foreseen(g, &since);
            // Of that, what came since the last picture: shown at once.
            let fresh = if passed < 0.5 {
                let (f, _) = self.over(now - passed, now);
                self.foreseen(g, &f)
            } else {
                [0.0; 2]
            };
            Some(([held[0] + coming[0], held[1] + coming[1]], fresh, camera))
        })();
        let Some((wanted, fresh, camera)) = wanted else {
            // No camera, or no rule: whatever was shown is let go of, not dropped.
            self.settle([0.0; 2], [0.0; 2], passed);
            return self.limited(seen.map(|s| s.0));
        };
        self.tally.ahead = self
            .tally
            .ahead
            .max((wanted[0].hypot(wanted[1]) as f32).to_degrees());
        self.settle(wanted, fresh, passed);
        self.limited(Some(camera))
    }

    /// Moves the turn shown towards `wanted`: what the stick did since the last picture at once, the
    /// rest (what the rule got wrong, a rule that begins or ends) eased.
    fn settle(&mut self, wanted: [f64; 2], fresh: [f64; 2], passed: f64) {
        for axis in 0..2 {
            if passed >= 0.5 {
                // After a pause there is nothing to carry on from.
                self.lead[axis] = 0.0;
                continue;
            }
            let lead = self.lead[axis] + fresh[axis];
            let lead = lead + (wanted[axis] - lead) * (1.0 - (-passed / EASE).exp());
            let none = wanted[axis] == 0.0 && lead.abs() < NONE;
            self.lead[axis] = if none { 0.0 } else { lead };
        }
    }

    /// The turn shown, held within the share of the picture it may take, as rows.
    fn limited(&mut self, camera: Option<View>) -> Option<Lead> {
        let camera = camera?;
        // Watching: counted as the plain word would turn it, shown as it is.
        let (share, turns) = match self.late {
            Late::Turn { share } => (share, true),
            _ => (SHARE, false),
        };
        let wide = [
            2.0 * (camera.tan_y * camera.aspect).atan(),
            2.0 * camera.tan_y.atan(),
        ];
        // Soft: the turn slows towards its limit, it does not stop at it.
        let by: [f32; 2] = std::array::from_fn(|axis| {
            let most = share * wide[axis];
            most * (self.lead[axis] as f32 / most).tanh()
        });
        if !turns || by[0].abs().max(by[1].abs()) < 1.0e-5 {
            self.note(by, None);
            return None;
        }
        let rows = rows(&camera, by);
        self.note(by, Some(&rows));
        Some(Lead { rows, by })
    }

    fn note(&mut self, by: [f32; 2], rows: Option<&[[f32; 3]; 3]>) {
        let size = by[0].hypot(by[1]).to_degrees();
        self.tally.sum += size;
        self.tally.most = self.tally.most.max(size);
        if let Some(rows) = rows {
            self.tally.turned += 1;
            self.tally.beyond = self.tally.beyond.max(beyond(rows));
        }
    }

    /// Whether a picture that stands (the title's next one is late) is to be drawn again all the
    /// same: the stick is out, or a turn is still on its way back to none.
    pub fn busy(&self) -> bool {
        let out = self
            .sticks
            .back()
            .is_some_and(|s| s.1[0].abs().max(s.1[1].abs()) >= IN_USE);
        matches!(self.late, Late::Turn { .. })
            && self.rule.believed
            && (out || self.lead.iter().any(|l| *l != 0.0))
    }

    pub fn believed(&self) -> bool {
        self.rule.believed
    }

    /// Nobody can draw a picture turned: from now on all is as without the switch's third word.
    pub fn stop(&mut self) {
        self.late = Late::Off;
    }

    /// For the log, and begins the next count.
    pub fn said(&mut self) -> Said {
        let t = std::mem::take(&mut self.tally);
        let best = self.rule.best();
        let full = best.map_or(0.0, |(g, _)| {
            let one = [counted(1.0), [0.0; 2]];
            self.foreseen(g, &one)[0].abs()
        });
        Said {
            believed: self.rule.believed,
            explains: best.map_or(0.0, |b| b.1.max(0.0) as f32),
            read_before_ms: best.map_or(0.0, |b| (READ_BEFORE[b.0] * 1.0e3) as f32),
            full_deg_s: (full as f32).to_degrees(),
            pictures: t.pictures,
            turned: t.turned,
            mean_deg: t.sum / t.pictures.max(1) as f32,
            most_deg: t.most,
            ahead_deg: t.ahead,
            off_deg: (t.off / f64::from(t.judged.max(1))) as f32,
            beyond: t.beyond,
        }
    }
}

/// The one of the process, and the clock its times are on.
static LATE: OnceLock<(Instant, Mutex<Turn>)> = OnceLock::new();

fn with<T>(f: impl FnOnce(f64, &mut Turn) -> T) -> Option<T> {
    let (clock, turn) = LATE.get()?;
    let mut turn = turn.lock().unwrap_or_else(PoisonError::into_inner);
    Some(f(clock.elapsed().as_secs_f64(), &mut turn))
}

/// Begins the late turn of this process, once. `world_step`: see [`Turn::new`].
pub fn start(late: Late, world_step: f64) {
    if late != Late::Off {
        let _ = LATE.set((Instant::now(), Mutex::new(Turn::new(late, world_step))));
    }
}

/// Whether [`start`] began one.
pub fn on() -> bool {
    LATE.get().is_some()
}

/// Ends it for good ([`Turn::stop`]).
pub fn stop() {
    with(|_, turn| turn.stop());
}

/// The right stick as the controller gives it now. Off, one load of a pointer that is not set.
pub fn stick(x: f32, y: f32) {
    with(|now, turn| turn.stick(now, [x, y]));
}

/// The title handed a frame over ([`Turn::frame`]).
pub fn frame(number: u64, view: Option<View>) {
    with(|now, turn| turn.frame(now, number, view));
}

/// The turn for a picture that goes to the screen now ([`Turn::lead`]).
pub fn lead(number: u64, ahead: f32) -> Option<Lead> {
    with(|now, turn| turn.lead(now, number, ahead)).flatten()
}

/// Whether a picture that stands is to be drawn again ([`Turn::busy`]).
pub fn busy() -> bool {
    with(|_, turn| turn.busy()).unwrap_or(false)
}

/// For the log ([`Turn::said`]).
pub fn said() -> Option<Said> {
    with(|_, turn| turn.said())
}

#[cfg(test)]
mod tests;
