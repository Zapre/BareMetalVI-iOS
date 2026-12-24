//! Carrying a finished picture to another moment: the mathematics of the shaders that draw it
//! (`crates/baremetal-metal/src/smooth/shader.rs`), step by step as they do it, so that tests can
//! compare the two and measure the result.
//!
//! Every texel of the title's depth and motion planes has a distance and a movement since the frame
//! before. Once a frame of the title [`flow`] takes the camera's part out of the movement: what
//! stands in the world, and what goes along with the camera (the player, the car), move as the
//! camera says, and only the rest ([`Flow::own`]) is carried on in a straight line.
//!
//! Not every movement the title writes is the one its picture makes: the wake of a boat, a
//! reflection and smoke stay where they are or go elsewhere. So [`Planes::tested`] looks at both
//! ends of each movement, in this picture and in the one before ([`Pair`]): it takes the movement
//! that explains the two better, and keeps how unlike they still are ([`Flow::doubt`]).
//!
//! For each picture shown, [`Field::land`] sends every texel to the cell of a grid (of the planes'
//! size) where it is at that moment, the nearest thing winning a cell, and [`Field::settle`] turns
//! the grid into the ways from each cell to the title's picture and to the one before it. [`shown`]
//! makes the picture: what both show, from both; what one of them hides, from the other; and where
//! the movement is in doubt, or much around is ([`Field::loose`]), the title's own picture that is
//! nearer in time. Two colours that are not alike are never mixed: a film's steps are as long as the
//! title's frames take (a fifth of a second and more on the phone), and somebody who moved would be
//! seen twice, half of him each time ([`one_of`]). So nothing is torn apart by a wrong movement, and
//! at both ends the title's own picture stands. Beyond the newest picture nothing can be compared:
//! there only movements beyond doubt are carried on, and the rest stays as it is.
//!
//! What does not move by itself, and is the surface the picture before shows where the camera leaves
//! it, has only changed its look (water, leaves, light): there is no movement to doubt, and the
//! camera carries it ([`Field::looks`]). And two pictures too unlike for their movements, but not
//! unlike enough for two shots ([`Shots`]), are carried by the camera alone ([`Flow::by_camera`]):
//! the view turns on, and what moved in it by itself is shown as one of the two pictures has it.

use super::rules::Rules;
use super::view::{Rows, View, add_scaled, carry, sub};

/// The title clears its motion vectors to -10000 where nothing writes them (the sky).
pub const UNWRITTEN: f32 = -9999.0;
/// Things this close in [`rank`] are one surface.
pub const SAME: u32 = 40;
/// A thing this much farther in [`rank`] than another lies behind it.
pub const BEHIND: u32 = 16;
/// How far a cell nothing landed on looks for one, in cells each way.
pub const SEARCH: i32 = 128;
/// The farthest a texel can land from its place, in cells each way.
const REACH: i32 = 511;
/// A cell nothing landed on.
pub const EMPTY: u32 = 0;

/// The mean difference of two colours (of their most different part, 0 to 1) that counts as full
/// [`Flow::doubt`].
const UNLIKE: f32 = 0.25;
/// Where trust in a movement begins to fall and where it ends, by its [`Flow::doubt`]: for a moment
/// between two pictures, and beyond the newest, where nothing shows a mistake.
const BETWEEN: [f32; 2] = [0.35, 0.7];
const BEYOND: [f32; 2] = [0.12, 0.32];
/// The doubt in what cannot be compared, because the picture before hides all of it: rather
/// trusted than not.
const UNSEEN: f32 = 0.27;
/// So much less unlike must a texel be if it stands on the screen, to take that for the title's
/// movement.
const BETTER: f32 = 0.03;
/// So many steps are taken towards the point of the title's picture that lands on a cell nothing
/// landed on, from the cell itself ([`back`]): in a fast turn the point is far away, and one step
/// falls short by a third of the way at the picture's edge.
const STEPS: usize = 4;
/// A film's black bars move with nothing, though the planes tell of the things behind them. No part
/// of them is brighter than `BLACK` in either picture, they lie within `BAR` of the picture from two
/// opposite edges, and they reach from one side to the other: that is asked at `ACROSS` points. A
/// night is black too, but not at the top and at the bottom at once.
const BLACK: f32 = 0.03;
const BAR: f32 = 1.0 / 6.0;
const ACROSS: i32 = 8;
/// The texels compared: one, and four of the same surface this far from it.
const AROUND: i32 = 3;
/// Two colours for one place that differ by the first are still one thing, by both together not at
/// all: then one of them is shown, never both ([`one_of`]).
const DIFFER: [f32; 2] = [0.05, 0.1];
/// One texel in so many, each way, is asked whether its movement is explained. The two pictures are
/// taken for two shots if fewer than `ONE_SHOT` of those are that were not outside before (the
/// picture before shows them, and their doubt is `EXPLAINED` or less), or if fewer than `INSIDE` of
/// all were not outside. Of 212 pictures the 10 between two shots had 0.15 and less, films so fast
/// that people came out double or in pieces 0.42 to 0.80, the others 0.84 and more.
pub const ASKED: i32 = 16;
const EXPLAINED: f32 = 0.34;
pub const ONE_SHOT: f32 = 0.82;
const INSIDE: f32 = 0.4;
/// With fewer explained than this, of those that were not outside before, the two pictures are two
/// shots whatever the cameras say: of the recorded pictures the 11 between two shots had 0.31 and
/// less, and no other less than 0.36. From here to `ONE_SHOT` they are of one shot but unlike
/// ([`Shots`]).
pub const TWO_SHOTS: f32 = 0.35;
/// The camera alone carries unlike pictures well only where nearly all of them stands in the world, as
/// water and leaves do. Where a film shows a face near by, or cuts to another camera, the camera's way
/// tears people and shows them twice. The title's vectors tell the two apart: what moves by itself by
/// more than this, in 640ths of the picture's width a frame, speaks against the camera
/// ([`Flow::against`]), and if more than `CONTRADICTS` of the texels asked that were not outside before
/// do, no picture is carried by the camera alone. In recorded pictures the share was at most 0.28 where
/// the camera did well and at least 0.4 where it did not; a sea's waves move by a few 640ths.
const AGAINST: f32 = 24.0;
pub const CONTRADICTS: f32 = 0.33;
/// A movement of its own of less than the first, in 640ths of the picture's width a frame, is none,
/// and from the second on it is one ([`Flow::moves`]): the title's vectors and its camera agree to
/// about half of the first.
const OWN: [f32; 2] = [1.0, 3.0];
/// Where the picture before shows another thing than the title's, the camera leaves that thing here
/// if it lands within so many cells: then the two pictures tell differently of this very place.
const HERE: f32 = 1.5;
/// What only the picture before shows is taken from there if its own movement leads here too: by
/// more than this many texels beside, it is trusted less, by twice as many not at all.
const STRAY: f32 = 4.0;
/// A limb that turns or light that changes leaves some of a thing explained and some not: carried
/// texel by texel it would fall to pieces. So the texels not explained are counted in tiles of so
/// many cells each way, and what is around as many of them as the first share of a tile is trusted
/// less, around the second not at all: it stays in one piece ([`Field::steady`]).
pub const TILE: i32 = 16;
const LOOSE: [f32; 2] = [0.1, 0.3];

/// What a texel of the title's planes does, as the flow texture holds it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Flow {
    /// Its own movement across the picture in one frame of the title, forward (pictures).
    pub own: [f32; 2],
    /// One over its distance along the view.
    pub near: f32,
    /// 0 for a thing that stands in the world, 1 for one that goes along with the camera.
    pub along: f32,
    /// How unlike the title's two pictures are at the ends of its movement, 0 to 1 ([`UNLIKE`]).
    pub doubt: f32,
    /// The picture before does not show it: something nearer is there, or it was outside.
    pub hidden: bool,
    /// It stands on the screen, whatever the title says.
    pub stands: bool,
    /// A film's black bar is here or in the texel beside it.
    pub bar: bool,
}

impl Flow {
    /// As the flow texture holds it: the last number has `bar`, `stands`, `along`, `hidden` and
    /// `doubt`.
    pub fn texel(&self) -> [f32; 4] {
        let flag = |of: bool, worth: f32| if of { worth } else { 0.0 };
        let stands = flag(self.bar, 16.0) + flag(self.stands, 8.0);
        let flags = stands + self.along * 4.0 + flag(self.hidden, 2.0);
        [self.own[0], self.own[1], self.near, flags + self.doubt]
    }

    pub fn of([x, y, near, mut rest]: [f32; 4]) -> Flow {
        let [bar, stands, along, hidden] = [16.0, 8.0, 4.0, 2.0].map(|worth| {
            let set = rest >= worth;
            rest -= if set { worth } else { 0.0 };
            set
        });
        Flow {
            own: [x, y],
            near,
            along: if along { 1.0 } else { 0.0 },
            doubt: rest,
            hidden,
            stands,
            bar,
        }
    }

    /// Whether its movement explains the two pictures.
    pub fn explained(&self) -> bool {
        !self.hidden && self.doubt <= EXPLAINED
    }

    /// How far its movement is to be trusted `ahead` of the picture, 0 to 1.
    fn trust(&self, ahead: f32) -> f32 {
        let [from, to] = if ahead > 0.0 { BEYOND } else { BETWEEN };
        1.0 - ((self.doubt - from) / (to - from)).clamp(0.0, 1.0)
    }

    /// How much of a movement of its own it has, 0 to 1, in planes of `size` ([`OWN`]).
    pub fn moves(&self, size: [i32; 2]) -> f32 {
        let far = far(self.own, size);
        ((far - OWN[0]) / (OWN[1] - OWN[0])).clamp(0.0, 1.0)
    }

    /// Whether the title's movement of it, in planes of `size`, says that the camera's way is not its
    /// own ([`AGAINST`]). What stands on the screen says nothing of the camera.
    pub fn against(&self, size: [i32; 2]) -> bool {
        !self.stands && far(self.own, size) > AGAINST
    }

    /// As it is taken while the title's two pictures are unlike ([`Shots::Unlike`]): it stands in the
    /// world or goes along with the camera, whatever the title says of it, and that is not doubted.
    /// Only what stands on the screen stays there. Whether the picture before shows it is asked of
    /// that picture ([`Field::settle`]).
    pub fn by_camera(self) -> Flow {
        Flow {
            own: if self.stands { self.own } else { [0.0; 2] },
            doubt: 0.0,
            hidden: false,
            ..self
        }
    }
}

/// How long the way `v` across a picture of planes of `size` is, in 640ths of its width.
fn far(v: [f32; 2], size: [i32; 2]) -> f32 {
    let (x, y) = (v[0], v[1] * (size[1] as f32 / size[0] as f32));
    (x * x + y * y).sqrt() * 640.0
}

/// The numbers that take a picture from the camera it was drawn with to another moment's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Warp {
    /// For things that stand in the world.
    pub rows: Rows,
    /// The fourth column for things that go along with the camera; the other three are the same.
    pub along: [f32; 3],
    /// How many frames of the title ahead the moment shown is (behind: negative).
    pub ahead: f32,
}

/// Where the thing the camera follows is: this far from the eye along the view.
fn pivot(v: &View, distance: f32) -> [f32; 3] {
    add_scaled(v.eye, v.back, -distance)
}

impl Warp {
    /// Nothing moves.
    pub const STILL: Warp = Warp {
        rows: [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
        ],
        along: [0.0; 3],
        ahead: 0.0,
    };

