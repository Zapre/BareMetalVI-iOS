//! What the late turn of `BAREMETAL_SMOOTH=<rate>:<behind>:turn` is worth, on a made-up title.
//!
//! `cargo run --release -p baremetal-backend --example smooth_turn -- [key=value ...]`
//!
//! Keys: `times=<file>` one frame time a line in ms, as `smooth_pace` takes (without: 215 ms with
//! the unevenness of a phone run); `lead=<s>` hand-over to picture (0.32); `full=<radians a second>`
//! the title's turn at a full stick (2.2); `share=<0.02-0.25>` (0.10); `shown=<a second>` (30);
//! `seconds=<s>` a scene (14); `pictures=<folder>` writes one picture of each scene as PPM (today,
//! turned, the true one); `scene=<name>` only that one; `every=<n>` draws and compares every nth
//! picture shown (3).
//!
//! The title here is not the real one: a third-person camera that goes round its player, reads the
//! stick once a frame when the frame begins, answers with a dead zone, a curve and its own
//! smoothing, and moves its world by at most 0.1 s a frame. Its pictures come `lead` after it hands
//! a frame over, and the real clock code ([`Timeline`]) says which moment is shown. The pictures
//! between two frames are drawn exactly here (the world at the moment shown, by ray casting), so
//! what is measured is the turn alone, not the faults of carrying pictures.
//!
//! For each scene and each way of showing: how long after the stick the view moves, how far the
//! view is from where the title's camera ends up for the stick so far (degrees, and as a delay), the
//! picture against the true one for that moment (dB, share of pixels plainly wrong), what lay
//! beyond the picture's edge, and how often the picture is read for a pixel.

use baremetal_backend::smooth::pace::Timeline;
use baremetal_backend::smooth::turn::{self, Late, Turn, angles, read_at, taps};
use baremetal_backend::smooth::view::{View, carry};

const SIZE: [usize; 2] = [256, 144];
const WORLD_STEP: f64 = 0.1;

type V3 = [f32; 3];

fn add(a: V3, b: V3, s: f32) -> V3 {
    [a[0] + b[0] * s, a[1] + b[1] * s, a[2] + b[2] * s]
}

/// A camera that looks at heading `yaw` (counter-clockwise from +y) and `pitch` up from `eye`.
fn camera(eye: V3, yaw: f32, pitch: f32) -> View {
    let (sy, cy) = yaw.sin_cos();
    let (sp, cp) = pitch.sin_cos();
    let forward = [-sy * cp, cy * cp, sp];
    let right = [cy, sy, 0.0];
    let back = forward.map(|x| -x);
    let up = [
        back[1] * right[2] - back[2] * right[1],
        back[2] * right[0] - back[0] * right[2],
        back[0] * right[1] - back[1] * right[0],
    ];
    View {
        right,
        up,
        back,
        eye,
        tan_y: 0.42,
        aspect: 16.0 / 9.0,
        near: 0.1,
        far: 5000.0,
    }
}

fn hash(a: i32, b: i32) -> f32 {
    let mut h = (a as u32).wrapping_mul(0x9E37_79B1) ^ (b as u32).wrapping_mul(0x85EB_CA77);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B_3C6D);
    h ^= h >> 12;
    (h & 0xffff) as f32 / 65535.0
}

/// A box that stands on the ground: its middle on the ground, half its width and depth, its
/// height, its colour; and how fast it drives along x (metres a second of the world).
struct Thing {
    at: [f32; 2],
    half: [f32; 2],
    height: f32,
    colour: V3,
    speed: f32,
}

/// What the title draws: a street of houses and posts, a car that drives, the player.
struct World {
    things: Vec<Thing>,
    /// How far behind the player the camera is, and how fast the player goes along +y.
    follow: f32,
    walks: f32,
}

