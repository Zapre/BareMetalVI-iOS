//! How good the pictures between the title's frames are (`BAREMETAL_SMOOTH`), on a made-up street
//! seen by a camera that follows a person or a car: each way of making a picture at a moment
//! between two frames is compared with the picture the street really shows then.
//!
//! `cargo run --release -p baremetal-backend --example smooth_eval -- [folder for pictures] [--quick] [--turns=<sum>]`
//!
//! `--turns`: which of the rules for fast turns apply, as `BAREMETAL_SMOOTH_TURNS` (0: none).
//! `--threads=<n>`: on so many threads at most (16).
//!
//! The title advances its world by at most 1/15 s a frame, so below 15 frames a second every frame
//! is one such step whatever the rate; a slower title only needs more pictures inside a step.

use baremetal_backend::smooth::rules::Rules;
use baremetal_backend::smooth::view::{Rows, View, carry};
use baremetal_backend::smooth::warp::{
    self, Field, Flow, Image, Older, Pair, Planes, Shots, Warp, Ways,
};
use baremetal_backend::smooth::{FOLLOW, judge};
use std::io::Write;
use std::sync::OnceLock;

/// The rules for fast turns that apply (`--turns`), and the most threads (`--threads`).
static RULES: OnceLock<Rules> = OnceLock::new();
static THREADS: OnceLock<usize> = OnceLock::new();

fn rules() -> Rules {
    *RULES.get().unwrap_or(&Rules::ALL)
}

const STEP: f32 = 1.0 / 15.0;
/// The picture and the depth and motion planes the title makes on the phone.
const PICTURE: [usize; 2] = [1280, 720];
const PLANES: [usize; 2] = [640, 360];

type V3 = [f32; 3];

// --- the street -------------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Solid {
    centre: V3,
    half: V3,
    yaw: f32,
    paint: u32,
}

/// What the camera follows and how it moves.
#[derive(Clone, Copy, PartialEq)]
enum Shot {
    /// Standing, the camera going round at 100 degrees a second.
    Turn,
    /// Walking, the camera still behind.
    Walk,
    /// Walking while the camera goes round at 100 degrees a second.
    WalkTurn,
    /// Walking; the camera starts to go round at frame 3.
    TurnStarts,
    /// Walking; the camera stops going round at frame 3.
    TurnStops,
    /// In a car at 25 m/s.
    Drive,
    /// In a car at 20 m/s, turning at 40 degrees a second.
    DriveBend,
    /// Standing, the camera going round at 265 degrees a second: a fast turn of the stick at three
    /// pictures a second (230 of 1280 pixels a picture).
    TurnFast,
    /// The same while walking.
    WalkTurnFast,
}

/// A fast turn of the stick in one step (radians).
const FAST: f32 = 0.309;

const SHOTS: [(Shot, &str); 9] = [
    (Shot::Turn, "standing, camera turns 100 deg/s"),
    (Shot::Walk, "walking"),
    (Shot::WalkTurn, "walking, camera turns 100 deg/s"),
    (Shot::TurnStarts, "walking, the turn starts"),
    (Shot::TurnStops, "walking, the turn stops"),
    (Shot::Drive, "driving 25 m/s"),
    (Shot::DriveBend, "driving 20 m/s in a bend"),
    (Shot::TurnFast, "standing, camera turns 265 deg/s"),
    (Shot::WalkTurnFast, "walking, camera turns 265 deg/s"),
];

/// The step the comparisons start from.
const FRAME: f32 = 3.0;

struct Actor {
    at: V3,
    heading: f32,
    yaw: f32,
    driving: bool,
}

/// `t` in steps of the title.
fn actor(shot: Shot, t: f32) -> Actor {
    let turn = 100f32.to_radians() * STEP;
    let walked = 1.6 * STEP * t;
    let walk = |yaw| Actor {
        at: [0.3, 2.0 + walked, 0.0],
        heading: 0.0,
        yaw,
        driving: false,
    };
    match shot {
        Shot::Turn => Actor {
            at: [0.3, 2.0, 0.0],
            heading: 0.4,
            yaw: turn * t,
            driving: false,
        },
        Shot::Walk => walk(0.12),
        Shot::WalkTurn => walk(turn * t),
        Shot::TurnFast => Actor {
            at: [0.3, 2.0, 0.0],
            heading: 0.4,
            yaw: FAST * (t - FRAME),
            driving: false,
        },
        Shot::WalkTurnFast => walk(FAST * (t - FRAME)),
        Shot::TurnStarts => walk(turn * (t - FRAME).max(0.0)),
        Shot::TurnStops => walk(turn * (t - FRAME).min(0.0)),
        Shot::Drive => {
            let y = 25.0 * STEP * t;
            Actor {
                at: [1.8, y, 0.0],
                heading: 0.0,
                yaw: 0.02,
                driving: true,
            }
        }
        Shot::DriveBend => {
            let (speed, rate) = (20.0f32, 40f32.to_radians());
            let a = rate * STEP * t - 0.35;
            let r = speed / rate;
            let at = [
                1.8 - r * (0.35f32.cos() - a.cos()),
                r * (a.sin() + 0.35f32.sin()),
                0.0,
            ];
            Actor {
                at,
                heading: a,
                yaw: a,
                driving: true,
            }
        }
    }
}

