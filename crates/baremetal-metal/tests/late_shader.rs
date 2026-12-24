//! `src/smooth/late_shader.rs` against the mathematics it repeats (`baremetal_backend::smooth::turn`),
//! pixel by pixel, where there is no Metal: compiled as C++ against `metal_shim/`, as
//! `smooth_shader.rs` does with the other shader. Without a compiler (`CXX`, or the first of `c++`,
//! `clang++` and `g++` that runs) the tests say so and pass.

use baremetal_backend::smooth::turn::{TAPS, read_at, rows, taps};
use baremetal_backend::smooth::view::View;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

#[path = "../src/smooth/late_shader.rs"]
mod late_shader;

type Rows = [[f32; 3]; 3];
type Texels = Vec<[f32; 4]>;

const SIZE: [usize; 2] = [320, 180];

/// The shader as a program of this machine's.
fn program() -> Option<&'static Path> {
    static MADE: OnceLock<Option<PathBuf>> = OnceLock::new();
    MADE.get_or_init(|| {
        let works = |c: &PathBuf| {
            let asked = Command::new(c).arg("--version").output();
            asked.is_ok_and(|o| o.status.success())
        };
        let named = std::env::var_os("CXX").map(PathBuf::from);
        let known = ["c++", "clang++", "g++"].map(PathBuf::from);
        let compiler = named.into_iter().chain(known).find(works)?;
        let shim = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/metal_shim");
        let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("late_shader");
        std::fs::create_dir_all(&folder).expect("a folder for the program");
        for (name, text) in [
            ("late.metal", late_shader::SOURCE),
            ("metal_stdlib", "#include \"metal_stdlib.h\"\n"),
        ] {
            std::fs::write(folder.join(name), text).expect("the shader's files");
        }
        let made = folder.join(format!("run{}", std::env::consts::EXE_SUFFIX));
        let mut c = Command::new(&compiler);
        if compiler.file_stem().is_some_and(|s| s == "clang") {
            c.arg("--driver-mode=g++");
        }
        c.args(["-std=c++17", "-O1", "-Wno-unknown-attributes"]);
        c.args(["-Wno-ignored-attributes", "-Wno-attributes"]);
        for folder in [&folder, &shim] {
            c.arg("-I").arg(folder);
        }
        let done = c.arg(shim.join("run_late.cpp")).arg("-o").arg(&made);
        let done = done.output().expect("the compiler ran a moment ago");
        let said = String::from_utf8_lossy(&done.stderr);
        assert!(done.status.success(), "{}: {said}", compiler.display());
        Some(made)
    })
    .as_deref()
}

fn pixels() -> impl Iterator<Item = [f32; 2]> {
    let middle = |i: usize, n: usize| (i as f32 + 0.5) / n as f32;
    (0..SIZE[1])
        .flat_map(move |y| (0..SIZE[0]).map(move |x| [middle(x, SIZE[0]), middle(y, SIZE[1])]))
}

/// The sky as the camera `v` sees it: what is far has a colour by its direction alone.
fn sky(v: &View) -> Texels {
    let paint = |uv| {
        let p = v.point(uv, 1.0);
        let d: [f32; 3] = std::array::from_fn(|i| p[i] - v.eye[i]);
        let long = d.iter().map(|x| x * x).sum::<f32>().sqrt();
        let wave = |a: f32, b: f32| 0.5 + 0.3 * (a / long * 9.0 + b).sin();
        [wave(d[0], 0.3), wave(d[1], 1.1), wave(d[2] * 2.0, 0.0), 1.0]
    };
    pixels().map(paint).collect()
}

/// A camera by the heading (counter-clockwise from x, seen from above) and pitch it looks along.
fn looking(heading: f32, pitch: f32) -> View {
    let ((sh, ch), (sp, cp)) = (heading.sin_cos(), pitch.sin_cos());
    View {
        right: [sh, -ch, 0.0],
        up: [-ch * sp, -sh * sp, cp],
        back: [-ch * cp, -sh * cp, -sp],
        eye: [10.0, -20.0, 2.0],
        tan_y: 0.42,
        aspect: 16.0 / 9.0,
        near: 0.1,
        far: 5000.0,
    }
}

/// `picture` and `over` through the shader.
fn drawn(program: &Path, name: &str, planes: [f32; 4], rows: &Rows, of: [&Texels; 2]) -> Texels {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let [into, out] = ["in", "out"].map(|end| folder.join(format!("late_{name}.{end}")));
    let mut bytes: Vec<u8> = SIZE
        .iter()
        .flat_map(|&n| (n as u32).to_le_bytes())
        .collect();
    let given = late_shader::words(planes, rows);
    assert_eq!(size_of_val(&given), 64);
    let floats = given
        .iter()
        .chain(of[0].as_flattened())
        .chain(of[1].as_flattened());
    bytes.extend(floats.flat_map(|f| f.to_le_bytes()));
    std::fs::write(&into, bytes).expect("room for the input");
    let done = Command::new(program).arg(&into).arg(&out).status();
    assert!(done.expect("the shader's program").success(), "{name}");
    let bytes = std::fs::read(&out).expect("its output");
    let _ = (std::fs::remove_file(into), std::fs::remove_file(out));
    let texel = |b: &[[u8; 4]; 4]| b.map(f32::from_le_bytes);
    let floats = bytes.as_chunks::<4>().0.as_chunks::<4>().0;
    floats.iter().map(texel).collect()
}

