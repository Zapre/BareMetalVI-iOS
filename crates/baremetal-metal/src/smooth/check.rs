//! One small made-up picture through the presenter's kernels when it starts, against the mathematics
//! they repeat (`baremetal_backend::smooth::warp`). `tests/smooth_shader.rs` compares the two where
//! the shader is compiled as C++; here Metal's compiler and this GPU have their say, in one line of
//! the log.

use super::screen::Carrier;
use super::*;
use baremetal_backend::smooth::warp::{Field, Planes};

const SIZE: [usize; 2] = [96, 54];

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

/// A floor, two walls standing on it that move, and the sky: of each texel one over its distance and
/// its movement to the frame before, seen from `was`.
fn scene(now: &View, was: &View) -> Vec<(f32, Option<[f32; 2]>)> {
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
            return (now.inverse_distance(0.0), None);
        }
        let mut p = now.point(uv, distance);
        p[0] -= if wall < floor { 0.1 } else { 0.0 };
        let (there, _) = was.project(p);
        (1.0 / distance, Some([there[0] - uv[0], there[1] - uv[1]]))
    };
    cells().map(texel).collect()
}

/// Shares of the cells where flow and way differ between the GPU and the mathematics.
fn compare(
    dev: &ProtocolObject<dyn MTLDevice>,
    queue: &ProtocolObject<dyn MTLCommandQueue>,
    flows: &[Kernel; 2],
    carrier: &mut Carrier,
    depth_format: MTLPixelFormat,
) -> Result<[f64; 2], String> {
    let (was, now) = (camera([0.0, 0.0, 1.8], 0.0), camera([0.1, 0.3, 1.8], 0.05));
    let to = now.toward(&camera([0.2, 0.6, 1.8], 0.1), 0.5);
    let (before, warp) = (
        Warp::new(&now, &was, -1.0, FOLLOW),
        Warp::new(&now, &to, 0.5, FOLLOW),
    );
    let far = now.inverse_distance(0.0);
    let depth = [far, now.inverse_distance(1.0) - far];
    let texels = scene(&now, &was);

    let size = SIZE.map(|n| n as f32);
    let motion: Vec<[f32; 2]> = texels
        .iter()
        .map(|t| {
            t.1.map_or([-10000.0; 2], |m| [m[0] * size[0], m[1] * size[1]])
        })
        .collect();
    let depths: Vec<f32> = texels.iter().map(|t| (t.0 - depth[0]) / depth[1]).collect();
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
    let bytes = |values: &[f32]| {
        values
            .iter()
            .flat_map(|v| v.to_ne_bytes())
            .collect::<Vec<u8>>()
    };
    let planes = [
        upload(&bytes(motion.as_flattened()), MTLPixelFormat::RG32Float)?,
        upload(&bytes(&depths), depth_format)?,
    ];
    e.end();

    let e = Encoding::new(cb.computeCommandEncoder().ok_or("no compute encoder")?);
    let usage = read | MTLTextureUsage::ShaderWrite;
    let flow = texture(dev, MTLPixelFormat::RGBA16Float, SIZE, usage).ok_or("no flow texture")?;
    encode_flow(&e, flows, &planes, &flow, (&before, depth));
    let ways = carrier.encode(dev, &e, &flow, &warp, 0)?;
    e.end();

    let e = Encoding::new(cb.blitCommandEncoder().ok_or("no blit encoder")?);
    let row = SIZE[0] * size_of_val(&[0u16; 4]);
    let made = [&flow, &ways].map(|t| {
        let to = dev.newBufferWithLength_options(row * SIZE[1], shared);
        if let Some(to) = &to {
            // SAFETY: the buffer has room for the texture's rows of 8 bytes a texel.
            unsafe {
                e.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toBuffer_destinationOffset_destinationBytesPerRow_destinationBytesPerImage(
                    &t.0, 0, 0, origin, whole, to, 0, row, row * SIZE[1],
                );
            }
        }
        to
    });
    e.end();
    cb.commit();
    cb.waitUntilCompleted();
    if cb.status() != MTLCommandBufferStatus::Completed {
        return Err(cb.error().map_or("not completed".into(), |e| {
            e.localizedDescription().to_string()
        }));
    }
    let [Some(flow), Some(ways)] = made.map(|b| {
        let b = b?;
        // SAFETY: the GPU has written all its texels, and nothing writes them again.
        let texels = unsafe {
            std::slice::from_raw_parts(b.contents().cast::<[u16; 4]>().as_ptr(), SIZE[0] * SIZE[1])
        };
        Some(
            texels
                .iter()
                .map(|t| t.map(half))
                .collect::<Vec<[f32; 4]>>(),
        )
    }) else {
        return Err("no memory for the result".into());
    };

    let grid = SIZE.map(|n| n as i32);
    let planes = Planes {
        size: grid,
        texels: &texels,
    };
    let share = |differ: usize| differ as f64 / texels.len() as f64;
    let at = |[x, y]: [usize; 2]| [x as i32, y as i32];
    let off = |a: [f32; 2], b: [f32; 2], by: f32| {
        !((a[0] - b[0]).abs() * size[0] <= by && (a[1] - b[1]).abs() * size[1] <= by)
    };
    let flows_differ = cells().zip(&flow).filter(|(cell, got)| {
        let want = planes.flow(&before, at(*cell));
        (got[2] - want.near).abs() > want.near * 0.002 || off([got[0], got[1]], want.own, 0.05)
    });
    let flows_differ = share(flows_differ.count());
    // From the GPU's own flows, so that a step before does not count again.
    let flows: Vec<Flow> = flow
        .iter()
        .map(|f| Flow {
            own: [f[0], f[1]],
            near: f[2],
            along: f[3],
        })
        .collect();
    let field = Field {
        size: grid,
        flows: &flows,
    };
    let marks = field.close_all(&field.land_all(&warp));
    let ways_differ = cells().zip(&ways).filter(|(cell, got)| {
        let (way, landed) = field.settle(&warp, &marks, at(*cell));
        landed != (got[2] > 0.5) || off([got[0], got[1]], way, 0.5)
    });
    Ok([flows_differ, share(ways_differ.count())])
}

pub(super) fn run(
    dev: &ProtocolObject<dyn MTLDevice>,
    queue: &ProtocolObject<dyn MTLCommandQueue>,
    flows: &[Kernel; 2],
    carrier: &mut Carrier,
) {
    for format in [MTLPixelFormat::R32Float, MTLPixelFormat::Depth32Float] {
        match autoreleasepool(|_| compare(dev, queue, flows, carrier, format)) {
            // A number at the edge of a cell may fall to either side of it: a few in a thousand.
            Ok([flows, ways]) if flows.max(ways) <= 0.01 => {
                tracing::info!(depth = ?format, flows, ways, "smooth: the GPU does what the mathematics says");
            }
            Ok([flows, ways]) => {
                tracing::error!(depth = ?format, flows, ways, "smooth: the GPU does something else than the mathematics (shares of cells)");
            }
            Err(error) => {
                tracing::warn!(depth = ?format, %error, "smooth: the kernels were not checked")
            }
        }
    }
}
