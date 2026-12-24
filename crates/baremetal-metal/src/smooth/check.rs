//! Two small made-up pictures through the presenter's kernels when it starts, against the mathematics
//! they repeat (`baremetal_backend::smooth::warp`). `tests/smooth_shader.rs` compares the two where
//! the shader is compiled as C++; here Metal's compiler and this GPU have their say, in one line of
//! the log. A GPU that does something else altogether shows none of its pictures.
//!
//! The same pictures once more in a turn as fast as a stick's ([`FAST`]), where they are carried by
//! the camera alone: said in the log as well, and no reason to show none.

use super::screen::{Carrier, Of};
use super::*;
use baremetal_backend::smooth::Kernels;
use baremetal_backend::smooth::warp::{Field, Image, Older, Pair, Planes, Shots, Way, Ways, shown};

const SIZE: [usize; 2] = [96, 54];
/// How high a film's black bars are above and below, in texels.
const BARS: usize = 4;
/// How far the camera turns from one picture to the next (radians): as in play at fifteen pictures
/// a second and more, and as a stick turns it at three to four. In the fast turn the mathematics
/// takes the two pictures for unlike ones, 10 of the 17 texels asked explained
/// (`Shots::Unlike`): neither one shot nor two for a count that is off by a few.
const SLOW: f32 = 0.02;
const FAST: f32 = 0.25;

