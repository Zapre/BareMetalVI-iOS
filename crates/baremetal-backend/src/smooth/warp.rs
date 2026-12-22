//! Carrying a finished picture to another moment: the mathematics of the shaders that draw it
//! (`crates/baremetal-metal/src/smooth/shader.rs`), step by step as they do it, so that tests can
//! compare the two and measure the result.
//!
//! Every texel of the title's depth and motion planes has a distance and a movement since the frame
//! before. Once a frame of the title [`flow`] takes the camera's part out of the movement: what
//! stands in the world, and what goes along with the camera (the player, the car), move as the
//! camera says, and only the rest ([`Flow::own`]) is carried on in a straight line.
//!
//! For each picture shown, [`land`] sends every texel to the cell of a grid (of the planes' size)
//! where it is at that moment, the nearest thing winning a cell, and [`settle`] turns the grid into
//! the way from each cell back to the title's picture, filling what nothing landed on from the
//! farthest thing beside it. The pixel shader only follows that way ([`Ways::at`]). Where nothing
//! of a picture landed, the title's picture before it often shows what is there.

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

/// What a texel of the title's planes does, as the flow texture holds it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Flow {
    /// Its own movement across the picture in one frame of the title, forward (pictures).
    pub own: [f32; 2],
    /// One over its distance along the view.
    pub near: f32,
    /// 0 for a thing that stands in the world, 1 for one that goes along with the camera.
    pub along: f32,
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
                own: [0.0; 2],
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
    }
}

/// The title's planes as the flow pass reads them: of each texel, one over the distance and the
/// movement [`flow`] takes.
pub struct Planes<'a> {
    pub size: [i32; 2],
    pub texels: &'a [(f32, Option<[f32; 2]>)],
}

