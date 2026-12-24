//! `BAREMETAL_SMOOTH`: pictures between the title's own frames. The title's presents only copy
//! their picture (its scene and its interface apart) and hold its motion vectors against it and the
//! picture before; a thread of its own ([`screen`]) shows one every 1/30 s, made of the two for the
//! moment it is shown at. `baremetal_backend::smooth` has the mathematics and the clock, [`shader`]
//! what the GPU does. The interface is never carried: it is drawn over each picture as it is.
//!
//! The title is never held: its present takes no drawable and waits for nothing, and without a free
//! texture its picture is left out. The presenter has a command queue of its own and takes none of
//! the host's locks. What passes between the two are textures the GPU has finished, each written
//! again only once nobody holds it.

mod check;
mod late;
mod late_shader;
mod screen;
mod shader;

use crate::frame_time;
use crate::gfx::{Encoding, Texture};
use crate::metal::{Metal, Queue};
use baremetal_backend::smooth::board::{Board, FlowOf, Kept, PICTURES, Shot};
use baremetal_backend::smooth::judge::{Fit, ROWS, fit, half, row};
use baremetal_backend::smooth::pace::STEP;
use baremetal_backend::smooth::rules::Rules;
use baremetal_backend::smooth::turn;
use baremetal_backend::smooth::view::View;
use baremetal_backend::smooth::warp::{CONTRADICTS, Flow, ONE_SHOT, TWO_SHOTS, Warp};
use baremetal_backend::smooth::{FOLLOW, Settings};
use block2::RcBlock;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2_foundation::NSString;
use objc2_metal::*;
use objc2_quartz_core::CAMetalLayer;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Instant;

/// Textures of one kind: those of the pictures kept, one still being drawn from, and two on their
/// way through the GPU.
const MOST: usize = PICTURES + 3;
/// Every how many frames some rows of the flow texture are read back to judge the camera.
const JUDGE_EVERY: u32 = 4;

type Device = Retained<ProtocolObject<dyn MTLDevice>>;
type Kernel = Retained<ProtocolObject<dyn MTLComputePipelineState>>;
type Library = Retained<ProtocolObject<dyn MTLLibrary>>;
type Buffer = Retained<ProtocolObject<dyn MTLBuffer>>;

/// A Metal resource that passes between threads.
struct Gpu<T: ?Sized>(Retained<ProtocolObject<T>>);
// SAFETY: Metal's resources may be used from any thread; what the GPU does to one is ordered by the
// command buffers' completion (see the module's notes).
unsafe impl Send for Gpu<dyn MTLTexture> {}
// SAFETY: as above.
unsafe impl Sync for Gpu<dyn MTLTexture> {}
// SAFETY: as above.
unsafe impl Send for Gpu<dyn MTLBuffer> {}
// SAFETY: as above.
unsafe impl Sync for Gpu<dyn MTLBuffer> {}

type Held = Arc<Gpu<dyn MTLTexture>>;

/// What the presenter keeps of a frame of the title.
#[derive(Clone)]
struct Picture {
    scene: Held,
    interface: Option<Held>,
    flow: Option<Held>,
}