    /// From the camera `from` a picture was drawn with to `to`, `ahead` frames on, for a camera that
    /// follows something `follow` away.
    pub fn new(from: &View, to: &View, ahead: f32, follow: f32) -> Warp {
        let along = sub(pivot(to, follow), pivot(from, follow));
        Warp {
            rows: from.rows_to(to),
            along: from.rows_carried(to, along).map(|r| r[3]),
            ahead,
        }
    }

    /// Without a camera: only the title's motion vectors, in a straight line.
    pub fn straight(ahead: f32) -> Warp {
        Warp {
            ahead,
            ..Warp::STILL
        }
    }

    /// As the shaders take it (`Carry`): the rows, then the fourth column for things that go along
    /// with the camera and `ahead`.
    pub fn words(&self) -> [f32; 16] {
        let mut words = [0.0; 16];
        words[..12].copy_from_slice(self.rows.as_flattened());
        words[12..15].copy_from_slice(&self.along);
        words[15] = self.ahead;
        words
    }

    /// Where the camera carries the point `p` of `flow`, without its own movement, and its distance
    /// there over its distance now.
    pub fn camera(&self, p: [f32; 2], flow: Flow) -> ([f32; 2], f32) {
        let mut rows = self.rows;
        for (row, along) in rows.iter_mut().zip(self.along) {
            row[3] += (along - row[3]) * flow.along;
        }
        carry(&rows, p, flow.near)
    }

    /// Where the point `p` of the title's picture is at the moment shown, and its distance there
    /// over its distance now.
    pub fn lands(&self, p: [f32; 2], flow: Flow) -> ([f32; 2], f32) {
        let (at, grown) = self.camera(p, flow);
        (
            [
                at[0] + flow.own[0] * self.ahead,
                at[1] + flow.own[1] * self.ahead,
            ],
            grown,
        )
    }
}

/// The flow of what is at `p`, with the movement `motion` (pictures, from now to the frame before;
/// `None` where the title wrote none) and one over its distance `near`. `before` carries this
/// frame's picture to the camera of the frame before (`ahead` -1).
pub fn flow(before: &Warp, p: [f32; 2], motion: Option<[f32; 2]>, near: f32) -> Flow {
    let Some(motion) = motion else {
        return Flow {
            near,
            ..Flow::default()
        };
    };
    let was = [p[0] + motion[0], p[1] + motion[1]];
    let left = |along: f32| {
        let (at, _) = before.camera(
            p,
            Flow {
                near,
                along,
                ..Flow::default()
            },
        );
        [at[0] - was[0], at[1] - was[1]]
    };
    let (still, with) = (left(0.0), left(1.0));
    let size = |v: [f32; 2]| v[0] * v[0] + v[1] * v[1];
    let (own, along) = if size(with) < size(still) {
        (with, 1.0)
    } else {
        (still, 0.0)
    };
    // Behind the camera before, there was no such place.
    let real = own[0].abs() <= 1.0 && own[1].abs() <= 1.0;
    Flow {
        own: if real { own } else { [0.0; 2] },
        near,
        along,
        ..Flow::default()
    }
}

/// A picture as the shaders sample it: between its texels, and at its edges the outermost ones.
#[derive(Clone, Copy)]
pub struct Image<'a> {
    pub size: [i32; 2],
    pub texels: &'a [[f32; 4]],
}

impl Image<'_> {
    pub fn at(&self, uv: [f32; 2]) -> [f32; 3] {
        let [x, y] = std::array::from_fn(|i| uv[i] * self.size[i] as f32 - 0.5);
        let (left, top) = (x.floor(), y.floor());
        let (fx, fy) = (x - left, y - top);
        let texel = |x: i32, y: i32| {
            let (x, y) = (x.clamp(0, self.size[0] - 1), y.clamp(0, self.size[1] - 1));
            self.texels[(y * self.size[0] + x) as usize]
        };
        let (l, t) = (left as i32, top as i32);
        let [a, b, c, d] =
            [(l, t), (l + 1, t), (l, t + 1), (l + 1, t + 1)].map(|(x, y)| texel(x, y));
        std::array::from_fn(|i| {
            (a[i] * (1.0 - fx) + b[i] * fx) * (1.0 - fy) + (c[i] * (1.0 - fx) + d[i] * fx) * fy
        })
    }
}

/// How unlike two colours are: by the part that differs most.
fn apart(a: [f32; 3], b: [f32; 3]) -> f32 {
    (0..3).fold(0.0, |most, i| (a[i] - b[i]).abs().max(most))
}

/// The title's picture and the one before it, and the flow of that one.
pub struct Pair<'a> {
    pub now: Image<'a>,
    pub was: Image<'a>,
    pub flows: &'a [Flow],
}

/// Whether both pictures are black at `p`.
fn both_black(now: &Image, was: &Image, p: [f32; 2]) -> bool {
    apart(now.at(p), [0.0; 3]).max(apart(was.at(p), [0.0; 3])) < BLACK
}

impl Pair<'_> {
    /// Whether a film's black bar is in the texel `at` of planes of `size`, or in the next one on
    /// the way to the edge: a bar may end inside a texel.
    fn bar(&self, size: [i32; 2], at: [i32; 2]) -> bool {
        let black = |p| both_black(&self.now, &self.was, p);
        (0..2).any(|axis| {
            let (n, i) = (size[axis], at[axis]);
            let next = if 2 * i < n { i - 1 } else { i + 1 };
            let line = (next.clamp(0, n - 1) as f32 + 0.5) / n as f32;
            line.min(1.0 - line) < BAR
                && (0..ACROSS).all(|k| {
                    let mut p = [(k as f32 + 0.5) / ACROSS as f32; 2];
                    p[axis] = line;
                    let mut opposite = p;
                    opposite[axis] = 1.0 - line;
                    black(p) && black(opposite)
                })
        })
    }
}

/// The title's planes as the flow pass reads them: of each texel, one over the distance and the
/// movement [`flow`] takes.
pub struct Planes<'a> {
    pub size: [i32; 2],
    pub texels: &'a [(f32, Option<[f32; 2]>)],
    pub rules: Rules,
}

impl Planes<'_> {
    fn texel(&self, at: [i32; 2]) -> (f32, Option<[f32; 2]>) {
        self.texels[(at[1] * self.size[0] + at[0]) as usize]
    }

    /// The texel `step` beside `at`, or the outermost one there.
    fn beside(&self, at: [i32; 2], step: [i32; 2]) -> [i32; 2] {
        std::array::from_fn(|i| (at[i] + step[i]).clamp(0, self.size[i] - 1))
    }

    /// Where the nearest thing is that is seen at `at` or in the four texels beside it: the picture
    /// has some of a near thing's colour just outside its edge.
    fn nearest(&self, at: [i32; 2]) -> [i32; 2] {
        let mut best = at;
        for step in [[-1, 0], [1, 0], [0, -1], [0, 1]] {
            let beside = self.beside(at, step);
            if self.texel(beside).0 > self.texel(best).0 {
                best = beside;
            }
        }
        best
    }

    /// The flow of the texel `at` as the title's movement gives it.
    pub fn flow(&self, before: &Warp, at: [i32; 2]) -> Flow {
        let best = self.nearest(at);
        let (near, motion) = self.texel(best);
        flow(before, centre(self.size, best), motion, near)
    }

    /// The flow of the texel `at`, its movement held against the two pictures. Without a picture
    /// before there is nothing to go by: full doubt.
    pub fn tested(&self, before: &Warp, at: [i32; 2], pair: Option<&Pair>) -> Flow {
        let best = self.nearest(at);
        let (near, motion) = self.texel(best);
        let p = centre(self.size, best);
        let told = flow(before, p, motion, near);
        let Some(pair) = pair else {
            return Flow { doubt: 1.0, ..told };
        };
        let (was, grown) = before.lands(p, told);
        let moves = [was[0] - p[0], was[1] - p[1]];
        // How near it was there: distance is measured along the view, so a turn alone changes it,
        // and what came from near the picture's edge is farther now. Behind that camera it was
        // not in the picture.
        let in_front = grown > 0.0;
        let behind = self.rules.there && !in_front;
        let there = if self.rules.there && !behind {
            rank(near / grown)
        } else {
            rank(near)
        };
        // Whether the picture before has something nearer there, or ends.
        let covered = |p: [f32; 2]| {
            let cell: [i32; 2] =
                std::array::from_fn(|i| (p[i] * self.size[i] as f32).floor() as i32);
            let holds = (0..2).all(|i| (0..self.size[i]).contains(&cell[i]));
            let nearer = |f: &Flow| rank(f.near) > there + SAME;
            behind || !holds || nearer(&pair.flows[(cell[1] * self.size[0] + cell[0]) as usize])
        };
        // How unlike the pictures are if it moves as the title says, and if it stands on the
        // screen; how many texels say so.
        let (mut moving, mut standing) = ([0.0, 0.0], [0.0, 0.0]);
        for step in [[0, 0], [AROUND, 0], [-AROUND, 0], [0, AROUND], [0, -AROUND]] {
            let beside = self.beside(best, step);
            if rank(self.texel(beside).0).abs_diff(rank(near)) > SAME {
                continue;
            }
            let q = centre(self.size, beside);
            let there = [q[0] + moves[0], q[1] + moves[1]];
            let (colour, old) = (pair.now.at(q), pair.was.at(q));
            standing = [standing[0] + apart(colour, old), standing[1] + 1.0];
            if !covered(there) {
                moving = [
                    moving[0] + apart(colour, pair.was.at(there)),
                    moving[1] + 1.0,
                ];
            }
        }
        let bar = pair.bar(self.size, at);
        let black = bar && both_black(&pair.now, &pair.was, p);
        let doubt = |unlike: f32| (unlike / UNLIKE).min(1.0);
        let stands = standing[0] / standing[1];
        let goes = if moving[1] > 0.0 {
            moving[0] / moving[1]
        } else {
            UNSEEN * UNLIKE
        };
        // Of water that looks different in every picture one way is as unlike as the other, and
        // which is less so is chance: in a turn every such texel that stood on the screen was a
        // piece of the picture left behind. It stands if that explains the pictures.
        let explains = !self.rules.camera || doubt(stands) <= EXPLAINED;
        if black || (stands + BETTER < goes && explains) {
            return Flow {
                doubt: doubt(stands),
                stands: true,
                bar,
                ..flow(before, p, Some([0.0; 2]), near)
            };
        }
        Flow {
            doubt: doubt(goes),
            hidden: covered(was),
            bar,
            ..told
        }
    }
}

/// The middle of the texel `at` in a picture of `size` texels.
fn centre(size: [i32; 2], at: [i32; 2]) -> [f32; 2] {
    std::array::from_fn(|i| (at[i] as f32 + 0.5) / size[i] as f32)
}

/// How near a thing is, 1 to 4095, in even steps of its distance's logarithm.
pub fn rank(near: f32) -> u32 {
    ((near.max(1.0e-6).log2() + 13.0) * 240.0).clamp(1.0, 4095.0) as u32
}

/// The mark that names the texel `from`, of `rank`, in the cell `to`.
fn name(rank: u32, from: [i32; 2], to: [i32; 2]) -> u32 {
    let d = [from[0] - to[0], from[1] - to[1]];
    if d[0].abs() > REACH || d[1].abs() > REACH {
        return EMPTY;
    }
    (rank << 20) | (((d[0] + 512) as u32) << 10) | (d[1] + 512) as u32
}

