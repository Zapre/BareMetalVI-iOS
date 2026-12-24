//! A made-up room as a camera that turns in it sees it, at three to four pictures a second: what the
//! rules for fast turns are for (`super::super::rules`), each with what it was like without it.

use super::super::view::dot;
use super::super::view::tests::camera;
use super::*;

const SIZE: [i32; 2] = [160, 90];
const FINE: [i32; 2] = [320, 180];
/// How far the wall of the room is from its middle (metres): it is round, so that a camera in the
/// middle sees every point of it as far away as every other.
const ROOM: f32 = 30.0;
/// The lens in play: 79 degrees across.
const LENS: f32 = 0.4663;

/// A ball in the room, bluer than anything on the wall.
#[derive(Clone, Copy)]
struct Ball {
    at: [f32; 3],
    radius: f32,
    /// How far it moves in a step of the title (metres), and whether the title's vectors tell.
    moves: [f32; 3],
    told: bool,
}

struct World {
    /// The wall below this height (radians from the middle) is water: it looks different in every
    /// picture, and stands as the wall does.
    water: f32,
    balls: Vec<Ball>,
    /// From this time on it is another room.
    other: f32,
    /// A film's black bars above and below, this much of the picture's height each: the pictures
    /// have them, and what the title says of its pictures knows nothing of them.
    bars: f32,
}

const ROOM_ONLY: World = World {
    water: -9.0,
    balls: Vec::new(),
    other: 9.0,
    bars: 0.0,
};

/// What is seen at a point: how far it is along the view, its colour, and where the title says it
/// was a step before.
struct Hit {
    along: f32,
    colour: [f32; 3],
    was: [f32; 3],
}

impl World {
    fn hit(&self, v: &View, uv: [f32; 2], t: f32) -> Hit {
        let ray = sub(v.point(uv, 1.0), v.eye);
        let mut nearest: Option<(f32, &Ball)> = None;
        for ball in &self.balls {
            let from = sub(v.eye, add_scaled(ball.at, ball.moves, t));
            let (a, h) = (dot(ray, ray), dot(from, ray));
            let inside = h * h - a * (dot(from, from) - ball.radius * ball.radius);
            let along = (-h - inside.max(0.0).sqrt()) / a;
            if inside > 0.0 && along > 0.0 && nearest.is_none_or(|n| along < n.0) {
                nearest = Some((along, ball));
            }
        }
        if let Some((along, ball)) = nearest {
            let p = add_scaled(v.eye, ray, along);
            return Hit {
                along,
                colour: [0.3, 0.3, 1.0],
                was: if ball.told { sub(p, ball.moves) } else { p },
            };
        }
        let (a, h) = (dot(ray, ray), dot(v.eye, ray));
        let along = (-h + (h * h - a * (dot(v.eye, v.eye) - ROOM * ROOM)).sqrt()) / a;
        let p = add_scaled(v.eye, ray, along);
        let (round, up) = (p[0].atan2(p[1]), (p[2] / ROOM).asin());
        let mut look = if t >= self.other { 40.0 } else { 0.0 };
        if up < self.water {
            look += t * 1.7;
        }
        let wave = |f: f32, g: f32| {
            let fine = 0.25 * (round * f + look * 5.0).sin() * (up * g).cos();
            0.5 + fine + 0.15 * (round * g + up * f + look * 3.0).sin()
        };
        Hit {
            along,
            colour: [wave(23.0, 17.0), wave(31.0, 11.0), 0.2],
            was: p,
        }
    }

    fn in_bars(&self, q: [f32; 2]) -> bool {
        q[1].min(1.0 - q[1]) < self.bars
    }

    /// The picture `v` sees at the time `t`.
    fn picture(&self, v: &View, t: f32) -> Vec<[f32; 3]> {
        let seen = |q| match self.in_bars(q) {
            true => [0.0; 3],
            false => self.hit(v, q, t).colour,
        };
        points(FINE).map(seen).collect()
    }
}

fn points(size: [i32; 2]) -> impl Iterator<Item = [f32; 2]> {
    (0..size[0] * size[1]).map(move |i| centre(size, [i % size[0], i / size[0]]))
}

/// How far a camera with `lens` turns (radians) to move the middle of its picture by `px` of 1280.
fn turn_of(px: f32, lens: f32) -> f32 {
    (px / 1280.0 * 2.0 * lens * 16.0 / 9.0).atan()
}

