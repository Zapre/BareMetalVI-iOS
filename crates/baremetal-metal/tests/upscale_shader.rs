//! The kernel of `tools/own-upscale` over made-up pictures where there is no Metal: compiled as C++ against
//! `metal_shim/`, as `ambient_shader.rs` does. Without a compiler (`CXX`, or the first of `c++`, `clang++` and
//! `g++` that runs) the tests say so and pass.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

type Texels = Vec<[f32; 4]>;

const KERNEL: &str = include_str!("../../../tools/own-upscale/upscale.metal.txt");
const PLAN: &str = include_str!("../../../tools/own-upscale/plan.txt");
/// Of this frame: the texture, and the part of it that is the picture (the title's is a little larger too).
const TEXTURE: [usize; 2] = [48, 32];
const RENDER: [usize; 2] = [48, 27];
/// 3.33 times that, as 1280x720 is of 384x216.
const OUTPUT: [usize; 2] = [160, 90];

fn program() -> Option<&'static Path> {
    static MADE: OnceLock<Option<PathBuf>> = OnceLock::new();
    MADE.get_or_init(|| {
        let works = |c: &PathBuf| {
            let asked = Command::new(c).arg("--version").output();
            asked.is_ok_and(|o| o.status.success())
        };
        let named = std::env::var_os("CXX").map(PathBuf::from);
        let known = ["c++", "clang++", "g++"].map(PathBuf::from);
        let Some(compiler) = named.into_iter().chain(known).find(works) else {
            eprintln!("no C++ compiler: the kernel is not run");
            return None;
        };
        let shim = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/metal_shim");
        let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("upscale_shader");
        std::fs::create_dir_all(&folder).expect("a folder for the program");
        let files = [("upscale.metal", KERNEL), ("metal_stdlib", "#include \"ambient.h\"\n")];
        for (name, text) in files {
            std::fs::write(folder.join(name), text).expect("the kernel's files");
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
        let done = c.arg(shim.join("run_upscale.cpp")).arg("-o").arg(&made);
        let done = done.output().expect("the compiler ran a moment ago");
        let said = String::from_utf8_lossy(&done.stderr);
        assert!(done.status.success(), "{}: {said}", compiler.display());
        Some(made)
    })
    .as_deref()
}

/// What the kernel is given for one frame.
struct Frame {
    shake: [f32; 2],
    masks: bool,
    packed: bool,
    /// Of this frame and the one before; the title's pictures are the scene's light divided by it.
    exposure: [f32; 2],
    colour: Texels,
    motion: Texels,
    depth: Texels,
    before: Texels,
    four: [f32; 4],
    two: [f32; 4],
    /// How much of the frame before may count: by texel, and everywhere.
    sure: Texels,
    trust: f32,
}

impl Frame {
    /// A still frame of `scene`, a colour by its place in the picture (0 to 1), after `before`.
    fn of(scene: impl Fn([f32; 2]) -> [f32; 3], shake: [f32; 2], before: Texels) -> Frame {
        let texel = |(x, y): (usize, usize)| {
            let at = [(x, 0), (y, 1)].map(|(n, i)| (n as f32 + 0.5 + shake[i]) / RENDER[i] as f32);
            let [r, g, b] = scene(at);
            // Below the picture the texture holds what must not be seen.
            if y < RENDER[1] { [r, g, b, 1.0] } else { [900.0; 4] }
        };
        let all = TEXTURE[0] * TEXTURE[1];
        Frame {
            shake,
            masks: false,
            packed: false,
            exposure: [1.0; 2],
            colour: places(TEXTURE).map(texel).collect(),
            motion: vec![[0.0; 4]; all],
            depth: vec![[0.5; 4]; all],
            before,
            four: [0.0; 4],
            two: [0.0; 4],
            sure: vec![[1.0; 4]; all],
            trust: 1.0,
        }
    }
}

/// What the kernel writes; what it leaves alone is -1, and 0 where it is packed.
struct Made {
    picture: Texels,
    kept: Texels,
    packed: Vec<u32>,
    four: Texels,
    two: Texels,
}

fn places(size: [usize; 2]) -> impl Iterator<Item = (usize, usize)> {
    (0..size[1]).flat_map(move |y| (0..size[0]).map(move |x| (x, y)))
}

/// The plan's own four numbers: how much of this frame is taken, and how it is sharpened.
fn numbers() -> Vec<f32> {
    let line = PLAN.lines().find_map(|l| l.trim().strip_prefix("number 48 ")).expect("the plan's numbers");
    line.split('#').next().unwrap().split_whitespace().map(|n| n.parse().unwrap()).collect()
}