fn camera(shot: Shot, t: f32) -> View {
    let who = actor(shot, t);
    let (distance, height, side, pitch) = match who.driving {
        true => (6.8, 1.6, 0.0, -0.13f32),
        false => (3.4, 1.55, 0.35, -0.08),
    };
    let (sy, cy) = who.yaw.sin_cos();
    let (sp, cp) = pitch.sin_cos();
    let forward = [-sy * cp, cy * cp, sp];
    let right = [cy, sy, 0.0];
    let back = forward.map(|x| -x);
    let up = [
        back[1] * right[2] - back[2] * right[1],
        back[2] * right[0] - back[0] * right[2],
        back[0] * right[1] - back[1] * right[0],
    ];
    let pivot = [
        who.at[0] + right[0] * side,
        who.at[1] + right[1] * side,
        who.at[2] + height,
    ];
    View {
        right,
        up,
        back,
        eye: std::array::from_fn(|i| pivot[i] + back[i] * distance),
        tan_y: 0.5,
        aspect: 16.0 / 9.0,
        near: 0.1,
        far: 4000.0,
    }
}

fn solids(shot: Shot, t: f32) -> Vec<Solid> {
    let mut out = Vec::new();
    let mut add = |centre: V3, half: V3, yaw: f32, paint: u32| {
        out.push(Solid {
            centre,
            half,
            yaw,
            paint,
        })
    };
    let who = actor(shot, t);
    // What the camera follows comes first: solid numbers below OWN are its parts.
    let (s, c) = who.heading.sin_cos();
    let placed = |x: f32, y: f32, z: f32| {
        [
            who.at[0] + c * x - s * y,
            who.at[1] + s * x + c * y,
            who.at[2] + z,
        ]
    };
    if who.driving {
        add(placed(0.0, 0.0, 0.62), [0.95, 2.25, 0.35], who.heading, 40);
        add(placed(0.0, -0.2, 1.2), [0.78, 1.15, 0.28], who.heading, 41);
        for (x, y) in [(-0.85, 1.4), (0.85, 1.4), (-0.85, -1.4), (0.85, -1.4)] {
            add(placed(x, y, 0.33), [0.12, 0.33, 0.33], who.heading, 42);
        }
    } else {
        let swing = if shot == Shot::Turn {
            0.0
        } else {
            0.24 * (t * STEP * 9.5).sin()
        };
        add(placed(0.0, 0.0, 1.16), [0.21, 0.13, 0.31], who.heading, 30);
        add(placed(0.0, 0.0, 1.64), [0.1, 0.12, 0.13], who.heading, 31);
        for side in [-1.0, 1.0] {
            add(
                placed(0.28 * side, -swing * side, 1.1),
                [0.06, 0.08, 0.33],
                who.heading,
                31,
            );
            add(
                placed(0.11 * side, swing * side, 0.42),
                [0.085, 0.1, 0.42],
                who.heading,
                32,
            );
        }
    }
    while out.len() < OWN {
        out.push(Solid {
            centre: [0.0, 0.0, -50.0],
            half: [0.1; 3],
            yaw: 0.0,
            paint: 0,
        });
    }
    let mut add = |centre: V3, half: V3, yaw: f32, paint: u32| {
        out.push(Solid {
            centre,
            half,
            yaw,
            paint,
        })
    };
    for i in -3..14 {
        let y = i as f32 * 17.0;
        let tall = |k: i32| 7.0 + ((i * 7 + k * 5).rem_euclid(9)) as f32 * 2.6;
        add(
            [-17.0, y, tall(0)],
            [6.0, 7.4, tall(0)],
            0.0,
            1 + (i.rem_euclid(3)) as u32,
        );
        add(
            [17.0, y + 6.0, tall(3)],
            [6.0, 7.6, tall(3)],
            0.0,
            1 + ((i + 1).rem_euclid(3)) as u32,
        );
        // Posts at the kerb: thin things show the edges of a warp.
        add([-6.3, y * 0.7 + 3.0, 2.4], [0.06, 0.06, 2.4], 0.0, 10);
        add([6.3, y * 0.7 + 8.0, 2.4], [0.06, 0.06, 2.4], 0.0, 10);
    }
    // Cars both ways, people crossing.
    let time = t * STEP;
    for i in 0..5 {
        let y = 14.0 + i as f32 * 23.0 - 12.0 * time;
        add([-2.6, y, 0.75], [0.95, 2.2, 0.6], 0.0, 20 + i as u32 % 3);
    }
    for i in 0..3 {
        let x = -4.0 + 1.5 * time + i as f32 * 2.1;
        add([x, 8.5 + i as f32 * 3.0, 0.88], [0.24, 0.17, 0.88], 0.2, 33);
    }
    out
}

