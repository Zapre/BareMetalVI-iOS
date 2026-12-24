//! `src/smooth/shader.rs` against the mathematics it repeats (`baremetal_backend::smooth::warp`), cell by
//! cell and pixel by pixel, where there is no Metal: the shader is compiled as C++ against the few
//! names of Metal's library it uses (`metal_shim/`). The compiler is the one `CXX` names, or the
//! first of `c++`, `clang++` and `g++` that runs; without one the tests say so and pass.

use baremetal_backend::smooth::rules::Rules;
use baremetal_backend::smooth::view::View;
use baremetal_backend::smooth::warp::{
    Field, Flow, Image, Older, Pair, Planes, Shots, TILE, Warp, Ways, shown,
};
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

/// One picture of the title's: what the flow pass takes.
struct Layer {
    frame: Frame,
    before: Warp,
    /// One over the distance of a depth of 0, and what a depth of 1 adds.
    depth: [f32; 2],
}

/// The first picture, the older and the newer, what carries the newer and the older to the moment
/// shown, and which of the rules for fast turns apply.
struct Case {
    layers: [Layer; 3],
    warp: Warp,
    on: Warp,
    rules: Rules,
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
        let paint = hit(now, middle(at, PICTURE), t).map_or([0.4, 0.6, 0.9], |(k, p, which)| {
            // Fainter far away, where a pixel holds more than one stripe.
            let faint = (6.0 / k).powi(2).min(1.0);
            let stripe = |v: f32| 0.5 + 0.5 * faint * (v * 3.0 + which as f32).sin();
            [stripe(p[0]), stripe(p[2] + p[1]), 0.2 * which as f32]
        });
        f.picture.push([paint[0], paint[1], paint[2], 1.0]);
    }
    f
}

/// Three frames of a camera, and the last `ahead` of its moment.
fn shot(moves: V3, turn: f32, ahead: f32, straight: bool) -> Case {
    let view = |n: f32| camera([moves[0] * n, moves[1] * n, 1.8 + moves[2] * n], turn * n);
    let layers = [1.0, 2.0, 3.0].map(|n: f32| {
        let (now, was) = (view(n), view(n - 1.0));
        let far = now.inverse_distance(0.0);
        Layer {
            frame: frame(&now, &was, n),
            before: if straight {
                Warp::straight(-1.0)
            } else {
                Warp::new(&now, &was, -1.0, 4.0)
            },
            depth: [far, now.inverse_distance(1.0) - far],
        }
    });
    let carried = |from: f32, ahead: f32| match straight {
        true => Warp::straight(ahead),
        false => Warp::new(&view(from), &view(from + ahead), ahead, 4.0),
    };
    Case {
        layers,
        warp: carried(3.0, ahead),
        on: carried(2.0, 1.0 + ahead),
        rules: Rules::ALL,
    }
}

/// What one side made of a case.
struct Made {
    /// Of the first picture, of the older held against it, and of the newer held against that.
    flows: [Vec<[f32; 4]>; 3],
    marks: Vec<u32>,
    /// Of the tiles, and how many texels speak against the camera.
    loose: Vec<u32>,
    closed: Vec<u32>,
    ways: Vec<[f32; 4]>,
    /// Trust, and which picture shows it.
    known: Vec<[f32; 4]>,
    /// The picture made, the one made if the two are of one shot whatever the count says, and the
    /// first with the interface over it.
    pictures: [Vec<[f32; 4]>; 3],
}

fn image(l: &Layer) -> Image<'_> {
    Image {
        size: PICTURE,
        texels: &l.frame.picture,
    }
}

fn flows(l: &Layer, pair: Option<&Pair>, rules: Rules) -> Vec<Flow> {
    let texels: Vec<_> = (l.frame.depth.iter().zip(&l.frame.motion))
        .map(|(&d, m)| {
            let motion = (m[0] > -9999.0).then(|| std::array::from_fn(|i| m[i] / SIZE[i] as f32));
            (l.depth[0] + d * l.depth[1], motion)
        })
        .collect();
    let planes = Planes {
        size: SIZE,
        texels: &texels,
        rules,
    };
    cells(SIZE)
        .map(|at| planes.tested(&l.before, at, pair))
        .collect()
}

