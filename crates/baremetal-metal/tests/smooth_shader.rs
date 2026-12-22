//! `src/smooth/shader.rs` against the mathematics it repeats (`baremetal_backend::smooth::warp`), cell by
//! cell and pixel by pixel, where there is no Metal: the shader is compiled as C++ against the few
//! names of Metal's library it uses (`metal_shim/`). The compiler is the one `CXX` names, or the
//! first of `c++`, `clang++` and `g++` that runs; without one the tests say so and pass.

use baremetal_backend::smooth::view::View;
use baremetal_backend::smooth::warp::{Field, Flow, Planes, Warp, Way, Ways};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

#[path = "../src/smooth/shader.rs"]
mod shader;

type V3 = [f32; 3];

/// The planes and the picture, in texels.
const SIZE: [i32; 2] = [96, 54];
const PICTURE: [i32; 2] = [192, 108];

fn works(name: &Path) -> bool {
    Command::new(name)
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// The shader as a program of this machine's.
fn program() -> Option<&'static Path> {
    static MADE: OnceLock<Option<PathBuf>> = OnceLock::new();
    MADE.get_or_init(|| {
        let named = std::env::var_os("CXX").map(PathBuf::from);
        let known = ["c++", "clang++", "g++"].map(PathBuf::from);
        let compiler = named.into_iter().chain(known).find(|c| works(c))?;
        let shim = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/metal_shim");
        let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("smooth_shader");
        std::fs::create_dir_all(&folder).expect("a folder for the program");
        let write = |name: &str, text: &str| {
            std::fs::write(folder.join(name), text).expect("the shader's files");
        };
        write("smooth.metal", shader::SOURCE);
        write("metal_stdlib", "#include \"metal_stdlib.h\"\n");
        let made = folder.join(format!("run{}", std::env::consts::EXE_SUFFIX));
        let mut c = Command::new(&compiler);
        if compiler.file_stem().is_some_and(|s| s == "clang") {
            c.arg("--driver-mode=g++");
        }
        let done = c
            .args([
                "-std=c++17",
                "-O1",
                "-Wno-unknown-attributes",
                "-Wno-ignored-attributes",
                "-Wno-attributes",
            ])
            .arg("-I")
            .arg(&folder)
            .arg("-I")
            .arg(&shim)
            .arg(shim.join("run.cpp"))
            .arg("-o")
            .arg(&made)
            .output()
            .expect("the compiler ran a moment ago");
        let said = String::from_utf8_lossy(&done.stderr);
        assert!(done.status.success(), "{}: {said}", compiler.display());
        Some(made)
    })
    .as_deref()
}

/// What the title's planes and picture hold of one frame.
struct Frame {
    /// Render pixels, from now to the frame before; -10000 where nothing was written.
    motion: Vec<[f32; 2]>,
    depth: Vec<f32>,
    picture: Vec<[f32; 4]>,
}

/// One picture to carry: what the flow pass and the others take.
struct Layer {
    frame: Frame,
    before: Warp,
    /// One over the distance of a depth of 0, and what a depth of 1 adds.
    depth: [f32; 2],
    warp: Warp,
}

fn camera(eye: V3, yaw: f32) -> View {
    let (s, c) = yaw.sin_cos();
    View {
        right: [c, -s, 0.0],
        up: [0.0, 0.0, 1.0],
        back: [-s, -c, 0.0],
        eye,
        tan_y: 0.45,
        aspect: 16.0 / 9.0,
        near: 0.1,
        far: 4000.0,
    }
}

/// Upright cards facing the camera: `y`, from and to in x and z, and how far each moves in x a frame.
const CARDS: [(f32, [f32; 2], [f32; 2], f32); 4] = [
    (60.0, [-40.0, -5.0], [0.0, 25.0], 0.0),
    (25.0, [4.0, 9.0], [0.0, 6.0], 0.0),
    (12.0, [-3.0, -2.6], [0.0, 9.0], 0.0),
    (7.0, [0.4, 1.5], [0.0, 1.8], 0.35),
];

fn hit(v: &View, uv: [f32; 2], t: f32) -> Option<(f32, V3, usize)> {
    let ahead = v.point(uv, 1.0);
    let dir: V3 = std::array::from_fn(|i| ahead[i] - v.eye[i]);
    let mut best: Option<(f32, V3, usize)> = None;
    let mut meet = |k: f32, which: usize, holds: &dyn Fn(V3) -> bool| {
        let p: V3 = std::array::from_fn(|i| v.eye[i] + dir[i] * k);
        if k > v.near && holds(p) && best.is_none_or(|b| k < b.0) {
            best = Some((k, p, which));
        }
    };
    meet(-v.eye[2] / dir[2], 0, &|_| true);
    for (i, (y, x, z, moves)) in CARDS.into_iter().enumerate() {
        let shift = moves * t;
        meet((y - v.eye[1]) / dir[1], i + 1, &|p| {
            (x[0] + shift..x[1] + shift).contains(&p[0]) && (z[0]..z[1]).contains(&p[2])
        });
    }
    best
}