/// What the texel `from` writes to the cell `to` it lands on, `near` there; the greatest stays: the
/// nearest.
pub fn mark(from: [i32; 2], to: [i32; 2], near: f32) -> u32 {
    name(rank(near), from, to)
}

/// The texel the mark of `cell` names.
pub fn source(mark: u32, cell: [i32; 2]) -> [i32; 2] {
    [
        cell[0] + ((mark >> 10) & 1023) as i32 - 512,
        cell[1] + (mark & 1023) as i32 - 512,
    ]
}

/// The picture before the title's, as [`Field::settle`] takes it.
#[derive(Clone, Copy)]
pub struct Older<'a> {
    /// What carries the title's picture to the camera of this one, as for [`flow`].
    pub before: &'a Warp,
    /// What carries this one to the moment shown.
    pub warp: &'a Warp,
    pub flows: &'a [Flow],
}

/// What the title's two pictures are to each other, by how much of what was not outside before the
/// movements explain ([`Field::shots`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shots {
    /// One shot: each thing is carried by its own movement.
    One,
    /// One shot, but too unlike for that: all is carried by the camera alone ([`Flow::by_camera`]).
    Unlike,
    /// Two shots, or as good as that: each picture is shown as it is for its half of the time.
    Two,
}

/// The flow texture and the landing grid, both `size` texels.
pub struct Field<'a> {
    pub size: [i32; 2],
    pub flows: &'a [Flow],
    pub rules: Rules,
}

impl Field<'_> {
    fn index(&self, at: [i32; 2]) -> usize {
        (at[1] * self.size[0] + at[0]) as usize
    }

    fn holds(&self, at: [i32; 2]) -> bool {
        (0..self.size[0]).contains(&at[0]) && (0..self.size[1]).contains(&at[1])
    }

    /// The cell a point of the picture is in, which may be outside the grid.
    fn cell(&self, p: [f32; 2]) -> [i32; 2] {
        std::array::from_fn(|i| (p[i] * self.size[i] as f32).floor() as i32)
    }

    /// The flow of the texel `at` as it is taken for pictures that are `shots` to each other.
    fn flow_at(&self, at: [i32; 2], shots: Shots) -> Flow {
        taken(self.flows[self.index(at)], shots)
    }

    /// How much of a movement of its own what is at `p`, of `flow`, has that could be wrong (0 to 1).
    /// None if it does not move by itself and the picture before shows the same surface where the
    /// camera leaves it: then it has only changed its look. Another thing there is somebody the
    /// title tells no movement of.
    fn looks(&self, older: &Older, p: [f32; 2], flow: &Flow) -> f32 {
        let moves = flow.moves(self.size);
        if !self.rules.camera || moves >= 1.0 {
            return 1.0;
        }
        let (was, grown) = older.before.lands(p, *flow);
        let there = self.cell(was);
        let same = grown > 0.0
            && self.holds(there)
            && rank(older.flows[self.index(there)].near).abs_diff(rank(flow.near / grown)) <= SAME;
        if same { moves } else { 1.0 }
    }

    /// How far the movement of what is at `p`, of `flow`, is to be trusted `ahead` of the picture, 0
    /// to 1: by its doubt, as far as it has a movement that could be wrong.
    fn trust(&self, older: &Older, p: [f32; 2], flow: &Flow, ahead: f32) -> f32 {
        let trust = flow.trust(ahead);
        let moves = if trust < 1.0 {
            self.looks(older, p, flow)
        } else {
            1.0
        };
        if moves < 1.0 {
            1.0 - (1.0 - trust) * moves
        } else {
            trust
        }
    }

    /// Sends the texel `from` to the cell it lands on: which one, and what it writes there.
    pub fn land(&self, warp: &Warp, from: [i32; 2], shots: Shots) -> Option<(usize, u32)> {
        let flow = self.flow_at(from, shots);
        let (at, grown) = warp.lands(centre(self.size, from), flow);
        let to = self.cell(at);
        let seen = grown > 0.0 && self.holds(to);
        seen.then(|| (self.index(to), mark(from, to, flow.near / grown)))
    }

    /// The grid of all texels sent.
    pub fn land_all(&self, warp: &Warp, shots: Shots) -> Vec<u32> {
        let mut marks = vec![EMPTY; self.flows.len()];
        for y in 0..self.size[1] {
            for x in 0..self.size[0] {
                if let Some((at, mark)) = self.land(warp, [x, y], shots) {
                    marks[at] = marks[at].max(mark);
                }
            }
        }
        marks
    }

    /// How many tiles of [`TILE`] cells the grid has each way.
    pub fn tiles(&self) -> [i32; 2] {
        self.size.map(|n| (n + TILE - 1) / TILE)
    }

    /// How many texels whose movement does not explain the title's pictures each tile has to do
    /// with: they are there, or land there, or were there before. What has only changed its look
    /// has no movement that could be wrong ([`Field::looks`]). `older`: the picture before, as for
    /// [`Field::settle`].
    pub fn loose(&self, warp: &Warp, older: &Older, shots: Shots) -> Vec<u32> {
        let tiles = self.tiles();
        let before = older.before;
        let mut loose = vec![0; (tiles[0] * tiles[1]) as usize];
        for y in 0..self.size[1] {
            for x in 0..self.size[0] {
                let flow = self.flow_at([x, y], shots);
                if flow.hidden || flow.doubt <= EXPLAINED {
                    continue;
                }
                let p = centre(self.size, [x, y]);
                if self.looks(older, p, &flow) <= 0.0 {
                    continue;
                }
                let mut last = None;
                for (at, grown) in [(p, 1.0), warp.lands(p, flow), before.lands(p, flow)] {
                    let cell = self.cell(at);
                    if grown > 0.0 && self.holds(cell) {
                        let tile = cell[1] / TILE * tiles[0] + cell[0] / TILE;
                        if last != Some(tile) {
                            loose[tile as usize] += 1;
                        }
                        last = Some(tile);
                    }
                }
            }
        }
        loose
    }

    /// How far a movement at `cell` is to be trusted by what is around it, 0 to 1. `loose`: the
    /// counts of the tiles, between whose middles it runs evenly. The last tiles each way may be cut
    /// off by the edge of the grid.
    fn steady(&self, loose: &[u32], cell: [i32; 2]) -> f32 {
        let tiles = self.tiles();
        let at = cell.map(|c| (c as f32 + 0.5) / TILE as f32 - 0.5);
        let from = at.map(f32::floor);
        let part = |x: i32, y: i32| {
            let x = (from[0] as i32 + x).clamp(0, tiles[0] - 1);
            let y = (from[1] as i32 + y).clamp(0, tiles[1] - 1);
            let cells = (self.size[0] - x * TILE).min(TILE) * (self.size[1] - y * TILE).min(TILE);
            loose[(y * tiles[0] + x) as usize] as f32 / cells as f32
        };
        let (fx, fy) = (at[0] - from[0], at[1] - from[1]);
        let top = part(0, 0) + (part(1, 0) - part(0, 0)) * fx;
        let low = part(0, 1) + (part(1, 1) - part(0, 1)) * fx;
        let share = top + (low - top) * fy;
        1.0 - ((share - LOOSE[0]) / (LOOSE[1] - LOOSE[0])).clamp(0.0, 1.0)
    }

    fn mark_at(&self, marks: &[u32], at: [i32; 2]) -> u32 {
        if self.holds(at) {
            marks[self.index(at)]
        } else {
            EMPTY
        }
    }

    /// The point of the title's picture that lands on `q`, following the texel `from` that landed
    /// near it: from where that texel is, and once more from the place this gives, if the picture
    /// shows the same thing there. And the flow of what is there.
    fn follow(&self, warp: &Warp, from: [i32; 2], q: [f32; 2], shots: Shots) -> ([f32; 2], Flow) {
        let flow = self.flow_at(from, shots);
        let p = back(warp, centre(self.size, from), flow, q);
        let cell = self.cell(p);
        if !self.holds(cell) {
            return (p, flow);
        }
        let there = self.flow_at(cell, shots);
        let same = rank(there.near).abs_diff(rank(flow.near)) <= SAME;
        if same {
            (back(warp, p, there, q), there)
        } else {
            (p, flow)
        }
    }

    /// The mark of `cell` with the cracks closed that open where a surface grew: a gap of one or two
    /// cells, empty or with something farther seen through it, between two marks of one nearer
    /// thing.
    pub fn close(&self, marks: &[u32], cell: [i32; 2]) -> u32 {
        let own = self.mark_at(marks, cell);
        let mut best = own;
        for step in [[1, 0], [0, 1], [1, 1], [1, -1]] {
            let at = |k: i32| self.mark_at(marks, [cell[0] + step[0] * k, cell[1] + step[1] * k]);
            let (back, fore) = ([at(-1), at(-2)], [at(1), at(2)]);
            for (a, b, k) in [
                (back[0], fore[0], -1),
                (back[0], fore[1], -1),
                (back[1], fore[0], 1),
            ] {
                let one = a != EMPTY && b != EMPTY && (a >> 20).abs_diff(b >> 20) <= SAME;
                let mark = if k < 0 { a } else { b };
                // The sky has cracks too, though nothing is farther.
                if one && (best == EMPTY || mark >> 20 > (best >> 20) + SAME) {
                    // The same texel, named from this cell.
                    let from = source(mark, [cell[0] + step[0] * k, cell[1] + step[1] * k]);
                    best = name(mark >> 20, from, cell);
                }
            }
        }
        best
    }

    /// The grid with its cracks closed.
    pub fn close_all(&self, marks: &[u32]) -> Vec<u32> {
        let cell = |i: usize| [i as i32 % self.size[0], i as i32 / self.size[0]];
        (0..marks.len())
            .map(|i| self.close(marks, cell(i)))
            .collect()
    }

    /// The ways from the middle of `cell` to what is shown there. `marks`: the grid, its cracks
    /// closed. `loose`: the counts of its tiles. `shots`: what the two pictures are to each other,
    /// as for the grid and the tiles.
    pub fn settle(
        &self,
        warp: &Warp,
        older: &Older,
        [marks, loose]: [&[u32]; 2],
        cell: [i32; 2],
        shots: Shots,
    ) -> Way {
        let mut way = self.leads(warp, older, marks, cell, shots);
        let mut steady = self.steady(loose, cell);
        if steady < 1.0 && 1.0 + warp.ahead >= 0.5 {
            // The title's picture as it is would show what is here in it, which may be shown where it
            // is at this moment too, beside what is not explained: a lamp post stood there twice.
            // Of the picture before nobody knows so well where its things went.
            let thing = self.flow_at(cell, shots);
            let (at, grown) = warp.lands(centre(self.size, cell), thing);
            let at = self.cell(at);
            if thing.explained() && grown > 0.0 && self.holds(at) {
                steady = steady.max(self.steady(loose, at));
            }
        }
        way.trust *= steady;
        way
    }

    /// Whether the picture before shows what the camera alone carries from `p` in the title's
    /// picture, of `flow`, to `q` ([`Shots::Unlike`]): it has the same surface where that came from.
    /// If it has another thing there, nearer or farther, and the camera leaves that thing here as
    /// well, the two pictures tell differently of this very place, and each is shown for its half
    /// of the time: what moved by itself stays whole. If the camera takes it elsewhere, it uncovered
    /// what is here, and only the title's picture has that.
    fn carried_from(&self, older: &Older, p: [f32; 2], flow: Flow, q: [f32; 2]) -> bool {
        if flow.stands {
            return true;
        }
        let (was, grown) = older.before.lands(p, flow);
        let (there, in_front) = (self.cell(was), grown > 0.0);
        if !in_front || !self.holds(there) {
            return false;
        }
        let it = older.flows[self.index(there)].by_camera();
        if rank(it.near).abs_diff(rank(flow.near / grown)) <= SAME {
            return true;
        }
        let (at, grown) = older.warp.lands(was, it);
        let off = |i: usize| ((at[i] - q[i]) * self.size[i] as f32).abs();
        grown > 0.0 && off(0).max(off(1)) <= HERE
    }

    /// [`Field::settle`], but for what is around the cell.
    fn leads(
        &self,
        warp: &Warp,
        older: &Older,
        marks: &[u32],
        cell: [i32; 2],
        shots: Shots,
    ) -> Way {
        let q = centre(self.size, cell);
        let bar = self.flow_at(cell, shots).bar;
        // A thing at `p` in the title's picture, and where the one before had it.
        let way = |p: [f32; 2], flow: Flow, seen: [bool; 2], trust: f32| {
            let (was, _) = older.before.lands(p, flow);
            Way {
                to: [p, was].map(|p| [p[0] - q[0], p[1] - q[1]]),
                seen,
                trust,
                bar,
            }
        };
        let mark = self.mark_at(marks, cell);
        if mark != EMPTY {
            let (p, flow) = self.follow(warp, source(mark, cell), q, shots);
            let before = match shots {
                Shots::Unlike => self.carried_from(older, p, flow, q),
                _ => !flow.hidden,
            };
            let trust = self.trust(older, p, &flow, warp.ahead);
            return way(p, flow, [true, before], trust);
        }
        // Not in the title's picture: a thing there hides it. What landed nearest to it on each of
        // the four sides, by its distance: the nearest of those things moved on from here, and what
        // lies behind it is the closest of the others. What stands on the screen (a film's bar) does
        // not go on into a place where the title's picture has nothing that stands: a turn took
        // the picture between the bars away from there, and the bars stayed.
        let stands = self.flow_at(cell, shots).stands;
        let mut beside = [(0, cell, 0); 4];
        for (side, step) in beside.iter_mut().zip([[1, 0], [-1, 0], [0, 1], [0, -1]]) {
            for k in 1..=SEARCH {
                let c = [cell[0] + step[0] * k, cell[1] + step[1] * k];
                let m = self.mark_at(marks, c);
                if m != EMPTY {
                    let from = source(m, c);
                    let there = self.flow_at(from, shots);
                    if !self.rules.camera || there.stands == stands {
                        *side = (rank(there.near), from, k);
                    }
                    break;
                }
            }
        }
        let front = beside.iter().fold(0, |rank, side| rank.max(side.0));
        let (mut from, mut steps) = (cell, 0);
        for behind in [true, false] {
            for &(rank, source, k) in &beside {
                let fits = k > 0 && (!behind || rank + BEHIND <= front);
                if fits && (steps == 0 || k < steps) {
                    (from, steps) = (source, k);
                }
            }
            if steps > 0 {
                break;
            }
        }
        if steps == 0 {
            return Way {
                bar,
                ..Way::default()
            };
        }
        // It goes on here as beside here, and the picture before has it where that says, unless
        // something nearer is there, or something that stands while this moves (a film's bars).
        // The doubt about one side is about all that are as far off: the next cell may take another
        // side, and lines would be drawn between them.
        let flow = self.flow_at(from, shots);
        let as_far = rank(flow.near) + SAME;
        let trust_of = |from: [i32; 2]| {
            let flow = self.flow_at(from, shots);
            self.trust(older, centre(self.size, from), &flow, warp.ahead)
        };
        let mut trust = trust_of(from);
        for &(rank, source, k) in &beside {
            if k > 0 && rank <= as_far {
                trust = trust.min(trust_of(source));
            }
        }
        let mut p = back(warp, q, flow, q);
        if self.rules.camera {
            for _ in 1..STEPS {
                p = back(warp, p, flow, q);
            }
        }
        let (was, grown) = older.before.lands(p, flow);
        let mut way = way(p, flow, [false, false], trust);
        let there = self.cell(was);
        if grown > 0.0 && self.holds(there) {
            let there = taken(older.flows[self.index(there)], shots);
            // Beyond the edge of the title's picture nothing of it covers what was there: a turn
            // took it out of the picture, whatever is nearer than what is beside it.
            let beyond = self.rules.camera && p.iter().any(|v| !(0.0..=1.0).contains(v));
            let nearer = rank(there.near) > rank(flow.near / grown) + SAME;
            way.seen[1] = (beyond || !nearer) && there.stands == flow.stands;
            // Leaves beside here that move each in its way would tear what is there into stripes.
            let (at, _) = older.warp.lands(was, there);
            let off = |i: usize| ((at[i] - q[i]) * self.size[i] as f32).abs();
            way.trust *= 1.0 - (off(0).max(off(1)) / STRAY - 1.0).clamp(0.0, 1.0);
        }
        way
    }

    /// Of the texels asked: how many there are, how many of them were not outside before, how many
    /// of those a movement explains, and how many of them speak against the camera
    /// ([`Flow::against`]). `before`: as for [`flow`]. A texel that was in the outermost cells before
    /// may have the flow of the one beside it ([`Planes::tested`]), which was outside: it says as
    /// little.
    pub fn asked(&self, before: &Warp) -> [u32; 4] {
        let (mut asked, mut inside, mut explained, mut against) = (0, 0, 0, 0);
        let edge = i32::from(self.rules.there);
        for y in (ASKED / 2..self.size[1]).step_by(ASKED as usize) {
            for x in (ASKED / 2..self.size[0]).step_by(ASKED as usize) {
                let flow = self.flows[self.index([x, y])];
                let (was, grown) = before.lands(centre(self.size, [x, y]), flow);
                let was = self.cell(was);
                asked += 1;
                if grown > 0.0 && (0..2).all(|i| (edge..self.size[i] - edge).contains(&was[i])) {
                    inside += 1;
                    explained += u32::from(flow.explained());
                    against += u32::from(flow.against(self.size));
                }
            }
        }
        [asked, inside, explained, against]
    }

    /// What the title's two pictures are to each other, whatever the camera says: two shots, or as
    /// good as that, if too much of what was not outside before is explained by no movement. What a
    /// turn brings in says nothing. Unlike pictures of which much moves by itself are two shots as
    /// well ([`AGAINST`]). `before`: as for [`flow`].
    pub fn shots(&self, before: &Warp) -> Shots {
        let [asked, inside, explained, against] = self.asked(before).map(|n| n as f32);
        let unlike = explained < ONE_SHOT * inside;
        let few = inside < INSIDE * asked;
        if !self.rules.camera {
            return if unlike || few {
                Shots::Two
            } else {
                Shots::One
            };
        }
        if few || explained < TWO_SHOTS * inside || unlike && against > CONTRADICTS * inside {
            Shots::Two
        } else if unlike {
            Shots::Unlike
        } else {
            Shots::One
        }
    }
}