/// Solids below this number are parts of what the camera follows.
const OWN: usize = 6;

fn hash(x: i32, y: i32, z: i32) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x9E37_79B1)
        ^ (y as u32).wrapping_mul(0x85EB_CA77)
        ^ (z as u32).wrapping_mul(0xC2B2_AE3D);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B_3C6D);
    h ^= h >> 13;
    (h & 0xFFFF) as f32 / 65535.0
}

/// Smooth noise of period 1, faded to its mean where a pixel covers more than half a period.
fn noise(u: f32, v: f32, seed: i32, footprint: f32) -> f32 {
    let (iu, iv) = (u.floor(), v.floor());
    let (fu, fv) = (u - iu, v - iv);
    let (su, sv) = (fu * fu * (3.0 - 2.0 * fu), fv * fv * (3.0 - 2.0 * fv));
    let at = |x: i32, y: i32| hash(iu as i32 + x, iv as i32 + y, seed);
    let a = at(0, 0) + (at(1, 0) - at(0, 0)) * su;
    let b = at(0, 1) + (at(1, 1) - at(0, 1)) * su;
    let n = a + (b - a) * sv;
    let keep = (1.0 - footprint * 1.6).clamp(0.0, 1.0);
    0.5 + (n - 0.5) * keep
}

fn paint(which: u32, u: f32, v: f32, normal: V3, pixel: f32) -> V3 {
    let base: V3 = match which {
        1 => [0.62, 0.52, 0.44],
        2 => [0.55, 0.57, 0.62],
        3 => [0.68, 0.62, 0.5],
        10 => [0.2, 0.22, 0.2],
        20 => [0.75, 0.13, 0.1],
        21 => [0.9, 0.88, 0.82],
        22 => [0.12, 0.25, 0.55],
        30 => [0.85, 0.82, 0.78],
        31 => [0.58, 0.4, 0.3],
        32 => [0.16, 0.2, 0.32],
        33 => [0.35, 0.5, 0.3],
        40 => [0.95, 0.55, 0.08],
        41 => [0.1, 0.12, 0.14],
        42 => [0.05, 0.05, 0.05],
        _ => [0.5; 3],
    };
    let mut shade =
        0.62 + 0.38 * (normal[0] * 0.55 + normal[1] * -0.35 + normal[2] * 0.76).max(0.0);
    if (1..4).contains(&which) && normal[2].abs() < 0.5 {
        // Windows, 1.6 by 3 m, and mortar.
        let (wu, wv) = ((u / 1.9).fract().abs(), (v / 3.1).fract().abs());
        let glass = (0.22..0.78).contains(&wu) && (0.25..0.75).contains(&wv);
        let keep = (1.0 - pixel * 0.8).clamp(0.0, 1.0);
        if glass {
            shade *= 1.0 - 0.6 * keep;
        }
        shade *= 0.8 + 0.4 * noise(u * 5.0, v * 9.0, 5, pixel * 9.0);
    } else {
        shade *= 0.85 + 0.3 * noise(u * 9.0, v * 9.0, which as i32, pixel * 9.0);
        if which == 30 {
            // Stripes on the shirt.
            shade *= if (v * 14.0).fract().abs() < 0.5 {
                0.72
            } else {
                1.05
            };
        }
    }
    base.map(|c| (c * shade).clamp(0.0, 1.0))
}

struct Hit {
    distance: f32,
    colour: V3,
    /// The solid hit (`usize::MAX` the ground), and where on it.
    solid: usize,
    local: V3,
}