/// The camera at `eye`, `yaw` radians round.
fn camera(eye: [f32; 3], yaw: f32) -> View {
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

fn middle([x, y]: [usize; 2]) -> [f32; 2] {
    [
        (x as f32 + 0.5) / SIZE[0] as f32,
        (y as f32 + 0.5) / SIZE[1] as f32,
    ]
}

fn cells() -> impl Iterator<Item = [usize; 2]> {
    (0..SIZE[1]).flat_map(|y| (0..SIZE[0]).map(move |x| [x, y]))
}

/// What the title gives of a frame: of each texel one over its distance and its movement to the frame
/// before, and its colour.
struct Frame {
    texels: Vec<(f32, Option<[f32; 2]>)>,
    colours: Vec<[u8; 4]>,
}

/// A floor, two walls standing on it that move, and the sky, seen from `now` and before from `was`,
/// between a film's black bars, of which the planes know nothing. `t`: how many frames the walls have
/// moved.
fn scene(now: &View, was: &View, t: f32) -> Frame {
    let texel = |at: [usize; 2]| {
        let uv = middle(at);
        let slope = now.point(uv, 1.0)[2] - now.eye[2];
        let floor = if slope < 0.0 {
            -now.eye[2] / slope
        } else {
            f32::MAX
        };
        let wall = match at[0] {
            20..34 if at[1] > 10 => 6.0,
            60..72 if at[1] > 20 => 3.0,
            _ => f32::MAX,
        };
        let distance = floor.min(wall);
        if distance == f32::MAX {
            return ((now.inverse_distance(0.0), None), [90, 140, 220, 255]);
        }
        let moves = if wall < floor { 0.1 } else { 0.0 };
        let mut p = now.point(uv, distance);
        // Fainter far away, where a pixel holds more than one wave.
        let faint = (12.0 / distance).powi(2).min(1.0);
        let wave = |v: f32| (127.0 + 90.0 * faint * v.sin()) as u8;
        let on = p[0] - moves * t;
        let colour = [
            wave(on * 2.0 + p[1]),
            wave(p[1] - on),
            wave(p[2] * 2.0),
            255,
        ];
        p[0] -= moves;
        let (there, _) = was.project(p);
        let moved = [there[0] - uv[0], there[1] - uv[1]];
        ((1.0 / distance, Some(moved)), colour)
    };
    let (texels, mut colours): (_, Vec<_>) = cells().map(texel).unzip();
    for ([_, y], colour) in cells().zip(&mut colours) {
        if y.min(SIZE[1] - 1 - y) < BARS {
            *colour = [0, 0, 0, 255];
        }
    }
    Frame { texels, colours }
}

/// What the GPU wrote for each of the texels, `N` bytes of it.
fn texels<const N: usize>(b: &Buffer) -> &[[u8; N]] {
    // SAFETY: a shared buffer with that many bytes a texel, which the GPU is done with.
    unsafe {
        std::slice::from_raw_parts(b.contents().cast::<[u8; N]>().as_ptr(), SIZE[0] * SIZE[1])
    }
}

fn halves<const N: usize>(texel: &[u8]) -> [f32; N] {
    std::array::from_fn(|i| half(u16::from_le_bytes([texel[2 * i], texel[2 * i + 1]])))
}

/// Shares of the cells where flows and ways, and of the pixels where the picture made of them,
/// differ between the GPU and the mathematics. Each step starts from what the GPU made of the one
/// before, so that a difference counts once.
fn compare(
    dev: &ProtocolObject<dyn MTLDevice>,
    queue: &ProtocolObject<dyn MTLCommandQueue>,
    flows: &[Kernel; 2],
    carrier: &mut Carrier,
    depth_format: MTLPixelFormat,
    (rules, turn): (Rules, f32),
) -> Result<([f64; 3], Shots), String> {
    let [first, was, now] = [0.0, 1.0, 2.0].map(|n| camera([0.05 * n, 0.2 * n, 1.8], turn * n));
    let before = [
        Warp::new(&was, &first, -1.0, FOLLOW),
        Warp::new(&now, &was, -1.0, FOLLOW),
    ];
    let to = was.toward(&now, 0.6);
    let warp = Warp::new(&now, &to, -0.4, FOLLOW);
    let older_ways = [before[1], Warp::new(&was, &to, 0.6, FOLLOW)];
    let frames = [scene(&was, &first, 1.0), scene(&now, &was, 2.0)];
    let far = now.inverse_distance(0.0);
    let depth = [far, now.inverse_distance(1.0) - far];

    let size = SIZE.map(|n| n as f32);
    let whole = MTLSize {
        width: SIZE[0],
        height: SIZE[1],
        depth: 1,
    };
    let origin = MTLOrigin { x: 0, y: 0, z: 0 };
    let shared = MTLResourceOptions::StorageModeShared;
    let read = MTLTextureUsage::ShaderRead;

    let cb = queue.commandBuffer().ok_or("no command buffer")?;
    let e = Encoding::new(cb.blitCommandEncoder().ok_or("no blit encoder")?);
    let upload = |bytes: &[u8], format| {
        // SAFETY: Metal copies the bytes before the call returns.
        let from = unsafe {
            dev.newBufferWithBytes_length_options(NonNull::from(bytes).cast(), bytes.len(), shared)
        };
        let (from, to) = from
            .zip(texture(dev, format, SIZE, read))
            .ok_or("no memory for the planes")?;
        let row = bytes.len() / SIZE[1];
        // SAFETY: the buffer holds the texture's rows, one after the other.
        unsafe {
            e.copyFromBuffer_sourceOffset_sourceBytesPerRow_sourceBytesPerImage_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                &from, 0, row, bytes.len(), whole, &to.0, 0, 0, origin,
            );
        }
        Ok::<_, String>(to)
    };
    // Its motion vectors and depth, and its picture.
    let planes = |f: &Frame| {
        let motion = |t: &(f32, Option<[f32; 2]>)| {
            let [x, y] =
                t.1.map_or([-10000.0; 2], |m| [m[0] * size[0], m[1] * size[1]]);
            [x.to_ne_bytes(), y.to_ne_bytes()]
        };
        let deep = |t: &(f32, Option<[f32; 2]>)| ((t.0 - depth[0]) / depth[1]).to_ne_bytes();
        let motion: Vec<_> = f.texels.iter().flat_map(motion).collect();
        let deep: Vec<_> = f.texels.iter().map(deep).collect();
        let planes = [
            upload(motion.as_flattened(), MTLPixelFormat::RG32Float)?,
            upload(deep.as_flattened(), depth_format)?,
        ];
        let picture = upload(f.colours.as_flattened(), MTLPixelFormat::RGBA8Unorm)?;
        Ok::<_, String>((planes, picture))
    };
    let (old, new) = (planes(&frames[0])?, planes(&frames[1])?);
    e.end();

    let e = Encoding::new(cb.computeCommandEncoder().ok_or("no compute encoder")?);
    let usage = read | MTLTextureUsage::ShaderWrite;
    let flow = || texture(dev, MTLPixelFormat::RGBA16Float, SIZE, usage).ok_or("no flow texture");
    let (old_flow, new_flow) = (flow()?, flow()?);
    encode_flow(
        &e,
        flows,
        (&old.0, &old.1),
        None,
        &old_flow,
        (&before[0], depth, rules),
    );
    let older = Some([&old.1, &old_flow]);
    encode_flow(
        &e,
        flows,
        (&new.0, &new.1),
        older,
        &new_flow,
        (&before[1], depth, rules),
    );
    let of = Of {
        scene: &new.1,
        flow: &new_flow,
        warp: &warp,
        back: &before[1],
        older: Some((&old.1, &old_flow, &older_ways)),
    };
    let [ways, known] = carrier.encode(dev, &e, &of)?;
    let made = carrier.make(dev, &e, &of)?;
    e.end();

    let e = Encoding::new(cb.blitCommandEncoder().ok_or("no blit encoder")?);
    let back = |t: &Held, texel: usize| {
        let row = SIZE[0] * texel;
        let to = dev
            .newBufferWithLength_options(row * SIZE[1], shared)
            .ok_or("no memory for the result")?;
        // SAFETY: the buffer has room for the texture's rows of `texel` bytes a texel.
        unsafe {
            e.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toBuffer_destinationOffset_destinationBytesPerRow_destinationBytesPerImage(
                &t.0, 0, 0, origin, whole, &to, 0, row, row * SIZE[1],
            );
        }
        Ok::<Buffer, String>(to)
    };
    let (old_flow, new_flow) = (back(&old_flow, 8)?, back(&new_flow, 8)?);
    let (ways, known, made) = (back(&ways, 8)?, back(&known, 4)?, back(&made, 4)?);
    e.end();
    cb.commit();
    cb.waitUntilCompleted();
    if cb.status() != MTLCommandBufferStatus::Completed {
        return Err(cb.error().map_or("not completed".into(), |e| {
            e.localizedDescription().to_string()
        }));
    }

    let grid = SIZE.map(|n| n as i32);
    let at = |[x, y]: [usize; 2]| [x as i32, y as i32];
    let off = |a: [f32; 2], b: [f32; 2], by: f32| {
        !((a[0] - b[0]).abs() * size[0] <= by && (a[1] - b[1]).abs() * size[1] <= by)
    };
    let share = |differ: usize| differ as f64 / (SIZE[0] * SIZE[1]) as f64;

    let pictures = frames.each_ref().map(|f| -> Vec<[f32; 4]> {
        let colour = |c: &[u8; 4]| c.map(|v| f32::from(v) / 255.0);
        f.colours.iter().map(colour).collect()
    });
    let [was, now] = pictures.each_ref().map(|p| Image {
        size: grid,
        texels: p,
    });
    let flows = |b| -> Vec<Flow> { texels::<8>(b).iter().map(|t| Flow::of(halves(t))).collect() };
    let (old, new) = (flows(&old_flow), flows(&new_flow));
    let pair = Pair {
        now,
        was,
        flows: &old,
    };
    let differ = |which: usize, got: &[Flow], pair: Option<&Pair>| {
        let planes = Planes {
            size: grid,
            texels: &frames[which].texels,
            rules,
        };
        let differs = |(cell, got): &([usize; 2], &Flow)| {
            let want = planes.tested(&before[which], at(*cell), pair);
            (got.near - want.near).abs() > want.near * 0.002
                || off(got.own, want.own, 0.05)
                || (got.hidden, got.stands, got.bar) != (want.hidden, want.stands, want.bar)
                || (got.doubt - want.doubt).abs() > 0.03
        };
        cells().zip(got).filter(differs).count()
    };
    let flows_differ = share(differ(0, &old, None)).max(share(differ(1, &new, Some(&pair))));

    let field = Field {
        size: grid,
        flows: &new,
        rules,
    };
    let older = Older {
        before: &older_ways[0],
        warp: &older_ways[1],
        flows: &old,
    };
    let shots = field.shots(&before[1]);
    let marks = field.close_all(&field.land_all(&warp, shots));
    let loose = field.loose(&warp, &older, shots);
    let got: Vec<Way> = (texels::<8>(&ways).iter().zip(texels::<4>(&known)))
        .map(|(ways, known)| {
            let ([x, y, u, v], [trust, seen]) = (halves(ways), halves(known));
            let seen = seen as u32;
            Way {
                to: [[x, y], [u, v]],
                seen: [seen & 1 != 0, seen & 2 != 0],
                trust,
                bar: seen & 4 != 0,
            }
        })
        .collect();
    let ways_differ = cells().zip(&got).filter(|(cell, got)| {
        let want = field.settle(&warp, &older, [&marks, &loose], at(*cell), shots);
        (want.seen, want.bar) != (got.seen, got.bar)
            || (0..2).any(|i| off(want.to[i], got.to[i], 0.5))
            || (want.trust - got.trust).abs() > 0.03
    });
    let ways_differ = share(ways_differ.count());

    let ways = Ways {
        size: grid,
        ways: got,
    };
    let cut = shots == Shots::Two;
    let made_differ = cells().zip(texels::<4>(&made)).filter(|(cell, got)| {
        let want = shown(&now, Some(&was), &ways, cut, warp.ahead, middle(*cell));
        // Ten bits a part, red lowest.
        let got = u32::from_le_bytes(**got);
        (0..3).any(|i| ((got >> (10 * i) & 1023) as f32 / 1023.0 - want[i]).abs() > 0.02)
    });
    let shares = [flows_differ, ways_differ, share(made_differ.count())];
    Ok((shares, shots))
}

