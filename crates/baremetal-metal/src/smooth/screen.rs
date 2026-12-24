//! The presenter of `BAREMETAL_SMOOTH`: a thread and a command queue of its own, and a drawable every
//! step of its pacer.

use super::*;
use baremetal_backend::smooth::board::{Next, Stage, present};
use baremetal_backend::smooth::pace::Pacer;
use baremetal_backend::smooth::warp::{ASKED, TILE};
use objc2::Message;
use objc2_quartz_core::{CACurrentMediaTime, CAMetalDrawable};
use std::time::Duration;

/// A line for the log this often.
const SAY: Duration = Duration::from_secs(5);

type Drawing = Retained<ProtocolObject<dyn MTLRenderPipelineState>>;

/// What carrying a picture needs, for flow textures of one size.
struct Grid {
    size: [usize; 2],
    /// A word a cell, one after them that counts the texels a movement explains, one for each tile of
    /// `Field::loose`, and one that counts those that speak against the camera.
    marks: Buffer,
    closed: Buffer,
    /// The ways from each cell to the newest picture and to the one before, and what is known of
    /// them.
    ways: [Held; 2],
}

/// The pictures made: finer than what the display shows, and every GPU of Apple's writes it.
const MADE: MTLPixelFormat = MTLPixelFormat::RGB10A2Unorm;

impl Grid {
    fn words([width, height]: [usize; 2]) -> usize {
        let tiles = |cells: usize| cells.div_ceil(TILE as usize);
        width * height + 1 + tiles(width) * tiles(height) + 1
    }

    fn new(dev: &ProtocolObject<dyn MTLDevice>, size: [usize; 2]) -> Result<Grid, String> {
        let words = Grid::words(size) * size_of_val(&0u32);
        let buffer = || {
            dev.newBufferWithLength_options(words, MTLResourceOptions::StorageModePrivate)
                .ok_or("no grid")
        };
        let usage = MTLTextureUsage::ShaderRead | MTLTextureUsage::ShaderWrite;
        let way = |format| texture(dev, format, size, usage).ok_or("no way texture");
        Ok(Grid {
            size,
            marks: buffer()?,
            closed: buffer()?,
            ways: [
                way(MTLPixelFormat::RGBA16Float)?,
                way(MTLPixelFormat::RG16Float)?,
            ],
        })
    }
}

/// The kernels that make a picture for another moment.
pub(super) struct Carrier {
    clear: Kernel,
    ask: Kernel,
    land: Kernel,
    close: Kernel,
    settle: Kernel,
    between: Kernel,
    /// Which of the rules for fast turns apply, as the kernels take it: their sum.
    rule: [f32; 4],
    grid: Option<Grid>,
    made: Option<Held>,
}

/// The title's pictures one is made of.
pub(super) struct Of<'a> {
    pub scene: &'a Held,
    pub flow: &'a Held,
    /// What carries it to the moment shown.
    pub warp: &'a Warp,
    /// What carries it to the camera of the frame before it, as its flow was made with.
    pub back: &'a Warp,
    /// The picture before it, its flow, and what carries this one to that one's camera and that
    /// one to the moment shown.
    pub older: Option<(&'a Held, &'a Held, &'a [Warp; 2])>,
}

impl Carrier {
    pub(super) fn new(
        dev: &ProtocolObject<dyn MTLDevice>,
        library: &ProtocolObject<dyn MTLLibrary>,
        rules: Rules,
    ) -> Result<Carrier, String> {
        let kernel = |name: &str| kernel(dev, library, name);
        Ok(Carrier {
            clear: kernel("smooth_clear")?,
            ask: kernel("smooth_ask")?,
            land: kernel("smooth_land")?,
            close: kernel("smooth_close")?,
            settle: kernel("smooth_settle")?,
            between: kernel("smooth_between")?,
            rule: [rules.sum() as f32, 0.0, 0.0, 0.0],
            grid: None,
            made: None,
        })
    }