/// `flow` as it is taken for pictures that are `shots` to each other.
fn taken(flow: Flow, shots: Shots) -> Flow {
    if shots == Shots::Unlike {
        flow.by_camera()
    } else {
        flow
    }
}

/// The point from which a thing with the flow of `p` lands on `q`. What comes nearer grows as its
/// distance shrinks, so a way on it is that much shorter in the title's picture.
fn back(warp: &Warp, p: [f32; 2], flow: Flow, q: [f32; 2]) -> [f32; 2] {
    let (at, grown) = warp.lands(p, flow);
    [p[0] + (q[0] - at[0]) * grown, p[1] + (q[1] - at[1]) * grown]
}

/// From a point of the picture shown to where the title's pictures show the same.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Way {
    /// To the title's picture and to the one before it (pictures).
    pub to: [[f32; 2]; 2],
    /// Which of the two shows it.
    pub seen: [bool; 2],
    /// How far the movement is to be trusted, 0 to 1.
    pub trust: f32,
    /// A film's black bar is here or beside it: what both pictures show black stays so, whatever
    /// lands on it.
    pub bar: bool,
}

/// Ways that differ by more than this many cells lead to different things.
pub const APART: f32 = 0.75;

/// The way textures, `size` texels.
pub struct Ways {
    pub size: [i32; 2],
    pub ways: Vec<Way>,
}

impl Ways {
    fn way(&self, x: i32, y: i32) -> Way {
        let (x, y) = (x.clamp(0, self.size[0] - 1), y.clamp(0, self.size[1] - 1));
        self.ways[(y * self.size[0] + x) as usize]
    }

    /// Whether a film's bar is at the point `p` or beside it.
    fn in_bar(&self, p: [f32; 2]) -> bool {
        let [x, y] = [0, 1].map(|i| (p[i] * self.size[i] as f32).floor() as i32);
        self.way(x, y).bar
    }

    /// The ways from the point `q`: between those of the four cells around it, or those of the cell
    /// it is in where they lead to different things.
    pub fn at(&self, q: [f32; 2]) -> Way {
        let size = self.size.map(|n| n as f32);
        let (x, y) = (q[0] * size[0], q[1] * size[1]);
        let own = self.way(x.floor() as i32, y.floor() as i32);
        let (left, top) = ((x - 0.5).floor(), (y - 0.5).floor());
        let (fx, fy) = (x - 0.5 - left, y - 0.5 - top);
        let (l, t) = (left as i32, top as i32);
        let four = [(l, t), (l + 1, t), (l, t + 1), (l + 1, t + 1)].map(|(x, y)| self.way(x, y));
        let mixed = |part: &dyn Fn(&Way) -> f32| {
            let [a, b, c, d] = four.each_ref().map(part);
            (a * (1.0 - fx) + b * fx) * (1.0 - fy) + (c * (1.0 - fx) + d * fx) * fy
        };
        let to = std::array::from_fn(|which| {
            let own = own.to[which];
            let mixed: [f32; 2] = std::array::from_fn(|i| mixed(&|w: &Way| w.to[which][i]));
            let off = |i: usize| ((mixed[i] - own[i]) * size[i]).abs();
            if off(0).max(off(1)) < APART {
                mixed
            } else {
                own
            }
        });
        Way {
            to,
            seen: own.seen,
            trust: mixed(&|w: &Way| w.trust),
            bar: own.bar,
        }
    }
}

/// What is shown of two colours for one place, `part` of it the second's: both mixed where they are
/// alike. Where they are not, a mix shows two things one through the other: only the one there is
/// more of.
fn one_of(a: [f32; 3], b: [f32; 3], part: f32) -> [f32; 3] {
    let differ = ((apart(a, b) - DIFFER[0]) / DIFFER[1]).clamp(0.0, 1.0);
    let more = f32::from(u8::from(part >= 0.5));
    let part = part + (more - part) * differ;
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * part)
}