impl Shot for Picture {
    fn age(&mut self) {
        self.interface = None;
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Role {
    Scene,
    Interface,
    Motion,
    Depth,
    Flow,
}

/// The picture taken last, while the next one's motion vectors may be held against it: only on the
/// queue that made it, which runs one after the other.
struct Last {
    number: u64,
    queue: usize,
    scene: Held,
    flow: Held,
}

/// The title's motion vectors and depth as its upscaler read them, and the part of both, from the
/// upper left corner, that it drew into.
struct Drawn {
    planes: [Held; 2],
    size: [usize; 2],
}

/// The textures the title's side writes. One nobody else holds is free.
#[derive(Default)]
struct Pool(Mutex<Vec<(Role, Held)>>);

/// Mean and most of some times.
#[derive(Clone, Copy, Default)]
struct Spread {
    count: u32,
    sum: f64,
    most: f64,
}

/// What happened since the last line of the log.
#[derive(Default)]
struct Tally {
    drawn: u32,
    /// Of those, carried to another moment, and with the help of the picture before.
    carried: u32,
    helped: u32,
    /// How far they were carried (steps of the title): sum, and the ends.
    ahead: [f64; 3],
    left_out: u32,
    failed: u32,
    /// On the GPU: taking a picture, drawing one, and how long one drawn waited for its turn.
    take: Spread,
    draw: Spread,
    wait: Spread,
    fit: Option<Fit>,
    /// Of the texels looked at that were not outside before: the share whose movement does not
    /// explain the title's two pictures, and the shares of them that the picture before hides and
    /// that move by themselves (the rest only looks different), and the share that speaks against the
    /// camera. How many pictures the presenter takes for two shots, and how many it carries by the
    /// camera alone.
    unexplained: [f32; 4],
    shots: u32,
    unlike: u32,
}

/// Where the title's threads leave their pictures.
pub struct Hub {
    clock: Instant,
    board: Board<Picture>,
    pool: Pool,
    planes: Mutex<Kept<Drawn>>,
    last: Mutex<Option<Last>>,
    /// The flow pass, from a depth plane of a colour format and of a depth format.
    flows: [Kernel; 2],
    /// Which of the rules for fast turns apply.
    rules: Rules,
    taken: AtomicU32,
    tally: Mutex<Tally>,
}

static HUB: OnceLock<&'static Hub> = OnceLock::new();

/// The hub, while pictures are shown between the title's frames.
pub fn hub() -> Option<&'static Hub> {
    HUB.get().copied()
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn size_of(t: &ProtocolObject<dyn MTLTexture>) -> [usize; 2] {
    [t.width(), t.height()]
}

fn texture(
    dev: &ProtocolObject<dyn MTLDevice>,
    format: MTLPixelFormat,
    [width, height]: [usize; 2],
    usage: MTLTextureUsage,
) -> Option<Held> {
    // SAFETY: a plain two-dimensional descriptor; Metal validates it at creation.
    let d = unsafe {
        MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
            format, width, height, false,
        )
    };
    d.setStorageMode(MTLStorageMode::Private);
    d.setUsage(usage);
    dev.newTextureWithDescriptor(&d).map(|t| Arc::new(Gpu(t)))
}

impl Pool {
    /// A free texture of this kind, or a new one; none while [`MOST`] are in use.
    fn lease(
        &self,
        dev: &ProtocolObject<dyn MTLDevice>,
        role: Role,
        format: MTLPixelFormat,
        size: [usize; 2],
    ) -> Option<Held> {
        let mut all = lock(&self.0);
        let fits = |t: &Held| t.0.pixelFormat() == format && size_of(&t.0) == size;
        // The title changed its resolution: what is left of the old one goes as it comes free.
        all.retain_mut(|(r, t)| *r != role || fits(t) || Arc::get_mut(t).is_none());
        let mut of_role = all.iter_mut().filter(|(r, _)| *r == role);
        let free =
            of_role.find_map(|(_, t)| (fits(t) && Arc::get_mut(t).is_some()).then(|| t.clone()));
        if free.is_some() || all.iter().filter(|(r, _)| *r == role).count() >= MOST {
            return free;
        }
        let usage = match role {
            Role::Flow => MTLTextureUsage::ShaderRead | MTLTextureUsage::ShaderWrite,
            _ => MTLTextureUsage::ShaderRead,
        };
        let made = texture(dev, format, size, usage)?;
        tracing::info!(?role, ?format, ?size, "smooth: a texture");
        all.push((role, made.clone()));
        Some(made)
    }
}

fn is_depth(format: MTLPixelFormat) -> bool {
    matches!(
        format,
        MTLPixelFormat::Depth32Float
            | MTLPixelFormat::Depth32Float_Stencil8
            | MTLPixelFormat::Depth16Unorm
    )
}

/// The whole first level of `from` into `to`, of the same format and size.
fn copy(
    e: &ProtocolObject<dyn MTLBlitCommandEncoder>,
    from: &ProtocolObject<dyn MTLTexture>,
    to: &Held,
) {
    // SAFETY: level 0 of slice 0 of two textures of one format and size.
    unsafe {
        e.copyFromTexture_sourceSlice_sourceLevel_toTexture_destinationSlice_destinationLevel_sliceCount_levelCount(
            from, 0, 0, &to.0, 0, 0, 1, 1,
        );
    }
}

fn set_bytes<T: Copy>(e: &ProtocolObject<dyn MTLComputeCommandEncoder>, values: &[T], at: usize) {
    // SAFETY: the bytes of `values`, a few dozen, copied before the call returns.
    unsafe { e.setBytes_length_atIndex(NonNull::from(values).cast(), size_of_val(values), at) };
}

fn set_texture(e: &ProtocolObject<dyn MTLComputeCommandEncoder>, t: &Held, at: usize) {
    // SAFETY: a live texture in a slot the kernels read or write it from.
    unsafe { e.setTexture_atIndex(Some(&t.0), at) };
}

/// One thread for each of `size` cells.
fn dispatch(e: &ProtocolObject<dyn MTLComputeCommandEncoder>, [width, height]: [usize; 2]) {
    let group = if height > 1 { [8, 8] } else { [64, 1] };
    let size = |[width, height]: [usize; 2]| MTLSize {
        width,
        height,
        depth: 1,
    };
    e.dispatchThreads_threadsPerThreadgroup(size([width, height]), size(group));
}

fn kernel(
    dev: &ProtocolObject<dyn MTLDevice>,
    library: &ProtocolObject<dyn MTLLibrary>,
    name: &str,
) -> Result<Kernel, String> {
    let f = library
        .newFunctionWithName(&NSString::from_str(name))
        .ok_or_else(|| format!("no {name}"))?;
    dev.newComputePipelineStateWithFunction_error(&f)
        .map_err(|e| format!("{name}: {}", e.localizedDescription()))
}

/// The flow pass: `planes` are the motion vectors and the depth of the picture `scene`, `older` the
/// picture before it and its flow, of the same size, if there is one.
fn encode_flow(
    e: &ProtocolObject<dyn MTLComputeCommandEncoder>,
    flows: &[Kernel; 2],
    (planes, scene): (&[Held; 2], &Held),
    older: Option<[&Held; 2]>,
    flow: &Held,
    (before, depth, rules): (&Warp, [f32; 2], Rules),
) {
    e.setComputePipelineState(&flows[usize::from(is_depth(planes[1].0.pixelFormat()))]);
    // Without one before, its slots hold something else: none may be empty, and it is not read.
    let [was, its] = older.unwrap_or([scene, &planes[0]]);
    let bound = [&planes[0], &planes[1], flow, scene, was, its];
    for (i, t) in bound.into_iter().enumerate() {
        set_texture(e, t, i);
    }
    let mut words = before.words().to_vec();
    let compared = f32::from(u8::from(older.is_some()));
    words.extend([depth[0], depth[1], compared, rules.sum() as f32]);
    set_bytes(e, &words, 0);
    dispatch(e, size_of(&flow.0));
}

impl Spread {
    fn note(&mut self, seconds: f64) {
        if seconds.is_finite() && seconds >= 0.0 {
            self.count += 1;
            self.sum += seconds;
            self.most = self.most.max(seconds);
        }
    }

