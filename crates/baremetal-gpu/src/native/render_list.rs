//! A PC run's record of the title's pipeline creations ([`super::compile_list`]) as the
//! descriptions the phone's host would ask Metal for, in the form of the phone's own record
//! (`baremetal_metal::render_record`), so that the render warm-up (`BAREMETAL_RENDER_WARM`) makes
//! pipelines of places the player has not been to. A tool for the PC (`examples/render_list.rs`);
//! nothing of it is in the app.
//!
//! The shaders are translated and the pipeline is described by the code the phone runs
//! (`Title::render_pipe_passes`), over a backend that keeps each description and makes nothing.
//! The translation settings are the environment's, as on the phone: with other `BAREMETAL_*`
//! switches than the phone's the descriptions have other keys, and the phone asks for none of them.

use super::compile_list::{self, Listed};
use super::state::Graphics;
use super::title::{Pipe, Title};
use baremetal_backend::backend::{ComputeBackend, RootLayout, Submission};
use baremetal_backend::resources::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;

/// A description's key and its bytes as the record holds them.
pub type Described = ([u8; 32], Vec<u8>);

/// Keeps the descriptions it is asked for.
#[derive(Default)]
struct Keeper {
    last: RefCell<Option<Described>>,
    dxil: RefCell<HashMap<String, Vec<u8>>>,
    buffers: RefCell<Vec<Box<[u8]>>>,
    libraries: Option<Libraries>,
}

/// The phone's shader libraries: which of those the descriptions need are there.
pub struct Libraries {
    reader: baremetal_metal::msc::Msc,
    have: PathBuf,
    out: PathBuf,
    /// The libraries asked for so far, and whether each was there.
    asked: RefCell<HashMap<String, bool>>,
}

impl Libraries {
    /// The libraries in `have` (a copy of the phone's `library-cache`, or the folder served to it);
    /// one that is not there is noted under `out/missing`, as a phone notes it
    /// (`prebuilt::note_miss`), for `prebake --misses out` to make.
    pub fn new(have: PathBuf, out: PathBuf) -> Result<Libraries, String> {
        let manifest = baremetal_metal::prebuilt::Manifest::read(&have).ok_or("no PREBUILT in the folder of libraries")?;
        manifest.write(&out).map_err(|e| format!("{}: {e}", out.display()))?;
        let reader = baremetal_metal::msc::Msc::prebuilt(&manifest.id, manifest.family, manifest.ios);
        Ok(Libraries { reader, have, out, asked: Default::default() })
    }

    fn ask(&self, dxil: &[u8], layout: Option<&RootLayout>, dual_source: bool, mesh: bool) {
        let name = self.reader.library_name(dxil, layout, dual_source, mesh);
        self.asked.borrow_mut().entry(name).or_insert_with_key(|name| {
            let there = self.have.join(name).is_file();
            if !there {
                baremetal_metal::prebuilt::note_miss(&self.out, name, dxil, layout, dual_source, mesh);
            }
            there
        });
    }
}

/// Describes listed pipelines, one after the other, and collects their translated programs.
pub struct Describer {
    title: Title<Keeper>,
}

impl Describer {
    pub fn new(libraries: Option<Libraries>) -> Self {
        Describer { title: Title::new(Keeper { libraries, ..Default::default() }, Default::default()) }
    }

    /// The names of the libraries the descriptions so far need, and whether each is there.
    pub fn libraries(&self) -> HashMap<String, bool> {
        self.title.host.backend.libraries.as_ref().map(|l| l.asked.borrow().clone()).unwrap_or_default()
    }

    /// The description of `l`, whose containers are in `containers`; the reason if it has none.
    pub fn describe(&mut self, l: &Listed<'_>, containers: &HashMap<String, &[u8]>) -> Result<Described, String> {
        let state = l.state.as_deref().ok_or("no stream")?;
        let graphics = compile_list::graphics_with_inputs(state).ok_or("its input layout does not read")?;
        if !graphics.names_targets() {
            return Err("its targets are the draw's".into());
        }
        let container = |stage: &str| match l.shader(stage) {
            Some(hash) => containers.get(hash).copied().map(Some).ok_or("a container is not listed"),
            None => Ok(None),
        };
        let (vertex, mesh, pixel) = (container("vertex")?, container("mesh")?, container("pixel")?);
        let stages = [vertex, mesh, pixel].iter().flatten().count();
        if stages != l.shaders.len() {
            return Err("other stages".into());
        }
        self.title.host.backend.last.borrow_mut().take();
        let made = match (vertex, mesh) {
            (Some(vertex), None) => self.vertex(vertex, pixel, &graphics)?,
            (None, Some(mesh)) => {
                let linked = crate::pipeline::linked_here(mesh, pixel)?;
                let more: Vec<_> = linked.passes[1..].iter().map(|p| &**p).collect();
                self.title.render_pipe_passes(&linked.passes[0], &more, linked.pixel.as_deref(), &graphics, "listed")
            }
            _ => return Err("no vertex or mesh program".into()),
        };
        match (self.title.host.backend.last.borrow_mut().take(), made) {
            (Some(described), _) => Ok(described),
            // The host keeps the pipelines of one run: the same description was made before.
            (None, Pipe::Render(..)) => Err("the same as one before".into()),
            (None, Pipe::Refused(why)) => Err(why.into()),
            _ => Err("a mesh program the host refuses".into()),
        }
    }

