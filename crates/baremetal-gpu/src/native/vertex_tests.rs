//! Capture a native host submission at the backend boundary without a GPU or shader converter.

use super::host::NativeHost;
use super::list::{ComputePso, NativeList};
use super::memory::{PoolInfo, PoolObserver};
use std::cell::RefCell;
use std::rc::Rc;
use baremetal_backend::backend::{BarrierBefore, ComputeBackend, RootLayout, Submission};
use baremetal_backend::resources::*;

#[test]
fn a_draw_with_only_vertex_slot_two_submits_its_buffer() {
    let host = NativeHost::new(Capture::default());
    let pool = PoolInfo {
        id: 1,
        base: 0x40000,
        len: 0x4000,
        memory_entry: None,
    };
    host.memory().mapped(0x80000, pool.len, &pool, 0);
    let mut list = NativeList::default();
    list.set_graphics_pipeline(&Rc::new(0), Topology::Triangles);
    list.set_render_targets(&[Rc::new(TextureDesc::d2(Format::Rgba8Unorm, 1, 1))], None);
    list.set_vertex_buffer(2, 0x80100);
    list.draw_instanced(3, 1, 0, 0).unwrap();
    host.execute(&(), &[&list], &[], &[]).unwrap();

    assert_eq!(host.unmapped(), 0, "empty vertex slots dropped the draw");
    assert_eq!(*host.backend.draws.borrow(), [vec![(2, 0x40000, 0x40100)]]);
}

/// A clear of a render target, then a draw into it: when the backend tells target extents, it is
/// given one pass that clears and draws (`baremetal_backend::clear_fold`); when it cannot, the
/// clear's pass and the draw's, as before. A refused submission still fails.
#[test]
fn a_clear_before_a_draw_into_its_target_goes_into_the_draws_pass() {
    let host = NativeHost::new(Capture::default());
    let pool = PoolInfo {
        id: 1,
        base: 0x40000,
        len: 0x4000,
        memory_entry: None,
    };
    host.memory().mapped(0x80000, pool.len, &pool, 0);
    let target = Rc::new(TextureDesc::d2(Format::Rgba8Unorm, 4, 4));
    let mut list = NativeList::default();
    list.clear_render_target(&target, [0.25, 0.5, 0.75, 1.0]);
    list.set_graphics_pipeline(&Rc::new(0), Topology::Triangles);
    list.set_render_targets(std::slice::from_ref(&target), None);
    list.set_vertex_buffer(2, 0x80100);
    list.draw_instanced(3, 1, 0, 0).unwrap();
    let clear = Some([0.25, 0.5, 0.75, 1.0]);

    host.backend.fold.set(true);
    host.execute(&(), &[&list], &[], &[]).unwrap();
    assert_eq!(*host.backend.render_passes.borrow(), [(vec![clear], 1)], "one pass clears and draws");

    host.backend.render_passes.borrow_mut().clear();
    host.backend.fold.set(false);
    host.execute(&(), &[&list], &[], &[]).unwrap();
    assert_eq!(*host.backend.render_passes.borrow(), [(vec![clear], 0), (vec![None], 1)], "no extents: as before");

    host.backend.fold.set(true);
    *host.backend.refuse.borrow_mut() = Some((true, vec![0]));
    assert!(host.execute(&(), &[&list], &[], &[]).is_err(), "the folded pass refused");
}

/// Draws of a pipeline that exports depth into no target need a pass of their own, which the
/// backend gives a depth attachment: their neighbours' pipelines do not fit it. No draw is lost
/// and the order stays; without such a pipeline the three draws are one pass.
#[test]
fn draws_that_export_depth_into_no_target_are_kept_in_a_pass_apart() {
    let host = NativeHost::new(Capture::default());
    let pool = PoolInfo { id: 1, base: 0x40000, len: 0x4000, memory_entry: None };
    host.memory().mapped(0x80000, pool.len, &pool, 0);
    let mut list = NativeList::default();
    list.set_render_targets(&[Rc::new(TextureDesc::d2(Format::Rgba8Unorm, 4, 4))], None);
    list.set_vertex_buffer(2, 0x80100);
    for pipeline in [1u8, 2, 2, 1] {
        list.set_graphics_pipeline(&Rc::new(pipeline), Topology::Triangles);
        list.draw_instanced(3, 1, 0, 0).unwrap();
    }
    host.execute(&(), &[&list], &[], &[]).unwrap();
    assert_eq!(*host.backend.passes.borrow(), [("render", 4)], "one pass, as before");

    host.backend.passes.borrow_mut().clear();
    host.backend.scratch_depth.set(Some(2));
    host.execute(&(), &[&list], &[], &[]).unwrap();
    assert_eq!(*host.backend.passes.borrow(), [("render", 1), ("render", 2), ("render", 1)]);
}

