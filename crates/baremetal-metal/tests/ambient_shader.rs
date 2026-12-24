//! The constant stand-in of `src/gfx/ambient_shader.rs` texel by texel where there is no Metal: the
//! shader is compiled as C++ against the names of Metal's library it uses (`metal_shim/ambient.h`),
//! for both kinds of depth image. The compiler is the one `CXX` names, or the first of `c++`,
//! `clang++` and `g++` that runs; without one the tests say so and pass.
//!
//! The light and the sky are what the title's own passes hold when its rays hit nothing, in the
//! units of its light (recorded on a PC, 24 December 2026): its probes keep 4.9 to 8.9 on a shaded
//! side outdoors at noon and nothing in a room, where the reflections hold up to 40 at a window.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

#[path = "../src/gfx/ambient_shader.rs"]
mod shader;

type V3 = [f32; 3];
const SIDE: usize = 8;

fn works(name: &Path) -> bool {
    Command::new(name)
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// The shader as programs of this machine's: with a colour and with a depth image for the depth.
fn programs() -> Option<&'static [PathBuf; 2]> {
    static MADE: OnceLock<Option<[PathBuf; 2]>> = OnceLock::new();
    MADE.get_or_init(|| {
        let named = std::env::var_os("CXX").map(PathBuf::from);
        let known = ["c++", "clang++", "g++"].map(PathBuf::from);
        let Some(compiler) = named.into_iter().chain(known).find(|c| works(c)) else {
            println!("no C++ compiler: the shader was not run");
            return None;
        };
        let shim = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/metal_shim");
        let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("ambient_shader");
        std::fs::create_dir_all(&folder).expect("a folder for the programs");
        let write = |name: &str, text: &str| {
            std::fs::write(folder.join(name), text).expect("the shader's files");
        };
        write("ambient.metal", shader::SOURCE);
        write("metal_stdlib", "#include \"ambient.h\"\n");
        Some([0, 1].map(|depth| {
            let made = folder.join(format!("run{depth}{}", std::env::consts::EXE_SUFFIX));
            let mut c = Command::new(&compiler);
            if compiler.file_stem().is_some_and(|s| s == "clang") {
                c.arg("--driver-mode=g++");
            }
            let done = c
                .args(["-std=c++17", "-O1", "-Wno-unknown-attributes"])
                .args(["-Wno-ignored-attributes", "-Wno-attributes"])
                .arg(format!("-DAMBIENT_DEPTH={depth}"))
                .args([Path::new("-I"), &folder, Path::new("-I"), &shim])
                .arg(shim.join("ambient.cpp"))
                .arg("-o")
                .arg(&made)
                .output()
                .expect("the compiler ran a moment ago");
            let said = String::from_utf8_lossy(&done.stderr);
            assert!(done.status.success(), "{}: {said}", compiler.display());
            made
        }))
    })
    .as_ref()
}

fn pack(c: V3) -> u32 {
    let top = c.into_iter().fold(0.0, f32::max);
    if top == 0.0 {
        return 0;
    }
    let e = (top.log2().floor() as i32 + 16).clamp(0, 31);
    let m = c.map(|v| ((v * 2f32.powi(24 - e) + 0.5) as u32).min(511));
    m[0] | m[1] << 9 | m[2] << 18 | (e as u32) << 27
}

fn unpack(v: u32) -> V3 {
    [0, 9, 18].map(|shift| ((v >> shift) & 511) as f32 * 2f32.powi((v >> 27) as i32 - 24))
}

fn luma(c: V3) -> f32 {
    c[0] * 0.2126 + c[1] * 0.7152 + c[2] * 0.0722
}

/// The settings of the host's (`native::ambient`), by default those of its registry.
#[derive(Clone, Copy)]
struct Set {
    /// None: the stand-in takes the light's place.
    keep_cap: Option<f32>,
    reflect_keep: f32,
}

const NOW: Set = Set {
    keep_cap: Some(16.0),
    reflect_keep: 4.0,
};
/// `BAREMETAL_AMBIENT_KEEP=0`.
const BEFORE: Set = Set {
    keep_cap: None,
    reflect_keep: 0.0,
};