    /// Mean and most, in milliseconds.
    fn ms(&self) -> [f64; 2] {
        [self.sum / f64::from(self.count.max(1)), self.most].map(|s| (s * 1e5).round() / 100.0)
    }
}

/// Rows of a flow texture on their way back to the CPU.
struct Sample {
    rows: Gpu<dyn MTLBuffer>,
    size: [usize; 2],
    used: Warp,
    judged: Warp,
}

impl Sample {
    fn copy(
        m: &Metal,
        cb: &ProtocolObject<dyn MTLCommandBuffer>,
        flow: &Held,
        of: &FlowOf,
    ) -> Option<Sample> {
        let judged = of.judged?;
        let size = size_of(&flow.0);
        let bytes = size[0] * size_of_val(&[0u16; 4]);
        let rows = m
            .dev
            .newBufferWithLength_options(bytes * ROWS, MTLResourceOptions::StorageModeShared)?;
        let e = Encoding::new(cb.blitCommandEncoder()?);
        for i in 0..ROWS {
            let origin = MTLOrigin {
                x: 0,
                y: row(i, size[1]),
                z: 0,
            };
            let one = MTLSize {
                width: size[0],
                height: 1,
                depth: 1,
            };
            // SAFETY: a row inside the texture, 8 bytes a texel, into its place in the buffer.
            unsafe {
                e.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toBuffer_destinationOffset_destinationBytesPerRow_destinationBytesPerImage(
                    &flow.0, 0, 0, origin, one, &rows, bytes * i, bytes, bytes,
                );
            }
        }
        e.end();
        Some(Sample {
            rows: Gpu(rows),
            size,
            used: of.before,
            judged,
        })
    }