fn middle(at: [i32; 2], size: [i32; 2]) -> [f32; 2] {
    std::array::from_fn(|i| (at[i] as f32 + 0.5) / size[i] as f32)
}

fn cells(size: [i32; 2]) -> impl Iterator<Item = [i32; 2]> {
    (0..size[1]).flat_map(move |y| (0..size[0]).map(move |x| [x, y]))
}

/// The frame at the time `t`, seen from `now` after one seen from `was`.
fn frame(now: &View, was: &View, t: f32) -> Frame {
    let mut f = Frame {
        motion: vec![],
        depth: vec![],
        picture: vec![],
    };
    let far = now.inverse_distance(0.0);
    for at in cells(SIZE) {
        let uv = middle(at, SIZE);
        let Some((distance, p, which)) = hit(now, uv, t) else {
            f.motion.push([-10000.0; 2]);
            f.depth.push(0.0);
            continue;
        };
        let moves = if which > 0 { CARDS[which - 1].3 } else { 0.0 };
        let (there, _) = was.project([p[0] - moves, p[1], p[2]]);
        f.motion
            .push(std::array::from_fn(|i| (there[i] - uv[i]) * SIZE[i] as f32));
        f.depth
            .push((1.0 / distance - far) / (now.inverse_distance(1.0) - far));
    }
    for at in cells(PICTURE) {
        let paint = hit(now, middle(at, PICTURE), t).map_or([0.4, 0.6, 0.9], |(_, p, which)| {
            let stripe = |v: f32| 0.5 + 0.5 * (v * 3.0 + which as f32).sin();
            [stripe(p[0]), stripe(p[2] + p[1]), 0.2 * which as f32]
        });
        f.picture.push([paint[0], paint[1], paint[2], 1.0]);
    }
    f
}

/// Four frames of a camera and what carries the third (and the second) `ahead` of the third.
fn shot(moves: V3, turn: f32, ahead: f32, straight: bool) -> [Layer; 2] {
    let view = |n: f32| camera([moves[0] * n, moves[1] * n, 1.8 + moves[2] * n], turn * n);
    let to = view(2.0 + ahead);
    [2.0, 1.0].map(|n: f32| {
        let (now, was) = (view(n), view(n - 1.0));
        let far = now.inverse_distance(0.0);
        let on = 2.0 + ahead - n;
        Layer {
            frame: frame(&now, &was, n),
            before: if straight {
                Warp::straight(-1.0)
            } else {
                Warp::new(&now, &was, -1.0, 4.0)
            },
            depth: [far, now.inverse_distance(1.0) - far],
            warp: if straight {
                Warp::straight(on)
            } else {
                Warp::new(&now, &to, on, 4.0)
            },
        }
    })
}

fn sample(texels: &[[f32; 4]], size: [i32; 2], uv: [f32; 2]) -> [f32; 4] {
    let (x, y) = (uv[0] * size[0] as f32 - 0.5, uv[1] * size[1] as f32 - 0.5);
    let (left, top) = (x.floor(), y.floor());
    let (fx, fy) = (x - left, y - top);
    let at = |x: i32, y: i32| {
        texels[(y.clamp(0, size[1] - 1) * size[0] + x.clamp(0, size[0] - 1)) as usize]
    };
    let (l, t) = (left as i32, top as i32);
    let [a, b, c, d] = [at(l, t), at(l + 1, t), at(l, t + 1), at(l + 1, t + 1)];
    std::array::from_fn(|i| {
        (a[i] * (1.0 - fx) + b[i] * fx) * (1.0 - fy) + (c[i] * (1.0 - fx) + d[i] * fx) * fy
    })
}

/// What one side made of one layer.
struct Made {
    flows: Vec<[f32; 4]>,
    marks: Vec<u32>,
    closed: Vec<u32>,
    ways: Vec<[f32; 4]>,
}