    /// The ways from each cell to the pictures (returned): `smooth_settle` says what they hold.
    pub(super) fn encode(
        &mut self,
        dev: &ProtocolObject<dyn MTLDevice>,
        e: &ProtocolObject<dyn MTLComputeCommandEncoder>,
        of: &Of,
    ) -> Result<[Held; 2], String> {
        let size = size_of(&of.flow.0);
        if self.grid.as_ref().is_none_or(|g| g.size != size) {
            self.grid = Some(Grid::new(dev, size)?);
        }
        let grid = self.grid.as_ref().ok_or("no grid")?;
        let words = of.warp.words();
        // Without an older picture its slot holds this one's flow: none may be empty. What a turn
        // brought in is told by the way to the camera before all the same.
        let (its, on) = match of.older {
            Some((_, its, ways)) => (its, ways[1]),
            None => (of.flow, Warp::straight(1.0 + of.warp.ahead)),
        };
        let before = of.back.words();
        e.setComputePipelineState(&self.clear);
        set_buffer(e, &grid.marks, 0);
        dispatch(e, [Grid::words(size), 1]);
        // What the two pictures are to each other, before a texel is sent anywhere: one thread
        // for each texel asked.
        let asked = size.map(|n| (n + ASKED as usize / 2 - 1) / ASKED as usize);
        e.setComputePipelineState(&self.ask);
        set_texture(e, of.flow, 0);
        set_bytes(e, &before, 2);
        set_bytes(e, &self.rule, 3);
        if asked.iter().all(|n| *n > 0) {
            dispatch(e, asked);
        }
        e.setComputePipelineState(&self.land);
        set_texture(e, its, 1);
        set_bytes(e, &words, 1);
        dispatch(e, size);
        e.setComputePipelineState(&self.close);
        set_buffer(e, &grid.closed, 1);
        set_bytes(e, &size.map(|n| n as u32), 2);
        dispatch(e, size);
        e.setComputePipelineState(&self.settle);
        for (i, ways) in grid.ways.iter().enumerate() {
            set_texture(e, ways, 1 + i);
        }
        set_texture(e, its, 3);
        set_buffer(e, &grid.closed, 0);
        set_bytes(e, &words, 1);
        set_bytes(e, &before, 2);
        set_bytes(e, &on.words(), 3);
        set_buffer(e, &grid.marks, 4);
        set_bytes(e, &self.rule, 5);
        dispatch(e, size);
        Ok(grid.ways.clone())
    }

    /// The picture for the moment `of.warp` says (returned), as large as the title's.
    pub(super) fn make(
        &mut self,
        dev: &ProtocolObject<dyn MTLDevice>,
        e: &ProtocolObject<dyn MTLComputeCommandEncoder>,
        of: &Of,
    ) -> Result<Held, String> {
        let ways = self.encode(dev, e, of)?;
        let size = size_of(&of.scene.0);
        let made = self.made.take().filter(|t| size_of(&t.0) == size);
        let usage = MTLTextureUsage::ShaderRead | MTLTextureUsage::ShaderWrite;
        let made = made.or_else(|| texture(dev, MADE, size, usage));
        let made = made.ok_or("no texture for the picture")?;
        e.setComputePipelineState(&self.between);
        // Without the older picture its slot holds the other: none may be empty, and it is not read.
        let older = of.older.map_or(of.scene, |o| o.0);
        let bound = [of.scene, older, &ways[0], &ways[1], &made];
        for (i, t) in bound.into_iter().enumerate() {
            set_texture(e, t, i);
        }
        let grid = self.grid.as_ref().ok_or("no grid")?;
        set_buffer(e, &grid.marks, 0);
        let part = of.older.map_or(1.0, |_| 1.0 + of.warp.ahead);
        let two = f32::from(u8::from(of.older.is_some()));
        let [width, height] = grid.size.map(|n| n as f32);
        set_bytes(e, &[width, height, part, two], 1);
        set_bytes(e, &self.rule, 2);
        dispatch(e, size);
        self.made = Some(made.clone());
        Ok(made)
    }
}

fn set_buffer(e: &ProtocolObject<dyn MTLComputeCommandEncoder>, b: &Buffer, at: usize) {
    // SAFETY: a live buffer of `Grid::words`, in a slot the kernels index within them.
    unsafe { e.setBuffer_offset_atIndex(Some(b), 0, at) };
}