/// What a ray from `eye` along `dir` (whose length along the view is 1) sees.
fn cast(solids: &[Solid], turns: &[[f32; 2]], eye: V3, dir: V3, pixel: f32) -> Option<Hit> {
    let mut best = f32::MAX;
    let mut hit = None;
    for (i, s) in solids.iter().enumerate() {
        let [sin, cos] = turns[i];
        let o = [
            eye[0] - s.centre[0],
            eye[1] - s.centre[1],
            eye[2] - s.centre[2],
        ];
        let o = [cos * o[0] + sin * o[1], cos * o[1] - sin * o[0], o[2]];
        let d = [
            cos * dir[0] + sin * dir[1],
            cos * dir[1] - sin * dir[0],
            dir[2],
        ];
        let (mut near, mut far, mut side) = (0.05f32, best, 3usize);
        for a in 0..3 {
            let inv = 1.0 / d[a];
            let (t0, t1) = ((-s.half[a] - o[a]) * inv, (s.half[a] - o[a]) * inv);
            let (t0, t1) = if t0 < t1 { (t0, t1) } else { (t1, t0) };
            if t0 > near {
                near = t0;
                side = a;
            }
            far = far.min(t1);
        }
        if near < far && side < 3 {
            best = near;
            let local = [o[0] + d[0] * near, o[1] + d[1] * near, o[2] + d[2] * near];
            hit = Some((i, local, side, -d[side].signum()));
        }
    }
    if dir[2] < -1e-6 {
        let t = -eye[2] / dir[2];
        if t > 0.05 && t < best {
            let (x, y) = (eye[0] + dir[0] * t, eye[1] + dir[1] * t);
            let grazing = pixel * t / (-dir[2]).max(0.05);
            let mut c: V3 = if x.abs() < 5.2 {
                [0.27, 0.27, 0.29]
            } else {
                [0.55, 0.53, 0.5]
            };
            let grain = 0.75 + 0.5 * noise(x * 3.0, y * 3.0, 9, grazing * 3.0);
            let patch = 0.85 + 0.3 * noise(x * 0.4, y * 0.4, 11, grazing * 0.4);
            c = c.map(|v| v * grain * patch);
            let line = x.abs() < 0.09 && (y / 6.0).fract().abs() < 0.5 && grazing < 0.8;
            if line || (x.abs() - 5.2).abs() < 0.07 {
                c = [0.85, 0.82, 0.6];
            }
            return Some(Hit {
                distance: t,
                colour: c,
                solid: usize::MAX,
                local: [x, y, 0.0],
            });
        }
    }
    let (i, local, side, sign) = hit?;
    let s = &solids[i];
    let mut n = [0.0; 3];
    n[side] = sign;
    let [sin, cos] = turns[i];
    let world = [cos * n[0] - sin * n[1], sin * n[0] + cos * n[1], n[2]];
    let (u, v) = match side {
        0 => (local[1], local[2]),
        1 => (local[0], local[2]),
        _ => (local[0], local[1]),
    };
    let colour = paint(s.paint, u + 100.0, v + 100.0, world, pixel * best);
    Some(Hit {
        distance: best,
        colour,
        solid: i,
        local,
    })
}

fn sky(dir: V3) -> V3 {
    let len = (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2]).sqrt();
    let z = (dir[2] / len).clamp(0.0, 1.0);
    let (u, v) = (dir[0] / len / (z + 0.25), dir[1] / len / (z + 0.25));
    let cloud = (noise(u * 2.2, v * 2.2, 21, 0.0) * 0.6 + noise(u * 6.0, v * 6.0, 22, 0.0) * 0.4
        - 0.45)
        .max(0.0)
        * 1.6;
    let blue = [0.42 - 0.2 * z, 0.6 - 0.16 * z, 0.86 - 0.08 * z];
    blue.map(|c| (c + (0.95 - c) * cloud).clamp(0.0, 1.0))
}

#[derive(Clone)]
struct Picture {
    size: [usize; 2],
    px: Vec<V3>,
    /// Whether the pixel shows what the camera follows.
    own: Vec<bool>,
}

fn rows<T: Send>(height: usize, out: &mut [T], width: usize, run: impl Fn(usize, &mut [T]) + Sync) {
    let threads = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(*THREADS.get().unwrap_or(&16));
    let next = std::sync::Mutex::new(out.chunks_mut(width).enumerate().take(height));
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let Some((y, row)) = next.lock().unwrap().next() else {
                        break;
                    };
                    run(y, row);
                }
            });
        }
    });
}

fn direction(v: &View, uv: [f32; 2]) -> V3 {
    let p = v.point(uv, 1.0);
    std::array::from_fn(|i| p[i] - v.eye[i])
}

fn turns(solids: &[Solid]) -> Vec<[f32; 2]> {
    solids.iter().map(|s| [s.yaw.sin(), s.yaw.cos()]).collect()
}