    /// Once the GPU has written them: what they say of the camera, and of those that were not
    /// outside before the share whose movement does not explain the pictures, the share the picture
    /// before hides, the share that moves by itself and is not explained, and the share that speaks
    /// against the camera.
    fn fit(&self, rules: Rules) -> (Option<Fit>, [f32; 4]) {
        let [width, height] = self.size;
        let rows = self.rows.0.contents().cast::<[u16; 4]>();
        // SAFETY: the shared buffer holds `ROWS` rows of texels of four 16-bit floats and nothing
        // writes it any more.
        let texels = unsafe { std::slice::from_raw_parts(rows.as_ptr(), width * ROWS) };
        let middle = |at: usize, of: usize| (at as f32 + 0.5) / of as f32;
        let flows = texels.iter().enumerate().map(|(i, t)| {
            let p = [
                middle(i % width, width),
                middle(row(i / width, height), height),
            ];
            (p, Flow::of(t.map(half)))
        });
        // As `Field::asked` counts them.
        let size = self.size.map(|n| n as i32);
        let edge = i32::from(rules.there);
        let inside = flows.clone().filter(|(p, flow)| {
            let (was, grown) = self.used.lands(*p, *flow);
            let cell = [0, 1].map(|i| (was[i] * size[i] as f32).floor() as i32);
            grown > 0.0 && (0..2).all(|i| (edge..size[i] - edge).contains(&cell[i]))
        });
        let (mut all, mut not, mut hidden, mut moving, mut against) = (0, 0, 0, 0, 0);
        for (_, flow) in inside {
            against += i32::from(flow.against(size));
            all += 1;
            not += i32::from(!flow.explained());
            hidden += i32::from(flow.hidden);
            moving += i32::from(!flow.hidden && !flow.explained() && flow.moves(size) > 0.0);
        }
        let fit = fit(flows, size, &self.used, &self.judged);
        (
            fit,
            [not, hidden, moving, against].map(|n| n as f32 / all.max(1) as f32),
        )
    }
}

impl Hub {
    fn now(&self) -> f64 {
        self.clock.elapsed().as_secs_f64()
    }

    /// The title recorded its upscaler, for a picture seen from `view`. Returns the number its
    /// planes go by.
    pub fn recorded(&self, view: Option<View>) -> u64 {
        self.board.recorded(view)
    }

    /// The title submitted the recording that keeps the planes `number`.
    pub fn submitted(&self, number: u64) {
        self.board.submitted(number);
    }

    /// The title handed a frame over (its PresentX): the number it goes by.
    pub fn handed_over(&self) -> u64 {
        self.board.handed_over(self.now())
    }

    /// The present of frame `number` follows what is accepted already.
    pub fn accept(&self, number: u64) {
        self.board.accept(number);
    }

    /// It was not presented after all.
    pub fn refuse(&self, number: u64) {
        self.board.refuse(number);
    }

    /// Copies the planes `number` (the motion vectors and the depth the title's upscaler reads), of
    /// which it drew into `drawn` (`None`: all), with `e` in the title's own order.
    pub(crate) fn keep_planes(
        &self,
        dev: &ProtocolObject<dyn MTLDevice>,
        e: &ProtocolObject<dyn MTLBlitCommandEncoder>,
        number: u64,
        [motion, depth]: [&ProtocolObject<dyn MTLTexture>; 2],
        drawn: Option<[usize; 2]>,
    ) {
        let lease = |role, t: &ProtocolObject<dyn MTLTexture>| {
            self.pool.lease(dev, role, t.pixelFormat(), size_of(t))
        };
        let (Some(to), Some(under)) = (lease(Role::Motion, motion), lease(Role::Depth, depth))
        else {
            return;
        };
        copy(e, motion, &to);
        copy(e, depth, &under);
        let (a, b) = (size_of(motion), size_of(depth));
        let both = [a[0].min(b[0]), a[1].min(b[1])];
        let size = drawn.map_or(both, |d| [d[0].min(both[0]), d[1].min(both[1])]);
        let planes = [to, under];
        lock(&self.planes).keep(number, Drawn { planes, size });
    }