/// What the kernel reads beside the image it changes: the light raised before (`Hold`), the light
/// of this frame's rays (`Raise`), and a sky of one light.
#[derive(Clone, Copy)]
struct Reads<'a> {
    raised: Option<&'a [u32]>,
    rays: Option<&'a [V3]>,
    sky: V3,
}

/// One run of the kernel.
fn run(held: f32, kept: f32, light: &[u32], reads: Reads) -> Option<Vec<u32>> {
    let Reads { raised, rays, sky } = reads;
    let programs = programs()?;
    let mut floor = [0u32; 19];
    let numbers = [
        0.6, 1.0, 0.98, 0.94, 1.0, 0.6, 0.1, 0.45, 0.36, 0.05, held, 0.15, 0.4,
    ];
    for (to, v) in floor.iter_mut().zip(numbers) {
        *to = f32::to_bits(v);
    }
    floor[13..17].copy_from_slice(&[SIDE as u32; 4]);
    // As the encoder leaves them where there is no raised light and no light of the rays.
    floor[17] = raised.map_or(0.0, |_| kept).to_bits();
    floor[18] = rays.map_or(0.0f32, |_| 4.0).to_bits();
    let mut words = floor.to_vec();
    words.extend([raised.is_some(), rays.is_some()].map(u32::from));
    words.extend(light);
    words.extend(raised.map_or_else(|| vec![0; light.len()], <[u32]>::to_vec));
    // A flat wall straight ahead: nothing shuts light out.
    words.extend([0.05f32.to_bits(); SIDE * SIDE]);
    let texel = |c: V3| [c[0], c[1], c[2], 1.0].map(f32::to_bits);
    words.extend(texel(sky).repeat(SIDE * SIDE));
    let rays = rays.map_or_else(|| vec![[0.0; 3]; light.len()], <[V3]>::to_vec);
    words.extend(rays.into_iter().flat_map(texel));
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    static RUNS: AtomicU32 = AtomicU32::new(0);
    let made = programs.each_ref().map(|program| {
        let file = program.with_extension(format!("{}.bin", RUNS.fetch_add(1, Relaxed)));
        let out = file.with_extension("out");
        std::fs::write(&file, &bytes).expect("the case");
        let code = Command::new(program).arg(&file).arg(&out).status();
        assert!(code.is_ok_and(|c| c.success()), "{}", program.display());
        let made = std::fs::read(&out).expect("what the kernel made");
        let _ = (std::fs::remove_file(file), std::fs::remove_file(out));
        let words = made.chunks_exact(4);
        words
            .map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]))
            .collect::<Vec<_>>()
    });
    assert_eq!(made[0], made[1], "both kinds of depth image");
    let [made, _] = made;
    Some(made)
}

/// The light and the reflections of a picture as the title's lighting then reads them, where its
/// rays have long brought the light it holds.
fn frame(set: Set, light: &[u32], reflections: &[u32], sky: V3) -> Option<[Vec<u32>; 2]> {
    let rays: Vec<V3> = light.iter().map(|&v| unpack(v)).collect();
    frame_of(set, light, &rays, reflections, sky)
}

/// The same, where this frame's rays brought other light than the title's history holds.
fn frame_of(
    set: Set,
    light: &[u32],
    rays: &[V3],
    reflections: &[u32],
    sky: V3,
) -> Option<[Vec<u32>; 2]> {
    let held = set.keep_cap.map_or(0.0, |cap| -(1.0 + cap));
    let rays = set.keep_cap.map(|_| rays);
    let raised = run(
        held,
        0.0,
        light,
        Reads {
            raised: None,
            rays,
            sky,
        },
    )?;
    let kept = set.keep_cap.map(|_| raised.as_slice());
    let reads = Reads {
        raised: kept,
        rays: None,
        sky,
    };
    let bound = run(0.5, set.reflect_keep, reflections, reads)?;
    Some([raised, bound])
}

/// The title's resolve (`CS_ScreenProbes_TemporalResolve`, read in its stream profile): its image of
/// the frame before, as the kernel left it, times the change of the exposure, mixed with a sixteenth
/// of the light of this frame's rays, in square roots where it is above 1.
fn resolve(before: &[u32], change: f32, rays: V3) -> Vec<u32> {
    let mixed = |v: u32| {
        let was = unpack(v);
        std::array::from_fn(|i| {
            let root = (was[i] * change).sqrt() * 15.0 / 16.0 + rays[i].sqrt() / 16.0;
            root * root
        })
    };
    before.iter().map(|&v| pack(mixed(v))).collect()
}

