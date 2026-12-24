//! `BAREMETAL_OWN_LIGHT`: compiles the Metal source of a plan and encodes its passes
//! (`baremetal_backend::own_light`; `docs/switches/BAREMETAL_OWN_LIGHT.md` has the file).
//!
//! The source comes from a file, so nothing about it is taken on trust: what a function expects at
//! each index is read from its reflection and compared with what the plan gives it, before the
//! title's work is left out ([`Metal::check_own_pass`]) and again when the pass is encoded. Compiling is
//! done on threads of its own; until it is done the check says so and the title draws as ever.

use super::*;
use baremetal_backend::own_light::{Blend, CONTROL, Grid, Image, Load, Origin, OwnPass, Run};
use objc2_foundation::{NSArray, NSString};
use std::sync::{Arc, OnceLock};

type RawTexture = Retained<ProtocolObject<dyn MTLTexture>>;
type Library = Retained<ProtocolObject<dyn MTLLibrary>>;
/// Something a thread makes.
type Job<T> = Arc<OnceLock<Result<T, String>>>;

/// The vertex function of a draw that names none: one triangle over the whole target. `uv` is 0, 0
/// in the upper left corner and 1, 1 in the lower right one.
const VERTEX: &str = "#include <metal_stdlib>
struct OwnCorner { float4 at [[position]]; float2 uv [[user(uv)]]; };
vertex OwnCorner own_corner(uint n [[vertex_id]]) {
    float2 uv = float2((n << 1) & 2, n & 2);
    return { float4(uv.x * 2 - 1, 1 - uv.y * 2, 0, 1), uv };
}";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    Float,
    Uint,
    Int,
}

/// A texture a function expects.
#[derive(Clone, Copy, Debug)]
struct Expected {
    index: usize,
    kind: MTLTextureType,
    depth: bool,
    class: Class,
    /// It writes it, and reads it too.
    writes: bool,
    both: bool,
}

/// What a function expects to be bound.
#[derive(Clone, Debug, Default)]
struct Expects {
    textures: Vec<Expected>,
    /// By index: the bytes it reads at least.
    buffers: Vec<(usize, usize)>,
    /// Something this host binds nothing for.
    other: Option<String>,
}

#[derive(Clone)]
enum State {
    Kernel(Retained<ProtocolObject<dyn MTLComputePipelineState>>, Expects),
    Draw(Retained<ProtocolObject<dyn MTLRenderPipelineState>>, Expects),
}

/// What a pipeline is made from, besides the source.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    vertex: Option<String>,
    function: String,
    /// Of a draw: how it blends, and its targets' indices and formats.
    draw: Option<(Blend, Vec<(usize, usize)>)>,
}

#[derive(Default)]
pub(crate) struct Own {
    text: Arc<str>,
    /// The source's library and [`VERTEX`]'s.
    library: Option<Job<[Library; 2]>>,
    states: FastMap<Key, Job<State>>,
    images: FastMap<Image, RawTexture>,
}

/// Runs `make` on a thread; what it cannot make is logged there, once.
fn job<T: Send + Sync + 'static>(what: String, make: impl FnOnce() -> Result<T, String> + Send + 'static) -> Job<T> {
    let job = Job::default();
    let out = job.clone();
    let run = move || {
        let made = make();
        match &made {
            Ok(_) => tracing::info!("own light: {what} is ready"),
            Err(e) => tracing::warn!("own light: {what} cannot be used, the title draws as without it: {e}"),
        }
        let _ = out.set(made);
    };
    if let Err(e) = std::thread::Builder::new().name("own light compile".into()).spawn(run) {
        let _ = job.set(Err(e.to_string()));
    }
    job
}

fn compile(dev: &ProtocolObject<dyn MTLDevice>, text: &str) -> Result<Library, String> {
    dev.newLibraryWithSource_options_error(&NSString::from_str(text), Some(&MTLCompileOptions::new()))
        .map_err(|e| e.localizedDescription().to_string())
}