/// The driver wires each buffer the passes name for their command buffer, unless a set holds it, and
/// reads in what is not in memory while it holds the rest: the phone froze in that. What brings the
/// pages in before (`baremetal_metal::wire_ready`) knows only what `make_resident` was given, so every
/// buffer of every kind of command must be in that list. [`Capture`] checks it for all its tests.
#[test]
fn make_resident_is_given_every_buffer_the_passes_name() {
    let host = NativeHost::new(Capture::default());
    // A pool for each thing a command can name.
    let mut pools = 0..16;
    let mut at = |host: &NativeHost<Capture>| {
        let n = pools.next().unwrap();
        let pool = PoolInfo { id: n + 1, base: 0x100_0000 + n as usize * 0x10_0000, len: 0x4000, memory_entry: None };
        host.memory().mapped(0x4000_0000 + n * 0x10_0000, pool.len, &pool, 0);
        0x4000_0000 + n as u64 * 0x10_0000
    };
    let mut list = NativeList::default();
    list.set_compute_pipeline(&Rc::new(ComputePso { pso: (), threads: [8, 8, 1], binding: None }));
    list.set_compute_root_view(0, at(&host));
    list.dispatch(1, 1, 1).unwrap();
    let (records, count) = (at(&host), at(&host));
    list.dispatch_indirect_counted(records, count, 0).unwrap();
    list.copy_buffer_region(at(&host), at(&host), 0x100);
    list.fill(at(&host), 0x100, 7);
    list.set_graphics_pipeline(&Rc::new(0), Topology::Triangles);
    list.set_render_targets(&[Rc::new(TextureDesc::d2(Format::Rgba8Unorm, 1, 1))], None);
    list.set_vertex_buffer(1, at(&host));
    list.set_index_buffer(at(&host), true);
    let (records, count) = (at(&host), at(&host));
    list.draw_indirect_counted(records, true, count, 0).unwrap();
    host.execute(&(), &[&list], &[], &[]).unwrap();

    assert_eq!(host.unmapped(), 0);
    let named: std::collections::BTreeSet<usize> = host.backend.named.take().into_iter().collect();
    let all: Vec<usize> = (0..pools.start as usize).map(|n| 0x100_0000 + n * 0x10_0000).collect();
    assert_eq!(named.into_iter().collect::<Vec<_>>(), all, "a pool no pass names shows nothing");
}