/// The colour shown at the point `q`, `ahead` steps after the title's picture `now`. `was`: the
/// picture before it, for a moment between the two. `cut`: they are of two shots
/// ([`Field::another_shot`]).
pub fn shown(
    now: &Image,
    was: Option<&Image>,
    ways: &Ways,
    cut: bool,
    ahead: f32,
    q: [f32; 2],
) -> [f32; 3] {
    // How much of the newer picture there is in a mix.
    let part = if was.is_some() { 1.0 + ahead } else { 1.0 };
    if cut {
        return was
            .filter(|_| part < 0.5)
            .map_or(now.at(q), |was| was.at(q));
    }
    let plain = was.map_or(now.at(q), |was| one_of(was.at(q), now.at(q), part));
    let way = ways.at(q);
    if way.bar && both_black(now, was.unwrap_or(now), q) {
        return plain;
    }
    let from = way.to.map(|to| [q[0] + to[0], q[1] + to[1]]);
    let within = |p: [f32; 2]| p.iter().all(|v| (0.0..=1.0).contains(v));
    let mut new = (way.seen[0] && within(from[0])).then(|| now.at(from[0]));
    let old = was.filter(|_| way.seen[1] && within(from[1]));
    let mut old = old.map(|was| was.at(from[1]));
    if !(old.zip(new)).is_some_and(|(old, new)| apart(old, new) <= DIFFER[0]) {
        // One of them may come out of a film's bar, which hides what goes there.
        new = new.filter(|_| !ways.in_bar(from[0]));
        old = old.filter(|_| !ways.in_bar(from[1]));
    }
    let (made, trust) = match (old, new) {
        (Some(old), Some(new)) => (one_of(old, new, part), way.trust),
        (Some(one), None) | (None, Some(one)) => (one, way.trust),
        (None, None) => (plain, 0.0),
    };
    one_of(plain, made, trust)
}

#[cfg(test)]
mod turned;

#[cfg(test)]
mod tests {
    use super::super::view::tests::camera;
    use super::*;

    const SIZE: [i32; 2] = [64, 36];

    /// A field where every texel has the flow `flow_of` gives for its middle.
    fn flows(flow_of: impl Fn([f32; 2]) -> Flow) -> Vec<Flow> {
        (0..SIZE[0] * SIZE[1])
            .map(|i| flow_of(centre(SIZE, [i % SIZE[0], i / SIZE[0]])))
            .collect()
    }

    /// The ways by the flows of the picture before and of this one, taken for one shot.
    fn settled(flows: [&[Flow]; 2], warp: &Warp) -> Ways {
        settled_as(flows, warp, Shots::One)
    }

    /// The same for two pictures that are `shots` to each other.
    fn settled_as([older, flows]: [&[Flow]; 2], warp: &Warp, shots: Shots) -> Ways {
        let field = Field {
            size: SIZE,
            flows,
            rules: Rules::ALL,
        };
        let marks = field.close_all(&field.land_all(warp, shots));
        let cells = 0..SIZE[0] * SIZE[1];
        let older = Older {
            before: &Warp::straight(-1.0),
            warp: &Warp::straight(1.0 + warp.ahead),
            flows: older,
        };
        let loose = field.loose(warp, &older, shots);
        let cell = |i: i32| [i % SIZE[0], i / SIZE[0]];
        let ways = cells
            .map(|i| field.settle(warp, &older, [&marks, &loose], cell(i), shots))
            .collect();
        Ways { size: SIZE, ways }
    }

    #[test]
    fn a_mark_names_its_texel_and_the_nearer_thing_is_greater() {
        for (from, to) in [([0, 0], [0, 0]), ([600, 3], [120, 300]), ([5, 9], [510, 0])] {
            let m = mark(from, to, 0.2);
            assert_ne!(m, EMPTY);
            assert_eq!(source(m, to), from);
            assert_eq!(m >> 20, rank(0.2));
        }
        assert_eq!(mark([0, 0], [600, 0], 1.0), EMPTY, "too far to name");
        // Whatever the texels: distance decides.
        assert!(mark([0, 0], [500, 500], 1.0 / 3.0) > mark([500, 500], [0, 0], 1.0 / 4.0));
        // From a hand's breadth to the horizon, and never nothing.
        assert!(rank(1.0 / 0.2) > rank(1.0) && rank(1.0) > rank(1.0 / 4000.0));
        assert!(rank(0.0) >= 1 && rank(1e9) <= 4095);
        // One surface a few percent farther from cell to cell is one thing; a metre behind is not.
        assert!(rank(1.0 / 3.0).abs_diff(rank(1.0 / 3.2)) <= SAME);
        assert!(rank(1.0 / 3.0) - rank(1.0 / 4.0) > SAME);
    }

    /// The camera turns about a person it follows: the ground stands, the person goes along, a car
    /// moves on its own, and each is seen as what it is.
    #[test]
    fn the_flow_tells_what_stands_what_goes_along_and_what_moves() {
        let v = camera([10.0, 20.0, 1.7], 0.3, -0.1);
        // One step before: 0.1 rad less, about a point 3.4 m before the eye, and 0.2 m farther back.
        let was = View {
            eye: [0.0; 3],
            ..camera([0.0; 3], 0.2, -0.1)
        };
        let walked = [-0.06f32, 0.19, 0.0];
        let about = sub(pivot(&v, 3.4), walked);
        let was = View {
            eye: add_scaled(about, was.back, 3.4),
            ..was
        };
        let before = Warp::new(&v, &was, -1.0, 3.4);
        let seen = |p: [f32; 2], distance: f32, moved: [f32; 3]| {
            let (there, _) = was.project(sub(v.point(p, distance), moved));
            flow(
                &before,
                p,
                Some([there[0] - p[0], there[1] - p[1]]),
                1.0 / distance,
            )
        };
        let small = |f: Flow| f.own[0].abs() < 1e-3 && f.own[1].abs() < 1e-3;
        let wall = seen([0.2, 0.4], 15.0, [0.0; 3]);
        assert!(wall.along == 0.0 && small(wall), "{wall:?}");
        let person = seen([0.52, 0.55], 3.4, walked);
        assert!(person.along == 1.0 && small(person), "{person:?}");
        let car = seen([0.7, 0.5], 12.0, [0.0, 0.8, 0.0]);
        assert!(!small(car), "{car:?}");
        // The sky: no movement of its own whatever its depth says.
        assert_eq!(
            flow(&before, [0.1, 0.1], None, 1e-4),
            Flow {
                near: 1e-4,
                ..Flow::default()
            }
        );
        // Carried on by one step, the car is where the street would show it.
        let on = v; // The camera stays; only the car's own movement is left.
        let (at, _) = Warp::new(&v, &on, 1.0, 3.4).lands([0.7, 0.5], car);
        let (want, _) = v.project(add_scaled(v.point([0.7, 0.5], 12.0), [0.0, 0.8, 0.0], 1.0));
        assert!(
            (at[0] - want[0]).abs() < 0.01 && (at[1] - want[1]).abs() < 0.01,
            "{at:?}, not {want:?}"
        );
    }

    #[test]
    fn the_edge_of_a_near_thing_takes_in_the_texels_beside_it() {
        let mut texels = vec![(0.01, None); 25];
        texels[12] = (0.5, Some([0.1, 0.0]));
        let planes = Planes {
            size: [5, 5],
            texels: &texels,
            rules: Rules::ALL,
        };
        let near = |x, y| planes.flow(&Warp::straight(-1.0), [x, y]).near;
        assert_eq!(
            [near(2, 2), near(1, 2), near(3, 2), near(2, 1), near(2, 3)],
            [0.5; 5]
        );
        assert_eq!([near(1, 1), near(0, 2), near(4, 4)], [0.01; 3]);
        // Its movement comes with it, forward.
        let own = planes.flow(&Warp::straight(-1.0), [1, 2]).own;
        assert!((own[0] + 0.1).abs() < 1e-6 && own[1] == 0.0, "{own:?}");
    }

    #[test]
    fn a_picture_at_its_own_moment_stays_as_it_is() {
        let flows = flows(|p| Flow {
            own: [0.03, -0.01],
            near: 0.05 + p[1],
            ..Flow::default()
        });
        let ways = settled([&flows; 2], &Warp::STILL);
        let stays = |w: &Way| w.seen[0] && w.to[0].iter().all(|x| x.abs() < 1e-6);
        assert!(ways.ways.iter().all(stays));
        assert!(stays(&ways.at([0.3, 0.7])));
    }

    /// The whole picture slides to the right by three cells and a quarter: every cell finds the
    /// point it comes from, between texels too, and the strip that opens on the left is in neither
    /// picture.
    #[test]
    fn every_cell_finds_where_its_point_came_from() {
        let slide = 3.25 / SIZE[0] as f32;
        let flows = flows(|_| Flow {
            own: [slide * 2.0, 0.0],
            near: 0.1,
            ..Flow::default()
        });
        let ways = settled([&flows; 2], &Warp::straight(0.5));
        for y in 0..SIZE[1] {
            for x in 0..SIZE[0] {
                let way = ways.ways[(y * SIZE[0] + x) as usize];
                assert_eq!(way.seen, [x >= 3; 2], "at {x}");
                for (to, by) in way.to.iter().zip([slide, slide * 3.0]) {
                    let right = (to[0] + by).abs() < 1e-5 && to[1].abs() < 1e-6;
                    assert!(right, "{to:?} at {x}");
                }
            }
        }
    }

    /// A near thing moves in front of a far one: it covers what it lands on, and what it covers in
    /// the title's picture is taken from the one before, where the far thing is.
    #[test]
    fn what_a_near_thing_covers_is_taken_from_the_picture_before() {
        let is_near = |p: [f32; 2]| (0.4..0.6).contains(&p[0]) && (0.3..0.7).contains(&p[1]);
        let of = |p| match is_near(p) {
            true => Flow {
                own: [0.2, 0.0],
                near: 1.0 / 3.0,
                ..Flow::default()
            },
            false => Flow {
                near: 1.0 / 20.0,
                ..Flow::default()
            },
        };
        let older = flows(|p| of([p[0] + 0.2, p[1]]));
        let flows = flows(of);
        // Half a step back, it is a tenth of the picture to the left.
        let ways = settled([&older, &flows], &Warp::straight(-0.5));
        // Had it been there before as well, no picture would show what is behind it.
        let never = settled([&flows; 2], &Warp::straight(-0.5));
        for i in 0..SIZE[0] * SIZE[1] {
            let q = centre(SIZE, [i % SIZE[0], i / SIZE[0]]);
            let way = ways.ways[i as usize];
            let from = [q[0] + way.to[0][0], q[1] + way.to[0][1]];
            let covers = is_near([q[0] + 0.1, q[1]]);
            let edge = [0.3, 0.4, 0.5, 0.6].iter().any(|e| (q[0] - e).abs() < 0.02)
                || [0.3, 0.7].iter().any(|e| (q[1] - e).abs() < 0.04);
            if edge {
                continue;
            }
            assert_eq!(way.seen, [covers || !is_near(q), true], "{q:?}");
            if way.seen[0] {
                assert_eq!(is_near(from), covers, "{q:?} shows {from:?}");
            } else {
                assert_eq!(way.to[1], [0.0; 2], "the far thing stands, {q:?}");
                assert_eq!(never.ways[i as usize].seen, [false; 2], "{q:?}");
            }
        }
    }

    /// A surface that comes nearer grows: the cells between its texels are closed, and nothing
    /// behind it shines through.
    #[test]
    fn a_surface_that_grows_has_no_cracks() {
        let (from, near_by) = (camera([0.0; 3], 0.0, 0.0), 5.0);
        let on = View {
            eye: add_scaled(from.eye, from.back, -2.0),
            ..from
        };
        let flows = flows(|_| Flow {
            near: 1.0 / near_by,
            ..Flow::default()
        });
        let warp = Warp::new(&from, &on, 1.0, 3.4);
        let field = Field {
            size: SIZE,
            flows: &flows,
            rules: Rules::ALL,
        };
        let open = field.land_all(&warp, Shots::One);
        assert!(
            open.iter().filter(|m| **m == EMPTY).count() > 500,
            "it grows by two thirds"
        );
        let ways = settled([&flows; 2], &warp);
        for i in 0..SIZE[0] * SIZE[1] {
            let (x, y) = (i % SIZE[0], i / SIZE[0]);
            // The outermost cells may have a texel on one side only.
            if x < 2 || y < 2 || x >= SIZE[0] - 2 || y >= SIZE[1] - 2 {
                continue;
            }
            let q = centre(SIZE, [x, y]);
            let way = ways.ways[i as usize];
            let want = [(0.5 - q[0]) * 0.4, (0.5 - q[1]) * 0.4];
            assert!(way.seen[0], "{q:?}");
            let off = (0..2).map(|i| (way.to[0][i] - want[i]).abs());
            assert!(
                off.fold(0.0, f32::max) < 2e-3,
                "{q:?}: {way:?}, not {want:?}"
            );
        }
    }