fn expected(l: &Layer) -> (Made, Ways) {
    let texels: Vec<_> = (l.frame.depth.iter().zip(&l.frame.motion))
        .map(|(&d, m)| {
            let motion = (m[0] > -9999.0).then(|| std::array::from_fn(|i| m[i] / SIZE[i] as f32));
            (l.depth[0] + d * l.depth[1], motion)
        })
        .collect();
    let planes = Planes {
        size: SIZE,
        texels: &texels,
    };
    let flows: Vec<Flow> = cells(SIZE).map(|at| planes.flow(&l.before, at)).collect();
    let field = Field {
        size: SIZE,
        flows: &flows,
    };
    let marks = field.land_all(&l.warp);
    let closed = field.close_all(&marks);
    let ways: Vec<Way> = cells(SIZE)
        .map(|at| field.settle(&l.warp, &closed, at))
        .collect();
    let made = Made {
        flows: flows
            .iter()
            .map(|f| [f.own[0], f.own[1], f.near, f.along])
            .collect(),
        marks,
        closed,
        ways: ways
            .iter()
            .map(|w| [w.0[0], w.0[1], f32::from(u8::from(w.1)), 0.0])
            .collect(),
    };
    (made, Ways { size: SIZE, ways })
}

/// The interface plane: a half-clear bar over an empty plane.
fn overlay() -> Vec<[f32; 4]> {
    cells(PICTURE)
        .map(|[x, y]| {
            if y > 90 {
                [1.0, 0.8, 0.1, (x % 5) as f32 * 0.25]
            } else {
                [0.0; 4]
            }
        })
        .collect()
}

fn shown(layers: &[Layer; 2], ways: &[Ways; 2], over: &[[f32; 4]], carried: bool) -> Vec<[f32; 4]> {
    cells(PICTURE)
        .map(|at| {
            let uv = middle(at, PICTURE);
            let there = |(way, landed): Way| ([uv[0] + way[0], uv[1] + way[1]], landed);
            let (mut from, mut which) = (uv, 0);
            if carried {
                let (now, was) = (there(ways[0].at(uv)), there(ways[1].at(uv)));
                (from, which) = if !now.1 && was.1 {
                    (was.0, 1)
                } else {
                    (now.0, 0)
                };
            }
            let c = sample(&layers[which].frame.picture, PICTURE, from);
            let o = sample(over, PICTURE, uv);
            std::array::from_fn(|i| {
                if i < 3 {
                    c[i] + (o[i] - c[i]) * o[3]
                } else {
                    1.0
                }
            })
        })
        .collect()
}

/// The two pictures through the shader: what it made of each, and the picture shown.
fn ran(
    program: &Path,
    name: &str,
    layers: &[Layer; 2],
    over: &[[f32; 4]],
    flags: [u32; 2],
) -> ([Made; 2], Vec<[f32; 4]>) {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let [into, out] = ["in", "out"].map(|end| folder.join(format!("smooth_{name}.{end}")));
    let mut words: Vec<u32> = [SIZE, PICTURE]
        .as_flattened()
        .iter()
        .map(|&n| n as u32)
        .collect();
    words.extend(flags);
    let mut put = |v: &[f32]| words.extend(v.iter().map(|f| f.to_bits()));
    for l in layers {
        put(&l.before.words());
        put(&[l.depth[0], l.depth[1], 0.0, 0.0]);
        put(&l.warp.words());
        l.frame
            .motion
            .iter()
            .for_each(|m| put(&[m[0], m[1], 0.0, 1.0]));
        l.frame.depth.iter().for_each(|&d| put(&[d, 0.0, 0.0, 1.0]));
        put(l.frame.picture.as_flattened());
    }
    put(over.as_flattened());
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    std::fs::File::create(&into)
        .and_then(|mut f| f.write_all(&bytes))
        .expect("room for the input");
    let done = Command::new(program)
        .arg(&into)
        .arg(&out)
        .status()
        .expect("the shader's program");
    assert!(done.success(), "{name}: {done}");
    let bytes = std::fs::read(&out).expect("its output");
    let mut words = bytes
        .chunks_exact(4)
        .map(|b| u32::from_le_bytes(b.try_into().expect("four bytes")));
    let n = (SIZE[0] * SIZE[1]) as usize;
    let whole =
        |words: &mut dyn Iterator<Item = u32>, n: usize| words.take(n).collect::<Vec<u32>>();
    let floats = |words: &mut dyn Iterator<Item = u32>, n: usize| -> Vec<[f32; 4]> {
        let flat: Vec<f32> = words.take(n * 4).map(f32::from_bits).collect();
        flat.chunks_exact(4)
            .map(|c| c.try_into().expect("four floats"))
            .collect()
    };
    let made = [(); 2].map(|()| Made {
        flows: floats(&mut words, n),
        marks: whole(&mut words, n),
        closed: whole(&mut words, n),
        ways: floats(&mut words, n),
    });
    let shown = floats(&mut words, (PICTURE[0] * PICTURE[1]) as usize);
    assert!(words.next().is_none() && shown.len() == (PICTURE[0] * PICTURE[1]) as usize);
    let _ = (std::fs::remove_file(into), std::fs::remove_file(out));
    (made, shown)
}