/// What the bindings of a function say it expects.
fn expects(bindings: &NSArray<ProtocolObject<dyn MTLBinding>>) -> Expects {
    let mut out = Expects::default();
    for b in bindings {
        if !b.isUsed() {
            continue;
        }
        let index = b.index();
        // SAFETY (both): the protocol a binding of that type has, as Metal documents it.
        match b.r#type() {
            MTLBindingType::Texture => {
                let t: &ProtocolObject<dyn MTLTextureBinding> = unsafe { &*std::ptr::from_ref(&*b).cast() };
                let class = match t.textureDataType() {
                    MTLDataType::UInt | MTLDataType::UShort => Class::Uint,
                    MTLDataType::Int | MTLDataType::Short => Class::Int,
                    _ => Class::Float,
                };
                if t.arrayLength() > 1 {
                    out.other = Some(format!("an array of textures at {index}"));
                }
                let access = b.access();
                out.textures.push(Expected {
                    index,
                    kind: t.textureType(),
                    depth: t.isDepthTexture(),
                    class,
                    writes: access != MTLBindingAccess::ReadOnly,
                    both: access == MTLBindingAccess::ReadWrite,
                });
            }
            MTLBindingType::Buffer => {
                let t: &ProtocolObject<dyn MTLBufferBinding> = unsafe { &*std::ptr::from_ref(&*b).cast() };
                out.buffers.push((index, t.bufferDataSize()));
            }
            MTLBindingType::Sampler => out.other = Some(format!("a sampler at {index} (write it into the source as a constexpr sampler)")),
            _ => out.other = Some(format!("\"{}\" at {index}, which is neither a texture nor a buffer", b.name())),
        }
    }
    out
}

fn function(library: &Library, name: &str) -> Result<Retained<ProtocolObject<dyn MTLFunction>>, String> {
    let found = library.newFunctionWithName(&NSString::from_str(name));
    found.ok_or_else(|| format!("the source has no function {name}"))
}

fn make_state(dev: &ProtocolObject<dyn MTLDevice>, [source, ours]: &[Library; 2], key: &Key) -> Result<State, String> {
    let shader = function(source, &key.function)?;
    let options = MTLPipelineOption::BindingInfo | MTLPipelineOption::BufferTypeInfo;
    let Some((blend, targets)) = &key.draw else {
        if shader.functionType() != MTLFunctionType::Kernel {
            return Err(format!("{} is no kernel", key.function));
        }
        let mut info = None;
        // SAFETY: a kernel of the library just made; what it expects is checked against the plan.
        let state = unsafe { dev.newComputePipelineStateWithFunction_options_reflection_error(&shader, options, Some(&mut info)) };
        let state = state.map_err(|e| e.localizedDescription().to_string())?;
        return Ok(State::Kernel(state, expects(&info.ok_or("no reflection")?.bindings())));
    };
    if shader.functionType() != MTLFunctionType::Fragment {
        return Err(format!("{} is no fragment function", key.function));
    }
    let vertex = match &key.vertex {
        Some(name) => function(source, name)?,
        None => function(ours, "own_corner")?,
    };
    let desc = MTLRenderPipelineDescriptor::new();
    desc.setLabel(Some(&NSString::from_str(&key.function)));
    desc.setVertexFunction(Some(&vertex));
    desc.setFragmentFunction(Some(&shader));
    for &(index, format) in targets {
        // SAFETY: an index below 8 (`Plan::parse`).
        let a = unsafe { desc.colorAttachments().objectAtIndexedSubscript(index) };
        a.setPixelFormat(MTLPixelFormat(format));
        use MTLBlendFactor as F;
        // Colour, then alpha: source and destination. Only what is added touches the target's alpha.
        let [from, to, from_alpha, to_alpha] = match blend {
            Blend::None => continue,
            Blend::Add => [F::One, F::One, F::One, F::One],
            Blend::Over => [F::SourceAlpha, F::OneMinusSourceAlpha, F::Zero, F::One],
            Blend::Multiply => [F::DestinationColor, F::Zero, F::Zero, F::One],
        };
        a.setBlendingEnabled(true);
        a.setSourceRGBBlendFactor(from);
        a.setDestinationRGBBlendFactor(to);
        a.setSourceAlphaBlendFactor(from_alpha);
        a.setDestinationAlphaBlendFactor(to_alpha);
    }
    let mut info = None;
    let state = dev.newRenderPipelineStateWithDescriptor_options_reflection_error(&desc, options, Some(&mut info));
    let state = state.map_err(|e| e.localizedDescription().to_string())?;
    let info = info.ok_or("no reflection")?;
    let mut expects = expects(&info.fragmentBindings());
    if info.vertexBindings().iter().any(|b| b.isUsed() && b.isArgument()) {
        expects.other = Some("something bound to the vertex function".into());
    }
    Ok(State::Draw(state, expects))
}