/// A camera in the middle of the room, turned by `yaw`.
fn turning(yaw: f32, lens: f32) -> View {
    View {
        tan_y: lens,
        ..camera([0.0; 3], yaw, 0.0)
    }
}

/// A camera that goes round the middle of the room, `far` from it, turned by `yaw`.
fn round(yaw: f32, far: f32) -> View {
    let v = turning(yaw, LENS);
    View {
        eye: add_scaled([0.0; 3], v.back, far),
        ..v
    }
}

/// The title's pictures of the times 1 and 2, seen by the last two of three cameras, and what it
/// says of them.
struct Turned<'a> {
    world: &'a World,
    views: [View; 3],
    texels: [Vec<(f32, Option<[f32; 2]>)>; 2],
    pictures: [Vec<[f32; 4]>; 2],
    /// How far from the eye what the camera follows is taken to be (metres).
    follow: f32,
    /// The flows made last, and the rules they were made with.
    made: std::cell::RefCell<Option<(Rules, [Vec<Flow>; 2])>>,
}

impl<'a> Turned<'a> {
    fn new(world: &'a World, views: [View; 3]) -> Turned<'a> {
        let texels = [1, 2].map(|n: usize| {
            let says = |p: [f32; 2]| {
                let hit = world.hit(&views[n], p, n as f32);
                let (was, there) = views[n - 1].project(hit.was);
                let moved = (there > 0.0).then(|| [was[0] - p[0], was[1] - p[1]]);
                (1.0 / hit.along, moved)
            };
            points(SIZE).map(says).collect()
        });
        let pictures = [1, 2].map(|n: usize| {
            let four = |[r, g, b]: [f32; 3]| [r, g, b, 1.0];
            (world.picture(&views[n], n as f32).into_iter())
                .map(four)
                .collect()
        });
        Turned {
            world,
            views,
            texels,
            pictures,
            follow: 4.0,
            made: Default::default(),
        }
    }

    /// What carries the picture of the time `n` to the camera before it.
    fn before(&self, n: usize) -> Warp {
        Warp::new(&self.views[n], &self.views[n - 1], -1.0, self.follow)
    }

    fn images(&self) -> [Image<'_>; 2] {
        [0, 1].map(|i| Image {
            size: FINE,
            texels: &self.pictures[i],
        })
    }

    /// The flows of the first, and of the second held against it.
    fn flows(&self, rules: Rules) -> [Vec<Flow>; 2] {
        if let Some((_, flows)) = self.made.borrow().as_ref().filter(|m| m.0 == rules) {
            return flows.clone();
        }
        let flows = self.tested(rules);
        *self.made.borrow_mut() = Some((rules, flows.clone()));
        flows
    }

    fn tested(&self, rules: Rules) -> [Vec<Flow>; 2] {
        let [was, now] = self.images();
        let all = |n: usize, pair: Option<&Pair>| -> Vec<Flow> {
            let planes = Planes {
                size: SIZE,
                texels: &self.texels[n - 1],
                rules,
            };
            let before = self.before(n);
            (0..SIZE[0] * SIZE[1])
                .map(|i| planes.tested(&before, [i % SIZE[0], i / SIZE[0]], pair))
                .collect()
        };
        let first = all(1, None);
        let pair = Pair {
            now,
            was,
            flows: &first,
        };
        let held = all(2, Some(&pair));
        [first, held]
    }

    /// What the two are taken for, and how much of what was not outside before is explained.
    fn shots(&self, rules: Rules) -> (Shots, f32) {
        let [_, flows] = self.flows(rules);
        let field = Field {
            size: SIZE,
            flows: &flows,
            rules,
        };
        let [_, inside, explained, _] = field.asked(&self.before(2));
        (
            field.shots(&self.before(2)),
            explained as f32 / inside as f32,
        )
    }

    /// The camera `part` of the way from the first picture to the second.
    fn view(&self, part: f32) -> View {
        self.views[1].toward(&self.views[2], part)
    }

    /// The picture shown `part` of the way from the first to the second.
    fn made(&self, part: f32, rules: Rules) -> Vec<[f32; 3]> {
        let [older, flows] = self.flows(rules);
        let field = Field {
            size: SIZE,
            flows: &flows,
            rules,
        };
        let (before, to, ahead) = (self.before(2), self.view(part), part - 1.0);
        let shots = field.shots(&before);
        let warp = Warp::new(&self.views[2], &to, ahead, self.follow);
        let older = Older {
            before: &before,
            warp: &Warp::new(&self.views[1], &to, part, self.follow),
            flows: &older,
        };
        let marks = field.close_all(&field.land_all(&warp, shots));
        let loose = field.loose(&warp, &older, shots);
        let cell = |i: i32| [i % SIZE[0], i / SIZE[0]];
        let ways = (0..SIZE[0] * SIZE[1])
            .map(|i| field.settle(&warp, &older, [&marks, &loose], cell(i), shots))
            .collect();
        let ways = Ways { size: SIZE, ways };
        let [was, now] = self.images();
        let cut = shots == Shots::Two;
        points(FINE)
            .map(|q| shown(&now, Some(&was), &ways, cut, ahead, q))
            .collect()
    }

    /// Of the pixels `of` picks, by what the room shows them at that moment, the share that `got`
    /// does not show as the room does: not what one of the title's two pictures has at that place
    /// in the room, nor between the two.
    fn wrong(&self, got: &[[f32; 3]], part: f32, of: impl Fn(&Hit) -> bool) -> f32 {
        let view = self.view(part);
        let (mut all, mut wrong) = (0, 0);
        for (q, got) in points(FINE).zip(got) {
            let [a, b] = [1.0, 2.0].map(|t| self.world.hit(&view, q, t));
            // Not in a film's bars, nor in the pixels their edge is in.
            let bars = self.world.bars + if self.world.bars > 0.0 { 0.03 } else { 0.0 };
            if !of(&a) || !of(&b) || q[1].min(1.0 - q[1]) < bars {
                continue;
            }
            let within = |i: usize| {
                let (low, high) = (a.colour[i].min(b.colour[i]), a.colour[i].max(b.colour[i]));
                (low - 0.08..=high + 0.08).contains(&got[i])
            };
            all += 1;
            wrong += i32::from(!(0..3).all(within));
        }
        assert!(all > 1000, "{all} pixels to look at");
        wrong as f32 / all as f32
    }
}

/// Three cameras a step apart, each turned by `turn` more than the one before.
fn three(turn: f32, view: impl Fn(f32) -> View) -> [View; 3] {
    [0.0, 1.0, 2.0].map(|n| view(turn * n))
}

/// The pixels that show a ball, and those that show a ball and something else one through the other.
fn balls(picture: &[[f32; 3]]) -> [usize; 2] {
    let count = |from: f32, to: f32| picture.iter().filter(|c| c[2] > from && c[2] <= to).count();
    [count(0.9, 2.0), count(0.35, 0.9)]
}

/// Nothing moves, nothing is covered and nothing changes its look: a turn alone, as far as a stick
/// turns the camera from one picture to the next, is one shot. Held against the distance a thing has
/// now, a band beside what the turn brought in counted as hidden.
#[test]
fn a_camera_that_only_turns_shows_one_shot() {
    let without = Rules {
        there: false,
        ..Rules::ALL
    };
    let room = ROOM_ONLY;
    for (lens, turns) in [
        (LENS, [0.2, 0.3, 0.4, 0.49]),
        (0.625, [0.2, 0.3, 0.4, 0.45]),
    ] {
        for turn in turns {
            let views = three(turn, |yaw| turning(yaw, lens));
            let two = Turned::new(&room, views);
            let (shots, explained) = two.shots(Rules::ALL);
            let (_, before) = two.shots(without);
            println!(
                "lens {lens}, {turn} rad: explained {explained:.3}, without the rule {before:.3}"
            );
            assert_eq!(shots, Shots::One, "lens {lens}, {turn} rad: {explained}");
            assert!(explained > 0.93, "lens {lens}, {turn} rad: {explained}");
            assert!(
                turn < 0.35 || before < 0.9,
                "lens {lens}, {turn} rad: {before}"
            );
        }
    }
    // The widest lens and the fastest turn of the stick: two shots it was.
    let two = Turned::new(&room, three(0.45, |yaw| turning(yaw, 0.625)));
    assert_eq!(two.shots(Rules::OLD).0, Shots::Two);
}

/// A third of the picture is water, which looks different in every picture, and the camera turns
/// by 230 of 1280 pixels from one picture to the next: too unlike for one shot. The view turns on
/// all the same, the water with it. Before, each picture stood as it was for its half of the time.
#[test]
fn unlike_pictures_turn_with_the_camera() {
    let world = World {
        water: -0.12,
        ..ROOM_ONLY
    };
    let turn = turn_of(230.0, LENS);
    let two = Turned::new(&world, three(turn, |yaw| turning(yaw, LENS)));
    let (shots, explained) = two.shots(Rules::ALL);
    assert_eq!(shots, Shots::Unlike, "{explained}");
    let wall = |hit: &Hit| (hit.was[2] / ROOM).asin() >= world.water;
    for part in [0.125, 0.25, 0.45, 0.55, 0.75, 0.875] {
        let made = two.made(part, Rules::ALL);
        let (dry, all) = (
            two.wrong(&made, part, wall),
            two.wrong(&made, part, |_| true),
        );
        println!("{part}: wrong of the wall {dry:.3}, of all {all:.3}");
        assert!(dry < 0.03, "{part}: {dry} of the wall is not where it is");
        assert!(
            all < 0.05,
            "{part}: {all} of the picture is not where it is"
        );
        // Without the rule: the title's picture as it stands, a quarter of a turn off and more.
        let without = [Rules::OLD, Rules::of(13)];
        for rules in without.into_iter().filter(|_| part == 0.25 || part == 0.75) {
            let held = two.made(part, rules);
            let off = two.wrong(&held, part, wall);
            assert!(
                off > 0.3,
                "{part}: only {off} of the wall is off without the rule"
            );
        }
    }
}

/// Another room in the second picture, though the cameras say it is the next frame of the same shot
/// and nothing moves by itself: no picture is made of the two. Each is shown as it is for its half.
#[test]
fn two_shots_stay_two_shots() {
    let world = World {
        other: 1.5,
        water: -0.12,
        ..ROOM_ONLY
    };
    for turn in [0.0, 0.1, turn_of(230.0, LENS)] {
        let two = Turned::new(&world, three(turn, |yaw| turning(yaw, LENS)));
        for rules in [Rules::ALL, Rules::OLD] {
            let (shots, explained) = two.shots(rules);
            assert_eq!(shots, Shots::Two, "{turn} rad: {explained}");
            assert!(explained < 0.2, "{turn} rad: {explained}");
        }
        for part in [0.3, 0.49, 0.51, 0.7] {
            let made = two.made(part, Rules::ALL);
            let of = two.images()[usize::from(part >= 0.5)];
            let same = |(q, got): ([f32; 2], &[f32; 3])| *got == of.at(q);
            assert!(points(FINE).zip(&made).all(same), "{turn} rad, {part}");
        }
    }
}

/// The cameras say that the view turned by 230 pixels, and the title's own vectors that nothing
/// moved: its camera was another one than the one read, or a film cut to it. A third of the picture
/// is water, so that no more than two thirds are explained. The camera's word is not taken: each
/// picture is shown as it is.
#[test]
fn the_camera_alone_carries_nothing_when_the_title_says_otherwise() {
    let world = World {
        water: -0.12,
        ..ROOM_ONLY
    };
    let views = three(turn_of(230.0, LENS), |yaw| turning(yaw, LENS));
    let stood = Turned::new(&world, three(0.0, |yaw| turning(yaw, LENS)));
    let two = Turned { views, ..stood };
    let [_, flows] = two.flows(Rules::ALL);
    let field = Field {
        size: SIZE,
        flows: &flows,
        rules: Rules::ALL,
    };
    let [_, inside, explained, against] = field.asked(&two.before(2));
    let part = |n: u32| n as f32 / inside as f32;
    assert!(
        (TWO_SHOTS..ONE_SHOT).contains(&part(explained)),
        "{explained} of {inside}"
    );
    assert!(part(against) > 0.8, "{against} of {inside}");
    assert_eq!(two.shots(Rules::ALL).0, Shots::Two);
    for (at, of) in [(0.3, 0), (0.7, 1)] {
        let made = two.made(at, Rules::ALL);
        let of = two.images()[of];
        let same = |(q, got): ([f32; 2], &[f32; 3])| *got == of.at(q);
        assert!(points(FINE).zip(&made).all(same), "{at}");
    }
    // Where the camera is right hardly anything speaks against it, whatever the water looks like.
    let right = Turned::new(&world, views);
    let [_, flows] = right.flows(Rules::ALL);
    let field = Field {
        flows: &flows,
        ..field
    };
    let [_, inside, _, against] = field.asked(&right.before(2));
    assert!(against * 20 < inside, "{against} of {inside}");
}

/// A ball crosses the picture while the camera turns over water. Whatever the title says of it, at
/// every moment it is there once and whole: as the nearer picture has it, where the camera leaves
/// it.
#[test]
fn what_moves_by_itself_in_unlike_pictures_is_seen_once() {
    let turns = [
        three(turn_of(230.0, LENS), |yaw| turning(yaw, LENS)),
        // Round the middle of the room as well: the ball moves before the wall by that too.
        three(turn_of(150.0, LENS), |yaw| round(yaw, 9.0)),
    ];
    for (views, told) in [
        (turns[0], false),
        (turns[0], true),
        (turns[1], false),
        (turns[1], true),
    ] {
        // 12 m before the camera of the second picture, a little to its right.
        let ahead = add_scaled(views[2].eye, views[2].back, -12.0);
        for moves in [[2.5, 0.0, 0.0], [0.3, 0.0, 0.4]] {
            let ball = Ball {
                at: sub(
                    add_scaled(ahead, views[2].right, 2.0),
                    [2.0 * moves[0], 0.0, 0.8],
                ),
                radius: 1.3,
                moves,
                told,
            };
            let world = World {
                water: -0.12,
                balls: vec![ball],
                ..ROOM_ONLY
            };
            let two = Turned::new(&world, views);
            assert_eq!(two.shots(Rules::ALL).0, Shots::Unlike);
            let one = balls(&world.picture(&views[2], 2.0))[0];
            assert!(one > 300, "a ball of {one} pixels");
            for part in [0.1, 0.45, 0.55, 0.9] {
                let [whole, half] = balls(&two.made(part, Rules::ALL));
                let round = views[0].eye != views[1].eye;
                let what = format!(
                    "round {round}, told {told}, {moves:?}, {part}: {whole} and {half} of {one}"
                );
                assert!(whole * 10 > one * 7 && whole * 10 < one * 13, "{what}");
                assert!(half * 8 < one, "{what}");
            }
        }
    }
}

/// The camera goes round a ball that stands, far over water: the ball moves before the wall from
/// one picture to the next, and the camera says how. It is where it is at every moment, and nowhere
/// else: what it uncovers is the title's picture alone.
#[test]
fn what_the_camera_goes_round_is_not_seen_twice_in_unlike_pictures() {
    let ball = Ball {
        at: [1.5, 0.0, -0.5],
        radius: 1.2,
        moves: [0.0; 3],
        told: true,
    };
    let world = World {
        water: -0.12,
        balls: vec![ball],
        ..ROOM_ONLY
    };
    let turn = turn_of(150.0, LENS);
    let two = Turned::new(&world, three(turn, |yaw| round(yaw, 9.0)));
    assert_eq!(two.shots(Rules::ALL).0, Shots::Unlike);
    for part in [0.2, 0.4, 0.6, 0.8] {
        let made = two.made(part, Rules::ALL);
        let truth = world.picture(&two.view(part), 1.0 + part);
        let ([whole, half], [one, _]) = (balls(&made), balls(&truth));
        let is = |c: &[f32; 3]| c[2] > 0.9;
        let off = made.iter().zip(&truth).filter(|(a, b)| is(a) != is(b));
        let off = off.count();
        let what = format!("{part}: {whole} and {half} of {one}, {off} elsewhere");
        assert!(one > 1500 && off * 12 < one && half * 12 < one, "{what}");
    }
}

/// A strip of water at the foot of the picture and a turn of 100 pixels: one shot. The water is
/// carried by the camera as the wall is, though no movement explains its look; before, it stayed
/// where it was on the screen.
#[test]
fn what_only_changed_its_look_turns_with_the_camera() {
    let world = World {
        water: -0.3,
        ..ROOM_ONLY
    };
    let turn = turn_of(100.0, LENS);
    let two = Turned::new(&world, three(turn, |yaw| turning(yaw, LENS)));
    let (shots, explained) = two.shots(Rules::ALL);
    assert_eq!(shots, Shots::One, "{explained}");
    let water = |hit: &Hit| (hit.was[2] / ROOM).asin() < world.water - 0.02;
    for part in [0.25, 0.75] {
        let carried = two.wrong(&two.made(part, Rules::ALL), part, water);
        let stood = two.wrong(&two.made(part, Rules::of(13)), part, water);
        println!("{part}: wrong of the water {carried:.3}, without the rule {stood:.3}");
        assert!(
            carried < 0.05,
            "{part}: {carried} of the water is not where it is"
        );
        assert!(
            stood > 0.2,
            "{part}: only {stood} of the water is off without the rule"
        );
    }
}

/// A film's black bars while the camera turns fast, over water and over none: they stand and stay
/// black, nothing of them is carried into the picture, and the picture between them turns.
#[test]
fn black_bars_stand_while_the_picture_turns() {
    let turn = turn_of(230.0, LENS);
    for (water, shots) in [(-0.12, Shots::Unlike), (-9.0, Shots::One)] {
        let world = World {
            water,
            bars: 1.0 / 9.0,
            ..ROOM_ONLY
        };
        let two = Turned::new(&world, three(turn, |yaw| turning(yaw, LENS)));
        assert_eq!(two.shots(Rules::ALL).0, shots);
        for part in [0.25, 0.45, 0.75] {
            let made = two.made(part, Rules::ALL);
            let deep = |q: [f32; 2]| q[1].min(1.0 - q[1]) < world.bars - 0.02;
            let lit = (points(FINE).zip(&made))
                .filter(|(q, c)| deep(*q) && c[0].max(c[1]).max(c[2]) > 0.1)
                .count();
            assert_eq!(lit, 0, "{shots:?}, {part}: lit inside the bars");
            let wrong = two.wrong(&made, part, |_| true);
            println!("{shots:?}, {part}: wrong between the bars {wrong:.3}");
            assert!(wrong < 0.05, "{shots:?}, {part}: {wrong} between the bars");
        }
    }
}

/// The camera stands, and so does everything but a strip of water that looks different in every
/// picture: every picture made is the one made before these rules.
#[test]
fn a_camera_that_stands_shows_what_it_showed() {
    let world = World {
        water: -0.3,
        ..ROOM_ONLY
    };
    let two = Turned::new(&world, three(0.0, |yaw| turning(yaw, LENS)));
    assert_eq!(two.shots(Rules::ALL).0, Shots::One);
    for part in [0.25, 0.5, 0.75] {
        let (new, old) = (two.made(part, Rules::ALL), two.made(part, Rules::OLD));
        let off = (new.iter().zip(&old)).fold(0.0, |off: f32, (a, b)| off.max(apart(*a, *b)));
        assert!(off < 1.0e-3, "{part}: {off}");
    }
}

/// A boat over water: the camera goes round it fast while it drives, and it goes along with the
/// camera. At every moment it is where the camera has it, once, and the water turns behind it.
#[test]
fn what_the_camera_follows_stays_before_it_in_a_fast_turn() {
    // 2.5 m a step, as at 25 m/s in a world that moves on by 100 ms a picture.
    let drives = [0.0, 2.5, 0.0];
    let boat = Ball {
        at: [0.0, 0.0, -1.0],
        radius: 1.5,
        moves: drives,
        told: true,
    };
    let world = World {
        water: -0.12,
        balls: vec![boat],
        ..ROOM_ONLY
    };
    let turn = turn_of(200.0, LENS);
    let views = [0.0f32, 1.0, 2.0].map(|n| {
        let v = round(turn * n, 9.0);
        View {
            eye: add_scaled(v.eye, drives, n),
            ..v
        }
    });
    let two = Turned {
        follow: 9.0,
        ..Turned::new(&world, views)
    };
    let (shots, explained) = two.shots(Rules::ALL);
    assert_eq!(shots, Shots::Unlike, "{explained}");
    let [_, flows] = two.flows(Rules::ALL);
    let along = flows.iter().filter(|f| f.near > 0.08 && f.along == 1.0);
    assert!(along.count() > 100, "the boat goes along with the camera");
    for part in [0.2, 0.4, 0.6, 0.8] {
        let made = two.made(part, Rules::ALL);
        let truth = world.picture(&two.view(part), 1.0 + part);
        let ([whole, half], [one, _]) = (balls(&made), balls(&truth));
        let is = |c: &[f32; 3]| c[2] > 0.9;
        let off = made.iter().zip(&truth).filter(|(a, b)| is(a) != is(b));
        let off = off.count();
        let wall = two.wrong(&made, part, |hit| hit.along > 12.0);
        println!(
            "{part}: the boat {whole} and {half} of {one}, {off} elsewhere; wrong behind it {wall:.3}"
        );
        assert!(one > 1500 && off * 10 < one && half * 10 < one, "{part}");
        assert!(
            wall < 0.06,
            "{part}: {wall} of what is behind it is not where it is"
        );
    }
}