/// The share of texels that differ by more than `by` in any part.
fn apart(a: &[[f32; 4]], b: &[[f32; 4]], by: f32) -> f64 {
    assert_eq!(a.len(), b.len());
    // A number that is none is not near.
    let near = |(a, b): (&[f32; 4], &[f32; 4])| a.iter().zip(b).all(|(a, b)| (a - b).abs() <= by);
    a.iter().zip(b).filter(|&p| !near(p)).count() as f64 / a.len() as f64
}

fn differ(a: &[u32], b: &[u32]) -> f64 {
    a.iter().zip(b).filter(|(a, b)| a != b).count() as f64 / a.len() as f64
}

/// Runs both sides on `layers` and compares every step. A number at the edge of a cell or of a rank
/// may fall to either side of it, so a texel in a thousand may differ.
fn compare(name: &str, layers: &[Layer; 2], depth_format: bool, carried: bool) {
    let Some(program) = program() else {
        eprintln!("no C++ compiler: the shader was not compared (set CXX)");
        return;
    };
    let over = overlay();
    let flags = [u32::from(depth_format), u32::from(carried)];
    let (made, picture) = ran(program, name, layers, &over, flags);
    let wanted = layers.each_ref().map(expected);
    for (which, (got, (want, _))) in made.iter().zip(&wanted).enumerate() {
        let off = [
            apart(&got.flows, &want.flows, 1.0e-5),
            differ(&got.marks, &want.marks),
            differ(&got.closed, &want.closed),
            apart(&got.ways, &want.ways, 1.0e-4),
        ];
        println!("{name} {which}: flows, marks, closed, ways that differ: {off:?}");
        assert!(off.iter().all(|&o| o <= 1.0e-3), "{name} {which}: {off:?}");
        let landed = want.ways.iter().filter(|w| w[2] > 0.5).count();
        assert!(
            landed * 20 > want.ways.len(),
            "{name}: only {landed} cells show something"
        );
    }
    let ways = wanted.map(|(_, w)| w);
    let off = apart(&picture, &shown(layers, &ways, &over, carried), 2.0e-3);
    println!("{name}: pixels that differ: {off}");
    assert!(off <= 1.0e-3, "{name}: {off}");
}

#[test]
fn the_shader_does_what_the_mathematics_says() {
    let (still, walk, slide) = ([0.0; 3], [0.1, 0.4, 0.0], [0.5, 0.0, 0.02]);
    for (name, moves, turn, ahead) in [
        ("still", still, 0.0, 0.5),
        ("turn_on", still, 0.09, 0.5),
        ("turn_back", still, 0.09, -0.5),
        ("walk_on", walk, 0.02, 0.5),
        ("walk_back", walk, 0.02, -0.25),
        ("slide_far", slide, -0.05, 1.0),
        ("slide_back", slide, -0.05, -0.6),
    ] {
        compare(name, &shot(moves, turn, ahead, false), false, true);
    }
}

#[test]
fn the_shader_goes_without_a_camera_from_a_depth_format_and_flat() {
    let moves = [0.1, 0.4, 0.0];
    compare("straight", &shot(moves, 0.05, 0.5, true), false, true);
    compare("depth_format", &shot(moves, 0.05, -0.5, false), true, true);
    compare("flat", &shot(moves, 0.05, 0.5, false), false, false);
}

/// Planes no title draws: every texel its own distance and movement, so that marks fall everywhere,
/// far outside too, and cracks and ties are the rule.
#[test]
fn the_shader_agrees_on_noise() {
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 40) as f32 / (1u64 << 24) as f32
    };
    for (i, spread) in [2.0, 12.0, 90.0].into_iter().enumerate() {
        let mut layers = shot([0.1, 0.3, 0.0], 0.03, [0.5, -0.5, 1.0][i], false);
        for l in &mut layers {
            for (m, d) in l.frame.motion.iter_mut().zip(&mut l.frame.depth) {
                *m = if next() < 0.1 {
                    [-10000.0; 2]
                } else {
                    [(next() - 0.5) * spread, (next() - 0.5) * spread]
                };
                *d = if next() < 0.1 {
                    0.0
                } else {
                    next().powi(4) * 0.05
                };
            }
        }
        compare(&format!("noise_{i}"), &layers, false, true);
    }
}