/// A texture as the function expects it: itself, or its first slice, or itself as an array of one.
fn fitted(t: &RawTexture, kind: MTLTextureType) -> Result<RawTexture, String> {
    let has = t.textureType();
    if has == kind {
        return Ok(t.clone());
    }
    let flat = [MTLTextureType::Type2D, MTLTextureType::Type2DArray];
    if !flat.contains(&has) || !flat.contains(&kind) {
        return Err(format!("the function expects a texture of {kind:?}, the title's is {has:?}"));
    }
    // SAFETY: all of its levels, and its first slice.
    unsafe {
        t.newTextureViewWithPixelFormat_textureType_levels_slices(
            t.pixelFormat(),
            kind,
            NSRange::new(0, t.mipmapLevelCount()),
            NSRange::new(0, 1),
        )
    }
    .ok_or_else(|| "no view of the texture's first slice".into())
}

fn class(format: MTLPixelFormat) -> Class {
    use MTLPixelFormat as P;
    match format {
        P::R8Uint | P::RG8Uint | P::RGBA8Uint | P::R16Uint | P::RG16Uint | P::RGBA16Uint | P::R32Uint | P::RG32Uint | P::RGBA32Uint
        | P::RGB10A2Uint | P::Stencil8 | P::X32_Stencil8 => Class::Uint,
        P::R8Sint | P::RG8Sint | P::RGBA8Sint | P::R16Sint | P::RG16Sint | P::RGBA16Sint | P::R32Sint | P::RG32Sint | P::RGBA32Sint => Class::Int,
        _ => Class::Float,
    }
}

/// Whether one binding may read and write a texture of `format` (the second tier, which every
/// Apple GPU since the A11 has).
fn reads_and_writes(format: MTLPixelFormat) -> bool {
    use MTLPixelFormat as P;
    matches!(
        format,
        P::R32Float | P::R32Uint | P::R32Sint | P::RGBA32Float | P::RGBA32Uint | P::RGBA32Sint | P::RGBA16Float | P::RGBA16Uint
            | P::RGBA16Sint | P::RGBA8Unorm | P::RGBA8Uint | P::RGBA8Sint | P::R16Float | P::R16Uint | P::R16Sint | P::R8Unorm | P::R8Uint
            | P::R8Sint
    )
}

/// The texture whose memory `t` shows.
fn root_of(t: &RawTexture) -> *const ProtocolObject<dyn MTLTexture> {
    t.parentTexture().map_or(Retained::as_ptr(t), |p| Retained::as_ptr(&p))
}

/// A pass with everything looked up.
struct Ready {
    state: State,
    textures: Vec<(usize, RawTexture)>,
    /// Index, texture, and what it held.
    targets: Vec<(usize, RawTexture, Load)>,
    /// Buffer 0, as long as the function reads it.
    constants: Vec<u32>,
}

impl Metal {
    /// Whether `pass` could be encoded now. The first question about a source starts compiling it.
    pub(super) fn check_own_pass(&self, pass: &OwnPass<Metal>) -> Result<(), String> {
        self.own_ready(pass).map(drop)
    }