fn run(program: &Path, name: &str, f: &Frame) -> Made {
    let mut words = [0u32; 52];
    let mut put = |at: usize, values: &[f32]| values.iter().enumerate().for_each(|(i, v)| words[at / 4 + i] = v.to_bits());
    for (at, size) in [(0x00, RENDER), (0x20, OUTPUT)] {
        let [w, h] = size.map(|n| n as f32);
        put(at, &[w, h, 1.0 / w, 1.0 / h]);
    }
    put(0x40, &f.shake);
    put(0x9c, &[f.trust]);
    put(0xb4, &[0.25, 0.1]);
    put(0xc0, &numbers());
    words[0x48 / 4] = f.masks.into();
    words[0x68 / 4] = f.packed.into();
    let sizes = [TEXTURE, OUTPUT, [1, 1]];
    let mut bytes: Vec<u8> = sizes.as_flattened().iter().flat_map(|&n| (n as u32).to_le_bytes()).collect();
    bytes.extend(words.iter().flat_map(|w| w.to_le_bytes()));
    let light = |e: f32| [e, 1.0 / e, 0.0, 0.0];
    let small = [light(f.exposure[0]), light(f.exposure[1]), [2.0, 0.0, 0.0, 0.0]];
    let masks = [f.four, f.two];
    for texels in [&small[..], &f.colour, &f.motion, &f.depth, &f.before, &masks, &f.sure] {
        bytes.extend(texels.as_flattened().iter().flat_map(|v| v.to_le_bytes()));
    }
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let [into, out] = ["in", "out"].map(|end| folder.join(format!("upscale_{name}.{end}")));
    std::fs::write(&into, bytes).expect("room for the input");
    let done = Command::new(program).arg(&into).arg(&out).status();
    assert!(done.expect("the kernel's program").success(), "{name}");
    let bytes = std::fs::read(&out).expect("its output");
    let _ = (std::fs::remove_file(into), std::fs::remove_file(out));
    let words = bytes.as_chunks::<4>().0;
    let all = OUTPUT[0] * OUTPUT[1];
    assert_eq!(words.len(), all * 17);
    let texels = |from: usize| {
        let part = words[from * all..(from + 4) * all].as_chunks::<4>().0;
        part.iter().map(|t| t.map(f32::from_le_bytes)).collect()
    };
    let packed = words[8 * all..9 * all].iter().map(|w| u32::from_le_bytes(*w)).collect();
    Made { picture: texels(0), kept: texels(4), packed, four: texels(9), two: texels(13) }
}

/// Where in the frame its `n`th picture is taken.
fn shake(n: usize) -> [f32; 2] {
    [2, 3].map(|base| {
        let (mut i, mut part, mut sum) = (n % 32 + 1, 1.0, 0.0);
        while i > 0 {
            part /= base as f32;
            sum += part * (i % base) as f32;
            i /= base;
        }
        sum - 0.5
    })
}

fn truth(scene: impl Fn([f32; 2]) -> [f32; 3]) -> Vec<[f32; 3]> {
    let at = |(x, y)| scene([(x, 0), (y, 1)].map(|(n, i): (usize, usize)| (n as f32 + 0.5) / OUTPUT[i] as f32));
    places(OUTPUT).map(at).collect()
}

/// The mean distance of two pictures, away from the edge.
fn apart(a: &Texels, b: &[[f32; 3]]) -> f32 {
    let inside = |&(x, y): &(usize, usize)| (8..OUTPUT[0] - 8).contains(&x) && (8..OUTPUT[1] - 8).contains(&y);
    let of = |(x, y): (usize, usize)| {
        let (a, b) = (a[y * OUTPUT[0] + x], b[y * OUTPUT[0] + x]);
        (0..3).map(|i| (a[i] - b[i]).abs()).sum::<f32>() / 3.0
    };
    let all: Vec<f32> = places(OUTPUT).filter(inside).map(of).collect();
    all.iter().sum::<f32>() / all.len() as f32
}

/// Slanted bars a little wider than a texel of the frame, and a colour that changes slowly.
fn bars([u, v]: [f32; 2]) -> [f32; 3] {
    let bar = (u * 16.0 + v * 5.0).fract() < 0.4;
    let light = if bar { 0.9 } else { 0.2 };
    [light, light * (0.4 + 0.6 * u), light * (0.4 + 0.6 * v)]
}