/// The street at step `t`, four rays a pixel.
fn picture(shot: Shot, t: f32) -> Picture {
    let [w, h] = PICTURE;
    let (view, solids) = (camera(shot, t), solids(shot, t));
    let turns = turns(&solids);
    let mut px = vec![([0f32; 3], false); w * h];
    let pixel = 2.0 * view.tan_y / h as f32;
    rows(h, &mut px, w, |y, row| {
        for (x, out) in row.iter_mut().enumerate() {
            let mut sum = [0.0; 3];
            let mut own = 0;
            for (dx, dy) in [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)] {
                let uv = [(x as f32 + dx) / w as f32, (y as f32 + dy) / h as f32];
                let dir = direction(&view, uv);
                let hit = cast(&solids, &turns, view.eye, dir, pixel);
                own += usize::from(hit.as_ref().is_some_and(|h| h.solid < OWN));
                let c = hit.map_or_else(|| sky(dir), |h| h.colour);
                (0..3).for_each(|i| sum[i] += c[i] * 0.25);
            }
            *out = (sum, own >= 2);
        }
    });
    let (px, own) = px.into_iter().unzip();
    Picture {
        size: [w, h],
        px,
        own,
    }
}

/// The depth (one over the distance) and movement planes the title draws at step `t`.
fn planes(shot: Shot, t: f32) -> Vec<(f32, Option<[f32; 2]>)> {
    let [w, h] = PLANES;
    let (view, before) = (camera(shot, t), camera(shot, t - 1.0));
    let (now, was) = (solids(shot, t), solids(shot, t - 1.0));
    let turns = turns(&now);
    let mut out = vec![(0.0, None); w * h];
    rows(h, &mut out, w, |y, row| {
        for (x, out) in row.iter_mut().enumerate() {
            let uv = [(x as f32 + 0.5) / w as f32, (y as f32 + 0.5) / h as f32];
            let Some(hit) = cast(&now, &turns, view.eye, direction(&view, uv), 0.0) else {
                *out = (1.0 / view.far, None);
                continue;
            };
            let point = match was.get(hit.solid) {
                None => hit.local,
                Some(s) => {
                    let (sin, cos) = s.yaw.sin_cos();
                    let l = hit.local;
                    [
                        s.centre[0] + cos * l[0] - sin * l[1],
                        s.centre[1] + sin * l[0] + cos * l[1],
                        s.centre[2] + l[2],
                    ]
                }
            };
            let (there, distance) = before.project(point);
            let moved = (distance > 0.0).then(|| [there[0] - uv[0], there[1] - uv[1]]);
            *out = (1.0 / hit.distance, moved);
        }
    });
    out
}

// --- the ways -----------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Debug)]
enum Way {
    /// The newest frame stays on the screen.
    Hold,
    /// The camera's turn about its eye.
    Eye,
    /// The motion vectors, in a straight line.
    Straight,
    /// The camera's turn, and what the motion vectors add to it in a straight line.
    EyeAndMotion,
    /// The camera's turn and move over the depth buffer, and what the motion vectors add.
    Depth,
    /// `Depth`, and what goes along with the camera kept with it.
    Follow,
    /// `Follow`, each texel of the planes sent to where it lands (the nearest wins).
    Send,
    /// What the presenter shows ([`warp::shown`]): `Send` with the movements held against the two
    /// pictures, made of both between them.
    Made,
    /// An ideal picture halfway between two frames (MetalFX frame interpolation at its best): only
    /// moments at whole and half steps.
    Halfway,
}

struct Frame {
    picture: Picture,
    planes: Vec<(f32, Option<[f32; 2]>)>,
    /// How far away what the camera follows is taken to be.
    follow: f32,
}

fn sample(p: &Picture, uv: [f32; 2]) -> V3 {
    let [w, h] = p.size;
    let (x, y) = (uv[0] * w as f32 - 0.5, uv[1] * h as f32 - 0.5);
    let (x, y) = (x.clamp(0.0, w as f32 - 1.0), y.clamp(0.0, h as f32 - 1.0));
    let (x0, y0) = (x as usize, y as usize);
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let at = |x: usize, y: usize| p.px[y * w + x];
    let (a, b, c, d) = (at(x0, y0), at(x1, y0), at(x0, y1), at(x1, y1));
    std::array::from_fn(|i| {
        (a[i] * (1.0 - fx) + b[i] * fx) * (1.0 - fy) + (c[i] * (1.0 - fx) + d[i] * fx) * fy
    })
}

/// The flow of each texel of the planes; without `spread`, of that texel alone.
fn flows(texels: &[(f32, Option<[f32; 2]>)], before: &Warp, spread: bool) -> Vec<Flow> {
    let [w, h] = PLANES;
    let planes = Planes {
        size: PLANES.map(|n| n as i32),
        texels,
        rules: rules(),
    };
    let mut out = vec![Flow::default(); w * h];
    rows(h, &mut out, w, |y, row| {
        for (x, out) in row.iter_mut().enumerate() {
            *out = if spread {
                planes.flow(before, [x as i32, y as i32])
            } else {
                let (near, motion) = texels[y * w + x];
                warp::flow(
                    before,
                    [(x as f32 + 0.5) / w as f32, (y as f32 + 0.5) / h as f32],
                    motion,
                    near,
                )
            };
        }
    });
    out
}

