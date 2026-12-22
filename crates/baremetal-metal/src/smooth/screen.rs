//! The presenter of `BAREMETAL_SMOOTH`: a thread and a command queue of its own, and a drawable every
//! step of its pacer.

use super::*;
use baremetal_backend::smooth::board::{Next, Stage, present};
use baremetal_backend::smooth::pace::Pacer;
use objc2::Message;
use objc2_quartz_core::{CACurrentMediaTime, CAMetalDrawable};
use std::time::Duration;

/// A line for the log this often.
const SAY: Duration = Duration::from_secs(5);

type Drawing = Retained<ProtocolObject<dyn MTLRenderPipelineState>>;

/// What carrying a picture needs, for flow textures of one size.
struct Grid {
    size: [usize; 2],
    marks: Buffer,
    closed: Buffer,
    /// The way from each cell back to the newest picture, and to the one before.
    ways: [Held; 2],
}

impl Grid {
    fn new(dev: &ProtocolObject<dyn MTLDevice>, size: [usize; 2]) -> Result<Grid, String> {
        let words = size[0] * size[1] * size_of_val(&0u32);
        let buffer = || {
            dev.newBufferWithLength_options(words, MTLResourceOptions::StorageModePrivate)
                .ok_or("no grid")
        };
        let usage = MTLTextureUsage::ShaderRead | MTLTextureUsage::ShaderWrite;
        let way = || texture(dev, MTLPixelFormat::RGBA16Float, size, usage).ok_or("no way texture");
        Ok(Grid {
            size,
            marks: buffer()?,
            closed: buffer()?,
            ways: [way()?, way()?],
        })
    }
}

/// The kernels that carry a picture to another moment.
pub(super) struct Carrier {
    clear: Kernel,
    land: Kernel,
    close: Kernel,
    settle: Kernel,
    grid: Option<Grid>,
}

impl Carrier {
    pub(super) fn new(
        dev: &ProtocolObject<dyn MTLDevice>,
        library: &ProtocolObject<dyn MTLLibrary>,
    ) -> Result<Carrier, String> {
        let kernel = |name: &str| kernel(dev, library, name);
        Ok(Carrier {
            clear: kernel("smooth_clear")?,
            land: kernel("smooth_land")?,
            close: kernel("smooth_close")?,
            settle: kernel("smooth_settle")?,
            grid: None,
        })
    }

    /// The way from each cell back to the picture whose flow this is, into way texture `which`
    /// (returned).
    pub(super) fn encode(
        &mut self,
        dev: &ProtocolObject<dyn MTLDevice>,
        e: &ProtocolObject<dyn MTLComputeCommandEncoder>,
        flow: &Held,
        warp: &Warp,
        which: usize,
    ) -> Result<Held, String> {
        let size = size_of(&flow.0);
        if self.grid.as_ref().is_none_or(|g| g.size != size) {
            self.grid = Some(Grid::new(dev, size)?);
        }
        let grid = self.grid.as_ref().ok_or("no grid")?;
        let buffer = |b: &Buffer, at: usize| {
            // SAFETY: a live buffer of a word a cell, in a slot the kernels index by cell.
            unsafe { e.setBuffer_offset_atIndex(Some(b), 0, at) };
        };
        let words = warp.words();
        e.setComputePipelineState(&self.clear);
        buffer(&grid.marks, 0);
        dispatch(e, [size[0] * size[1], 1]);
        e.setComputePipelineState(&self.land);
        set_texture(e, flow, 0);
        set_bytes(e, &words, 1);
        dispatch(e, size);
        e.setComputePipelineState(&self.close);
        buffer(&grid.closed, 1);
        set_bytes(e, &size.map(|n| n as u32), 2);
        dispatch(e, size);
        e.setComputePipelineState(&self.settle);
        set_texture(e, &grid.ways[which], 1);
        buffer(&grid.closed, 0);
        set_bytes(e, &words, 1);
        dispatch(e, size);
        Ok(grid.ways[which].clone())
    }
}

/// Draws the pictures into the layer's drawables.
struct Screen {
    hub: &'static Hub,
    layer: Retained<CAMetalLayer>,
    dev: Device,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    library: Library,
    carrier: Carrier,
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
        // The way back to the picture, and the picture before it with the way there.
        let (mut ways, mut helper) = (None, None);
        if let Some((warp, flow)) = next.shown.warp.as_ref().zip(shot.flow.as_ref()) {
            let e = Encoding::new(cb.computeCommandEncoder().ok_or("no compute encoder")?);
            ways = Some(self.carrier.encode(&self.dev, &e, flow, warp, 0)?);
            // Both ways are looked up on one grid.
            let older = next
                .older
                .as_ref()
                .and_then(|o| Some((&o.scene, o.flow.as_ref()?)));
            let older = older.filter(|o| size_of(&o.1.0) == size_of(&flow.0));
            if let Some((warp, (scene, flow))) = next.shown.before.as_ref().zip(older) {
                helper = Some((scene, self.carrier.encode(&self.dev, &e, flow, warp, 1)?));
            }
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
        // What the shader does not read this time holds the picture: no slot may be empty.
        let bound = [
            Some(&shot.scene),
            ways.as_ref(),
            helper.as_ref().map(|h| h.0),
            helper.as_ref().map(|h| &h.1),
            shot.interface.as_ref(),
        ];
        for (i, t) in bound.into_iter().enumerate() {
            // SAFETY: a live texture in a slot the shader samples.
            unsafe { e.setFragmentTexture_atIndex(Some(&t.unwrap_or(&shot.scene).0), i) };
        }
        let flag = |on: bool| f32::from(u8::from(on));
        let cells = ways
            .as_ref()
            .map_or([1; 2], |w| size_of(&w.0))
            .map(|n| n as f32);
        let sheet = [
            cells[0],
            cells[1],
            flag(ways.is_some()),
            flag(helper.is_some()),
            flag(shot.interface.is_some()),
            0.0,
            0.0,
            0.0,
        ];
        // SAFETY: the 32 bytes of `Sheet`, copied before the call returns; then three vertices, no
        // vertex buffers.
        unsafe {
            e.setFragmentBytes_length_atIndex(NonNull::from(&sheet).cast(), size_of_val(&sheet), 0);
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
        if ways.is_some() {
            let ahead = f64::from(next.shown.ahead);
            tally.carried += 1;
            tally.helped += u32::from(helper.is_some());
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
) -> Result<(), String> {
    let queue = m.dev.newCommandQueue().ok_or("no command queue")?;
    queue.setLabel(Some(&NSString::from_str("smooth")));
    let mut carrier = Carrier::new(&m.dev, &library)?;
    check::run(&m.dev, &queue, &hub.flows, &mut carrier);
    let mut screen = Screen {
        hub,
        layer: layer.retain(),
        dev: m.dev.clone(),
        queue,
        library,
        carrier,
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