impl World {
    fn new(follow: f32, walks: f32) -> World {
        let mut things = Vec::new();
        for i in -5..16 {
            for side in [-1.0f32, 1.0] {
                let r = hash(i, side as i32);
                // Houses on both sides of a street along y.
                things.push(Thing {
                    at: [side * (9.0 + 3.0 * r), i as f32 * 9.0],
                    half: [2.5 + 2.0 * r, 3.5],
                    height: 4.0 + 9.0 * hash(i, 7 + side as i32),
                    colour: [
                        0.35 + 0.4 * r,
                        0.3 + 0.3 * hash(i, 3),
                        0.3 + 0.35 * hash(i, 5),
                    ],
                    speed: 0.0,
                });
                // Lamp posts near the kerb.
                things.push(Thing {
                    at: [side * 4.2, i as f32 * 9.0 + 4.0],
                    half: [0.08, 0.08],
                    height: 4.5,
                    colour: [0.12, 0.12, 0.14],
                    speed: 0.0,
                });
            }
        }
        things.push(Thing {
            at: [-60.0, 14.0],
            half: [2.2, 0.9],
            height: 1.5,
            colour: [0.75, 0.1, 0.1],
            speed: 9.0,
        });
        World {
            things,
            follow,
            walks,
        }
    }

    fn player(&self, time: f64) -> V3 {
        [0.0, self.walks * time as f32, 0.0]
    }

    /// The title's camera for a heading and pitch at a time of its world: round the player.
    fn camera(&self, time: f64, yaw: f32, pitch: f32) -> View {
        let aim = add(self.player(time), [0.0, 0.0, 1.5], 1.0);
        let looks = camera(aim, yaw, pitch);
        View {
            eye: add(aim, looks.back, self.follow),
            ..looks
        }
    }

    /// The colour along a ray, and one over its distance along the view (0: the sky).
    fn ray(&self, v: &View, uv: [f32; 2], time: f64) -> (V3, f32) {
        let (tx, ty) = (v.tan_y * v.aspect, v.tan_y);
        let d = add(
            add(v.back.map(|x| -x), v.right, (2.0 * uv[0] - 1.0) * tx),
            v.up,
            (1.0 - 2.0 * uv[1]) * ty,
        );
        let o = v.eye;
        // The sky: bands by height and stripes by heading, so that a turn shows in it.
        let len = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
        let (heading, high) = (d[1].atan2(d[0]), d[2] / len);
        let stripe = (heading * 40.0).sin() * 0.5 + 0.5;
        let cloud = ((heading * 7.0).sin() * (high * 23.0).cos()) * 0.5 + 0.5;
        let mut colour = [
            0.45 + 0.2 * cloud,
            0.6 + 0.15 * cloud - 0.1 * stripe * (1.0 - high).powi(8),
            0.85 - 0.25 * high,
        ];
        // `t` counts along the view: the ray's direction is 1 long along it.
        let mut nearest = f32::MAX;
        if d[2] < -1e-6 {
            let t = -o[2] / d[2];
            if t > 0.0 {
                nearest = t;
                let p = add(o, d, t);
                let tile = ((p[0] * 0.5).floor() as i32 + (p[1] * 0.5).floor() as i32) & 1;
                let road = p[0].abs() < 3.5;
                let line = road && p[0].abs() < 0.12 && (p[1] * 0.25).fract().abs() < 0.5;
                let grey = if road { 0.22 } else { 0.42 } + 0.06 * tile as f32;
                let noise = 0.05 * hash((p[0] * 4.0).floor() as i32, (p[1] * 4.0).floor() as i32);
                colour = if line {
                    [0.85, 0.85, 0.7]
                } else {
                    [grey + noise, grey + noise, grey * 0.95 + noise]
                };
            }
        }
        let player = self.player(time);
        let own = Thing {
            at: [player[0], player[1]],
            half: [0.28, 0.2],
            height: 1.8,
            colour: [0.15, 0.3, 0.7],
            speed: 0.0,
        };
        for thing in self.things.iter().chain([&own]) {
            let x = thing.at[0] + thing.speed * time as f32;
            let low = [x - thing.half[0], thing.at[1] - thing.half[1], 0.0];
            let high = [x + thing.half[0], thing.at[1] + thing.half[1], thing.height];
            let (mut from, mut to, mut side) = (0.0f32, nearest, 0);
            for axis in 0..3 {
                if d[axis].abs() < 1e-9 {
                    if o[axis] < low[axis] || o[axis] > high[axis] {
                        from = f32::MAX;
                    }
                    continue;
                }
                let (a, b) = (
                    (low[axis] - o[axis]) / d[axis],
                    (high[axis] - o[axis]) / d[axis],
                );
                let (a, b) = (a.min(b), a.max(b));
                if a > from {
                    (from, side) = (a, axis);
                }
                to = to.min(b);
            }
            if from < to && from > 0.0 {
                nearest = from;
                let p = add(o, d, from);
                // Windows, and sides of different brightness.
                let shade = [0.75, 1.0, 1.15][side];
                let window = thing.height > 3.0
                    && (p[2] * 0.6).fract() > 0.45
                    && ((p[0] + p[1]) * 0.7).fract().abs() > 0.5;
                let c = if window {
                    [0.1, 0.12, 0.18]
                } else {
                    thing.colour
                };
                colour = c.map(|x| (x * shade).min(1.0));
            }
        }
        let near = if nearest == f32::MAX {
            0.0
        } else {
            1.0 / nearest
        };
        (colour, near)
    }