/// `Err`: the pictures of these kernels are not to be shown.
pub(super) fn run(
    dev: &ProtocolObject<dyn MTLDevice>,
    queue: &ProtocolObject<dyn MTLCommandQueue>,
    flows: &[Kernel; 2],
    carrier: &mut Carrier,
    rules: Rules,
) -> Result<(), String> {
    let mut checked = false;
    for format in [MTLPixelFormat::R32Float, MTLPixelFormat::Depth32Float] {
        for turn in [SLOW, FAST] {
            let of = (rules, turn);
            let compared = autoreleasepool(|_| compare(dev, queue, flows, carrier, format, of));
            let ([flows, ways, made], taken) = match compared {
                Ok(told) => told,
                Err(error) => {
                    tracing::warn!(depth = ?format, turn, %error, "smooth: the kernels were not checked");
                    continue;
                }
            };
            // Only the slow turn says whether pictures are shown: that is what it said before.
            checked |= turn == SLOW;
            match Kernels::of(&[flows, ways, made]) {
                Kernels::Right => {
                    tracing::info!(depth = ?format, turn, ?taken, flows, ways, made, "smooth: the GPU does what the mathematics says");
                }
                Kernels::Wrong if turn == SLOW => {
                    return Err(format!(
                        "the GPU does something else than the mathematics, from a depth of {format:?} in \
                         these shares: flows {flows:.3}, ways {ways:.3}, pictures {made:.3}"
                    ));
                }
                Kernels::Rough | Kernels::Wrong => {
                    tracing::error!(depth = ?format, turn, ?taken, flows, ways, made, "smooth: the GPU does something else than the mathematics (shares of cells)");
                }
            }
        }
    }
    let why = || "the kernels could not be checked".to_string();
    checked.then_some(()).ok_or_else(why)
}