fn nearest(flows: &[Flow], uv: [f32; 2]) -> Flow {
    let [w, h] = PLANES;
    let x = ((uv[0] * w as f32) as i32).clamp(0, w as i32 - 1) as usize;
    let y = ((uv[1] * h as f32) as i32).clamp(0, h as i32 - 1) as usize;
    flows[y * w + x]
}

/// The other way round: for the pixel `q`, look for the point that lands on it, from where a thing
/// far away would come from. No grid, but it misses things that move far, and things behind others.
fn search(warp: &Warp, back: &Rows, q: [f32; 2], flow_at: impl Fn([f32; 2]) -> Flow) -> [f32; 2] {
    let (mut p, _) = carry(back, q, 0.0);
    for _ in 0..4 {
        let (at, _) = warp.lands(p, flow_at(p));
        p = [p[0] + q[0] - at[0], p[1] + q[1] - at[1]];
    }
    p
}

/// How far away the presenter takes what the camera follows to be at step `FRAME`: what the pictures
/// before it told (`judge::fit`, `board::Board::judge`), eight straight ahead and eight of the shot.
fn followed(shot: Shot) -> f32 {
    let size = PLANES.map(|n| n as i32);
    let ahead = match actor(shot, 0.0).driving {
        true => Shot::Drive,
        false => Shot::Walk,
    };
    let mut follow = FOLLOW;
    for (shot, back) in [ahead, shot]
        .into_iter()
        .flat_map(|shot| (1..=8).rev().map(move |back| (shot, back)))
    {
        let n = FRAME - back as f32;
        let before = Warp::new(&camera(shot, n), &camera(shot, n - 1.0), -1.0, follow);
        let flows = flows(&planes(shot, n), &before, true);
        let texels = (0..judge::ROWS).flat_map(|i| {
            let y = judge::row(i, PLANES[1]);
            let flows = &flows;
            (0..PLANES[0]).map(move |x| {
                let p = [
                    (x as f32 + 0.5) / PLANES[0] as f32,
                    (y as f32 + 0.5) / PLANES[1] as f32,
                ];
                (p, flows[y * PLANES[0] + x])
            })
        });
        let fit = judge::fit(texels, size, &before, &before);
        if let Some(told) = fit.and_then(|f| f.follow) {
            follow += (told - follow) * 0.5;
        }
    }
    follow
}

/// The ways from the camera `to`, `ahead` steps after step `FRAME`, to the picture of that step and
/// to the one before, by the flows of the one before and of this; and what the two are taken for.
fn sent(
    shot: Shot,
    [older, flows]: [&[Flow]; 2],
    follow: f32,
    ahead: f32,
    to: &View,
) -> (Ways, Shots) {
    let (now, was) = (camera(shot, FRAME), camera(shot, FRAME - 1.0));
    let warp = Warp::new(&now, to, ahead, follow);
    let before = Warp::new(&now, &was, -1.0, follow);
    let older = Older {
        before: &before,
        warp: &Warp::new(&was, to, 1.0 + ahead, follow),
        flows: older,
    };
    let field = Field {
        size: PLANES.map(|n| n as i32),
        flows,
        rules: rules(),
    };
    let shots = field.shots(&before);
    let marks = field.close_all(&field.land_all(&warp, shots));
    let loose = field.loose(&warp, &older, shots);
    let mut ways = vec![warp::Way::default(); flows.len()];
    rows(PLANES[1], &mut ways, PLANES[0], |y, row| {
        for (x, out) in row.iter_mut().enumerate() {
            *out = field.settle(&warp, &older, [&marks, &loose], [x as i32, y as i32], shots);
        }
    });
    let size = field.size;
    (Ways { size, ways }, shots)
}

/// The flows of the last of `frames`, held against its picture and the one before
/// ([`Planes::tested`]).
fn tested(shot: Shot, frames: [&Frame; 2], pictures: [Image; 2]) -> [Vec<Flow>; 2] {
    let run = |which: usize, pair: Option<&Pair>| {
        let n = FRAME - 1.0 + which as f32;
        let before = Warp::new(
            &camera(shot, n),
            &camera(shot, n - 1.0),
            -1.0,
            frames[which].follow,
        );
        let planes = Planes {
            size: PLANES.map(|n| n as i32),
            texels: &frames[which].planes,
            rules: rules(),
        };
        let mut out = vec![Flow::default(); planes.texels.len()];
        rows(PLANES[1], &mut out, PLANES[0], |y, row| {
            for (x, out) in row.iter_mut().enumerate() {
                *out = planes.tested(&before, [x as i32, y as i32], pair);
            }
        });
        out
    };
    let flows = run(0, None);
    let [was, now] = pictures;
    let pair = Pair {
        now,
        was,
        flows: &flows,
    };
    let new = run(1, Some(&pair));
    [flows, new]
}