    /// Between cells of one surface the way runs evenly; across an edge it does not mix the two.
    #[test]
    fn the_way_is_smooth_on_a_surface_and_sharp_at_its_edge() {
        let cell = 1.0 / SIZE[0] as f32;
        let way = |x: i32| {
            let to = if x < 32 { x as f32 * 0.1 } else { 8.0 };
            Way {
                to: [[to * cell, 0.0], [-to * cell, 0.0]],
                seen: [x < 32, true],
                trust: if x < 32 { 1.0 } else { 0.0 },
                bar: false,
            }
        };
        let ways = Ways {
            size: SIZE,
            ways: (0..SIZE[0] * SIZE[1]).map(|i| way(i % SIZE[0])).collect(),
        };
        let at = |x: f32| ways.at([x * cell, 0.5]);
        let leads = |x: f32, to: f32| {
            let way = at(x).to;
            (way[0][0] - to * cell).abs() < 1e-6 && (way[1][0] + to * cell).abs() < 1e-6
        };
        assert!(leads(10.5, 1.0));
        assert!(leads(11.0, 1.05), "half way between two cells");
        assert!(at(31.9).seen[0] && leads(31.9, 3.1));
        assert!(!at(32.1).seen[0] && leads(32.1, 8.0));
        // Trust runs evenly over the edge.
        assert!((at(32.0).trust - 0.5).abs() < 1e-5 && at(30.0).trust == 1.0);
    }

    #[test]
    fn a_flow_goes_through_its_texture() {
        for flags in 0..16 {
            for doubt in [0.0, 0.25, 0.5, 1.0] {
                let flow = Flow {
                    own: [0.25, -0.5],
                    near: 0.125,
                    along: (flags % 2) as f32,
                    doubt,
                    hidden: flags & 2 != 0,
                    stands: flags & 4 != 0,
                    bar: flags & 8 != 0,
                };
                assert_eq!(Flow::of(flow.texel()), flow);
            }
        }
    }

    /// Two pictures of `SIZE` times two pixels, by what they show at a point, and what the title
    /// says of the second: one over the distance and the movement to the first.
    struct Two {
        pictures: [Vec<[f32; 4]>; 2],
        texels: [Vec<(f32, Option<[f32; 2]>)>; 2],
    }

    const FINE: [i32; 2] = [SIZE[0] * 2, SIZE[1] * 2];

    impl Two {
        /// `paint` and `says` get the point and the time: 0 for the first picture, 1 for the second.
        fn new(
            paint: impl Fn([f32; 2], f32) -> [f32; 3],
            says: impl Fn([f32; 2], f32) -> (f32, Option<[f32; 2]>),
        ) -> Two {
            let points = |size: [i32; 2]| {
                (0..size[0] * size[1]).map(move |i| centre(size, [i % size[0], i / size[0]]))
            };
            let picture = |t: f32| {
                let texel = |q| {
                    let [r, g, b] = paint(q, t);
                    [r, g, b, 1.0]
                };
                points(FINE).map(texel).collect()
            };
            Two {
                pictures: [picture(0.0), picture(1.0)],
                texels: [0.0, 1.0].map(|t| points(SIZE).map(|p| says(p, t)).collect()),
            }
        }

        fn images(&self) -> [Image<'_>; 2] {
            [0, 1].map(|i| Image {
                size: FINE,
                texels: &self.pictures[i],
            })
        }

        /// The flows of the first, and of the second held against it.
        fn flows(&self) -> [Vec<Flow>; 2] {
            let before = Warp::straight(-1.0);
            let [was, now] = self.images();
            let cells = |i: i32| [i % SIZE[0], i / SIZE[0]];
            let all = |texels, pair: Option<&Pair>| -> Vec<Flow> {
                let planes = Planes {
                    size: SIZE,
                    texels,
                    rules: Rules::ALL,
                };
                let flow = |i| planes.tested(&before, cells(i), pair);
                (0..SIZE[0] * SIZE[1]).map(flow).collect()
            };
            let flows = all(&self.texels[0], None);
            assert!(flows.iter().all(|f| f.doubt == 1.0), "nothing to go by");
            let pair = Pair {
                now,
                was,
                flows: &flows,
            };
            let held = all(&self.texels[1], Some(&pair));
            [flows, held]
        }

        /// What they are taken for.
        fn shots(&self) -> Shots {
            let [_, flows] = self.flows();
            let field = Field {
                size: SIZE,
                flows: &flows,
                rules: Rules::ALL,
            };
            field.shots(&Warp::straight(-1.0))
        }

        /// The picture `ahead` of the second, the two taken for `shots`: each of its points and its
        /// colour there.
        fn shown(&self, ahead: f32, shots: Shots) -> Vec<([f32; 2], [f32; 3])> {
            let [older, flows] = self.flows();
            let ways = settled_as([&older, &flows], &Warp::straight(ahead), shots);
            let [was, now] = self.images();
            let was = (ahead < 0.0).then_some(&was);
            let cut = shots == Shots::Two;
            (0..FINE[0] * FINE[1])
                .map(|i| centre(FINE, [i % FINE[0], i / FINE[0]]))
                .map(|q| (q, shown(&now, was, &ways, cut, ahead, q)))
                .collect()
        }
    }

    /// Stripes and waves, not the same anywhere near.
    fn cloth(p: [f32; 2]) -> [f32; 3] {
        let wave = |v: f32| 0.5 + 0.4 * v.sin();
        [
            wave(p[0] * 61.0 + p[1] * 7.0),
            wave(p[1] * 53.0 - p[0] * 11.0),
            wave((p[0] + p[1]) * 37.0),
        ]
    }

    /// A camera that follows a boat over water: the title's vectors say of the wake that it moves
    /// back as the water does, but it stands on the screen. Water there is none of here.
    #[test]
    fn what_the_vectors_tell_wrongly_stays_where_it_is() {
        let moved = [4.0 / SIZE[0] as f32, 0.0];
        let wake = |p: [f32; 2]| p[0] < 0.5;
        // The wake stands; the rest goes left by four texels a step.
        let paint = |p: [f32; 2], t: f32| match wake(p) {
            true => cloth(p),
            false => cloth([p[0] + moved[0] * t, p[1]]),
        };
        let two = Two::new(paint, |_, _| (0.1, Some(moved)));
        for (i, f) in two.flows()[1].iter().enumerate() {
            let p = centre(SIZE, [i as i32 % SIZE[0], i as i32 / SIZE[0]]);
            let edge = (p[0] - 0.5).abs() < 0.12 || p[0] > 0.9;
            let own = if wake(p) { 0.0 } else { -moved[0] };
            assert!(
                edge || ((f.own[0] - own).abs() < 1e-6 && f.doubt < 0.2 && !f.hidden),
                "{p:?}: {f:?}"
            );
        }
        // So half way between the two, and half a step on, the wake is where it is and whole. A tile
        // around the edge, and the side where new things come in, may stay the title's own picture.
        let tile = TILE as f32 / SIZE[0] as f32;
        for ahead in [-0.5, 0.5] {
            for (q, got) in two.shown(ahead, Shots::One) {
                let away = (q[0] - 0.5).abs() < 0.12 || q[0] > 0.85;
                let near = (q[0] - 0.5).abs() < tile || q[0] > 0.85 - tile;
                let want = paint(q, 1.0 + ahead);
                let held = near && apart(got, paint(q, 1.0)) < 0.06;
                assert!(
                    away || held || apart(got, want) < 0.06,
                    "{ahead} {q:?}: {got:?}, not {want:?}"
                );
            }
        }
    }

    /// Movements that explain nothing: between the two pictures there is the nearer of them, and
    /// beyond them the last as it is; nothing is carried anywhere.
    #[test]
    fn what_no_movement_explains_is_never_torn() {
        // Everything changes a little everywhere, and the vectors point away from it all.
        let paint = |p: [f32; 2], t: f32| cloth([p[0] * (1.0 + t), p[1]]);
        let two = Two::new(paint, |p, _| (0.1, Some([0.2 * p[1] - 0.1, 0.15])));
        let [older, flows] = two.flows();
        let doubted = flows.iter().filter(|f| f.trust(-0.5) < 0.5).count();
        assert!(
            doubted * 10 > flows.len() * 8,
            "{doubted} of {}",
            flows.len()
        );
        assert_eq!(two.shots(), Shots::Two);
        let [was, now] = two.images();
        // As two shots: each picture for its half of the time.
        for (ahead, of) in [(-0.8, was), (-0.3, now), (0.4, now)] {
            assert!(
                two.shown(ahead, Shots::Two)
                    .iter()
                    .all(|&(q, c)| c == of.at(q))
            );
        }
        // Taken for one shot all the same: the nearer, but for the few that agree by chance.
        let ways = settled([&older, &flows], &Warp::straight(-0.25));
        let mut other = 0;
        for i in 0..FINE[0] * FINE[1] {
            let q = centre(FINE, [i % FINE[0], i / FINE[0]]);
            let (a, b) = (was.at(q), now.at(q));
            let got = shown(&now, Some(&was), &ways, false, -0.25, q);
            other += i32::from(apart(got, one_of(a, b, 0.75)) > 0.05);
        }
        assert!(other * 10 < FINE[0] * FINE[1], "{other}");
    }

    /// A film's black bars, of which the title's planes know nothing: they stand, and nothing of
    /// them comes into the picture between them.
    #[test]
    fn black_bars_stay_out_of_the_picture() {
        let by = 6.0 / SIZE[1] as f32;
        let bars = |p: [f32; 2]| !(0.125..0.875).contains(&p[1]);
        let paint = |p: [f32; 2], t: f32| match bars(p) {
            true => [0.0; 3],
            false => cloth([p[0], p[1] + by * t]).map(|c| 0.3 + 0.7 * c),
        };
        for way in [1.0, -1.0] {
            let paint = |p: [f32; 2], t: f32| paint(p, t * way);
            let two = Two::new(paint, |_, _| (0.05, Some([0.0, by * way])));
            for ahead in [-0.75, -0.5, -0.25] {
                for (q, c) in two.shown(ahead, Shots::One) {
                    // But for the pixels the edge is in.
                    if [0.125, 0.875].iter().all(|e| (q[1] - e).abs() > 0.02) {
                        let bright = c[0].max(c[1]).max(c[2]);
                        assert_eq!(bright < 0.2, bars(q), "{way} {ahead} {q:?}: {c:?}");
                    }
                }
            }
        }
    }