/// What the mathematics makes of a case, and what it takes its last two pictures for.
fn expected(c: &Case, two: bool, over: &[[f32; 4]]) -> (Made, Shots) {
    let [first, was, now] = c.layers.each_ref().map(image);
    let start = flows(&c.layers[0], None, c.rules);
    let against = |l: usize, now, was, its| {
        let pair = Pair {
            now,
            was,
            flows: its,
        };
        flows(&c.layers[l], Some(&pair), c.rules)
    };
    let old = against(1, was, first, &start);
    let new = against(2, now, was, &old);
    let field = Field {
        size: SIZE,
        flows: &new,
        rules: c.rules,
    };
    let older = Older {
        before: &c.layers[2].before,
        warp: &c.on,
        flows: &old,
    };
    let shots = field.shots(older.before);
    let mut marks = field.land_all(&c.warp, shots);
    let closed = field.close_all(&marks);
    let mut loose = field.loose(&c.warp, &older, shots);
    let ways: Vec<_> = cells(SIZE)
        .map(|at| field.settle(&c.warp, &older, [&closed, &loose], at, shots))
        .collect();
    // The word after the grid: of the texels asked, those that were not outside in the older
    // picture, and in its upper half those of them whose movement is explained.
    let [_, inside, explained, against] = field.asked(older.before);
    marks.push(inside + (explained << 16));
    loose.push(against);
    let flat = |w: &baremetal_backend::smooth::warp::Way| {
        let [to, back] = w.to;
        [to[0], to[1], back[0], back[1]]
    };
    let one = |yes: bool, of: f32| if yes { of } else { 0.0 };
    let known = |w: &baremetal_backend::smooth::warp::Way| {
        let seen = one(w.seen[0], 1.0) + one(w.seen[1], 2.0) + one(w.bar, 4.0);
        [w.trust, seen, 0.0, 0.0]
    };
    let (flat, known) = (
        ways.iter().map(flat).collect(),
        ways.iter().map(known).collect(),
    );
    let ways = Ways { size: SIZE, ways };
    let cut = shots == Shots::Two;
    println!(
        "  taken for: {shots:?} ({explained} of {inside} explained, {against} against the camera)"
    );
    let (over, was) = (
        Image {
            size: PICTURE,
            texels: over,
        },
        two.then_some(&was),
    );
    let [made, one_shot] = [cut, false].map(|cut| -> Vec<[f32; 4]> {
        cells(PICTURE)
            .map(|at| shown(&now, was, &ways, cut, c.warp.ahead, middle(at, PICTURE)))
            .map(|[r, g, b]| [r, g, b, 1.0])
            .collect()
    });
    let covered = cells(PICTURE).zip(&made).map(|(at, c)| {
        let o = over.texels[(at[1] * PICTURE[0] + at[0]) as usize];
        let part = |i: usize| c[i] + (o[i] - c[i]) * o[3];
        [part(0), part(1), part(2), 1.0]
    });
    let made = Made {
        flows: [&start, &old, &new].map(|f| f.iter().map(Flow::texel).collect()),
        marks,
        loose,
        closed,
        ways: flat,
        known,
        pictures: [made.clone(), one_shot, covered.collect()],
    };
    (made, shots)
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

/// The case through the shader. `two`: the older picture helps.
fn ran(
    program: &Path,
    name: &str,
    c: &Case,
    over: &[[f32; 4]],
    depth_format: bool,
    two: bool,
) -> Made {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let [into, out] = ["in", "out"].map(|end| folder.join(format!("smooth_{name}.{end}")));
    let mut words: Vec<u32> = [SIZE, PICTURE]
        .as_flattened()
        .iter()
        .map(|&n| n as u32)
        .collect();
    words.extend([u32::from(depth_format), u32::from(two), c.rules.sum()]);
    let mut put = |v: &[f32]| words.extend(v.iter().map(|f| f.to_bits()));
    for (i, l) in c.layers.iter().enumerate() {
        put(&l.before.words());
        // Each but the first is held against the one before.
        let rules = c.rules.sum() as f32;
        put(&[l.depth[0], l.depth[1], i.min(1) as f32, rules]);
        l.frame
            .motion
            .iter()
            .for_each(|m| put(&[m[0], m[1], 0.0, 1.0]));
        l.frame.depth.iter().for_each(|&d| put(&[d, 0.0, 0.0, 1.0]));
        put(l.frame.picture.as_flattened());
    }
    put(&c.warp.words());
    put(&c.on.words());
    let [part, helps] = if two {
        [1.0 + c.warp.ahead, 1.0]
    } else {
        [1.0, 0.0]
    };
    put(&[SIZE[0] as f32, SIZE[1] as f32, part, helps]);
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
    let whole = |words: &mut dyn Iterator<Item = u32>, n: usize| -> Vec<u32> {
        let taken: Vec<u32> = words.take(n).collect();
        assert_eq!(taken.len(), n);
        taken
    };
    let floats = |words: &mut dyn Iterator<Item = u32>, size: [i32; 2]| -> Vec<[f32; 4]> {
        whole(words, (size[0] * size[1]) as usize * 4)
            .chunks_exact(4)
            .map(|c| std::array::from_fn(|i| f32::from_bits(c[i])))
            .collect()
    };
    let n = (SIZE[0] * SIZE[1]) as usize;
    let tiles = SIZE.map(|n| (n as usize).div_ceil(TILE as usize));
    // And the count of those that speak against the camera.
    let tiles = tiles[0] * tiles[1] + 1;
    let made = Made {
        flows: [(); 3].map(|()| floats(&mut words, SIZE)),
        marks: whole(&mut words, n + 1),
        loose: whole(&mut words, tiles),
        closed: whole(&mut words, n),
        ways: floats(&mut words, SIZE),
        known: floats(&mut words, SIZE),
        pictures: [(); 3].map(|()| floats(&mut words, PICTURE)),
    };
    assert!(words.next().is_none());
    let _ = (std::fs::remove_file(into), std::fs::remove_file(out));
    made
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

/// Runs both sides on `case` and compares every step. A number at the edge of a cell or of a rank
/// may fall to either side of it, so a texel in a thousand may differ. Returns how many cells are in
/// or beside a film's black bar, if there was something to compare with.
fn compare(name: &str, case: &Case, depth_format: bool, two: bool) -> Option<usize> {
    compared(name, case, depth_format, two).map(|c| c.0)
}

/// [`compare`], and what the mathematics takes the last two pictures for.
fn compared(name: &str, case: &Case, depth_format: bool, two: bool) -> Option<(usize, Shots)> {
    let Some(program) = program() else {
        eprintln!("no C++ compiler: the shader was not compared (set CXX)");
        return None;
    };
    let over = overlay();
    let got = ran(program, name, case, &over, depth_format, two);
    let (want, shots) = expected(case, two, &over);
    let off = [
        ("first flows", apart(&got.flows[0], &want.flows[0], 1.0e-5)),
        ("old flows", apart(&got.flows[1], &want.flows[1], 1.0e-4)),
        ("flows", apart(&got.flows[2], &want.flows[2], 1.0e-4)),
        ("marks", differ(&got.marks, &want.marks)),
        ("loose", differ(&got.loose, &want.loose)),
        ("closed", differ(&got.closed, &want.closed)),
        ("ways", apart(&got.ways, &want.ways, 1.0e-4)),
        ("known", apart(&got.known, &want.known, 2.0e-3)),
        ("made", apart(&got.pictures[0], &want.pictures[0], 2.0e-3)),
        (
            "one shot",
            apart(&got.pictures[1], &want.pictures[1], 2.0e-3),
        ),
        ("shown", apart(&got.pictures[2], &want.pictures[2], 2.0e-3)),
    ];
    println!("{name}: shares that differ: {off:?}");
    assert!(off.iter().all(|o| o.1 <= 1.0e-3), "{name}: {off:?}");
    let count = |of: &dyn Fn(&[f32; 4]) -> bool| want.known.iter().filter(|k| of(k)).count();
    let n = want.known.len();
    let (landed, trusted) = (count(&|k| k[1] % 2.0 == 1.0), count(&|k| k[0] > 0.5));
    let bars = count(&|k| k[1] >= 4.0);
    println!("  of {n}: landed {landed}, trusted {trusted}, in a film's bars {bars}");
    assert!(
        landed * 20 > n,
        "{name}: only {landed} cells show something"
    );
    Some((bars, shots))
}

#[test]
fn the_shader_does_what_the_mathematics_says() {
    let (still, walk, slide) = ([0.0; 3], [0.1, 0.4, 0.0], [0.5, 0.0, 0.02]);
    for (name, moves, turn, ahead) in [
        ("still", still, 0.0, -0.5),
        ("turn_on", still, 0.05, 0.5),
        ("turn_back", still, 0.05, -0.5),
        ("walk_on", walk, 0.02, 0.5),
        ("walk_back", walk, 0.02, -0.25),
        ("slide_far", slide, -0.05, 1.0),
        ("slide_back", slide, -0.05, -0.6),
    ] {
        compare(name, &shot(moves, turn, ahead, false), false, ahead < 0.0);
    }
}

#[test]
fn the_shader_goes_without_a_camera_from_a_depth_format_and_without_the_older_picture() {
    let moves = [0.1, 0.4, 0.0];
    compare("straight", &shot(moves, 0.05, -0.5, true), false, true);
    compare("depth_format", &shot(moves, 0.05, -0.5, false), true, true);
    compare("alone", &shot(moves, 0.05, -0.5, false), false, false);
}

/// A film's bars, lying or upright, and a black thing between them; and the same thing alone, before
/// a sky as black as it is.
#[test]
fn the_shader_agrees_on_what_is_black() {
    for (name, ahead, bars) in [
        ("bars_back", -0.5, Some(1)),
        ("bars_on", 0.5, Some(1)),
        ("bars_upright", -0.4, Some(0)),
        ("black_sky", -0.5, None),
    ] {
        let mut case = shot([0.5, 0.2, 0.0], 0.05, ahead, false);
        for l in &mut case.layers {
            for (at, c) in cells(PICTURE).zip(&mut l.frame.picture) {
                let bar = bars.map_or(at[1] < PICTURE[1] / 9, |axis: usize| {
                    at[axis].min(PICTURE[axis] - 1 - at[axis]) < PICTURE[axis] / 9
                });
                let thing = (at[0] - PICTURE[0] / 2).abs() < PICTURE[0] / 8;
                if bar || thing && at[1] < PICTURE[1] / 2 {
                    *c = [0.01, 0.0, 0.02, 1.0];
                }
            }
        }
        if let Some(found) = compare(name, &case, false, ahead < 0.0) {
            // Two bars, and the texels beside them.
            let n = SIZE[0] * SIZE[1];
            let most = bars.map_or(0..1, |_| n * 2 / 9..n * 3 / 10);
            assert!(most.contains(&(found as i32)), "{name}: {found} of {n}");
        }
    }
}

/// Planes no title draws: every texel its own distance and movement, so that marks fall everywhere,
/// far outside too, and cracks and ties are the rule. The pictures are nearly even, so that some
/// movements explain them and some do not; or not at all, as two shots.
#[test]
fn the_shader_agrees_on_noise() {
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 40) as f32 / (1u64 << 24) as f32
    };
    for (i, (spread, ahead, colours)) in [
        (2.0, -0.5, 0.3),
        (12.0, -0.7, 0.2),
        (90.0, -0.2, 0.1),
        (12.0, 1.0, 0.1),
        (12.0, -0.7, 1.0),
        (12.0, -0.2, 1.0),
    ]
    .into_iter()
    .enumerate()
    {
        let mut case = shot([0.1, 0.3, 0.0], 0.03, ahead, false);
        for l in &mut case.layers {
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
            for c in &mut l.frame.picture {
                *c = [next(), next(), next(), 1.0].map(|v| 0.5 + (v - 0.5) * colours);
            }
        }
        for rules in [Rules::ALL, Rules::OLD] {
            case.rules = rules;
            compare(
                &format!("noise_{i}_{}", rules.sum()),
                &case,
                false,
                ahead < 0.0,
            );
        }
    }
}