/// The picture of the last of `frames` (step `FRAME`; the one before is of the step before) carried
/// `ahead` steps on, to the camera `to`.
fn carried(shot: Shot, frames: [&Frame; 2], way: Way, ahead: f32, to: &View) -> Picture {
    let [w, h] = PICTURE;
    let mut out = vec![[0f32; 3]; w * h];
    let middle = |x: usize, y: usize| [(x as f32 + 0.5) / w as f32, (y as f32 + 0.5) / h as f32];
    if matches!(way, Way::Send | Way::Made) {
        let texels = frames.map(|f| -> Vec<[f32; 4]> {
            let texel = |c: &V3| [c[0], c[1], c[2], 1.0];
            f.picture.px.iter().map(texel).collect()
        });
        let [was, now] = texels.each_ref().map(|texels| Image {
            size: PICTURE.map(|n| n as i32),
            texels,
        });
        let frame = frames[1];
        let [older, flows] = if way == Way::Made {
            tested(shot, frames, [was, now])
        } else {
            let (now, was) = (camera(shot, FRAME), camera(shot, FRAME - 1.0));
            let before = Warp::new(&now, &was, -1.0, frame.follow);
            [(); 2].map(|()| flows(&frame.planes, &before, true))
        };
        let (ways, shots) = sent(shot, [&older, &flows], frame.follow, ahead, to);
        if way == Way::Made {
            TAKEN.with(|t| t.set(Some(shots)));
        }
        let cut = shots == Shots::Two;
        let older = (ahead < 0.0).then_some(&was);
        rows(h, &mut out, w, |y, row| {
            for (x, out) in row.iter_mut().enumerate() {
                let q = middle(x, y);
                *out = if way == Way::Made {
                    warp::shown(&now, older, &ways, cut, ahead, q)
                } else {
                    let [to, _] = ways.at(q).to;
                    now.at([q[0] + to[0], q[1] + to[1]])
                };
            }
        });
        return Picture {
            size: [w, h],
            px: out,
            own: Vec::new(),
        };
    }
    let frame = frames[1];
    let (now, was) = (camera(shot, FRAME), camera(shot, FRAME - 1.0));
    let far = 1.0 / now.far;
    // The ways without depth put everything as far away as the sky.
    let flat = matches!(way, Way::Eye | Way::Straight | Way::EyeAndMotion);
    let (mut before, mut warp) = (
        Warp::new(&now, &was, -1.0, frame.follow),
        Warp::new(&now, to, ahead, frame.follow),
    );
    if way == Way::Straight {
        (before, warp) = (Warp::straight(-1.0), Warp::straight(ahead));
    }
    if way != Way::Follow {
        for w in [&mut before, &mut warp] {
            w.along = w.rows.map(|r| r[3]);
        }
    }
    let flows = if flat {
        let motion = |m: Option<[f32; 2]>| if way == Way::Eye { None } else { m };
        let planes: Vec<_> = frame
            .planes
            .iter()
            .map(|&(_, m)| (far, motion(m)))
            .collect();
        flows(&planes, &before, false)
    } else {
        flows(&frame.planes, &before, true)
    };
    let back = if way == Way::Straight {
        Warp::STILL.rows
    } else {
        to.rows_to(&now)
    };
    rows(h, &mut out, w, |y, row| {
        for (x, out) in row.iter_mut().enumerate() {
            let p = search(&warp, &back, middle(x, y), |p| nearest(&flows, p));
            *out = sample(&frame.picture, p);
        }
    });
    Picture {
        size: [w, h],
        px: out,
        own: Vec::new(),
    }
}

thread_local! {
    /// What the two pictures of the last picture made were taken for.
    static TAKEN: std::cell::Cell<Option<Shots>> = const { std::cell::Cell::new(None) };
}

// --- the comparison -----------------------------------------------------------------------------

struct Score {
    psnr: f32,
    /// PSNR over the pixels that show what the camera follows.
    own: f32,
    /// Share of pixels off by more than a tenth of full brightness.
    bad: f32,
}