    fn own_image_texture(&self, image: &Image) -> Result<RawTexture, String> {
        // SAFETY: a size the plan was checked for.
        let td = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                pixel_format(image.format),
                image.size[0],
                image.size[1],
                false,
            )
        };
        td.setUsage(MTLTextureUsage::ShaderRead | MTLTextureUsage::ShaderWrite | MTLTextureUsage::RenderTarget);
        td.setStorageMode(MTLStorageMode::Private);
        let texture = self.dev.newTextureWithDescriptor(&td).ok_or_else(|| format!("no texture for image {}", image.name))?;
        texture.setLabel(Some(&NSString::from_str(&format!("own light {}", image.name))));
        Ok(texture)
    }

    fn own_ready(&self, pass: &OwnPass<Metal>) -> Result<Ready, String> {
        let (plan, what) = (pass.plan, pass.what());
        let mut own = self.own.borrow_mut();
        let own = &mut *own;
        if own.library.is_none() || own.text != plan.text {
            own.text = plan.text.clone();
            own.states.clear();
            let (dev, text) = (self.dev.clone(), plan.text.clone());
            own.library = Some(job(plan.source.clone().unwrap_or_default(), move || Ok([compile(&dev, &text)?, compile(&dev, VERTEX)?])));
        }
        own.images.retain(|image, _| plan.images.contains(image));
        let mut image = |i: usize| -> Result<RawTexture, String> {
            let image = &plan.images[i];
            if let Some(t) = own.images.get(image) {
                return Ok(t.clone());
            }
            let made = self.own_image_texture(image)?;
            own.images.insert(image.clone(), made.clone());
            Ok(made)
        };
        let mut texture = |from: Origin, title: &Option<Rc<Texture>>| match (from, title) {
            (Origin::Image(i), _) => image(i),
            (_, Some(t)) => Ok(t.tex.clone()),
            _ => Err("a texture was not found".to_owned()),
        };
        let mut targets = Vec::with_capacity(what.targets.len());
        for (arg, title) in what.targets.iter().zip(&pass.targets) {
            let t = texture(arg.from, title)?;
            if !t.usage().contains(MTLTextureUsage::RenderTarget) || is_depth(t.pixelFormat()) {
                return Err(format!("target {} cannot be drawn into ({:?})", arg.index, t.pixelFormat()));
            }
            targets.push((arg.index, t, arg.load));
        }
        let key = match &what.run {
            Run::Kernel { name, .. } => Key { vertex: None, function: name.clone(), draw: None },
            Run::Draw { vertex, fragment, blend } => Key {
                vertex: vertex.clone(),
                function: fragment.clone(),
                draw: Some((*blend, targets.iter().map(|(i, t, _)| (*i, t.pixelFormat().0)).collect())),
            },
        };
        let library = own.library.as_ref().expect("made above");
        let libraries = match library.get() {
            None => return Err("its source is being compiled".into()),
            Some(Err(e)) => return Err(format!("its source does not compile: {e}")),
            Some(Ok(libraries)) => libraries,
        };
        let state = match own.states.get(&key) {
            Some(state) => state,
            None => {
                let (dev, libraries, made) = (self.dev.clone(), libraries.clone(), key.clone());
                let made = job(key.function.clone(), move || make_state(&dev, &libraries, &made));
                own.states.entry(key).or_insert(made)
            }
        };
        let state = match state.get() {
            None => return Err("its pipeline is being made".into()),
            Some(Err(e)) => return Err(e.clone()),
            Some(Ok(state)) => state.clone(),
        };
        let expects = match &state {
            State::Kernel(_, e) | State::Draw(_, e) => e,
        };
        if let Some(other) = &expects.other {
            return Err(format!("the function expects {other}"));
        }
        let mut constants = pass.words.clone();
        for &(index, bytes) in &expects.buffers {
            if index == 0 {
                let given = pass.constants(bytes).ok_or_else(|| format!("the function expects {bytes} bytes of constants, more than a plan has"))?;
                constants = given.into_owned();
            } else if !what.buffers.iter().any(|b| b.index == index) {
                return Err(format!("the function expects {bytes} bytes in buffer {index}, the plan has none there"));
            }
        }
        if let (State::Kernel(state, _), Run::Kernel { group, .. }) = (&state, &what.run)
            && group.iter().product::<usize>() > state.maxTotalThreadsPerThreadgroup()
        {
            return Err(format!("the kernel runs in groups of at most {} threads", state.maxTotalThreadsPerThreadgroup()));
        }
        let mut textures = Vec::with_capacity(expects.textures.len());
        for e in &expects.textures {
            let index = e.index;
            let given = what.textures.iter().zip(&pass.textures).find(|(arg, _)| arg.index == index);
            let (arg, title) = given.ok_or_else(|| format!("the function expects a texture at {index}, the plan has none"))?;
            if title.is_none() && arg.when.is_some_and(|when| !when.uses(&pass.words)) {
                continue;
            }
            let t = texture(arg.from, title)?;
            let format = t.pixelFormat();
            if is_depth(format) != e.depth {
                let (is, not) = if e.depth { ("a depth texture", "is none") } else { ("no depth texture", "is one (depth2d)") };
                return Err(format!("the function expects {is} at {index}, the one there {not}: {format:?}"));
            }
            if class(format) != e.class {
                return Err(format!("the function expects {:?} values at {index}, the texture there is {format:?}", e.class));
            }
            if e.writes && !(arg.write && t.usage().contains(MTLTextureUsage::ShaderWrite)) {
                return Err(format!("the function writes the texture at {index}, which the plan or the title does not allow"));
            }
            if e.both && !reads_and_writes(format) {
                return Err(format!("a kernel cannot read and write {format:?} at {index}: read it through another index"));
            }
            if targets.iter().any(|(_, target, _)| root_of(target) == root_of(&t)) {
                return Err(format!("the draw reads its own target at {index}: take it as [[color(n)]]"));
            }
            textures.push((index, fitted(&t, e.kind)?));
        }
        Ok(Ready { state, textures, targets, constants })
    }

    /// Encodes `pass` into `cb` (no encoder open on it), after everything before it and before
    /// everything after it. A failure is told to [`CONTROL`], which gives the title its work back.
    pub(super) fn encode_own(&self, cb: &ProtocolObject<dyn MTLCommandBuffer>, pass: &OwnPass<Metal>, order: Option<&Order<'_>>) {
        if let Err(e) = self.try_encode_own(cb, pass, order) {
            CONTROL.failed(format!("pass {}: {e}", pass.what().name));
        }
    }

    fn try_encode_own(
        &self,
        cb: &ProtocolObject<dyn MTLCommandBuffer>,
        pass: &OwnPass<Metal>,
        order: Option<&Order<'_>>,
    ) -> Result<(), String> {
        let what = pass.what();
        let ready = self.own_ready(pass)?;
        let label = NSString::from_str(&format!("own light {}", what.name));
        // The address of a title buffer, as an offset into the pool buffer it lies in.
        let offset = |(buffer, at): &(Rc<Buffer>, *const u8)| (*at as usize).wrapping_sub(buffer.base as usize);
        let words: &[u32] = &ready.constants;
        match (&ready.state, &what.run) {
            (State::Kernel(state, _), Run::Kernel { group, grid, .. }) => {
                let grid = match *grid {
                    Grid::Fixed(grid) => grid,
                    Grid::Written(by) => {
                        let first = what.textures.iter().find(|t| t.write).and_then(|t| ready.textures.iter().find(|r| r.0 == t.index));
                        let (_, t) = first.ok_or("the kernel does not use the first texture it is given to write")?;
                        [t.width().div_ceil(by), t.height().div_ceil(by), t.depth().div_ceil(by)]
                    }
                };
                let encoder = cb.computeCommandEncoder().ok_or("no compute encoder")?;
                let e = Encoding::new(encoder);
                e.setLabel(Some(&label));
                if let Some(order) = order {
                    order.wait_compute(&e);
                }
                e.setComputePipelineState(state);
                pass.buffers.iter().for_each(|b| b.0.named());
                // SAFETY: Metal copies the constants. What the function reads at each index was compared
                // with what is bound there; the buffers and textures outlive the encoding, and the
                // command buffer keeps them from then on.
                unsafe {
                    if !words.is_empty() {
                        e.setBytes_length_atIndex(NonNull::from(words).cast(), size_of_val(words), 0);
                    }
                    for (arg, b) in what.buffers.iter().zip(&pass.buffers) {
                        e.setBuffer_offset_atIndex(Some(&b.0.buf), offset(b), arg.index);
                    }
                    for (index, t) in &ready.textures {
                        e.setTexture_atIndex(Some(t), *index);
                    }
                }
                e.dispatchThreads_threadsPerThreadgroup(size(grid), size(*group));
                if let Some(order) = order {
                    order.update_compute(&e);
                }
                e.end();
            }
            (State::Draw(state, _), Run::Draw { .. }) => {
                let desc = MTLRenderPassDescriptor::new();
                for (index, t, load) in &ready.targets {
                    // SAFETY: an index below 8 (`Plan::parse`).
                    let a = unsafe { desc.colorAttachments().objectAtIndexedSubscript(*index) };
                    a.setTexture(Some(t));
                    a.setStoreAction(MTLStoreAction::Store);
                    a.setLoadAction(match load {
                        Load::Load => MTLLoadAction::Load,
                        Load::Any => MTLLoadAction::DontCare,
                        Load::Clear => MTLLoadAction::Clear,
                    });
                }
                let encoder = cb.renderCommandEncoderWithDescriptor(&desc).ok_or("no render encoder")?;
                let e = Encoding::new(encoder);
                e.setLabel(Some(&label));
                if let Some(order) = order {
                    // The usual wait holds the vertices back, and so the fragments behind them.
                    order.wait_render(&e);
                }
                e.setRenderPipelineState(state);
                pass.buffers.iter().for_each(|b| b.0.named());
                // SAFETY: as above.
                unsafe {
                    if !words.is_empty() {
                        e.setFragmentBytes_length_atIndex(NonNull::from(words).cast(), size_of_val(words), 0);
                    }
                    for (arg, b) in what.buffers.iter().zip(&pass.buffers) {
                        e.setFragmentBuffer_offset_atIndex(Some(&b.0.buf), offset(b), arg.index);
                    }
                    for (index, t) in &ready.textures {
                        e.setFragmentTexture_atIndex(Some(t), *index);
                    }
                    e.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, 0, 3);
                }
                if let Some(order) = order {
                    order.update_render(&e);
                }
                e.end();
            }
            _ => return Err("the function is of the other kind".into()),
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "own_pass_tests.rs"]
mod tests;