    /// The camera turns so fast that half of the picture is new: one shot all the same.
    #[test]
    fn a_fast_turn_is_no_other_shot() {
        let by = 0.5;
        let paint = |p: [f32; 2], t: f32| cloth([p[0] + by * t, p[1]]);
        let two = Two::new(paint, |_, _| (0.1, Some([by, 0.0])));
        let [_, flows] = two.flows();
        let hidden = flows.iter().filter(|f| f.hidden).count();
        assert!(hidden * 20 > flows.len() * 9, "{hidden} of {}", flows.len());
        assert_eq!(two.shots(), Shots::One);
        // Where both show it, it is where it is.
        let half = two.shown(-0.5, Shots::One);
        let off = (half.iter())
            .filter(|(q, _)| q[0] > 0.3 && q[0] < 0.7)
            .map(|&(q, c)| apart(c, paint(q, 0.5)))
            .fold(0.0, f32::max);
        assert!(off < 0.12, "{off}");
    }

    /// The camera pans, and what left the newer picture stands beside leaves of which every other
    /// band moves as the wind has it. The older picture is not torn into bands there: it is shown
    /// where its own movement says it is, or the nearer of the two is.
    #[test]
    fn what_left_the_picture_is_not_torn_by_the_leaves_beside_it() {
        let by = 0.25;
        // Leaves of one green, and left of them a wall that only the older picture shows.
        let paint = |p: [f32; 2], t: f32| match p[0] + by * t < 0.2 {
            true => [0.9, 0.2, 0.9],
            false => [0.4, 0.6, 0.3],
        };
        let windy = |p: [f32; 2]| (p[1] * 6.0) as i32 % 2 == 1;
        let says = |p: [f32; 2], t: f32| {
            let wind = if t > 0.5 && windy(p) { 0.3 } else { 0.0 };
            (0.1, Some([by + wind, 0.0]))
        };
        let two = Two::new(paint, says);
        // How green it is there: the wall 0.2, the leaves 0.6.
        // Never both; up to the middle of the step the wall whole, and once it has gone the leaves.
        // From the middle on, while it goes, a band not explained shows the newer picture.
        for (ahead, walls) in [(-0.75, 432), (-0.55, 432), (-0.5, 100), (-0.25, 0)] {
            let (mut wall, mut all) = (0, 0);
            for (q, [_, green, _]) in two.shown(ahead, Shots::One) {
                if (0.015..0.06).contains(&q[0]) {
                    assert!(!(0.21..0.59).contains(&green), "both at {q:?}: {green}");
                    wall += i32::from(green < 0.21);
                    all += 1;
                }
            }
            assert_eq!(all, 432);
            let fits = if walls == 100 {
                wall > walls
            } else {
                wall == walls
            };
            assert!(fits, "{ahead}: {wall} of {all}");
        }
    }

    /// A lamp post the camera drives past, beside much that no movement explains: it is told well, so
    /// it is where it is at each moment, and nowhere else, not even in what stays as it is around.
    #[test]
    fn a_thing_told_well_stands_nowhere_twice() {
        let by = 0.15;
        let post = |p: [f32; 2], t: f32| (p[0] - 0.35 - by * t).abs() < 0.03;
        // Right of it everything changes, whatever the vectors say.
        let paint = |p: [f32; 2], t: f32| match post(p, t) {
            true => [0.9, 0.1, 0.1],
            false if p[0] > 0.6 => cloth([p[0] * (1.0 + t), p[1]]).map(|c| 0.2 + 0.2 * c),
            false => [0.3, 0.3, 0.3],
        };
        let says = |p: [f32; 2], t: f32| match post(p, t) {
            true => (0.5, Some([-by, 0.0])),
            false => (0.1, Some([0.0, 0.0])),
        };
        let two = Two::new(paint, says);
        for ahead in [-0.4, -0.25] {
            let shown = two.shown(ahead, Shots::One);
            let red = |(_, c): &&([f32; 2], [f32; 3])| c[0] > 0.6;
            let is = shown.iter().filter(red).count();
            let is_there = shown.iter().filter(red);
            let off = |q: [f32; 2]| (q[0] - 0.35 - by * (1.0 + ahead)).abs();
            let elsewhere = is_there.filter(|(q, _)| off(*q) > 0.05).count();
            assert!(is > 0, "{ahead}: gone");
            assert!(
                elsewhere * 20 < is,
                "{ahead}: {elsewhere} of {is} elsewhere"
            );
        }
    }

    /// Somebody in red who walks before a wall the title's camera turns past, or stands before, by
    /// so far a step as in a film on the phone. `told`: the title's vectors know how. The most
    /// pixels, in thousandths of the picture, that show him and the wall one through the other.
    fn twice(turn: f32, walk: f32, told: bool) -> usize {
        const RED: [f32; 3] = [0.9, 0.1, 0.1];
        let him = |p: [f32; 2], t: f32| {
            let middle = 0.45 + walk * t;
            (p[0] - middle).abs() < 0.08 && (0.2..0.9).contains(&p[1])
        };
        let paint = |p: [f32; 2], t: f32| match him(p, t) {
            true => RED,
            false => [0.1, 0.5 + 0.1 * ((p[0] + turn * t) * 40.0).sin(), 0.7],
        };
        let says = |p: [f32; 2], t: f32| match him(p, t) {
            true => (0.5, Some([if told { -walk } else { 0.0 }, 0.0])),
            false => (0.1, Some([turn, 0.0])),
        };
        let two = Two::new(paint, says);
        let ghosts = |ahead: f32| {
            let through = |c: &[f32; 3]| c[0] > 0.2 && c[0] < 0.8;
            let shown = two.shown(ahead, Shots::One);
            shown.iter().filter(|(_, c)| through(c)).count() * 1000 / shown.len()
        };
        let most = [-0.8, -0.6, -0.5, -0.4, -0.2].map(ghosts);
        most.into_iter().fold(0, usize::max)
    }

    /// Whatever the title's vectors say of somebody who moves far in a step, and whether the camera
    /// stands or turns, he is there once and never half: where the movement does not hold, the
    /// nearer picture is shown and not both.
    #[test]
    fn nobody_is_seen_twice() {
        for turn in [0.0, 0.06] {
            for told in [true, false] {
                let ghosts = twice(turn, 0.2, told);
                assert!(ghosts <= 5, "turn {turn}, told {told}: {ghosts} of 1000");
            }
        }
    }

    /// A film the title's camera says nothing of: somebody walks fast before a wall that changes its
    /// look a little everywhere, and the title's vectors know of him or do not. The pictures are too
    /// unlike for their movements and not unlike enough for two shots: every pixel shows one of the
    /// two as it stands, the nearer in time where they differ, as when they were taken for two shots.
    /// Nobody is carried anywhere, so nobody is seen twice or in pieces.
    #[test]
    fn a_film_without_a_camera_is_held_when_its_pictures_are_unlike() {
        const RED: [f32; 3] = [0.9, 0.1, 0.1];
        for told in [true, false] {
            let him = |p: [f32; 2], t: f32| {
                (p[0] - 0.3 - 0.25 * t).abs() < 0.08 && (0.2..0.9).contains(&p[1])
            };
            let paint = |p: [f32; 2], t: f32| match him(p, t) {
                true => RED,
                false if p[1] > 0.75 => {
                    cloth([p[0] * (1.0 + 0.3 * t), p[1]]).map(|c| 0.3 + 0.4 * c)
                }
                false => [0.1, 0.5 + 0.1 * (p[0] * 40.0).sin(), 0.7],
            };
            let says = |p: [f32; 2], t: f32| match him(p, t) {
                true => (0.5, Some([if told { -0.25 } else { 0.0 }, 0.0])),
                false => (0.1, Some([0.0; 2])),
            };
            let two = Two::new(paint, says);
            assert_eq!(two.shots(), Shots::Unlike, "told {told}");
            let [was, now] = two.images();
            for ahead in [-0.8f32, -0.55, -0.45, -0.2] {
                for (q, got) in two.shown(ahead, Shots::Unlike) {
                    let held = one_of(was.at(q), now.at(q), 1.0 + ahead);
                    assert!(
                        apart(got, held) < 1.0e-3,
                        "told {told}, {ahead}, {q:?}: {got:?}"
                    );
                }
            }
        }
    }

    /// An arm of which every other row of texels is explained: all of it is held as it is, and what
    /// is far from it is carried on.
    #[test]
    fn what_is_half_explained_stays_in_one_piece() {
        let before = Warp::straight(-1.0);
        let by = 4.0 / SIZE[0] as f32;
        let all: Vec<Flow> = (0..SIZE[0] * SIZE[1])
            .map(|i| {
                let [x, y] = [i % SIZE[0], i / SIZE[0]];
                let bad = x < 16 && y % 2 == 0;
                Flow {
                    doubt: if bad { 1.0 } else { 0.0 },
                    ..flow(&before, centre(SIZE, [x, y]), Some([by, 0.0]), 0.1)
                }
            })
            .collect();
        let ways = settled([&all, &all], &Warp::straight(-0.5));
        for y in 0..SIZE[1] {
            let trust = |x: i32| ways.ways[(y * SIZE[0] + x) as usize].trust;
            assert!((0..12).all(|x| trust(x) == 0.0), "row {y} is torn");
            assert!((40..56).all(|x| trust(x) == 1.0), "row {y} is held");
        }
    }

    /// Each cell of what the title's picture hides takes the nearest side for what goes on there:
    /// a doubt about one side is about the whole gap, unless a nearer thing is there. What only
    /// changed its look is no doubt about a movement.
    #[test]
    fn a_gap_is_trusted_as_a_whole() {
        let (before, warp) = (Warp::straight(-1.0), Warp::straight(-0.5));
        let moves = 4.0 / SIZE[0] as f32;
        for (near, own, trust) in [(0.1, moves, 0.0), (0.5, moves, 1.0), (0.1, 0.0, 1.0)] {
            // The left half stands, and of the right half nothing is sure: it moves by itself, or
            // it stands as well and looks different.
            let says = |i: i32| {
                let p = centre(SIZE, [i % SIZE[0], i / SIZE[0]]);
                let sure = flow(&before, p, Some([0.0; 2]), 0.1);
                match i % SIZE[0] < 32 {
                    true => sure,
                    false => Flow {
                        doubt: 1.0,
                        near,
                        own: [own, 0.0],
                        ..sure
                    },
                }
            };
            let flows: Vec<Flow> = (0..SIZE[0] * SIZE[1]).map(says).collect();
            let field = Field {
                size: SIZE,
                flows: &flows,
                rules: Rules::ALL,
            };
            let mut marks = field.land_all(&warp, Shots::One);
            for (i, m) in marks.iter_mut().enumerate() {
                if (30..34).contains(&(i as i32 % SIZE[0])) {
                    *m = EMPTY;
                }
            }
            let older = Older {
                before: &before,
                warp: &Warp::straight(0.5),
                flows: &flows,
            };
            for x in 30..34 {
                let way = field.leads(&warp, &older, &marks, [x, 18], Shots::One);
                assert_eq!(way.trust, trust, "{near} {own} {x}");
            }
        }
    }