/// Draws the pictures into the layer's drawables.
struct Screen {
    hub: &'static Hub,
    layer: Retained<CAMetalLayer>,
    dev: Device,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    library: Library,
    carrier: Carrier,
    /// Turns each picture by the stick as it is drawn, if asked for (`late.rs`).
    turner: Option<late::Turner>,
    drawings: Vec<(MTLPixelFormat, Drawing)>,
    drawable: Option<Retained<ProtocolObject<dyn CAMetalDrawable>>>,
    /// Seconds from one picture to the next.
    interval: f64,
    said: Instant,
    complained: bool,
}
// SAFETY: made by the thread that starts the presenter and used by the presenter's alone; a layer
// hands out drawables on any thread.
unsafe impl Send for Screen {}

impl Screen {
    fn drawing(&mut self, format: MTLPixelFormat) -> Result<Drawing, String> {
        if let Some((_, made)) = self.drawings.iter().find(|d| d.0 == format) {
            return Ok(made.clone());
        }
        let function = |name: &str| {
            self.library
                .newFunctionWithName(&NSString::from_str(name))
                .ok_or_else(|| format!("no {name}"))
        };
        let d = MTLRenderPipelineDescriptor::new();
        d.setVertexFunction(Some(&*function("smooth_vertex")?));
        d.setFragmentFunction(Some(&*function("smooth_fragment")?));
        // SAFETY: colour attachment 0 always exists.
        unsafe { d.colorAttachments().objectAtIndexedSubscript(0) }.setPixelFormat(format);
        let made = self.dev.newRenderPipelineStateWithDescriptor_error(&d);
        let made = made.map_err(|e| e.localizedDescription().to_string())?;
        self.drawings.push((format, made.clone()));
        Ok(made)
    }

    fn show(&mut self, next: &Next<Picture>) -> Result<(), String> {
        let drawable = self.drawable.take().ok_or("no drawable")?;
        let target = drawable.texture();
        let state = self.drawing(target.pixelFormat())?;
        let cb = self.queue.commandBuffer().ok_or("no command buffer")?;
        cb.setLabel(Some(&NSString::from_str("smooth: show")));
        let shot = &next.shot;
        // The picture for this moment, if it is not one of the title's own.
        let (mut made, mut helped) = (None, false);
        if let Some((warp, flow)) = next.shown.warp.as_ref().zip(shot.flow.as_ref()) {
            // Both are looked up on one grid.
            let fits = |its: &&Held| size_of(&its.0) == size_of(&flow.0);
            let older = next.older.as_ref().zip(next.shown.before.as_ref());
            let of = Of {
                scene: &shot.scene,
                flow,
                warp,
                back: &next.shown.back,
                older: older
                    .and_then(|(o, way)| Some((&o.scene, o.flow.as_ref().filter(fits)?, way))),
            };
            helped = of.older.is_some();
            let e = Encoding::new(cb.computeCommandEncoder().ok_or("no compute encoder")?);
            made = Some(self.carrier.make(&self.dev, &e, &of)?);
            e.end();
        }
        let pass = MTLRenderPassDescriptor::new();
        // SAFETY: colour attachment 0 always exists.
        let a = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
        a.setTexture(Some(&target));
        a.setLoadAction(MTLLoadAction::DontCare);
        a.setStoreAction(MTLStoreAction::Store);
        let e = Encoding::new(
            cb.renderCommandEncoderWithDescriptor(&pass)
                .ok_or("no render encoder")?,
        );
        e.setRenderPipelineState(&state);
        // Without an interface its slot holds the picture: none may be empty.
        let bound = [made.as_ref(), shot.interface.as_ref()];
        for (i, t) in bound.into_iter().enumerate() {
            // SAFETY: a live texture in a slot the shader samples.
            unsafe { e.setFragmentTexture_atIndex(Some(&t.unwrap_or(&shot.scene).0), i) };
        }
        let interface = f32::from(u8::from(shot.interface.is_some()));
        let planes = [interface, 0.0, 0.0, 0.0];
        let (dev, format) = (&self.dev, target.pixelFormat());
        let turner = self.turner.as_mut();
        let turned = turner.is_some_and(|t| t.set(dev, &e, format, next, planes));
        // SAFETY: the 16 bytes of `planes`, copied before the call returns; then three vertices, no
        // vertex buffers.
        unsafe {
            if !turned {
                let bytes = NonNull::from(&planes).cast();
                e.setFragmentBytes_length_atIndex(bytes, size_of_val(&planes), 0);
            }
            e.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, 0, 3);
        }
        e.end();
        let presentable = ProtocolObject::<dyn MTLDrawable>::from_ref(&*drawable);
        let presented = RcBlock::new(|shown: NonNull<ProtocolObject<dyn MTLDrawable>>| {
            // SAFETY: Metal gives the callback the drawable it just presented.
            crate::present::window_drawable(unsafe { shown.as_ref() }.presentedTime());
        });
        // SAFETY: Metal copies the block before returning.
        unsafe { presentable.addPresentedHandler(&*presented as *const _ as *mut _) };
        // Not sooner after the last one: of two that come together only one would be seen.
        cb.presentDrawable_afterMinimumDuration(presentable, self.interval * 0.87);
        let (hub, committed) = (self.hub, CACurrentMediaTime());
        // What it reads stays as it is until it has run.
        let read = (next.shot.clone(), next.older.clone());
        let done = RcBlock::new(move |cb: NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
            let _ = &read;
            // SAFETY: Metal passes the command buffer that completed.
            let cb = unsafe { cb.as_ref() };
            let mut tally = lock(&hub.tally);
            tally.failed += u32::from(cb.status() != MTLCommandBufferStatus::Completed);
            tally.draw.note(cb.GPUEndTime() - cb.GPUStartTime());
            tally.wait.note(cb.GPUStartTime() - committed);
        });
        // SAFETY: Metal keeps the block until it has run.
        unsafe { cb.addCompletedHandler(&*done as *const _ as *mut _) };
        cb.commit();
        let mut tally = lock(&hub.tally);
        tally.drawn += 1;
        if made.is_some() {
            let ahead = f64::from(next.shown.ahead);
            tally.carried += 1;
            tally.helped += u32::from(helped);
            let [sum, from, to] = tally.ahead;
            tally.ahead = [sum + ahead, from.min(ahead), to.max(ahead)];
        }
        Ok(())
    }
}