const NOON: V3 = [147.0, 341.0, 601.0];
const DARK: V3 = [0.0004, 0.0006, 0.0008];
/// The light of a shaded side of the boat, and what the sky gives its reflections.
const SHADE: V3 = [3.66, 5.03, 7.17];
const GLOSS: V3 = [5.97, 8.16, 10.84];

fn all(c: V3) -> Vec<u32> {
    vec![pack(c); SIDE * SIDE]
}

#[test]
fn shaded_sides_outdoors_keep_the_titles_sky_light_and_reflections() {
    let Some([light, shine]) = frame(NOW, &all(SHADE), &all(GLOSS), NOON) else {
        return;
    };
    assert_eq!(light, all(SHADE), "the title's own light");
    assert_eq!(shine, all(GLOSS), "the title's own reflections");
    // As it was: a fifth of the light, a twentieth of the reflections.
    let [light, shine] = frame(BEFORE, &all(SHADE), &all(GLOSS), NOON).unwrap();
    assert!((luma(unpack(light[0])) - 0.877).abs() < 0.01);
    assert!((luma(unpack(shine[0])) - 0.438).abs() < 0.01);
}

#[test]
fn a_room_by_day_stays_as_it_was() {
    // No light of the title's; reflections from none to a bright window's. Under several skies:
    // the packed stand-in is a little above or below the one worked out.
    let window: Vec<u32> = (0..SIDE * SIDE)
        .map(|i| pack([0.6 * i as f32; 3]))
        .collect();
    let dark = all([0.0; 3]);
    for sky in [NOON, [0.9; 3], [1.7, 2.0, 2.6], [3.1; 3], [4.4, 5.0, 5.2]] {
        let Some(now) = frame(NOW, &dark, &window, sky) else {
            return;
        };
        let before = frame(BEFORE, &dark, &window, sky).unwrap();
        assert_eq!(now, before, "under {sky:?}");
    }
}

#[test]
fn a_night_outdoors_stays_as_it_was() {
    let (light, shine) = (all([0.010, 0.013, 0.018]), all([0.004, 0.006, 0.009]));
    let Some(now) = frame(NOW, &light, &shine, DARK) else {
        return;
    };
    assert_eq!(now, frame(BEFORE, &light, &shine, DARK).unwrap());
}

/// A door: what is outside it changes nothing inside, so nothing pumps on the way through.
#[test]
fn a_room_does_not_change_with_what_is_seen_through_its_door() {
    let outside = |i: usize| i % SIDE >= 5;
    let mixed = |out: V3, inside: V3| -> Vec<u32> {
        (0..SIDE * SIDE)
            .map(|i| pack(if outside(i) { out } else { inside }))
            .collect()
    };
    let glint = [9.0; 3];
    let Some(door) = frame(NOW, &mixed(SHADE, [0.0; 3]), &mixed(GLOSS, glint), NOON) else {
        return;
    };
    let room = frame(BEFORE, &all([0.0; 3]), &all(glint), NOON).unwrap();
    for i in 0..SIDE * SIDE {
        let expected = match outside(i) {
            true => [pack(SHADE), pack(GLOSS)],
            false => [room[0][i], room[1][i]],
        };
        assert_eq!([door[0][i], door[1][i]], expected, "texel {i}");
    }
}

/// From a room's light to the sky's in small steps, the reflections' bound has no jump either.
#[test]
fn the_reflections_bound_grows_with_the_kept_light() {
    let steps: Vec<u32> = (0..SIDE * SIDE)
        .map(|i| pack([0.05 * i as f32; 3]))
        .collect();
    let Some([_, shine]) = frame(NOW, &steps, &all([30.0; 3]), NOON) else {
        return;
    };
    let shine: Vec<f32> = shine.iter().map(|&v| luma(unpack(v))).collect();
    for pair in shine.windows(2) {
        let step = pair[1] - pair[0];
        assert!((-0.01..0.6).contains(&step), "{} to {}", pair[0], pair[1]);
    }
    assert!((shine[0] - 0.438).abs() < 0.01, "a room's: {}", shine[0]);
    assert!(shine[SIDE * SIDE - 1] > 8.0, "{}", shine[SIDE * SIDE - 1]);
}