/// Still frames add up to a finer picture than any one of them, and only when the shake is taken the way
/// round the title means it.
#[test]
fn still_frames_add_up_to_more_than_one_of_them() {
    let Some(program) = program() else { return };
    let truth = truth(bars);
    let after = |name: &str, frames: usize, turned: f32| {
        let mut before = vec![[-1.0; 4]; OUTPUT[0] * OUTPUT[1]];
        for n in 0..frames {
            let mut f = Frame::of(bars, shake(n), before);
            f.shake = f.shake.map(|s| s * turned);
            before = run(program, name, &f).picture;
        }
        apart(&before, &truth)
    };
    let (one, many, wrong) = (after("one", 1, 1.0), after("many", 24, 1.0), after("wrong", 24, -1.0));
    assert!(many < one * 0.8, "one frame {one}, 24 frames {many}");
    assert!(many < wrong * 0.7, "the right way {many}, the other way round {wrong}");
}

/// What the frame before showed is not seen where this one has nothing like it, and never what lies in the
/// texture outside the picture.
#[test]
fn nothing_of_the_frame_before_stays_where_it_does_not_belong() {
    let Some(program) = program() else { return };
    let grey = |_: [f32; 2]| [0.2, 0.3, 0.4];
    let mut f = Frame::of(grey, [0.3, 0.4], vec![[50.0, 0.0, 7.0, 1.0]; OUTPUT[0] * OUTPUT[1]]);
    let far = truth(grey);
    let worst = |made: &Texels| {
        let each = made.iter().zip(&far).flat_map(|(a, b)| (0..3).map(|i| (a[i] - b[i]).abs()));
        each.fold(0.0, f32::max)
    };
    assert!(worst(&run(program, "lamp", &f).picture) < 1e-3);
    // Come from outside the picture: whatever was at its edge has nothing to say.
    let mut f = Frame::of(bars, [0.3, 0.4], vec![[0.0; 4]; OUTPUT[0] * OUTPUT[1]]);
    f.motion.fill([500.0, 0.0, 0.0, 0.0]);
    let dark = run(program, "outside", &f).picture;
    f.before.fill([9.0; 4]);
    assert!(run(program, "outside", &f).picture == dark);
}

/// After a cut the title lets nothing of the kept picture count, and nothing where a thing has just come into
/// view: then ours shows this frame alone, whatever was kept.
#[test]
fn nothing_kept_counts_where_the_title_lets_none_of_it() {
    let Some(program) = program() else { return };
    let mut f = Frame::of(bars, [0.3, 0.4], vec![[0.0; 4]; OUTPUT[0] * OUTPUT[1]]);
    let mut shown = |sure: fn(usize) -> f32, trust: f32, kept: f32| {
        f.sure = (0..TEXTURE[0] * TEXTURE[1]).map(|i| [sure(i % TEXTURE[0]), 0.0, 0.0, 0.0]).collect();
        f.trust = trust;
        f.before.fill([kept; 4]);
        run(program, "cut", &f).picture
    };
    let differ = |a: &Texels, b: &Texels, columns: std::ops::Range<usize>| {
        places(OUTPUT).filter(|p| columns.contains(&p.0)).filter(|&(x, y)| (0..3).any(|i| (a[y * OUTPUT[0] + x][i] - b[y * OUTPUT[0] + x][i]).abs() > 1e-4)).count()
    };
    let all = 0..OUTPUT[0];
    assert!(differ(&shown(|_| 1.0, 1.0, 0.0), &shown(|_| 1.0, 1.0, 9.0), all.clone()) > 1000, "it counts else");
    assert_eq!(differ(&shown(|_| 1.0, 0.0, 0.0), &shown(|_| 1.0, 0.0, 9.0), all), 0, "a cut");
    let half = |x: usize| if x < TEXTURE[0] / 2 { 0.0 } else { 1.0 };
    let (dark, bright) = (shown(half, 1.0, 0.0), shown(half, 1.0, 9.0));
    assert_eq!(differ(&dark, &bright, 0..OUTPUT[0] / 2 - 8), 0, "come into view");
    assert!(differ(&dark, &bright, OUTPUT[0] / 2 + 8..OUTPUT[0]) > 300, "seen before");
}

/// What is no number, in the kept picture (a texture nobody has written yet) or in this frame, is gone from what
/// is kept one frame later.
#[test]
fn what_is_no_number_does_not_stay() {
    let Some(program) = program() else { return };
    let mut f = Frame::of(bars, [0.3, 0.4], vec![[f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::NAN]; OUTPUT[0] * OUTPUT[1]]);
    let whole = |t: &Texels| t.iter().flatten().all(|v| v.is_finite());
    assert!(whole(&run(program, "nan", &f).kept));
    f.colour[10 * TEXTURE[0] + 10] = [f32::INFINITY, f32::NAN, 1.0, 1.0];
    let made = run(program, "nan", &f);
    assert!(whole(&made.kept), "a texel of this frame");
}