/// The buffers `passes` name.
pub(super) fn buffers_named<'a, B: GraphicsBackend>(passes: &'a [Pass<'a, B>]) -> Vec<&'a B::Buffer> {
    let mut named = Vec::new();
    for pass in passes {
        match pass {
            Pass::Compute(dispatches) => {
                for d in *dispatches {
                    named.extend(d.resources.iter().copied());
                    named.extend(d.indirect.map(|i| i.0));
                    named.extend(d.count.map(|c| c.0));
                }
            }
            Pass::Render(pass) => {
                for d in &pass.draws {
                    named.extend(d.resources.iter().copied());
                    named.extend(d.vertex_buffers.iter().map(|v| v.1));
                    named.extend(d.index_buffer.map(|i| i.0));
                    named.extend(d.indirect.map(|i| i.0));
                    named.extend(d.count.map(|c| c.0));
                }
            }
            Pass::Own(own) => named.extend(own.buffers.iter().map(|b| &*b.0)),
            Pass::Blit(ops) => named.extend(ops.iter().flat_map(|op| match op {
                BlitOp::Copy { src, dst, .. } => vec![src.0, dst.0],
                BlitOp::Fill { dst, .. } | BlitOp::CopyTextureToBuffer { dst, .. } => vec![dst.0],
                BlitOp::CopyBufferToTexture { src, .. } => vec![src.0],
                BlitOp::CopyTexture { .. } | BlitOp::CopyDepthPlane { .. } => vec![],
            })),
            Pass::Ambient(_) | Pass::Upscale(_) | Pass::Planes(_) | Pass::ClearColorRects { .. } => {}
        }
    }
    named
}

#[derive(Default)]
pub(super) struct Capture {
    pub(super) views: RefCell<Vec<ViewDesc>>,
    /// What the last `make_resident` was given, and the buffers the passes since named.
    resident: RefCell<Vec<usize>>,
    named: RefCell<Vec<usize>>,
    // For each draw, the (slot, pool base, resolved address) bindings received.
    draws: RefCell<Vec<Vec<(usize, usize, usize)>>>,
    pub(super) compute_barriers: RefCell<Vec<Vec<BarrierBefore>>>,
    render_barriers: RefCell<Vec<bool>>,
    host_buffers: RefCell<Vec<Box<[u8]>>>,
    // (heap index, pool base, resolved address, size) for each buffer descriptor write.
    pub(super) buffer_writes: RefCell<Vec<(usize, usize, usize, u32)>>,
    // When set, `submit_passes` fails with it: (whether the command buffer committed, the pass
    // indices dropped from it).
    pub(super) refuse: std::cell::RefCell<Option<(bool, Vec<usize>)>>,
    /// Whether `target_extent` tells extents (so the host folds clear-only passes), and each
    /// render pass given: its colour targets' clears and its draw count.
    fold: std::cell::Cell<bool>,
    render_passes: RefCell<Vec<RenderSeen>>,
    /// Each compute, render or blit pass given: its kind and how many dispatches, draws or
    /// operations it holds.
    pub(super) passes: RefCell<Vec<(&'static str, usize)>>,
    /// Each fill given: address, length, byte.
    pub(super) fills: RefCell<Vec<(usize, usize, u8)>>,
    /// Each dispatch and draw given.
    pub(super) work: RefCell<Vec<Work>>,
    /// The pipeline whose draws need a pass with a depth attachment of its own, by number
    /// (`GraphicsBackend::render_pipeline_scratch_depth`).
    scratch_depth: std::cell::Cell<Option<usize>>,
    /// Each pass of `BAREMETAL_OWN_LIGHT` given: its name, constants, and textures' formats.
    pub(super) own: RefCell<Vec<OwnSeen>>,
    /// What `check_own` answers, when it is no.
    pub(super) own_refused: std::cell::Cell<bool>,
    /// A texture of this format is one the function cannot take.
    pub(super) own_refused_format: std::cell::Cell<Option<Format>>,
}

/// What a dispatch or draw was given: its arguments, its pixel stage's, the buffers it reaches and
/// its vertex streams.
type Work = (Vec<u8>, Option<Vec<u8>>, Vec<usize>, Vec<(usize, usize, usize)>);
pub(super) type OwnSeen = (String, Vec<u32>, Vec<Option<Format>>);

/// A render pass as `Capture` was given it: its colour targets' clears and its draw count.
type RenderSeen = (Vec<Option<[f64; 4]>>, usize);

pub(super) enum CapturedDescriptor {
    Buffer(usize, usize, u32),
    Texture(TextureDesc),
}

impl super::host::DescriptorBackend for Capture {
    type Descriptor = CapturedDescriptor;
    fn capture_descriptor(&self, heap: &Self::Heap, index: usize) -> Self::Descriptor {
        if let Some(t) = heap.borrow()[index] { return CapturedDescriptor::Texture(t); }
        let writes = self.buffer_writes.borrow();
        let &(_, base, ptr, size) = writes.iter().rev().find(|w| w.0 == index).expect("written entry");
        CapturedDescriptor::Buffer(base, ptr, size)
    }
    fn write_descriptor(&self, heap: &Self::Heap, index: usize, entry: &Self::Descriptor) {
        match entry {
            CapturedDescriptor::Buffer(base, ptr, size) => self.write_buffer(heap, index, base, *ptr as *const u8, *size),
            CapturedDescriptor::Texture(t) => self.write_texture(heap, index, t, 0.0),
        }
    }
}

impl GraphicsBackend for Capture {
    type RenderPipeline = u8;

    fn render_pipeline_scratch_depth(&self, p: &u8) -> bool {
        self.scratch_depth.get() == Some(usize::from(*p))
    }

    fn submit_passes(&self, _: &(), work: &PassSubmission<'_, Self>) -> Result<(), SubmitFailure> {
        let resident = self.resident.borrow();
        for &b in buffers_named(work.passes) {
            assert!(resident.contains(&b), "a pass names pool {b:#x}, which make_resident was not given");
            self.named.borrow_mut().push(b);
        }
        drop(resident);
        if let Some((committed, refused)) = self.refuse.borrow().as_ref() {
            return Err(SubmitFailure {
                committed: *committed,
                refused: refused.clone(),
                error: "refused for the test".to_string(),
            });
        }
        for pass in work.passes {
            match pass {
                Pass::Compute(d) => self.passes.borrow_mut().push(("compute", d.len())),
                Pass::Render(r) => self.passes.borrow_mut().push(("render", r.draws.len())),
                Pass::Own(own) => {
                    let all = own.textures.iter().chain(&own.targets);
                    let seen = (own.what().name.clone(), own.words.clone(), all.map(|t| t.as_ref().map(|t| t.format)).collect());
                    self.passes.borrow_mut().push(("own", own.pass));
                    self.own.borrow_mut().push(seen);
                }
                Pass::Blit(ops) => {
                    self.passes.borrow_mut().push(("blit", ops.len()));
                    self.fills.borrow_mut().extend(ops.iter().filter_map(|op| match op {
                        BlitOp::Fill { dst, len, value } => Some((dst.1 as usize, *len, *value)),
                        _ => None,
                    }));
                }
                _ => {}
            }
            match pass {
                Pass::Compute(dispatches) => {
                    self.work.borrow_mut().extend((dispatches.iter()).map(|d| {
                        (d.root.0.clone(), None, d.resources.iter().map(|b| **b).collect(), Vec::new())
                    }));
                    self.compute_barriers
                        .borrow_mut()
                        .push(dispatches.iter().map(|d| d.barrier_before).collect());
                }
                Pass::Render(render) => {
                    self.render_barriers.borrow_mut().push(render.barrier_before);
                    self.render_passes
                        .borrow_mut()
                        .push((render.color.iter().map(|c| c.clear).collect(), render.draws.len()));
                    self.work.borrow_mut().extend((render.draws.iter()).map(|d| {
                        let streams = d.vertex_buffers.iter().map(|&(slot, base, at)| (slot, *base, at as usize));
                        let ps = d.fragment_root.as_ref().map(|a| a.0.clone());
                        (d.root.0.clone(), ps, d.resources.iter().map(|b| **b).collect(), streams.collect())
                    }));
                    for draw in &render.draws {
                        self.draws.borrow_mut().push(
                            draw.vertex_buffers
                                .iter()
                                .map(|&(slot, base, address)| (slot, *base, address as usize))
                                .collect(),
                        );
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn create_render_pipeline(&self, _: &RenderPipelineDesc<'_>) -> Result<u8, String> {
        unreachable!()
    }

    fn check_own(&self, pass: &baremetal_backend::own_light::OwnPass<Self>) -> Result<(), String> {
        let format = self.own_refused_format.get();
        let other = format.is_some() && pass.textures.iter().flatten().any(|t| Some(t.format) == format);
        if self.own_refused.get() || other { Err("refused for the test".into()) } else { Ok(()) }
    }
}

impl ComputeBackend for Capture {
    type Queue = ();
    type Fence = std::cell::Cell<u64>;
    type Buffer = usize;
    type Pipeline = ();
    type Heap = RefCell<Vec<Option<TextureDesc>>>;

    fn wrap_title_memory(&self, base: *mut u8, _: usize) -> Result<usize, String> {
        Ok(base as usize)
    }

    fn create_queue(&self) -> Result<(), String> {
        unreachable!()
    }
    fn create_fence(&self, v: u64) -> Result<Self::Fence, String> {
        Ok(v.into())
    }
    fn host_buffer(&self, len: usize) -> Result<(usize, *mut u8), String> {
        let mut bytes = vec![0; len].into_boxed_slice();
        let ptr = bytes.as_mut_ptr();
        self.host_buffers.borrow_mut().push(bytes);
        Ok((ptr as usize, ptr))
    }
    fn gpu_address(&self, _: &usize, at: *const u8) -> u64 {
        at as u64
    }
    fn create_compute_pipeline(&self, _: &[u8]) -> Result<(), String> {
        unreachable!()
    }
    fn create_compute_pipeline_with(&self, _: &[u8], _: &RootLayout) -> Result<(), String> {
        unreachable!()
    }
    fn submit(&self, _: &(), _: &Submission<'_, Self>) -> Result<(), String> {
        unreachable!()
    }
    fn make_resident(&self, _: &(), buffers: &[&usize]) -> Result<(), String> {
        self.resident.replace(buffers.iter().map(|b| **b).collect());
        Ok(())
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

impl ResourceBackend for Capture {
    type Texture = TextureDesc;
    type Sampler = ();

    fn create_heap(&self, _: HeapKind, count: usize) -> Result<Self::Heap, String> {
        Ok(RefCell::new(vec![None; count]))
    }
    fn target_extent(&self, t: &TextureDesc) -> Option<baremetal_backend::clear_fold::TargetExtent> {
        let extent = baremetal_backend::clear_fold::TargetExtent { width: t.width, height: t.height, layers: 1, samples: 1 };
        self.fold.get().then_some(extent)
    }
    fn heap_address(&self, _: &Self::Heap, index: usize) -> u64 {
        (index * 32) as u64
    }
    fn write_buffer(&self, heap: &Self::Heap, index: usize, base: &usize, address: *const u8, size: u32) {
        heap.borrow_mut()[index] = None;
        self.buffer_writes.borrow_mut().push((index, *base, address as usize, size));
    }
    fn write_texture(&self, heap: &Self::Heap, slot: usize, tex: &TextureDesc, _: f32) {
        heap.borrow_mut()[slot] = Some(*tex);
    }
    fn write_sampler(&self, _: &Self::Heap, _: usize, _: &(), _: f32) {
        unreachable!()
    }
    fn clear_entry(&self, _: &Self::Heap, _: usize) {
        unreachable!()
    }
    fn create_texture(&self, desc: &TextureDesc) -> Result<TextureDesc, String> {
        Ok(*desc)
    }
    fn create_texture_view(&self, tex: &TextureDesc, view: &ViewDesc) -> Result<TextureDesc, String> {
        self.views.borrow_mut().push(*view);
        Ok(TextureDesc {
            format: view.format,
            ..*tex
        })
    }
    fn create_texture_over_memory(
        &self,
        _: &usize,
        _: *const u8,
        _: &TextureDesc,
        _: usize,
    ) -> Result<TextureDesc, String> {
        unreachable!()
    }
    fn linear_alignment(&self, _: Format) -> usize {
        unreachable!()
    }
    fn upload_texture(&self, _: &TextureDesc, _: usize, _: usize, _: &[u8], _: usize, _: usize) {
        unreachable!()
    }
    fn read_texture(&self, _: &TextureDesc, _: usize, _: usize, _: &mut [u8], _: usize, _: usize) {
        unreachable!()
    }
    fn create_sampler(&self, _: &SamplerDesc) -> Result<(), String> {
        unreachable!()
    }
}

/// A pool of real memory shown to the "title" at an alias, the way `title_tests` makes one.
pub(super) fn aliased_pool(host: &NativeHost<Capture>, mem: &[u8]) -> u64 {
    let base = mem.as_ptr() as usize;
    let alias = (base + 0x8000_0000) & !0xfff;
    let pool = PoolInfo { id: 1, base, len: mem.len(), memory_entry: None };
    host.memory().mapped(alias, pool.len, &pool, 0);
    alias as u64
}

#[test]
fn a_submission_that_never_committed_pays_its_value_writes_on_the_cpu() {
    let backend = Capture::default();
    backend.refuse.replace(Some((false, Vec::new())));
    let host = NativeHost::new(backend);
    let mem = vec![0u8; 0x4000].into_boxed_slice();
    let alias = aliased_pool(&host, &mem);
    let mut list = NativeList::default();
    list.fill(alias + 0x100, 8, 0xAB);
    list.fill(alias + 0x200, 4, 0x5A);
    let err = host.execute(&(), &[&list], &[], &[]);
    assert!(err.is_err(), "the backend refused the submission");
    assert_eq!(&mem[0x100..0x108], &[0xAB; 8], "the lost submission's first fill was not paid");
    assert_eq!(&mem[0x200..0x204], &[0x5A; 4], "the lost submission's second fill was not paid");
}

#[test]
fn a_committed_failure_leaves_the_fills_to_the_backend() {
    let backend = Capture::default();
    // The command buffer commits, but pass 0 (the first fill) and pass 1 (the draw) are dropped.
    // The backend re-encodes the refused pass's fills itself (#80), in the GPU's order: the host
    // pays none of them here, where a CPU write would let a waiter go on before this command
    // buffer's earlier GPU passes have run.
    backend.refuse.replace(Some((true, vec![0, 1])));
    let host = NativeHost::new(backend);
    let mem = vec![0u8; 0x4000].into_boxed_slice();
    let alias = aliased_pool(&host, &mem);
    let mut list = NativeList::default();
    list.set_graphics_pipeline(&Rc::new(0), Topology::Triangles);
    list.set_render_targets(&[Rc::new(TextureDesc::d2(Format::Rgba8Unorm, 1, 1))], None);
    list.fill(alias + 0x100, 8, 0xAB); // pass 0: refused
    list.set_vertex_buffer(2, alias + 0x300);
    list.draw_instanced(3, 1, 0, 0).unwrap(); // pass 1: refused
    list.fill(alias + 0x200, 4, 0x5A); // pass 2: kept, runs on the GPU
    let err = host.execute(&(), &[&list], &[], &[]);
    assert!(err.is_err(), "the backend refused passes 0 and 1");
    assert_eq!(&mem[0x100..0x108], &[0; 8], "a committed failure's fills are the backend's (re-encoded)");
    assert_eq!(&mem[0x200..0x204], &[0; 4], "a kept pass's fill must stay with the GPU");
}

/// A submission that never committed lost every pass, and no GPU work of its is in flight: the
/// host pays all of its fills on the CPU, so a waiter on one goes on (#80).
#[test]
fn an_uncommitted_failure_pays_every_fill_on_the_cpu() {
    let backend = Capture::default();
    backend.refuse.replace(Some((false, vec![])));
    let host = NativeHost::new(backend);
    let mem = vec![0u8; 0x4000].into_boxed_slice();
    let alias = aliased_pool(&host, &mem);
    let mut list = NativeList::default();
    list.fill(alias + 0x100, 8, 0xAB);
    list.fill(alias + 0x200, 4, 0x5A);
    let err = host.execute(&(), &[&list], &[], &[]);
    assert!(err.is_err(), "the backend refused the submission");
    assert_eq!(&mem[0x100..0x108], &[0xAB; 8], "the first fill was paid");
    assert_eq!(&mem[0x200..0x204], &[0x5A; 4], "the second fill was paid");
}

/// A submission that never committed waited for a fence value: its fills come after that value is
/// reached, not at once (#484). Until then the host holds them.
#[test]
fn an_uncommitted_failure_holds_its_fills_until_its_waits_are_reached() {
    let backend = Capture::default();
    backend.refuse.replace(Some((false, vec![])));
    let host = NativeHost::new(backend);
    let mem = vec![0u8; 0x4000].into_boxed_slice();
    let alias = aliased_pool(&host, &mem);
    let gate = Rc::new(host.backend.create_fence(0).unwrap());
    let mut list = NativeList::default();
    list.fill(alias + 0x100, 8, 0xAB);
    let err = host.execute(&(), &[&list], &[(&gate, 1)], &[]);
    assert!(err.is_err(), "the backend refused the submission");
    assert_eq!(&mem[0x100..0x108], &[0; 8], "the fill landed before the value it waited for");
    assert!(host.holds_fills());
    assert_eq!(host.pay_held_fills(), (0, 1), "the wait is not reached yet");
    assert_eq!(&mem[0x100..0x108], &[0; 8]);
    host.backend.signal(&gate, 1);
    assert_eq!(host.pay_held_fills(), (1, 0), "the wait is reached");
    assert_eq!(&mem[0x100..0x108], &[0xAB; 8], "the fill was paid");
    assert!(!host.holds_fills());
}

/// Fills held for a wait keep their order: a later lost submission with no wait of its own is held
/// behind them, so its value write does not land first and get overwritten (#484).
#[test]
fn a_later_uncommitted_failure_waits_behind_held_fills() {
    let backend = Capture::default();
    backend.refuse.replace(Some((false, vec![])));
    let host = NativeHost::new(backend);
    let mem = vec![0u8; 0x4000].into_boxed_slice();
    let alias = aliased_pool(&host, &mem);
    let gate = Rc::new(host.backend.create_fence(0).unwrap());
    let mut first = NativeList::default();
    first.fill(alias + 0x100, 4, 0x11);
    assert!(host.execute(&(), &[&first], &[(&gate, 1)], &[]).is_err());
    let mut second = NativeList::default();
    second.fill(alias + 0x100, 4, 0x22);
    assert!(host.execute(&(), &[&second], &[], &[]).is_err());
    assert_eq!(&mem[0x100..0x104], &[0; 4], "the later fill went ahead of the held one");
    host.backend.signal(&gate, 1);
    assert_eq!(host.pay_held_fills(), (2, 0));
    assert_eq!(&mem[0x100..0x104], &[0x22; 4], "the fills landed in queue order");
}

/// A held fill whose wait is reached is paid by the next submission, with no other call.
#[test]
fn the_next_submission_pays_fills_whose_waits_are_reached() {
    let backend = Capture::default();
    backend.refuse.replace(Some((false, vec![])));
    let host = NativeHost::new(backend);
    let mem = vec![0u8; 0x4000].into_boxed_slice();
    let alias = aliased_pool(&host, &mem);
    let gate = Rc::new(host.backend.create_fence(0).unwrap());
    let mut list = NativeList::default();
    list.fill(alias + 0x100, 4, 0x33);
    assert!(host.execute(&(), &[&list], &[(&gate, 1)], &[]).is_err());
    host.backend.signal(&gate, 1);
    host.backend.refuse.replace(None);
    host.execute(&(), &[], &[], &[]).unwrap();
    assert_eq!(&mem[0x100..0x104], &[0x33; 4], "the next submission paid the held fill");
}

#[test]
fn a_submitted_piece_leaves_its_value_writes_to_the_gpu() {
    let host = NativeHost::new(Capture::default());
    let mem = vec![0u8; 0x4000].into_boxed_slice();
    let alias = aliased_pool(&host, &mem);
    let mut list = NativeList::default();
    list.fill(alias + 0x100, 8, 0xAB);
    host.execute(&(), &[&list], &[], &[]).unwrap();
    assert_eq!(&mem[0x100..0x108], &[0; 8], "the host wrote a fill the GPU was given");
}

#[test]
fn barriers_propagate_to_dispatches_and_render_passes_without_splitting_multi_record_indirect() {
    use super::list::ComputePso;
    use BarrierBefore::{None as NoBarrier, Required, Title};
    let host = NativeHost::new(Capture::default());
    let mem = vec![0u8; 0x4000].into_boxed_slice();
    let alias = aliased_pool(&host, &mem);
    let pso = Rc::new(ComputePso {
        pso: (),
        threads: [64, 1, 1],
        binding: None,
    });
    let mut list = NativeList::default();
    list.set_compute_pipeline(&pso);
    list.dispatch(1, 1, 1).unwrap();
    list.dispatch(2, 1, 1).unwrap();
    list.barrier();
    list.indirect_records(alias + 0x100, 12, 3, None, |l, rec, _| l.dispatch_indirect(rec))
        .unwrap();
    // A barrier before a dropped draw (no render target) must carry forward to the kept render pass.
    list.barrier();
    list.set_graphics_pipeline(&Rc::new(0), Topology::Triangles);
    list.draw_instanced(3, 1, 0, 0).unwrap();
    list.set_render_targets(&[Rc::new(TextureDesc::d2(Format::Rgba8Unorm, 1, 1))], None);
    list.draw_instanced(3, 1, 0, 0).unwrap();

    // A second command list in the same `ExecuteCommandLists` submission gets a barrier at its
    // list boundary even when neither list ends nor starts with an explicit `Cmd::Barrier`.
    let mut list2 = NativeList::default();
    list2.set_compute_pipeline(&pso);
    list2.dispatch(1, 1, 1).unwrap();
    let mut list3 = NativeList::default();
    list3.set_compute_pipeline(&pso);
    list3.dispatch(2, 1, 1).unwrap();

    host.execute(&(), &[&list, &list2, &list3], &[], &[]).unwrap();
    assert_eq!(
        *host.backend.compute_barriers.borrow(),
        vec![
            vec![NoBarrier, NoBarrier, Title, NoBarrier, NoBarrier],
            vec![Required, Required],
        ],
        "only the first record after a barrier or list boundary carries its source"
    );
    assert_eq!(
        *host.backend.render_barriers.borrow(),
        vec![true],
        "barrier before a dropped draw carries onto the next kept render pass"
    );
}