    /// A near thing passes before a far one: at every moment between the two pictures both are
    /// where they are, also where one picture hides the far one; at the ends stand the title's own
    /// pictures.
    #[test]
    fn a_moment_between_two_pictures_is_made_of_both() {
        // To the right by eight texels a step, over a wall that stands.
        let by = 8.0 / SIZE[0] as f32;
        let holds = |p: [f32; 2], t: f32| {
            (0.35 + by * t..0.55 + by * t).contains(&p[0]) && (0.25..0.8).contains(&p[1])
        };
        let paint = |p: [f32; 2], t: f32| match holds(p, t) {
            true => cloth([p[0] - by * t, p[1]]).map(|c| c * 0.4),
            false => cloth([p[1], p[0]]).map(|c| 0.5 + 0.5 * c),
        };
        let says = |p: [f32; 2], t: f32| match holds(p, t) {
            true => (0.5, Some([-by, 0.0])),
            false => (0.05, Some([0.0; 2])),
        };
        let two = Two::new(paint, says);
        // What it leaves was hidden before, and only that.
        for (i, f) in two.flows()[1].iter().enumerate() {
            let p = centre(SIZE, [i as i32 % SIZE[0], i as i32 / SIZE[0]]);
            let edges =
                [0.35, 0.55].map(|e| (p[0] - e).abs() < 0.035 || (p[0] - e - by).abs() < 0.035);
            let edges = edges[0] || edges[1] || [0.25, 0.8].iter().any(|e| (p[1] - e).abs() < 0.05);
            let left = holds(p, 0.0) && !holds(p, 1.0);
            assert!(edges || f.hidden == left, "{p:?}: {f:?}");
        }
        for ahead in [-0.75f32, -0.5, -0.25] {
            let t = 1.0 + ahead;
            let wrong = |&&(q, got): &&([f32; 2], [f32; 3])| {
                let edges = [0.35, 0.55].map(|e| (q[0] - e - by * t).abs() < 0.035);
                let edges =
                    edges[0] || edges[1] || [0.25, 0.8].iter().any(|e| (q[1] - e).abs() < 0.05);
                !edges && apart(got, paint(q, t)) > 0.12
            };
            let all = two.shown(ahead, Shots::One);
            let wrong = all.iter().filter(wrong).count();
            assert!(wrong * 200 < all.len(), "{ahead}: {wrong} of {}", all.len());
        }
        let [was, now] = two.images();
        for (ahead, of) in [(-1.0, was), (-1.0e-6, now)] {
            for (q, got) in two.shown(ahead, Shots::One) {
                assert!(apart(got, of.at(q)) < 0.03, "{ahead} {q:?}");
            }
        }
    }

    /// The picture `ahead` of the second of two, all of them `size` texels, as [`Two`] makes it at
    /// its own small size: there the five points compared are as far apart as a film's bar is high.
    fn made(
        size: [i32; 2],
        paint: &dyn Fn([f32; 2], f32) -> [f32; 3],
        says: &dyn Fn([f32; 2], f32) -> (f32, Option<[f32; 2]>),
        ahead: f32,
    ) -> Vec<([f32; 2], [f32; 3])> {
        let n = size[0] * size[1];
        let cell = |i: i32| [i % size[0], i / size[0]];
        let points = || (0..n).map(|i| centre(size, cell(i)));
        let pictures: [Vec<[f32; 4]>; 2] = [0.0, 1.0].map(|t| {
            let texel = |q| {
                let [r, g, b] = paint(q, t);
                [r, g, b, 1.0]
            };
            points().map(texel).collect()
        });
        let texels = [0.0, 1.0].map(|t| points().map(|p| says(p, t)).collect::<Vec<_>>());
        let [was, now] = [0, 1].map(|i: usize| Image {
            size,
            texels: &pictures[i],
        });
        let before = Warp::straight(-1.0);
        let all = |i: usize, pair: Option<&Pair>| -> Vec<Flow> {
            let planes = Planes {
                size,
                texels: &texels[i],
                rules: Rules::ALL,
            };
            (0..n)
                .map(|i| planes.tested(&before, cell(i), pair))
                .collect()
        };
        let first = all(0, None);
        let pair = Pair {
            now,
            was,
            flows: &first,
        };
        let flows = all(1, Some(&pair));
        let field = Field {
            size,
            flows: &flows,
            rules: Rules::ALL,
        };
        let warp = Warp::straight(ahead);
        let marks = field.close_all(&field.land_all(&warp, Shots::One));
        let older = Older {
            before: &before,
            warp: &Warp::straight(1.0 + ahead),
            flows: &first,
        };
        let loose = field.loose(&warp, &older, Shots::One);
        let ways =
            (0..n).map(|i| field.settle(&warp, &older, [&marks, &loose], cell(i), Shots::One));
        let ways = Ways {
            size,
            ways: ways.collect(),
        };
        points()
            .map(|q| (q, shown(&now, Some(&was), &ways, false, ahead, q)))
            .collect()
    }

    /// As [`black_bars_stay_out_of_the_picture`], but the picture between the bars moves by more
    /// than a bar is high in one step of the title, as it does at three to five pictures a second,
    /// or the title has something nearer behind the bar: what comes out of the bar was hidden.
    #[test]
    fn black_bars_stay_black_when_the_picture_moves_fast() {
        // As high as the title's own: 40 of 720 lines.
        const BAR: f32 = 40.0 / 720.0;
        let bars = |p: [f32; 2]| !(BAR..1.0 - BAR).contains(&p[1]);
        let mut lit = vec![];
        for (what, up, ground) in [("fast", 0.08, 0.02), ("ground", 0.04, 0.5)] {
            for by in [[0.05, up], [-0.05, up], [0.05, -up], [-0.05, -up]] {
                let paint = |p: [f32; 2], t: f32| match bars(p) {
                    true => [0.0; 3],
                    false => cloth([p[0] + by[0] * t, p[1] + by[1] * t]).map(|c| 0.3 + 0.7 * c),
                };
                // Behind the bars the title has the sky too, or ground.
                let says = |p: [f32; 2], _| (if bars(p) { ground } else { 0.02 }, Some(by));
                for ahead in [-0.75, -0.5, -0.25] {
                    let deep = |q: [f32; 2]| q[1].min(1.0 - q[1]) < BAR - 0.01;
                    let all: Vec<_> = (made([320, 180], &paint, &says, ahead).into_iter())
                        .filter(|(q, _)| deep(*q))
                        .collect();
                    let bright = |c: [f32; 3]| c[0].max(c[1]).max(c[2]) >= 0.2;
                    let n = all.iter().filter(|(_, c)| bright(*c)).count();
                    if n > 0 {
                        lit.push(format!(
                            "{what} {by:?} at {ahead}: {:.1} % of the bars",
                            100.0 * n as f32 / all.len() as f32
                        ));
                    }
                }
            }
        }
        assert!(
            lit.is_empty(),
            "lit inside the bars, black in both pictures: {lit:#?}"
        );
    }

    /// How much of the way a thing of one colour, `dark` bright, that moves by eight texels a step
    /// before a bright wall has lost of its width half way between the two pictures.
    fn lost_of(dark: f32) -> f32 {
        let by = 8.0 / SIZE[0] as f32;
        let holds = |p: [f32; 2], t: f32| {
            (0.35 + by * t..0.55 + by * t).contains(&p[0]) && (0.25..0.8).contains(&p[1])
        };
        let paint = |p: [f32; 2], t: f32| match holds(p, t) {
            true => [dark; 3],
            false => cloth([p[1], p[0]]).map(|c| 0.5 + 0.5 * c),
        };
        let says = |p: [f32; 2], t: f32| match holds(p, t) {
            true => (0.5, Some([-by, 0.0])),
            false => (0.05, Some([0.0; 2])),
        };
        let two = Two::new(paint, says);
        let row: Vec<_> = (two.shown(-0.5, Shots::One).into_iter())
            .filter(|(q, _)| (q[1] - 0.5).abs() < 0.5 / FINE[1] as f32 + 1e-6)
            .collect();
        let rows = row.len() / FINE[0] as usize;
        let width = row.iter().filter(|(_, c)| c[0] < 0.3).count() as f32
            / (rows * FINE[0] as usize) as f32;
        1.0 - width / 0.2
    }

    /// Black clothes, a black car, anything in the shade: it is as wide between the two pictures as
    /// in them.
    #[test]
    fn a_black_thing_that_moves_keeps_its_width() {
        let [grey, black] = [0.06, 0.02].map(lost_of);
        println!("lost of its width half way: dark grey {grey:.3}, black {black:.3}");
        assert!(grey.abs() < 0.08, "dark grey lost {grey}");
        assert!(black.abs() < 0.08, "black lost {black}");
    }

    /// How bright a lamp is where it should be, `ahead` of the second of two pictures (the least of
    /// its pixels, but for its edges), and how bright the night is behind it (the most). It moves by
    /// more than its own width a step before what `night` says is there: black, or something else.
    fn lamp(height: [f32; 2], night: &dyn Fn([f32; 2]) -> [f32; 3], ahead: f32) -> [f32; 2] {
        let by = 8.0 / SIZE[0] as f32;
        let holds = |p: [f32; 2], t: f32, more: f32| {
            (0.42 + by * t - more..0.5 + by * t + more).contains(&p[0])
                && (height[0] - more..height[1] + more).contains(&p[1])
        };
        let paint = |p: [f32; 2], t: f32| match holds(p, t, 0.0) {
            true => [1.0, 0.9, 0.6],
            false => night(p),
        };
        let says = |p: [f32; 2], t: f32| match holds(p, t, 0.0) {
            true => (0.2, Some([-by, 0.0])),
            false => (0.02, Some([0.0; 2])),
        };
        let all = Two::new(paint, says).shown(ahead, Shots::One);
        let t = 1.0 + ahead;
        let edge = 1.5 / SIZE[1] as f32;
        let within = (all.iter()).filter(|(q, _)| holds(*q, t, -0.5 * edge));
        let lit = within.fold(1.0, |least, (_, c)| c[0].min(least));
        let rows = height[0] + edge..height[1] - edge;
        let near = |q: [f32; 2]| rows.contains(&q[1]) && !holds(q, t, edge);
        let beside = all.iter().filter(|(q, _)| near(*q));
        [lit, beside.fold(0.0, |most, (_, c)| c[0].max(most))]
    }

    /// At night a lamp passes before what is black in both pictures at the places it is shown at
    /// between them. It is there all the same, and nothing of it stays where it was.
    #[test]
    fn a_light_at_night_does_not_go_out_between_the_pictures() {
        // Black from one side to the other, or only the sky.
        let black = |_: [f32; 2]| [0.0f32; 3];
        let sky = |p: [f32; 2]| match p[1] < 0.5 {
            true => [0.0; 3],
            false => cloth(p),
        };
        let mut wrong = vec![];
        let nights: [(_, _, &dyn Fn([f32; 2]) -> _); 2] = [
            ("in the middle", [0.4, 0.6], &black),
            ("high up", [0.03, 0.15], &sky),
        ];
        for (what, height, night) in nights {
            for ahead in [-0.6, -0.5, -0.4] {
                let [lit, beside] = lamp(height, night, ahead);
                if lit < 0.9 || beside > 0.1 {
                    wrong.push(format!(
                        "{what} at {ahead}: {lit:.2}, beside it {beside:.2}"
                    ));
                }
            }
        }
        assert!(wrong.is_empty(), "a lamp of 1.00: {wrong:#?}");
    }

    /// The sky is farther than anything: a crack in it has nothing behind it to be nearer than.
    #[test]
    fn the_sky_has_no_cracks_either() {
        let flows = flows(|p| Flow {
            // Drawn apart by a tenth from the middle.
            own: [(p[0] - 0.5) * 0.2, (p[1] - 0.5) * 0.2],
            near: 1.0e-4,
            ..Flow::default()
        });
        let field = Field {
            size: SIZE,
            flows: &flows,
            rules: Rules::ALL,
        };
        let open = field.land_all(&Warp::straight(1.0), Shots::One);
        let holes = |marks: &[u32]| marks.iter().filter(|m| **m == EMPTY).count();
        let shut = field.close_all(&open);
        assert!(holes(&open) > 300, "{}", holes(&open));
        assert_eq!(holes(&shut), 0);
    }
}