/// The frame before is looked up where the motion of the nearest thing says: a picture that went 3 pixels of
/// the output on (the bars repeat after 10) is found again, with the motion as the title gives it: render pixels,
/// to the frame before.
#[test]
fn the_picture_is_followed_along_the_motion() {
    let Some(program) = program() else { return };
    let moved = 3.0 / OUTPUT[0] as f32;
    let old: Texels = truth(bars).into_iter().map(|[r, g, b]| [r, g, b, 1.0]).collect();
    let now = |[u, v]: [f32; 2]| bars([u + moved, v]);
    let share = |motion: f32| {
        let mut f = Frame::of(now, [0.0; 2], old.clone());
        // A far background that stands still lies behind every other texel: the nearest one counts.
        for (i, (motion_at, depth)) in f.motion.iter_mut().zip(&mut f.depth).enumerate() {
            let near = (i % TEXTURE[0] + i / TEXTURE[0]).is_multiple_of(2);
            (*motion_at, *depth) = if near { ([motion, 0.0, 0.0, 0.0], [0.5; 4]) } else { ([0.0; 4], [0.1; 4]) };
        }
        apart(&run(program, "moved", &f).picture, &truth(now))
    };
    let step = moved * RENDER[0] as f32;
    let (right, still, back) = (share(step), share(0.0), share(-step));
    assert!(right < still * 0.2 && right < back * 0.2, "along {right}, not at all {still}, against {back}");
}

/// Each picture of the title's is light divided by its own frame's exposure, and so is the one before.
#[test]
fn a_changed_exposure_does_not_change_the_light() {
    let Some(program) = program() else { return };
    let mut f = Frame::of(bars, [0.1, -0.2], vec![[-1.0; 4]; OUTPUT[0] * OUTPUT[1]]);
    let old = truth(bars);
    f.before = old.iter().map(|c| [c[0], c[1], c[2], 0.0]).collect();
    let same = run(program, "exposure1", &f).picture;
    f.exposure = [4.0, 0.5];
    f.colour.iter_mut().for_each(|c| *c = c.map(|v| v / 4.0));
    f.before.iter_mut().for_each(|c| *c = c.map(|v| v / 0.5));
    let other = run(program, "exposure2", &f).picture;
    for (a, b) in same.iter().zip(&other) {
        assert!((0..3).all(|i| (a[i] - b[i] * 4.0).abs() < 2e-3), "{a:?} {b:?}");
    }
}

/// The kept picture goes where the title's flag says, in the form it says, and the masks follow theirs.
#[test]
fn the_other_targets_are_the_titles_way() {
    let Some(program) = program() else { return };
    let scene = |at: [f32; 2]| bars(at).map(|v| v * 40.0 * at[0] * at[0]);
    let mut f = Frame::of(scene, [0.0; 2], vec![[0.0; 4]; OUTPUT[0] * OUTPUT[1]]);
    (f.four, f.two) = ([0.1, 0.2, 0.3, 0.4], [0.5, 0.6, 0.0, 0.0]);
    let plain = run(program, "floats", &f);
    let light = |t: &Texels| t.iter().map(|c| [c[0], c[1], c[2]]).collect::<Vec<_>>();
    assert_eq!(light(&plain.kept), light(&plain.picture));
    assert!(plain.kept.iter().all(|c| c[3] == 0.0) && plain.packed.iter().all(|&p| p == 0));
    assert!(plain.four.iter().chain(&plain.two).all(|m| *m == [0.0; 4]), "not in use: 0, as the title writes them");

    (f.masks, f.packed) = (true, true);
    let made = run(program, "packed", &f);
    assert!(made.kept.iter().all(|c| *c == [-1.0; 4]), "the title binds nothing there");
    for (packed, shown) in made.packed.iter().zip(&made.picture) {
        let scale = 2f32.powi((packed >> 27) as i32 - 24);
        let top = shown[0].max(shown[1]).max(shown[2]).max(1e-4);
        for (i, shown) in shown[..3].iter().enumerate() {
            let read = (packed >> (9 * i) & 0x1ff) as f32 * scale;
            assert!((read - shown).abs() <= top / 256.0, "{read} for {shown}");
        }
    }
    let near = |m: &[f32; 4], want: [f32; 4]| (0..4).all(|i| (m[i] - want[i]).abs() < 1e-6);
    assert!(made.four.iter().all(|m| near(m, f.four)) && made.two.iter().all(|m| near(m, f.two)));
}