    /// As `glue::make_host_pipe` for a stream with a vertex program.
    fn vertex(&mut self, vertex: &[u8], pixel: Option<&[u8]>, g: &Graphics) -> Result<Pipe<Keeper>, String> {
        let integer = g.color_formats().map_or(0, |c| super::shaders::integer_targets(&c));
        let vs = super::shaders::translate(vertex)?;
        let ps = pixel
            .map(|ps| if integer == 0 { super::shaders::translate(ps) } else { super::shaders::translate_targets(ps, integer) })
            .transpose()?;
        Ok(self.title.render_pipe(&vs, ps.as_ref(), g, "listed"))
    }

    /// The translated programs of the descriptions since the last call, by file name.
    pub fn programs(&mut self) -> HashMap<String, Vec<u8>> {
        self.title.host.backend.dxil.take()
    }
}

impl GraphicsBackend for Keeper {
    type RenderPipeline = ();

    fn create_render_pipeline(&self, d: &RenderPipelineDesc<'_>) -> Result<(), String> {
        let mut dxil = self.dxil.borrow_mut();
        let described = baremetal_metal::render_record::describe(d, &mut |name, bytes| {
            dxil.entry(name).or_insert_with(|| bytes.to_vec());
        });
        if let Some(libraries) = &self.libraries {
            // As `gfx::finish_render` and `gfx::finish_mesh` ask for them.
            match &d.mesh {
                Some(m) => {
                    let passes = std::iter::once(m.mesh).chain(m.more.iter().map(Vec::as_slice));
                    passes.for_each(|dxil| libraries.ask(dxil, m.layout, false, true));
                }
                None => libraries.ask(d.vs, d.vs_layout, false, false),
            }
            if let Some(ps) = d.ps {
                libraries.ask(ps, d.ps_layout, d.needs_dual_source(), false);
            }
        }
        *self.last.borrow_mut() = Some(described);
        Ok(())
    }

    fn submit_passes(&self, _: &(), _: &PassSubmission<'_, Self>) -> Result<(), SubmitFailure> {
        Err(SubmitFailure { committed: false, refused: Vec::new(), error: NOTHING.into() })
    }
}

const NOTHING: &str = "this backend only keeps descriptions";

impl PresentBackend for Keeper {
    type Surface = ();
    fn create_surface(&self, _: *mut std::ffi::c_void) -> Result<(), String> {
        Err(NOTHING.into())
    }
    fn present(&self, _: &(), _: &(), _: &[&()]) -> Result<(), String> {
        Err(NOTHING.into())
    }
}

impl super::host::DescriptorBackend for Keeper {
    type Descriptor = ();
    fn capture_descriptor(&self, _: &(), _: usize) {}
    fn write_descriptor(&self, _: &(), _: usize, _: &()) {}
}

impl ComputeBackend for Keeper {
    type Queue = ();
    type Fence = std::cell::Cell<u64>;
    type Buffer = usize;
    type Pipeline = ();
    type Heap = ();

    fn create_queue(&self) -> Result<(), String> {
        Ok(())
    }
    fn create_fence(&self, v: u64) -> Result<Self::Fence, String> {
        Ok(v.into())
    }
    fn wrap_title_memory(&self, base: *mut u8, _: usize) -> Result<usize, String> {
        Ok(base as usize)
    }
    fn host_buffer(&self, len: usize) -> Result<(usize, *mut u8), String> {
        let mut bytes = vec![0; len].into_boxed_slice();
        let ptr = bytes.as_mut_ptr();
        self.buffers.borrow_mut().push(bytes);
        Ok((ptr as usize, ptr))
    }
    fn gpu_address(&self, buffer: &usize, _: *const u8) -> u64 {
        *buffer as u64
    }
    fn create_compute_pipeline(&self, _: &[u8]) -> Result<(), String> {
        Err(NOTHING.into())
    }
    fn create_compute_pipeline_with(&self, _: &[u8], _: &RootLayout) -> Result<(), String> {
        Err(NOTHING.into())
    }
    fn submit(&self, _: &(), _: &Submission<'_, Self>) -> Result<(), String> {
        Err(NOTHING.into())
    }
    fn signal(&self, f: &Self::Fence, v: u64) {
        f.set(v);
    }
    fn completed(&self, f: &Self::Fence) -> u64 {
        f.get()
    }
    fn wait(&self, f: &Self::Fence, v: u64, _: u64) -> bool {
        f.get() >= v
    }
}

impl ResourceBackend for Keeper {
    type Texture = ();
    type Sampler = ();

    fn create_heap(&self, _: HeapKind, _: usize) -> Result<(), String> {
        Ok(())
    }
    fn heap_address(&self, _: &(), _: usize) -> u64 {
        0
    }
    fn write_buffer(&self, _: &(), _: usize, _: &usize, _: *const u8, _: u32) {}
    fn write_texture(&self, _: &(), _: usize, _: &(), _: f32) {}
    fn write_sampler(&self, _: &(), _: usize, _: &(), _: f32) {}
    fn clear_entry(&self, _: &(), _: usize) {}
    fn create_texture(&self, _: &TextureDesc) -> Result<(), String> {
        Err(NOTHING.into())
    }
    fn create_texture_view(&self, _: &(), _: &ViewDesc) -> Result<(), String> {
        Err(NOTHING.into())
    }
    fn create_texture_over_memory(&self, _: &usize, _: *const u8, _: &TextureDesc, _: usize) -> Result<(), String> {
        Err(NOTHING.into())
    }
    fn linear_alignment(&self, _: Format) -> usize {
        1
    }
    fn upload_texture(&self, _: &(), _: usize, _: usize, _: &[u8], _: usize, _: usize) {}
    fn read_texture(&self, _: &(), _: usize, _: usize, _: &mut [u8], _: usize, _: usize) {}
    fn create_sampler(&self, _: &SamplerDesc) -> Result<(), String> {
        Err(NOTHING.into())
    }
}