    /// Takes the picture `sources` (the title's scene, then its interface) after the work already
    /// submitted to `queue`. `hidden`: nobody sees the window.
    pub(crate) fn take(
        &'static self,
        m: &Metal,
        queue: &Queue,
        sources: &[&Texture],
        hidden: bool,
    ) -> Result<(), String> {
        let taken = self.board.take(self.now());
        let number = taken.number;
        // The picture before this one, unless one was left out between them.
        let last = lock(&self.last).take();
        let flow = taken
            .flow
            .and_then(|of| Some((of, lock(&self.planes).take(of.planes)?)));
        if hidden {
            return Ok(());
        }
        let _cpu = frame_time::CpuScope::new();
        let lease = |role, t: &ProtocolObject<dyn MTLTexture>| {
            self.pool.lease(&m.dev, role, t.pixelFormat(), size_of(t))
        };
        // What is copied where: the scene, then the interface if the title shows one.
        let mut copies = Vec::with_capacity(2);
        for (source, role) in sources.iter().zip([Role::Scene, Role::Interface]) {
            let from = source.view_without_srgb(m);
            let Some(to) = lease(role, &from) else {
                lock(&self.tally).left_out += 1;
                return Ok(());
            };
            copies.push((from, to));
        }
        let scene = copies.first().ok_or("nothing to present")?.1.clone();
        let interface = copies.get(1).map(|c| c.1.clone());
        let flow = flow.and_then(|(of, Drawn { planes, size })| {
            let format = MTLPixelFormat::RGBA16Float;
            let flow = self.pool.lease(&m.dev, Role::Flow, format, size)?;
            Some((of, planes, flow))
        });
        if flow.is_none() {
            self.board.not_carried(number);
        }
        let on = std::ptr::from_ref(&*queue.0).cast::<()>() as usize;
        let older = last.filter(|l| {
            let fits = |f: &(_, _, Held)| size_of(&f.2.0) == size_of(&l.flow.0);
            l.number + 1 == number && l.queue == on && flow.as_ref().is_some_and(fits)
        });
        autoreleasepool(|_| {
            let cb = queue.0.commandBuffer().ok_or("no command buffer")?;
            cb.setLabel(Some(&NSString::from_str("smooth: take")));
            let e = Encoding::new(cb.blitCommandEncoder().ok_or("no blit encoder")?);
            // After the title's last pass, whatever Metal sees of what that wrote. The title's next
            // one does not wait for this: it draws its next picture elsewhere.
            if let Some((fence, begun)) = queue.6.get()
                && begun.get()
            {
                e.waitForFence(fence);
            }
            for (from, to) in &copies {
                copy(&e, from, to);
            }
            e.end();
            let mut sample = None;
            if let Some((of, planes, flow)) = &flow {
                let e = Encoding::new(cb.computeCommandEncoder().ok_or("no compute encoder")?);
                let older = older.as_ref().map(|l| [&l.scene, &l.flow]);
                let way = (&of.before, of.depth, self.rules);
                encode_flow(&e, &self.flows, (planes, &scene), older, flow, way);
                e.end();
                if self.taken.fetch_add(1, Relaxed).is_multiple_of(JUDGE_EVERY) {
                    sample = Sample::copy(m, &cb, flow, of);
                }
            }
            // The planes are free for another frame once this one's flow is made.
            let (planes, flow) = flow.map(|(_, planes, flow)| (planes, flow)).unzip();
            *lock(&self.last) = flow.clone().map(|flow| Last {
                number,
                queue: on,
                scene: scene.clone(),
                flow,
            });
            let picture = Picture {
                scene,
                interface,
                flow,
            };
            let timing = frame_time::start().map(frame_time::GpuSubmission::begin);
            let done = RcBlock::new(move |cb: NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
                let _ = (&planes, &older);
                // SAFETY: Metal passes the command buffer that completed.
                let cb = unsafe { cb.as_ref() };
                let (from, to) = (cb.GPUStartTime(), cb.GPUEndTime());
                if let Some(timing) = &timing {
                    frame_time::present_completed(timing, from, to);
                }
                if cb.status() != MTLCommandBufferStatus::Completed {
                    lock(&self.tally).failed += 1;
                    return;
                }
                self.board.arrived(self.now(), number, picture.clone());
                let told = sample.as_ref().map(|s| s.fit(self.rules));
                let fit = told.and_then(|t| t.0);
                if let Some(fit) = fit {
                    self.board.judge(fit);
                }
                let mut tally = lock(&self.tally);
                tally.take.note(to - from);
                tally.fit = fit.or(tally.fit);
                tally.unexplained = told.map_or(tally.unexplained, |t| t.1);
                // As `Field::shots` takes them, by the rows looked at.
                let explained = told.map(|t| 1.0 - t.1[0]);
                let two = if self.rules.camera {
                    TWO_SHOTS
                } else {
                    ONE_SHOT
                };
                let wrong = told.is_some_and(|t| t.1[3] > CONTRADICTS) && self.rules.camera;
                let unlike = explained.is_some_and(|e| e < ONE_SHOT);
                let flat = explained.is_some_and(|e| e < two) || unlike && wrong;
                tally.shots += u32::from(flat);
                tally.unlike += u32::from(unlike && !flat);
            });
            // SAFETY: Metal keeps the block until it has run.
            unsafe { cb.addCompletedHandler(&*done as *const _ as *mut _) };
            crate::wire_ready::present();
            cb.commit();
            Ok(())
        })
    }