/// `texels` between the four nearest, held at the edge.
fn at(texels: &Texels, uv: [f32; 2]) -> [f32; 4] {
    let p: [f32; 2] = std::array::from_fn(|i| uv[i] * SIZE[i] as f32 - 0.5);
    let texel = |x: f32, y: f32| {
        let [x, y] = [(x, 0), (y, 1)].map(|(v, i)| v.clamp(0.0, SIZE[i] as f32 - 1.0) as usize);
        texels[y * SIZE[0] + x]
    };
    let ([l, t], [fx, fy]) = (p.map(f32::floor), p.map(|v| v - v.floor()));
    let c = [
        texel(l, t),
        texel(l + 1.0, t),
        texel(l, t + 1.0),
        texel(l + 1.0, t + 1.0),
    ];
    std::array::from_fn(|i| {
        (c[0][i] * (1.0 - fx) + c[1][i] * fx) * (1.0 - fy)
            + (c[2][i] * (1.0 - fx) + c[3][i] * fx) * fy
    })
}

/// Turns by `(heading, pitch)` in degrees: small, at the limit, both ways, more than any limit
/// allows, and so far that part or all of the picture is behind the camera.
const TURNS: [[f32; 2]; 9] = [
    [0.0, 0.0],
    [1.5, -0.7],
    [-7.3, 0.0],
    [7.3, 4.6],
    [0.0, -4.6],
    [-18.0, 11.0],
    [60.0, 0.0],
    [100.0, 30.0],
    [180.0, 0.0],
];

#[test]
fn the_shader_reads_where_the_mathematics_says() {
    let Some(program) = program() else {
        return eprintln!("no C++ compiler: the shader was not compared (set CXX)");
    };
    let seen = looking(0.7, -0.15);
    let picture = sky(&seen);
    let over: Texels = pixels()
        .map(|[x, y]| [1.0, x, 0.1, if y > 0.8 { (x * 40.0).fract() } else { 0.0 }])
        .collect();
    for (i, by) in TURNS.into_iter().enumerate() {
        for interface in [0.0, 1.0] {
            let rows = rows(&seen, by.map(f32::to_radians));
            let name = format!("{i}_{interface}");
            let planes = [interface, 0.0, 0.0, 0.0];
            let got = drawn(program, &name, planes, &rows, [&picture, &over]);
            let want = pixels().map(|uv| {
                let (places, count) = taps(read_at(&rows, uv).unwrap_or(uv));
                assert!(count == 1 || count == TAPS);
                let read = places[..count].iter().map(|&p| at(&picture, p));
                let sum = read.fold([0.0; 4], |s, c| std::array::from_fn(|i| s[i] + c[i]));
                let (o, colour) = (at(&over, uv), sum.map(|s| s / count as f32));
                let part = o[3] * interface;
                std::array::from_fn(|i| {
                    if i < 3 {
                        colour[i] + (o[i] - colour[i]) * part
                    } else {
                        1.0
                    }
                })
            });
            let want: Texels = want.collect();
            assert_eq!(got.len(), want.len());
            let near = |a: &[f32; 4], b: &[f32; 4]| (0..4).all(|i| (a[i] - b[i]).abs() < 2.0e-3);
            let off = got.iter().zip(&want).filter(|(a, b)| !near(a, b)).count();
            // A point at the very edge may fall to either side of it.
            assert!(off * 1000 <= got.len(), "{by:?}: {off} pixels differ");
        }
    }
}

/// The whole way, with cameras made here: a picture turned left and up is what a camera that looks
/// farther left and up sees, wherever the title's picture shows it.
#[test]
fn a_picture_turned_is_what_the_turned_camera_sees() {
    let Some(program) = program() else {
        return eprintln!("no C++ compiler: the shader was not compared (set CXX)");
    };
    let clear = vec![[0.0; 4]; SIZE[0] * SIZE[1]];
    for (heading, pitch) in [(0.7, -0.15), (-2.9, 0.4), (3.1, 0.0)] {
        let seen = looking(heading, pitch);
        for by in [
            [5.0f32, 0.0],
            [-5.0, 0.0],
            [0.0, 3.0],
            [0.0, -3.0],
            [6.0, -4.0],
        ] {
            let turn = by.map(f32::to_radians);
            let rows = rows(&seen, turn);
            let got = drawn(
                program,
                &format!("whole_{heading}_{}_{}", by[0], by[1]),
                [0.0; 4],
                &rows,
                [&sky(&seen), &clear],
            );
            let want = sky(&looking(heading + turn[0], pitch + turn[1]));
            // Not where a reading is held at the edge.
            let inner =
                |q: [f32; 2]| (0..2).all(|i| (q[i] - 0.5).abs() < 0.5 - 1.0 / SIZE[i] as f32);
            let inside = |uv: [f32; 2]| read_at(&rows, uv).is_some_and(inner);
            let (mut most, mut count) = (0.0f32, 0);
            for ((uv, a), b) in pixels().zip(&got).zip(&want) {
                if inside(uv) {
                    most = (0..3).map(|i| (a[i] - b[i]).abs()).fold(most, f32::max);
                    count += 1;
                }
            }
            assert!(count * 10 > got.len() * 7, "{by:?}: {count} inside");
            assert!(most < 2.0e-3, "{by:?} from {heading} {pitch}: {most}");
        }
    }
}