    fn draw(&self, v: &View, time: f64) -> Picture {
        let mut p = Picture::new();
        for y in 0..SIZE[1] {
            for x in 0..SIZE[0] {
                let uv = [
                    (x as f32 + 0.5) / SIZE[0] as f32,
                    (y as f32 + 0.5) / SIZE[1] as f32,
                ];
                let (colour, near) = self.ray(v, uv, time);
                p.colour[y * SIZE[0] + x] = colour;
                p.near[y * SIZE[0] + x] = near;
            }
        }
        p
    }
}

#[derive(Clone)]
struct Picture {
    colour: Vec<V3>,
    near: Vec<f32>,
}

impl Picture {
    fn new() -> Picture {
        Picture {
            colour: vec![[0.0; 3]; SIZE[0] * SIZE[1]],
            near: vec![0.0; SIZE[0] * SIZE[1]],
        }
    }

    /// Between its four nearest texels, held at the edge: as the GPU's sampler does.
    fn at(&self, uv: [f32; 2]) -> V3 {
        let x = (uv[0] * SIZE[0] as f32 - 0.5).clamp(0.0, SIZE[0] as f32 - 1.0);
        let y = (uv[1] * SIZE[1] as f32 - 0.5).clamp(0.0, SIZE[1] as f32 - 1.0);
        let (x0, y0) = (x.floor() as usize, y.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(SIZE[0] - 1), (y0 + 1).min(SIZE[1] - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let get = |x: usize, y: usize| self.colour[y * SIZE[0] + x];
        let (a, b, c, d) = (get(x0, y0), get(x1, y0), get(x0, y1), get(x1, y1));
        std::array::from_fn(|i| {
            (a[i] * (1.0 - fx) + b[i] * fx) * (1.0 - fy) + (c[i] * (1.0 - fx) + d[i] * fx) * fy
        })
    }

    fn near_at(&self, uv: [f32; 2]) -> f32 {
        let x = ((uv[0] * SIZE[0] as f32) as usize).min(SIZE[0] - 1);
        let y = ((uv[1] * SIZE[1] as f32) as usize).min(SIZE[1] - 1);
        self.near[y * SIZE[0] + x]
    }

    /// As `late.rs` draws it through `rows`; also the share beyond the edge and the mean readings.
    fn turned(&self, rows: &[[f32; 3]; 3]) -> (Picture, f32, f32) {
        let mut out = Picture::new();
        let (mut beyond, mut read) = (0usize, 0usize);
        for y in 0..SIZE[1] {
            for x in 0..SIZE[0] {
                let uv = [
                    (x as f32 + 0.5) / SIZE[0] as f32,
                    (y as f32 + 0.5) / SIZE[1] as f32,
                ];
                let q = read_at(rows, uv).unwrap_or(uv);
                let (places, count) = taps(q);
                let mut c = [0.0; 3];
                for place in &places[..count] {
                    let s = self.at(*place);
                    c = add(c, s, 1.0 / count as f32);
                }
                out.colour[y * SIZE[0] + x] = c;
                beyond += usize::from(count > 1);
                read += count;
            }
        }
        let all = (SIZE[0] * SIZE[1]) as f32;
        (out, beyond as f32 / all, read as f32 / all)
    }

    /// A try at more: turned round the player as the title's camera goes, each point by its own
    /// distance. Not built for the GPU; here to see whether it would be worth it.
    fn turned_round(&self, seen: &View, to: &View) -> (Picture, f32, f32) {
        let rows = to.rows_to(seen);
        let mut out = Picture::new();
        let mut beyond = 0usize;
        for y in 0..SIZE[1] {
            for x in 0..SIZE[0] {
                let uv = [
                    (x as f32 + 0.5) / SIZE[0] as f32,
                    (y as f32 + 0.5) / SIZE[1] as f32,
                ];
                // Where it is read depends on how far away it is, which is known only there: three
                // rounds from "far away".
                let mut q = carry(&rows, uv, 0.0).0;
                for _ in 0..3 {
                    let near = self.near_at(q.map(|v| v.clamp(0.0, 1.0)));
                    q = carry(&rows, uv, near).0;
                }
                let (places, count) = taps(q);
                let mut c = [0.0; 3];
                for place in &places[..count] {
                    c = add(c, self.at(*place), 1.0 / count as f32);
                }
                out.colour[y * SIZE[0] + x] = c;
                beyond += usize::from(count > 1);
            }
        }
        (out, beyond as f32 / (SIZE[0] * SIZE[1]) as f32, 4.0)
    }

    /// One over the distance, spread over `radius` texels to each side: near things reach out.
    fn spread(&self, radius: usize) -> Vec<f32> {
        let mut along = vec![0.0; self.near.len()];
        let r = radius as isize;
        for y in 0..SIZE[1] {
            for x in 0..SIZE[0] {
                let mut sum = 0.0;
                for k in -r..=r {
                    let at = (x as isize + k).clamp(0, SIZE[0] as isize - 1) as usize;
                    sum += self.near[y * SIZE[0] + at];
                }
                along[y * SIZE[0] + x] = sum / (2 * r + 1) as f32;
            }
        }
        let mut out = vec![0.0; self.near.len()];
        for y in 0..SIZE[1] {
            for x in 0..SIZE[0] {
                let mut sum = 0.0;
                for k in -r..=r {
                    let at = (y as isize + k).clamp(0, SIZE[1] as isize - 1) as usize;
                    sum += along[at * SIZE[0] + x];
                }
                out[y * SIZE[0] + x] = sum / (2 * r + 1) as f32;
            }
        }
        out
    }

    /// Turned round the player with what a GPU has (`turn::read_round`): `near` is one over the
    /// distance, spread, of the title's picture (not of the moment shown).
    fn turned_soft(&self, rows: &[[f32; 4]; 3], near: &[f32]) -> (Picture, f32, f32) {
        let mut out = Picture::new();
        let mut beyond = 0usize;
        let near_at = |q: [f32; 2]| {
            let x = ((q[0].clamp(0.0, 1.0) * SIZE[0] as f32) as usize).min(SIZE[0] - 1);
            let y = ((q[1].clamp(0.0, 1.0) * SIZE[1] as f32) as usize).min(SIZE[1] - 1);
            near[y * SIZE[0] + x]
        };
        for y in 0..SIZE[1] {
            for x in 0..SIZE[0] {
                let uv = [
                    (x as f32 + 0.5) / SIZE[0] as f32,
                    (y as f32 + 0.5) / SIZE[1] as f32,
                ];
                let q = turn::read_round(rows, uv, near_at).unwrap_or(uv);
                let (places, count) = taps(q);
                let mut c = [0.0; 3];
                for place in &places[..count] {
                    c = add(c, self.at(*place), 1.0 / count as f32);
                }
                out.colour[y * SIZE[0] + x] = c;
                beyond += usize::from(count > 1);
            }
        }
        let all = (SIZE[0] * SIZE[1]) as f32;
        (out, beyond as f32 / all, 1.0 + turn::ROUNDS as f32)
    }

    /// Against the true picture: the mean squared difference, and the share of pixels plainly
    /// wrong (off by more than 0.08).
    fn against(&self, truth: &Picture) -> (f64, f64) {
        let (mut squares, mut wrong) = (0.0f64, 0usize);
        for (a, b) in self.colour.iter().zip(&truth.colour) {
            let mut most = 0.0f32;
            for i in 0..3 {
                let d = (a[i] - b[i]).abs();
                squares += f64::from(d * d);
                most = most.max(d);
            }
            wrong += usize::from(most > 0.08);
        }
        let n = self.colour.len() as f64;
        (squares / (3.0 * n), wrong as f64 / n)
    }
}

fn save(folder: &str, name: &str, parts: &[&Picture]) {
    let mut bytes = format!("P6\n{} {}\n255\n", SIZE[0] * parts.len(), SIZE[1]).into_bytes();
    for y in 0..SIZE[1] {
        for p in parts {
            for x in 0..SIZE[0] {
                bytes.extend(p.colour[y * SIZE[0] + x].map(|c| (c.clamp(0.0, 1.0) * 255.0) as u8));
            }
        }
    }
    let _ = std::fs::create_dir_all(folder);
    std::fs::write(format!("{folder}/{name}.ppm"), bytes).expect("the picture");
}

/// What the player does and what the title is in, in a scene.
struct Scene {
    name: &'static str,
    /// The right stick's x at a time.
    stick: fn(f64) -> f32,
    /// Whether the camera listens to it, and what it turns by itself (radians a frame).
    listens: bool,
    own: f64,
    follow: f32,
    walks: f32,
}

fn pulse(t: f64, every: f64, long: f64) -> bool {
    t.rem_euclid(every) < long
}

const SCENES: [Scene; 8] = [
    Scene {
        name: "standing",
        stick: |_| 0.0,
        listens: true,
        own: 0.0,
        follow: 2.7,
        walks: 0.0,
    },
    Scene {
        name: "aiming",
        // Short corrections to either side.
        stick: |t| {
            let side = if (t / 1.3).floor() as i64 % 2 == 0 {
                0.45
            } else {
                -0.45
            };
            if pulse(t, 1.3, 0.3) { side } else { 0.0 }
        },
        listens: true,
        own: 0.0,
        follow: 2.7,
        walks: 0.0,
    },
    Scene {
        name: "looking",
        stick: |t| (t * 1.3).sin() as f32 * 0.9,
        listens: true,
        own: 0.0,
        follow: 2.7,
        walks: 0.0,
    },
    Scene {
        name: "sweeping",
        // A full stick for a second and a half, then let go.
        stick: |t| if pulse(t, 3.5, 1.5) { 1.0 } else { 0.0 },
        listens: true,
        own: 0.0,
        follow: 2.7,
        walks: 0.0,
    },
    Scene {
        name: "walking",
        stick: |t| (t * 0.9).sin() as f32 * 0.4,
        listens: true,
        own: 0.0,
        follow: 2.7,
        walks: 1.6,
    },
    Scene {
        name: "driving",
        stick: |t| (t * 0.7).sin() as f32 * 0.35,
        listens: true,
        own: 0.0,
        follow: 6.0,
        walks: 16.0,
    },
    Scene {
        name: "film",
        stick: |_| 0.0,
        listens: false,
        own: 0.03,
        follow: 2.7,
        walks: 0.0,
    },
    Scene {
        name: "film+stick",
        stick: |t| (t * 1.3).sin() as f32 * 0.9,
        listens: false,
        own: 0.03,
        follow: 2.7,
        walks: 0.0,
    },
];

/// A frame of the made-up title.
#[derive(Clone, Copy)]
struct Frame {
    /// When it read the stick, when it was handed over, the time of its world, its heading.
    read: f64,
    at: f64,
    world: f64,
    heading: f64,
    view: View,
}

struct Setup {
    times: Vec<f64>,
    lead: f64,
    full: f64,
    share: f32,
    shown: f64,
    seconds: f64,
    pictures: Option<String>,
    /// Every how many pictures shown one is drawn and compared.
    every: u32,
    /// How far the distances are spread for the turn round the player (texels of this picture).
    spread: usize,
}

/// The title's frames for a scene: `learn` seconds of looking around first, then the scene.
fn frames(setup: &Setup, scene: &Scene, world: &World, learn: f64) -> Vec<Frame> {
    let stick = |t: f64| {
        if t < learn {
            (t * 1.3).sin() as f32 * 0.9
        } else {
            (scene.stick)(t - learn)
        }
    };
    let (mut out, mut at, mut time, mut heading, mut rate) = (Vec::new(), 0.5, 0.0, 0.0f64, 0.0f64);
    let mut i = 0;
    while at < learn + setup.seconds + 2.0 {
        let interval = setup.times[i % setup.times.len()];
        i += 1;
        // Read when the frame begins, shortly after the one before was handed over.
        let read = at + 0.02;
        at += interval;
        let step = interval.clamp(1.0 / 30.0, WORLD_STEP);
        let listens = scene.listens || read < learn;
        let s = f64::from(stick(read));
        let pushed = ((s.abs() - 0.12) / 0.88).max(0.0).powf(1.7) * s.signum();
        let wanted = if listens { -setup.full * pushed } else { 0.0 };
        // The title's own smoothing of its camera: three quarters of the way a frame.
        rate += 0.75 * (wanted - rate);
        heading += rate * step + if read < learn { 0.0 } else { scene.own };
        time += step;
        out.push(Frame {
            read,
            at,
            world: time,
            heading,
            view: world.camera(time, heading as f32, -0.12),
        });
    }
    out
}

/// The heading the title ends at for the stick as it stood until `t`: its own camera, without the
/// time it takes to show it.
fn ideal(frames: &[Frame], t: f64) -> f64 {
    let after = frames.partition_point(|f| f.read < t);
    match (after.checked_sub(1).map(|i| frames[i]), frames.get(after)) {
        (Some(a), Some(b)) => {
            a.heading + (b.heading - a.heading) * (t - a.read) / (b.read - a.read)
        }
        (Some(a), None) => a.heading,
        (None, b) => b.map_or(0.0, |b| b.heading),
    }
}

/// One way of showing, measured.
#[derive(Default)]
struct Measure {
    /// When, the heading shown, the heading wished for.
    track: Vec<(f64, f64, f64)>,
    squares: [f64; 2],
    wrong: [f64; 2],
    beyond: (f32, f32),
    read: f32,
    pictures: u32,
}

impl Measure {
    fn add(
        &mut self,
        shown: &Picture,
        wished: &Picture,
        as_turned: &Picture,
        beyond: f32,
        read: f32,
    ) {
        for (i, truth) in [wished, as_turned].into_iter().enumerate() {
            let (squares, wrong) = shown.against(truth);
            self.squares[i] += squares;
            self.wrong[i] += wrong;
        }
        self.beyond = (self.beyond.0 + beyond, self.beyond.1.max(beyond));
        self.read += read;
        self.pictures += 1;
    }

    /// The mean distance from the heading wished for (degrees), and the delay at which the heading
    /// shown fits the wished one best (ms).
    fn behind(&self, frames: &[Frame]) -> (f64, f64) {
        let n = self.track.len().max(1) as f64;
        let off = self.track.iter().map(|t| (t.1 - t.2).abs()).sum::<f64>() / n;
        let mut best = (f64::MAX, 0.0);
        for step in 0..=90 {
            let delay = f64::from(step) / 60.0;
            let miss: f64 = self
                .track
                .iter()
                .map(|t| (t.1 - ideal(frames, t.0 - delay)).abs())
                .sum();
            if miss < best.0 {
                best = (miss, delay);
            }
        }
        (off.to_degrees(), best.1 * 1.0e3)
    }

    /// How long after the stick first left its rest the heading shown had moved by half a degree
    /// (ms); `None`: it never did, or the stick never moved.
    fn answers(&self, scene: &Scene) -> Option<f64> {
        let mut delays = Vec::new();
        let (mut resting, mut t) = (0.0f64, 0.0f64);
        // Every time the stick leaves its rest after at least 0.8 s there.
        while t < 60.0 {
            let s = (scene.stick)(t).abs();
            if s < 0.12 {
                resting += 1.0 / 240.0;
            } else {
                if resting > 0.8 {
                    let from = self.track.iter().rfind(|p| p.0 <= t).map(|p| p.1);
                    let moved = from.and_then(|from| {
                        let later = self.track.iter().filter(|p| p.0 > t);
                        let mut later = later.filter(|p| (p.1 - from).abs() > 0.5f64.to_radians());
                        later.next().map(|p| p.0 - t)
                    });
                    delays.extend(moved);
                }
                resting = 0.0;
            }
            t += 1.0 / 240.0;
        }
        (!delays.is_empty()).then(|| delays.iter().sum::<f64>() / delays.len() as f64 * 1.0e3)
    }
}

fn db(squares: f64) -> f64 {
    -10.0 * squares.max(1e-12).log10()
}

fn run(setup: &Setup, scene: &Scene) {
    const LEARN: f64 = 8.0;
    let world = World::new(scene.follow, scene.walks);
    let frames = frames(setup, scene, &world, LEARN);
    let mut line = Timeline::new(setup.shown, 1.0, scene.follow);
    let mut late = Turn::new(Late::Turn { share: setup.share }, WORLD_STEP);
    let stick = |t: f64| {
        if t < LEARN {
            (t * 1.3).sin() as f32 * 0.9
        } else {
            (scene.stick)(t - LEARN)
        }
    };
    let mut ways: [Measure; 4] = Default::default();
    let (mut handed, mut came) = (0, 0);
    let (mut now, mut next_shown) = (0.0f64, 0.6f64);
    let mut believed_at = None;
    let mut saved = false;
    let mut drawn = 0u32;
    while now < LEARN + setup.seconds {
        now += 1.0 / 240.0;
        late.stick(now, [stick(now), 0.0]);
        while handed < frames.len() && frames[handed].at <= now {
            let number = line.handed_over(frames[handed].at, Some(frames[handed].view), true);
            late.frame(frames[handed].at, number, Some(frames[handed].view));
            handed += 1;
        }
        while came < frames.len() && frames[came].at + setup.lead <= now {
            line.arrived(frames[came].at + setup.lead, came as u64);
            came += 1;
        }
        if believed_at.is_none() && late.believed() {
            believed_at = Some(now);
        }
        if now < next_shown {
            continue;
        }
        next_shown += 1.0 / setup.shown;
        let Some(shown) = line.show(now) else {
            continue;
        };
        let lead = late.lead(now, shown.number, shown.ahead);
        if now < LEARN {
            if now + 1.0 / setup.shown >= LEARN {
                // The scene's own numbers begin here.
                late.said();
            }
            continue;
        }
        // The moment shown: its camera and the time of its world, as `Timeline::show` has them.
        let n = shown.number as usize;
        let picture = frames[n];
        let (view, time, heading) = if shown.ahead < -1e-3 && n > 0 {
            let (a, part) = (frames[n - 1], f64::from(1.0 + shown.ahead));
            let time = a.world + (picture.world - a.world) * part;
            (
                a.view.toward(&picture.view, part as f32),
                time,
                a.heading + (picture.heading - a.heading) * part,
            )
        } else if shown.ahead > 1e-3 && n + 1 < frames.len() {
            let (b, part) = (frames[n + 1], f64::from(shown.ahead));
            let time = picture.world + (b.world - picture.world) * part;
            (
                picture.view.toward(&b.view, part as f32),
                time,
                picture.heading + (b.heading - picture.heading) * part,
            )
        } else {
            (picture.view, picture.world, picture.heading)
        };
        let wished_heading = ideal(&frames, now);
        let by = lead.map_or([0.0; 2], |l| l.by);
        ways[0].track.push((
            now - LEARN,
            heading - frames[0].heading,
            wished_heading - frames[0].heading,
        ));
        for way in &mut ways[1..] {
            let shown = heading + f64::from(by[0]) - frames[0].heading;
            way.track
                .push((now - LEARN, shown, wished_heading - frames[0].heading));
        }
        // The pictures themselves only every few: they take the time.
        drawn += 1;
        if !drawn.is_multiple_of(setup.every) {
            continue;
        }
        let today = world.draw(&view, time);
        let pitch = angles(&view)[1];
        let wished = world.draw(&world.camera(time, wished_heading as f32, pitch), time);
        // What the title would draw for the heading the turned picture shows.
        let turned_view = world.camera(time, (heading + f64::from(by[0])) as f32, pitch);
        let as_turned = world.draw(&turned_view, time);
        let (rigid, beyond, read) = match &lead {
            Some(l) => today.turned(&l.rows),
            None => (today.clone(), 0.0, 1.0),
        };
        let (round, beyond_round, read_round) = match &lead {
            Some(_) => today.turned_round(&view, &turned_view),
            None => (today.clone(), 0.0, 1.0),
        };
        // Round the player with what the GPU has: the distances of the title's own picture, spread.
        let (soft, beyond_soft, read_soft) = match &lead {
            Some(_) => {
                let near = world
                    .draw(&picture.view, picture.world)
                    .spread(setup.spread);
                today.turned_soft(&turn::rows_round(&view, by, scene.follow), &near)
            }
            None => (today.clone(), 0.0, 1.0),
        };
        ways[3].add(&soft, &wished, &as_turned, beyond_soft, read_soft);
        ways[0].add(&today, &wished, &today, 0.0, 1.0);
        ways[1].add(&rigid, &wished, &as_turned, beyond, read);
        ways[2].add(&round, &wished, &as_turned, beyond_round, read_round);
        if let Some(folder) = setup
            .pictures
            .as_ref()
            .filter(|_| !saved && by[0].abs() > 0.06)
        {
            save(
                folder,
                scene.name,
                &[&today, &rigid, &round, &soft, &as_turned, &wished],
            );
            saved = true;
        }
    }
    let said = late.said();
    let shifted: Vec<Frame> = frames
        .iter()
        .map(|f| Frame {
            read: f.read - LEARN,
            heading: f.heading - frames[0].heading,
            ..*f
        })
        .collect();
    println!(
        "{:<11} rule believed after {:.1} s of looking around; in the scene: explained {:.2}, miss {:.2} deg a frame, title ahead of its pictures by up to {:.1} deg",
        scene.name,
        believed_at.unwrap_or(f64::NAN),
        said.explains,
        said.off_deg,
        said.ahead_deg
    );
    let names = ["today", "turn", "round, exact", "round, soft"];
    for (name, way) in names.iter().zip(&ways) {
        let n = f64::from(way.pictures.max(1));
        let (off, delay) = way.behind(&shifted);
        let answers = way
            .answers(scene)
            .map_or("     -".into(), |ms| format!("{ms:6.0}"));
        println!(
            "  {:<12} answers {} ms | off {:5.2} deg, as delay {:4.0} ms | wished {:5.2} dB {:5.1} % wrong | as turned {:5.2} dB {:5.1} % | beyond mean {:4.1} % most {:4.1} % | reads {:.2}",
            name,
            answers,
            off,
            delay,
            db(way.squares[0] / n),
            100.0 * way.wrong[0] / n,
            db(way.squares[1] / n),
            100.0 * way.wrong[1] / n,
            100.0 * way.beyond.0 / n as f32,
            100.0 * way.beyond.1,
            way.read / n as f32,
        );
    }
}

/// Frame times as uneven as the phone's: 215 ms in the middle, a quarter more or less, and a long
/// one now and then.
fn phone_times() -> Vec<f64> {
    (0..400)
        .map(|i| {
            let r = hash(i, 91);
            let long = if hash(i, 17) > 0.96 { 0.25 } else { 0.0 };
            0.215 * f64::from(0.75 + 0.5 * r) + long
        })
        .collect()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let value = |key: &str| {
        args.iter()
            .find_map(|a| a.strip_prefix(key)?.strip_prefix('=').map(str::to_owned))
    };
    let number = |key: &str, or: f64| value(key).and_then(|v| v.parse().ok()).unwrap_or(or);
    let times = match value("times") {
        Some(file) => std::fs::read_to_string(file)
            .expect("the file of frame times")
            .lines()
            .filter_map(|l| l.trim().parse::<f64>().ok())
            .map(|ms| ms / 1.0e3)
            .collect(),
        None => phone_times(),
    };
    let setup = Setup {
        times,
        lead: number("lead", 0.32),
        full: number("full", 2.2),
        share: number("share", f64::from(turn::SHARE)) as f32,
        shown: number("shown", 30.0),
        seconds: number("seconds", 14.0),
        pictures: value("pictures"),
        every: number("every", 3.0).max(1.0) as u32,
        spread: number("spread", 6.0) as usize,
    };
    let mean = setup.times.iter().sum::<f64>() / setup.times.len() as f64;
    println!(
        "title: a frame every {:.0} ms ({:.1} real a second), its picture {:.0} ms after it is handed over, {:.0} shown a second, turn up to {:.0} % of the picture",
        mean * 1e3,
        1.0 / mean,
        setup.lead * 1e3,
        setup.shown,
        setup.share * 100.0
    );
    println!(
        "columns: 'wished' = against the picture the title would draw for the stick as it stands now; 'as turned' = against the one it would draw for the heading shown (the faults of turning alone)"
    );
    let only = value("scene");
    for scene in SCENES
        .iter()
        .filter(|s| only.as_deref().is_none_or(|o| o == s.name))
    {
        run(&setup, scene);
    }
}