    /// The line of the log.
    fn say(&self) {
        let t = std::mem::take(&mut *lock(&self.tally));
        let state = self.board.state();
        let hundredths = |v: f64| (v * 100.0).round() / 100.0;
        let ahead = [
            t.ahead[0] / f64::from(t.carried.max(1)),
            t.ahead[1],
            t.ahead[2],
        ]
        .map(hundredths);
        let [interval, lead] = state
            .means
            .map_or([0.0; 2], |(i, l)| [i, l].map(|s| (s * 1e3).round()));
        let fit = t.fit.map_or([0.0; 2], |f| [f.moved, f.left]);
        tracing::info!(
            drawn = t.drawn, carried = t.carried, helped = t.helped, ?ahead,
            title_frames = state.counts.frames, cuts = state.counts.cuts, no_planes = state.counts.flat,
            left_out = t.left_out, failed = t.failed, flat = state.flat,
            interval_ms = interval, lead_ms = lead,
            camera = state.believed, moved_px = fit[0], unexplained_px = fit[1], follow_m = state.follow,
            unlike_percent = (t.unexplained[0] * 100.0).round(), hidden_percent = (t.unexplained[1] * 100.0).round(),
            moving_percent = (t.unexplained[2] * 100.0).round(),
            against_percent = (t.unexplained[3] * 100.0).round(), two_shots = t.shots, by_camera = t.unlike,
            draw_ms = ?t.draw.ms(), wait_ms = ?t.wait.ms(), take_ms = ?t.take.ms(),
            "smooth: shown"
        );
    }
}

fn make(m: &Metal, layer: &CAMetalLayer, settings: Settings, rules: Rules) -> Result<(), String> {
    let library = m
        .dev
        .newLibraryWithSource_options_error(&NSString::from_str(shader::SOURCE), None);
    let library = library.map_err(|e| e.localizedDescription().to_string())?;
    let flows = [
        kernel(&m.dev, &library, "smooth_flow")?,
        kernel(&m.dev, &library, "smooth_flow_depth")?,
    ];
    // As long as the process, as the title's surface is.
    let hub: &'static Hub = Box::leak(Box::new(Hub {
        clock: Instant::now(),
        board: Board::new(settings.per_second, settings.behind, FOLLOW),
        pool: Pool::default(),
        planes: Mutex::default(),
        last: Mutex::default(),
        flows,
        rules,
        taken: AtomicU32::new(0),
        tally: Mutex::default(),
    }));
    // The longest step of the title's world in a frame: what a slow frame turns its camera for.
    let step = baremetal_core::switches::WORLD_STEP_MS.var().ok();
    let step = step.and_then(|ms| ms.trim().parse::<f64>().ok());
    let step = step.filter(|ms| *ms > 0.0).map_or(STEP[1], |ms| ms / 1.0e3);
    hub.board.rule(rules, step);
    turn::start(settings.late, step);
    let turner = late::Turner::new(&m.dev, settings.late, layer.pixelFormat());
    screen::spawn(hub, m, layer, library, settings.per_second, turner)?;
    // Only now that there is somebody to show them do the title's pictures go there.
    let _ = HUB.set(hub);
    Ok(())
}

/// Starts the presenter for `layer` if `BAREMETAL_SMOOTH` asks for it. When something of it cannot be
/// made, the title's pictures are presented as without it. `hdr`: the title may show pictures the
/// shader does not know.
pub(crate) fn start(m: &Metal, layer: &CAMetalLayer, hdr: bool) {
    let asked = baremetal_core::switches::SMOOTH.var().unwrap_or_default();
    let turns = baremetal_core::switches::SMOOTH_TURNS
        .var()
        .unwrap_or_default();
    let made = Settings::parse(&asked).and_then(|settings| match settings {
        Some(_) if hdr => Err("not with BAREMETAL_REPORT_HDR".into()),
        Some(settings) if HUB.get().is_none() => {
            let rules = Rules::parse(&turns)?;
            make(m, layer, settings, rules).map(|()| Some((settings, rules)))
        }
        _ => Ok(None),
    });
    match made {
        Ok(None) => {}
        Ok(Some((settings, rules))) => {
            tracing::info!(
                ?settings,
                ?rules,
                "smooth: pictures between the title's frames"
            )
        }
        Err(error) => tracing::error!(%error, "smooth: off"),
    }
}