impl Planes<'_> {
    /// The flow of the texel `at`: that of the nearest thing seen there or in the four texels
    /// beside it, because the picture has some of a near thing's colour just outside its edge.
    pub fn flow(&self, before: &Warp, at: [i32; 2]) -> Flow {
        let texel = |at: [i32; 2]| self.texels[(at[1] * self.size[0] + at[0]) as usize];
        let mut best = at;
        for step in [[-1, 0], [1, 0], [0, -1], [0, 1]] {
            let beside = std::array::from_fn(|i| (at[i] + step[i]).clamp(0, self.size[i] - 1));
            if texel(beside).0 > texel(best).0 {
                best = beside;
            }
        }
        let (near, motion) = texel(best);
        flow(before, centre(self.size, best), motion, near)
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

/// The flow texture and the landing grid, both `size` texels.
pub struct Field<'a> {
    pub size: [i32; 2],
    pub flows: &'a [Flow],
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

    fn flow_at(&self, at: [i32; 2]) -> Flow {
        self.flows[self.index(at)]
    }

    /// Sends the texel `from` to the cell it lands on: which one, and what it writes there.
    pub fn land(&self, warp: &Warp, from: [i32; 2]) -> Option<(usize, u32)> {
        let flow = self.flow_at(from);
        let (at, grown) = warp.lands(centre(self.size, from), flow);
        let to = self.cell(at);
        let seen = grown > 0.0 && self.holds(to);
        seen.then(|| (self.index(to), mark(from, to, flow.near / grown)))
    }

    /// The grid of all texels sent.
    pub fn land_all(&self, warp: &Warp) -> Vec<u32> {
        let mut marks = vec![EMPTY; self.flows.len()];
        for y in 0..self.size[1] {
            for x in 0..self.size[0] {
                if let Some((at, mark)) = self.land(warp, [x, y]) {
                    marks[at] = marks[at].max(mark);
                }
            }
        }
        marks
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
    /// shows the same thing there. What comes nearer grows as its distance shrinks, so a way on it
    /// is that much shorter in the title's picture.
    fn follow(&self, warp: &Warp, from: [i32; 2], q: [f32; 2]) -> [f32; 2] {
        let step = |p: [f32; 2], flow: Flow| {
            let (at, grown) = warp.lands(p, flow);
            [p[0] + (q[0] - at[0]) * grown, p[1] + (q[1] - at[1]) * grown]
        };
        let flow = self.flow_at(from);
        let p = step(centre(self.size, from), flow);
        let cell = self.cell(p);
        if !self.holds(cell) {
            return p;
        }
        let there = self.flow_at(cell);
        let same = rank(there.near).abs_diff(rank(flow.near)) <= SAME;
        if same { step(p, there) } else { p }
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
                if one && mark >> 20 > (best >> 20) + SAME {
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

    /// The way from the middle of `cell` to the point of the title's picture shown there, and
    /// whether something landed there. `marks`: the grid, its cracks closed.
    pub fn settle(&self, warp: &Warp, marks: &[u32], cell: [i32; 2]) -> Way {
        let q = centre(self.size, cell);
        let way = |p: [f32; 2]| [p[0] - q[0], p[1] - q[1]];
        let mark = self.mark_at(marks, cell);
        if mark != EMPTY {
            return (way(self.follow(warp, source(mark, cell), q)), true);
        }
        // Uncovered. What landed nearest to it on each of the four sides, by its distance in the
        // title's picture: the nearest of those things moved away from here, and what lies behind it
        // is the closest of the others.
        let mut beside = [(0, cell, [0, 0], 0); 4];
        for (side, step) in beside.iter_mut().zip([[1, 0], [-1, 0], [0, 1], [0, -1]]) {
            for k in 1..=SEARCH {
                let c = [cell[0] + step[0] * k, cell[1] + step[1] * k];
                let m = self.mark_at(marks, c);
                if m != EMPTY {
                    let from = source(m, c);
                    *side = (rank(self.flow_at(from).near), from, step, k);
                    break;
                }
            }
        }
        let front = beside.iter().fold(0, |rank, side| rank.max(side.0));
        let (mut far, mut from, mut along, mut steps) = (0, cell, [0, 0], 0);
        for behind in [true, false] {
            for &(rank, source, step, k) in &beside {
                let fits = k > 0 && (!behind || rank + BEHIND <= front);
                if fits && (steps == 0 || k < steps) {
                    (far, from, along, steps) = (rank, source, step, k);
                }
            }
            if steps > 0 {
                break;
            }
        }
        if steps == 0 {
            return ([0.0; 2], false);
        }
        // Seen as in a mirror held where it ends, as far as the same thing goes on there.
        let beyond = [
            cell[0] + along[0] * (2 * steps - 1),
            cell[1] + along[1] * (2 * steps - 1),
        ];
        let m = self.mark_at(marks, beyond);
        if m != EMPTY {
            let there = source(m, beyond);
            if rank(self.flow_at(there).near) <= far + SAME {
                from = there;
            }
        }
        (way(centre(self.size, from)), false)
    }
}

/// From a point of the picture shown to the point of the title's picture seen there (pictures), and
/// whether something landed there: otherwise it is a guess.
pub type Way = ([f32; 2], bool);

/// Ways that differ by more than this many cells lead to different things.
pub const APART: f32 = 0.75;

/// The way texture, `size` texels.
pub struct Ways {
    pub size: [i32; 2],
    pub ways: Vec<Way>,
}

impl Ways {
    fn way(&self, x: i32, y: i32) -> Way {
        let (x, y) = (x.clamp(0, self.size[0] - 1), y.clamp(0, self.size[1] - 1));
        self.ways[(y * self.size[0] + x) as usize]
    }

    /// The way from the point `q`: between those of the four cells around it, or the way of the cell
    /// it is in where they lead to different things.
    pub fn at(&self, q: [f32; 2]) -> Way {
        let size = self.size.map(|n| n as f32);
        let (x, y) = (q[0] * size[0], q[1] * size[1]);
        let (own, landed) = self.way(x.floor() as i32, y.floor() as i32);
        let (left, top) = ((x - 0.5).floor(), (y - 0.5).floor());
        let (fx, fy) = (x - 0.5 - left, y - 0.5 - top);
        let (l, t) = (left as i32, top as i32);
        let [a, b, c, d] =
            [(l, t), (l + 1, t), (l, t + 1), (l + 1, t + 1)].map(|(x, y)| self.way(x, y).0);
        let mixed: [f32; 2] = std::array::from_fn(|i| {
            (a[i] * (1.0 - fx) + b[i] * fx) * (1.0 - fy) + (c[i] * (1.0 - fx) + d[i] * fx) * fy
        });
        let apart = [(mixed[0] - own[0]) * size[0], (mixed[1] - own[1]) * size[1]];
        let one = apart[0].abs().max(apart[1].abs()) < APART;
        (if one { mixed } else { own }, landed)
    }
}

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

    fn settled(flows: &[Flow], warp: &Warp) -> Ways {
        let field = Field { size: SIZE, flows };
        let marks = field.close_all(&field.land_all(warp));
        let cells = 0..SIZE[0] * SIZE[1];
        let ways = cells
            .map(|i| field.settle(warp, &marks, [i % SIZE[0], i / SIZE[0]]))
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
            along: 0.0,
        });
        let ways = settled(&flows, &Warp::STILL);
        assert!(
            ways.ways
                .iter()
                .all(|w| w.1 && w.0[0].abs() < 1e-6 && w.0[1].abs() < 1e-6)
        );
        assert_eq!(ways.at([0.3, 0.7]).0.map(|x| x.abs() < 1e-6), [true; 2]);
    }

    /// The whole picture slides to the right by three cells and a quarter: every cell finds the
    /// point it comes from, between texels too, and the strip that opens on the left is a guess.
    #[test]
    fn every_cell_finds_where_its_point_came_from() {
        let slide = 3.25 / SIZE[0] as f32;
        let flows = flows(|_| Flow {
            own: [slide * 2.0, 0.0],
            near: 0.1,
            along: 0.0,
        });
        let ways = settled(&flows, &Warp::straight(0.5));
        for y in 0..SIZE[1] {
            for x in 0..SIZE[0] {
                let (way, landed) = ways.ways[(y * SIZE[0] + x) as usize];
                assert_eq!(landed, x >= 3, "at {x}");
                if landed {
                    assert!(
                        (way[0] + slide).abs() < 1e-5 && way[1].abs() < 1e-6,
                        "{way:?} at {x}"
                    );
                } else {
                    // Filled from inside the picture, not from its edge outwards.
                    assert!(
                        (x as f32 + 0.5) / SIZE[0] as f32 + way[0] >= 0.0,
                        "{way:?} at {x}"
                    );
                }
            }
        }
    }

    /// A near thing moves in front of a far one: it covers what it lands on, and where it was the
    /// far thing goes on, taken from beside it and never from the near thing.
    #[test]
    fn what_a_near_thing_uncovers_is_filled_from_behind_it() {
        let is_near = |p: [f32; 2]| (0.4..0.6).contains(&p[0]) && (0.3..0.7).contains(&p[1]);
        let of = |p| match is_near(p) {
            true => Flow {
                own: [0.2, 0.0],
                near: 1.0 / 3.0,
                along: 0.0,
            },
            false => Flow {
                own: [0.0; 2],
                near: 1.0 / 20.0,
                along: 0.0,
            },
        };
        let flows = flows(of);
        let ways = settled(&flows, &Warp::straight(0.5));
        for i in 0..SIZE[0] * SIZE[1] {
            let q = centre(SIZE, [i % SIZE[0], i / SIZE[0]]);
            let (way, landed) = ways.ways[i as usize];
            let from = [q[0] + way[0], q[1] + way[1]];
            let covers = is_near([q[0] - 0.1, q[1]]);
            let edge = [0.4, 0.5, 0.6, 0.7].iter().any(|e| (q[0] - e).abs() < 0.02)
                || [0.3, 0.7].iter().any(|e| (q[1] - e).abs() < 0.04);
            if edge {
                continue;
            }
            assert_eq!(is_near(from), covers, "{q:?} shows {from:?}");
            assert_eq!(landed, covers || !is_near(q), "{q:?}");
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
            own: [0.0; 2],
            near: 1.0 / near_by,
            along: 0.0,
        });
        let warp = Warp::new(&from, &on, 1.0, 3.4);
        let field = Field {
            size: SIZE,
            flows: &flows,
        };
        let open = field.land_all(&warp);
        assert!(
            open.iter().filter(|m| **m == EMPTY).count() > 500,
            "it grows by two thirds"
        );
        let ways = settled(&flows, &warp);
        for i in 0..SIZE[0] * SIZE[1] {
            let (x, y) = (i % SIZE[0], i / SIZE[0]);
            // The outermost cells may have a texel on one side only.
            if x < 2 || y < 2 || x >= SIZE[0] - 2 || y >= SIZE[1] - 2 {
                continue;
            }
            let q = centre(SIZE, [x, y]);
            let (way, landed) = ways.ways[i as usize];
            let want = [(0.5 - q[0]) * 0.4, (0.5 - q[1]) * 0.4];
            assert!(landed, "{q:?}");
            assert!(
                (way[0] - want[0]).abs() < 2e-3 && (way[1] - want[1]).abs() < 2e-3,
                "{q:?}: {way:?}, not {want:?}"
            );
        }
    }

    /// Between cells of one surface the way runs evenly; across an edge it does not mix the two.
    #[test]
    fn the_way_is_smooth_on_a_surface_and_sharp_at_its_edge() {
        let cell = 1.0 / SIZE[0] as f32;
        let way = |x: i32| {
            if x < 32 {
                ([x as f32 * 0.1 * cell, 0.0], true)
            } else {
                ([8.0 * cell, 0.0], false)
            }
        };
        let ways = Ways {
            size: SIZE,
            ways: (0..SIZE[0] * SIZE[1]).map(|i| way(i % SIZE[0])).collect(),
        };
        let at = |x: f32| ways.at([x * cell, 0.5]);
        assert!((at(10.5).0[0] - 1.0 * cell).abs() < 1e-6);
        assert!(
            (at(11.0).0[0] - 1.05 * cell).abs() < 1e-6,
            "half way between two cells"
        );
        assert!(at(31.9).1 && (at(31.9).0[0] - 3.1 * cell).abs() < 1e-6);
        assert!(!at(32.1).1 && (at(32.1).0[0] - 8.0 * cell).abs() < 1e-6);
    }
}