fn score(got: &Picture, want: &Picture) -> Score {
    let luma = |c: V3| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    let (mut all, mut own, mut owned, mut bad) = (0f64, 0f64, 0usize, 0usize);
    for ((g, w), &is_own) in got.px.iter().zip(&want.px).zip(&want.own) {
        let e = (0..3).map(|i| f64::from(g[i] - w[i]).powi(2)).sum::<f64>() / 3.0;
        all += e;
        if is_own {
            own += e;
            owned += 1;
        }
        bad += usize::from((luma(*g) - luma(*w)).abs() > 0.1);
    }
    let n = got.px.len();
    let db = |sum: f64, n: usize| (-10.0 * (sum / n.max(1) as f64).max(1e-9).log10()) as f32;
    Score {
        psnr: db(all, n),
        own: db(own, owned),
        bad: bad as f32 / n as f32,
    }
}

fn save(folder: &str, name: &str, p: &Picture) {
    let path = std::path::Path::new(folder).join(format!("{name}.ppm"));
    let mut bytes = format!("P6 {} {} 255\n", p.size[0], p.size[1]).into_bytes();
    bytes.extend(p.px.iter().flat_map(|c| c.map(|v| (v * 255.0 + 0.5) as u8)));
    if let Err(e) = std::fs::File::create(&path).and_then(|mut f| f.write_all(&bytes)) {
        eprintln!("{}: {e}", path.display());
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let quick = args.iter().any(|a| a == "--quick");
    if let Some(sum) = args.iter().find_map(|a| a.strip_prefix("--turns=")) {
        let _ = RULES.set(Rules::parse(sum).expect("--turns"));
    }
    if let Some(n) = args.iter().find_map(|a| a.strip_prefix("--threads=")) {
        let _ = THREADS.set(n.parse::<usize>().expect("--threads").max(1));
    }
    println!("rules for fast turns: {:?}", rules());
    let folder = args.iter().find(|a| !a.starts_with("--"));
    if let Some(f) = folder {
        std::fs::create_dir_all(f).expect("folder for pictures");
    }
    let ways = [
        Way::Hold,
        Way::Eye,
        Way::Straight,
        Way::EyeAndMotion,
        Way::Depth,
        Way::Follow,
        Way::Send,
        Way::Made,
        Way::Halfway,
    ];
    let moments: &[f32] = if quick {
        &[-0.5, 0.5]
    } else {
        &[-0.5, -0.25, 0.25, 0.5, 0.75, 1.0]
    };
    println!(
        "PSNR in dB (whole picture / what the camera follows) and share of clearly wrong pixels"
    );
    for (shot, name) in SHOTS {
        let follow = followed(shot);
        let [before, frame] = [FRAME - 1.0, FRAME].map(|t| Frame {
            picture: picture(shot, t),
            planes: planes(shot, t),
            follow,
        });
        println!("\n{name} (what the camera follows taken to be {follow:.2} m away)");
        for &ahead in moments {
            let want = picture(shot, FRAME + ahead);
            for known in [true, false] {
                let (now, was, next) = (
                    camera(shot, FRAME),
                    camera(shot, FRAME - 1.0),
                    camera(shot, FRAME + 1.0),
                );
                // The camera shown: on the way to the title's next one, or on from its last two.
                let to = match ahead < 0.0 {
                    true => was.toward(&now, 1.0 + ahead),
                    false if known => now.toward(&next, ahead),
                    false => was.toward(&now, 1.0 + ahead),
                };
                let mut line = format!(
                    "  {ahead:5.2} {}",
                    if known {
                        "next camera known "
                    } else {
                        "next camera guessed"
                    }
                );
                for way in ways {
                    if !known && matches!(way, Way::Hold | Way::Straight | Way::Halfway)
                        || (!known && ahead < 0.0)
                    {
                        continue;
                    }
                    let got = match way {
                        Way::Hold => frame.picture.clone(),
                        Way::Halfway => picture(shot, FRAME + (ahead * 2.0).floor() / 2.0),
                        _ => carried(shot, [&before, &frame], way, ahead, &to),
                    };
                    let s = score(&got, &want);
                    line += &format!(
                        " | {way:?} {:.1}/{:.1} {:.1}%",
                        s.psnr,
                        s.own,
                        s.bad * 100.0
                    );
                    if way == Way::Made {
                        let taken = TAKEN.with(|t| t.take());
                        line += &taken.map_or(String::new(), |t| format!(" ({t:?})"));
                    }
                    if let (Some(f), true) = (folder, known) {
                        save(
                            f,
                            &format!("{shot_n}_{ahead}_{way:?}", shot_n = shot as u8),
                            &got,
                        );
                    }
                }
                if known || ahead >= 0.0 {
                    println!("{line}");
                }
            }
            if let Some(f) = folder {
                save(f, &format!("{}_{ahead}_truth", shot as u8), &want);
            }
        }
    }
}