/// The title's resolve mixes the light of the frame before in again, times a number (a guess, #54:
/// the change of the exposure): here a third more a frame for twenty frames, as if one came in
/// from the day. A room's rays bring nothing, so what comes back is the stand-in, which must not
/// grow.
#[test]
fn a_room_does_not_light_up_while_the_exposure_falls() {
    let mut light = all([0.0; 3]);
    let glint = all([9.0; 3]);
    let before = frame(BEFORE, &light, &glint, NOON);
    let none = [[0.0; 3]; SIDE * SIDE];
    for n in 0..20 {
        let Some(now) = frame_of(NOW, &light, &none, &glint, NOON) else {
            return;
        };
        assert_eq!(Some(&now), before.as_ref(), "frame {n}");
        light = now[0]
            .iter()
            .map(|&v| pack(unpack(v).map(|c| c * 1.33 * 15.0 / 16.0)))
            .collect();
    }
}

/// What other memory left in the light is held to sixteen times the stand-in.
#[test]
fn kept_light_and_what_follows_from_it_stay_bounded() {
    let wild = all([60_000.0, 0.0, 60_000.0]);
    let Some([light, shine]) = frame(NOW, &wild, &wild, NOON) else {
        return;
    };
    assert!(luma(unpack(light[0])) < 16.1 * 0.88);
    assert!(luma(unpack(shine[0])) < 4.0 * 16.1 * 0.88);
}

/// A surface whose history is the stand-in (one who comes out of a room, a spot a shadow has left)
/// gets the sky's light in a few seconds. While light below 1.5 times the stand-in never counted,
/// the sixteenth a frame could not lift it past that, and it stayed as dark as the room.
#[test]
fn what_comes_out_of_a_room_gets_the_skys_light() {
    let dark = all([0.0; 3]);
    let rays = [SHADE; SIDE * SIDE];
    let Some([mut light, _]) = frame(NOW, &dark, &dark, NOON) else {
        return;
    };
    let mut before = luma(unpack(light[0]));
    for n in 0..60 {
        let mixed = resolve(&light, 1.0, SHADE);
        [light, _] = frame_of(NOW, &mixed, &rays, &dark, NOON).unwrap();
        let now = luma(unpack(light[0]));
        assert!(
            (-0.01..0.6).contains(&(now - before)),
            "frame {n}: {before} to {now}"
        );
        before = now;
    }
    assert!(before > 0.9 * luma(SHADE), "{before} of {}", luma(SHADE));
}

/// Light a little above the stand-in stays what it is too: it does not sink to it frame by frame.
#[test]
fn light_a_little_above_the_stand_in_stays() {
    for times in [1.2, 1.6, 2.0, 2.4] {
        let own = [0.84, 0.88, 0.95].map(|v| v * times);
        let rays = [own; SIDE * SIDE];
        let mut light = all(own);
        for n in 0..20 {
            let Some([now, _]) = frame_of(NOW, &light, &rays, &all([0.0; 3]), NOON) else {
                return;
            };
            let left = luma(unpack(now[0])) / luma(own);
            assert!(
                (left - 1.0).abs() < 0.02,
                "{times} times, frame {n}: {left}"
            );
            light = resolve(&now, 1.0, own);
        }
    }
}

/// A sky picture that is not written yet, or holds numbers that are none, gives a bounded stand-in,
/// and light of the rays that is no number bears nothing out.
#[test]
fn wild_numbers_make_no_wild_light() {
    let (none, inf) = (f32::NAN, f32::INFINITY);
    let dark = all([0.0; 3]);
    for sky in [[none; 3], [inf; 3], [-inf; 3], [1e30, 0.0, none], [0.0; 3]] {
        for rays in [[none; 3], [0.0; 3]] {
            let little = all([1.0; 3]);
            let rays = [rays; SIDE * SIDE];
            let Some([light, _]) = frame_of(NOW, &dark, &rays, &dark, sky) else {
                return;
            };
            assert!(
                (0.03..0.95).contains(&luma(unpack(light[0]))),
                "under {sky:?}"
            );
            let lit = frame_of(NOW, &little, &rays, &dark, NOON).unwrap();
            assert_eq!(lit[0], frame(BEFORE, &dark, &dark, NOON).unwrap()[0]);
        }
    }
}