/// A picture of `case` whose floor looks different in every picture, as water does: no movement
/// explains it, though it stands in the world.
fn with_water(mut case: Case) -> Case {
    for (n, l) in case.layers.iter_mut().enumerate() {
        for (at, c) in cells(PICTURE).zip(&mut l.frame.picture) {
            // The floor is what has no blue.
            if c[2] == 0.0 && at[1] > PICTURE[1] / 2 {
                let wave = ((at[0] * 7 + at[1] * 13) as f32 * 0.37 + n as f32 * 2.1).sin();
                *c = [0.5 + 0.4 * wave, c[1], 0.0, 1.0];
            }
        }
    }
    case
}

/// Turns as fast as a stick turns the camera at three pictures a second, with every sum of the
/// rules for them: a turn alone, a turn over water, and a turn into another picture altogether.
/// The two sides agree on what the pictures are taken for and on every step after it, and each of
/// the three answers comes up.
#[test]
fn the_shader_agrees_in_fast_turns() {
    let still = [0.0; 3];
    let round = [0.9, 0.3, 0.0];
    let (mut taken, mut wrong) = (vec![], vec![]);
    for sum in [15, 0, 1, 2, 3, 13] {
        for (name, moves, turn, ahead) in [
            ("fast_back", still, 0.3, -0.75),
            ("fast_half", still, -0.3, -0.45),
            ("fast_on", still, 0.25, 0.5),
            ("fast_round", round, 0.2, -0.3),
        ] {
            for water in [false, true] {
                let mut case = shot(moves, turn, ahead, false);
                if water {
                    case = with_water(case);
                }
                case.rules = Rules::of(sum);
                let name = format!("{name}_{sum}_{}", u8::from(water));
                let two = ahead < 0.0;
                if let Some((_, shots)) = compared(&name, &case, false, two) {
                    taken.push((sum, shots));
                }
                if two && water && sum == 15 {
                    // The same without the older picture's help, as after a picture left out.
                    compare(&format!("{name}_alone"), &case, false, false);
                }
            }
        }
        // Another picture altogether after a turn, of which the title's planes say nothing new.
        let mut case = shot(still, 0.3, -0.5, false);
        for (at, c) in cells(PICTURE).zip(&mut case.layers[2].frame.picture) {
            *c = match (at[0] / 8 + at[1] / 8) % 2 {
                0 => [1.0, 0.0, 1.0, 1.0],
                _ => [0.0, 1.0, 0.6, 1.0],
            };
        }
        case.rules = Rules::of(sum);
        if let Some((_, shots)) = compared(&format!("fast_cut_{sum}"), &case, false, true) {
            taken.push((sum, shots));
        }
        // The cameras say that the view hardly moved, and the title's vectors that all of it did.
        let mut case = with_water(shot(still, 0.02, -0.5, false));
        for l in &mut case.layers {
            l.frame.motion.fill([20.0, 4.0]);
        }
        case.rules = Rules::of(sum);
        if let Some((_, shots)) = compared(&format!("fast_wrong_{sum}"), &case, false, true) {
            assert_ne!(shots, Shots::Unlike, "carried by a camera that is wrong");
            wrong.push((sum, shots));
        }
    }
    if program().is_some() {
        for shots in [Shots::One, Shots::Unlike, Shots::Two] {
            assert!(taken.contains(&(15, shots)), "never {shots:?}: {taken:?}");
        }
        assert!(wrong.contains(&(15, Shots::Two)), "{wrong:?}");
        // Without the rule for them unlike pictures are two shots.
        assert!(taken.iter().all(|t| t.0 & 2 != 0 || t.1 != Shots::Unlike));
    }
}