impl Stage for Screen {
    type Shot = Picture;

    fn now(&self) -> f64 {
        self.hub.now()
    }

    fn ready(&mut self) -> bool {
        // iOS lets no app that is not in front use the GPU.
        if crate::present::window_hidden() || crate::revoked::revoked() {
            self.drawable = None;
            return false;
        }
        if self.drawable.is_none() {
            // Waits up to a second for one the display gives back.
            self.drawable = autoreleasepool(|_| self.layer.nextDrawable());
        }
        self.drawable.is_some()
    }

    fn draw(&mut self, next: Next<Picture>) {
        if let Err(error) = autoreleasepool(|_| self.show(&next))
            && !std::mem::replace(&mut self.complained, true)
        {
            tracing::error!(%error, "smooth: a picture was not shown (said once)");
        }
        if self.said.elapsed() >= SAY {
            self.said = Instant::now();
            self.hub.say();
        }
    }
}

/// Makes what the presenter needs and starts it.
pub(super) fn spawn(
    hub: &'static Hub,
    m: &Metal,
    layer: &CAMetalLayer,
    library: Library,
    per_second: f64,
    turner: Option<late::Turner>,
) -> Result<(), String> {
    let queue = m.dev.newCommandQueue().ok_or("no command queue")?;
    queue.setLabel(Some(&NSString::from_str("smooth")));
    let mut carrier = Carrier::new(&m.dev, &library, hub.rules)?;
    check::run(&m.dev, &queue, &hub.flows, &mut carrier, hub.rules)?;
    let mut screen = Screen {
        hub,
        layer: layer.retain(),
        dev: m.dev.clone(),
        queue,
        library,
        carrier,
        turner,
        drawings: Vec::new(),
        drawable: None,
        interval: 1.0 / per_second,
        said: Instant::now(),
        complained: false,
    };
    // Made now, not with the first picture.
    screen.drawing(layer.pixelFormat())?;
    let presenter = std::thread::Builder::new().name("baremetal smooth".into());
    let presenter = presenter.spawn(move || {
        // Under a millisecond a picture, and late is lost: ahead of the title's own threads.
        baremetal_platform::thread::set_user_interactive();
        present(&hub.board, Pacer::new(per_second), &mut screen);
    });
    presenter.map(drop).map_err(|e| e.to_string())
}
