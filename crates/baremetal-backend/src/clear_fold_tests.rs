//! `clear_fold`: a folded list leaves every target as the list given did, pixel for pixel.

use crate::backend::{ComputeBackend, HeapAccess, Heaps, RootArgs, RootLayout, Submission};
use crate::clear_fold::{FoldMap, TargetExtent, fold_clear_passes};
use crate::resources::*;
use std::collections::HashMap;

/// A target: an id, its size, slices and samples, and whether the backend tells its extent.
struct Tex {
    id: usize,
    extent: TargetExtent,
    known: bool,
}

/// The traits' types with nothing behind them: passes are made and folded, never run.
struct Stub;

impl ComputeBackend for Stub {
    type Queue = ();
    type Fence = ();
    type Buffer = ();
    type Pipeline = ();
    type Heap = ();
    fn create_queue(&self) -> Result<Self::Queue, String> { unimplemented!() }
    fn create_fence(&self, _: u64) -> Result<Self::Fence, String> { unimplemented!() }
    fn wrap_title_memory(&self, _: *mut u8, _: usize) -> Result<Self::Buffer, String> { unimplemented!() }
    fn host_buffer(&self, _: usize) -> Result<(Self::Buffer, *mut u8), String> { unimplemented!() }
    fn gpu_address(&self, _: &Self::Buffer, _: *const u8) -> u64 { unimplemented!() }
    fn create_compute_pipeline(&self, _: &[u8]) -> Result<Self::Pipeline, String> { unimplemented!() }
    fn create_compute_pipeline_with(&self, _: &[u8], _: &RootLayout) -> Result<Self::Pipeline, String> { unimplemented!() }
    fn submit(&self, _: &Self::Queue, _: &Submission<'_, Self>) -> Result<(), String> { unimplemented!() }
    fn signal(&self, _: &Self::Fence, _: u64) { unimplemented!() }
    fn completed(&self, _: &Self::Fence) -> u64 { unimplemented!() }
    fn wait(&self, _: &Self::Fence, _: u64, _: u64) -> bool { unimplemented!() }
}

impl ResourceBackend for Stub {
    type Texture = Tex;
    type Sampler = ();
    fn create_heap(&self, _: HeapKind, _: usize) -> Result<Self::Heap, String> { unimplemented!() }
    fn heap_address(&self, _: &Self::Heap, _: usize) -> u64 { unimplemented!() }
    fn write_buffer(&self, _: &Self::Heap, _: usize, _: &Self::Buffer, _: *const u8, _: u32) { unimplemented!() }
    fn write_texture(&self, _: &Self::Heap, _: usize, _: &Self::Texture, _: f32) { unimplemented!() }
    fn write_sampler(&self, _: &Self::Heap, _: usize, _: &Self::Sampler, _: f32) { unimplemented!() }
    fn clear_entry(&self, _: &Self::Heap, _: usize) { unimplemented!() }
    fn create_texture(&self, _: &TextureDesc) -> Result<Self::Texture, String> { unimplemented!() }
    fn create_texture_view(&self, _: &Self::Texture, _: &ViewDesc) -> Result<Self::Texture, String> { unimplemented!() }
    fn create_texture_over_memory(&self, _: &Self::Buffer, _: *const u8, _: &TextureDesc, _: usize) -> Result<Self::Texture, String> {
        unimplemented!()
    }
    fn linear_alignment(&self, _: Format) -> usize { unimplemented!() }
    fn upload_texture(&self, _: &Self::Texture, _: usize, _: usize, _: &[u8], _: usize, _: usize) { unimplemented!() }
    fn read_texture(&self, _: &Self::Texture, _: usize, _: usize, _: &mut [u8], _: usize, _: usize) { unimplemented!() }
    fn create_sampler(&self, _: &SamplerDesc) -> Result<Self::Sampler, String> { unimplemented!() }
    fn target_extent(&self, tex: &Tex) -> Option<TargetExtent> {
        tex.known.then_some(tex.extent)
    }
}

impl GraphicsBackend for Stub {
    type RenderPipeline = ();
    fn create_render_pipeline(&self, _: &RenderPipelineDesc<'_>) -> Result<Self::RenderPipeline, String> { unimplemented!() }
    fn submit_passes(&self, _: &Self::Queue, _: &PassSubmission<'_, Self>) -> Result<(), SubmitFailure> { unimplemented!() }
}

/// A draw that says which it is.
fn draw<'a>(id: u32) -> Draw<'a, Stub> {
    Draw {
        pipeline: &(),
        topology: Topology::Triangles,
        state: DrawState::default(),
        root: RootArgs(Vec::new()),
        fragment_root: None,
        object_root: None,
        heaps: Heaps::default(),
        heap_access: HeapAccess {
            all_stages: 0,
            all_writes: false,
            ranges: &[],
            ranges_complete: true,
            guest_descriptors: false,
            buffer_only: false,
        },
        resources: Vec::new(),
        vertex_buffers: Vec::new(),
        index_buffer: None,
        call: DrawCall::Arrays { vertex_count: id, instance_count: 1, first_vertex: 0, first_instance: 0 },
        indirect: None,
        count: None,
    }
}

fn render<'a>(color: Vec<(&'a Tex, Option<f64>)>, depth: Option<(&'a Tex, Option<f32>, Option<u8>)>, draws: &[u32], barrier: bool) -> Pass<'a, Stub> {
    Pass::Render(RenderPass {
        color: color.into_iter().map(|(texture, c)| ColorTarget { texture, clear: c.map(|v| [v; 4]) }).collect(),
        depth: depth.map(|(texture, clear, clear_stencil)| DepthTarget { texture, clear, clear_stencil }),
        draws: draws.iter().map(|&id| draw(id)).collect(),
        barrier_before: barrier,
    })
}

fn fold<'a>(passes: Vec<Pass<'a, Stub>>) -> (Vec<Pass<'a, Stub>>, FoldMap) {
    fold_clear_passes(passes, |t| Stub.target_extent(t))
}

/// What a list leaves in its targets, run as a GPU would: each pixel of each plane (colour, depth,
/// stencil) of each target holds a value folded from its last clear and the draws after it. A pass
/// clears and draws only in the area all its targets cover.
fn run(passes: &[Pass<'_, Stub>]) -> HashMap<(usize, u8, usize, usize), u64> {
    let mut planes = HashMap::new();
    for pass in passes {
        let Pass::Render(rp) = pass else { continue };
        let targets: Vec<&Tex> = rp.color.iter().map(|c| c.texture).chain(rp.depth.iter().map(|d| d.texture)).collect();
        let Some(w) = targets.iter().map(|t| t.extent.width).min() else { continue };
        let h = targets.iter().map(|t| t.extent.height).min().expect("a target");
        let mut touch = |id: usize, plane: u8, f: &dyn Fn(u64) -> u64| {
            for y in 0..h {
                for x in 0..w {
                    let v = planes.entry((id, plane, x, y)).or_insert(0);
                    *v = f(*v);
                }
            }
        };
        for c in &rp.color {
            if let Some(v) = c.clear {
                touch(c.texture.id, 0, &|_| 1_000 + v[0] as u64);
            }
        }
        if let Some(d) = &rp.depth {
            if let Some(v) = d.clear {
                touch(d.texture.id, 1, &|_| 2_000 + v as u64);
            }
            if let Some(s) = d.clear_stencil {
                touch(d.texture.id, 2, &|_| 3_000 + s as u64);
            }
        }
        for d in &rp.draws {
            let DrawCall::Arrays { vertex_count: id, .. } = d.call else { unreachable!() };
            let stamp = |v: u64| v.wrapping_mul(1_000_003).wrapping_add(id as u64 + 1);
            for c in &rp.color {
                touch(c.texture.id, 0, &stamp);
            }
            if let Some(t) = &rp.depth {
                touch(t.texture.id, 1, &stamp);
                touch(t.texture.id, 2, &stamp);
            }
        }
    }
    planes
}

fn barriers(passes: &[Pass<'_, Stub>]) -> Vec<bool> {
    passes.iter().map(|p| matches!(p, Pass::Render(rp) if rp.barrier_before)).collect()
}

fn targets() -> Vec<Tex> {
    let e = |width, height, samples| TargetExtent { width, height, layers: 1, samples };
    vec![
        Tex { id: 0, extent: e(4, 4, 1), known: true },
        Tex { id: 1, extent: e(4, 4, 1), known: true },
        Tex { id: 2, extent: e(3, 4, 1), known: true },
        Tex { id: 3, extent: e(4, 4, 4), known: true },
        Tex { id: 4, extent: e(4, 4, 1), known: false },
        // Depth targets.
        Tex { id: 5, extent: e(4, 4, 1), known: true },
        Tex { id: 6, extent: e(4, 2, 1), known: true },
    ]
}

/// The usual shape: a colour clear and a depth clear, then the draws into both, in one pass.
#[test]
fn clears_before_a_pass_go_into_its_load_actions() {
    let t = targets();
    let passes = vec![
        render(vec![(&t[0], Some(1.0))], None, &[], true),
        render(vec![], Some((&t[5], Some(0.5), Some(7))), &[], false),
        render(vec![(&t[0], None)], Some((&t[5], None, None)), &[1, 2], false),
    ];
    let before = run(&passes);
    let (folded, map) = fold(passes);
    assert_eq!(folded.len(), 1);
    let Pass::Render(rp) = &folded[0] else { panic!("a render pass") };
    assert_eq!(rp.color[0].clear, Some([1.0; 4]));
    assert_eq!((rp.depth.as_ref().unwrap().clear, rp.depth.as_ref().unwrap().clear_stencil), (Some(0.5), Some(7)));
    assert!(rp.barrier_before, "the first pass's barrier goes with it");
    assert_eq!(rp.draws.len(), 2);
    assert_eq!(run(&folded), before);
    assert_eq!((map.given(0), map.folded()), (0..3, 2));
    assert_eq!(map.refused(&[0]), vec![0, 1, 2], "a refused pass stands for the passes folded into it");
}

/// Where the result could differ, nothing folds: a target the next pass does not have, a smaller
/// area, other samples, an extent the backend cannot tell, a pass between, a later clear of the
/// same target that cannot fold.
#[test]
fn a_clear_folds_only_where_the_picture_cannot_change() {
    let t = targets();
    let cases: Vec<(&str, Vec<Pass<'_, Stub>>)> = vec![
        ("a target the next pass lacks", vec![render(vec![(&t[1], Some(1.0))], None, &[], false), render(vec![(&t[0], None)], None, &[1], false)]),
        (
            "a smaller area (a 3x4 target beside it)",
            vec![render(vec![(&t[0], Some(1.0))], None, &[], false), render(vec![(&t[0], None), (&t[2], None)], None, &[1], false)],
        ),
        (
            "a smaller depth target",
            vec![render(vec![(&t[0], Some(1.0))], None, &[], false), render(vec![(&t[0], None)], Some((&t[6], None, None)), &[1], false)],
        ),
        ("other samples", vec![render(vec![(&t[0], Some(1.0))], None, &[], false), render(vec![(&t[0], None), (&t[3], None)], None, &[1], false)]),
        ("an extent not told", vec![render(vec![(&t[4], Some(1.0))], None, &[], false), render(vec![(&t[4], None)], None, &[1], false)]),
        ("a blit between", vec![render(vec![(&t[0], Some(1.0))], None, &[], false), Pass::Blit(Vec::new()), render(vec![(&t[0], None)], None, &[1], false)]),
        ("depth as the next pass lacks it", vec![render(vec![], Some((&t[5], None, Some(3))), &[], false), render(vec![(&t[0], None)], None, &[1], false)]),
    ];
    for (what, passes) in cases {
        let n = passes.len();
        let before = run(&passes);
        let (folded, map) = fold(passes);
        assert_eq!((folded.len(), map.folded()), (n, 0), "{what}");
        assert_eq!(run(&folded), before, "{what}");
    }
    // Two clears of one target: the later folds, and the earlier, which cannot fold past it
    // (the target it also clears is missing from the next pass), stays before.
    let passes = vec![
        render(vec![(&t[0], Some(1.0)), (&t[1], Some(2.0))], None, &[], false),
        render(vec![(&t[0], Some(3.0))], None, &[], false),
        render(vec![(&t[0], None)], None, &[1], false),
    ];
    let before = run(&passes);
    let (folded, map) = fold(passes);
    assert_eq!((folded.len(), map.given(0), map.given(1)), (2, 0..1, 1..3));
    assert_eq!(run(&folded), before, "the later clear (3) is what the draw sees");
}

/// The next pass's own clear comes after the folded one and stays.
#[test]
fn the_next_passs_own_clear_stays() {
    let t = targets();
    let passes = vec![render(vec![(&t[0], Some(1.0))], None, &[], false), render(vec![(&t[0], Some(2.0))], None, &[1], false)];
    let before = run(&passes);
    let (folded, _) = fold(passes);
    let Pass::Render(rp) = &folded[0] else { panic!("a render pass") };
    assert_eq!((folded.len(), rp.color[0].clear), (1, Some([2.0; 4])));
    assert_eq!(run(&folded), before);
}

/// Random lists of render passes (clears, draws, targets of several sizes, samples and known
/// extents) and other passes: the folded list leaves every target as the list given, pixel for
/// pixel; barriers are kept; the map gives each folded pass a run of the passes given, in order.
#[test]
fn a_folded_list_leaves_every_target_as_the_list_given() {
    let t = targets();
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    let mut below = |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % n
    };
    let (mut folded_in_all, mut draw_id) = (0, 0);
    for round in 0..3_000 {
        let mut passes = Vec::new();
        // The targets of the pass before: as in a frame, a pass often draws where the last did.
        let mut last: (Vec<&Tex>, Option<&Tex>) = (Vec::new(), None);
        for _ in 0..2 + below(8) {
            if below(6) == 0 {
                passes.push(Pass::Blit(Vec::new()));
                continue;
            }
            if below(2) == 0 {
                last = (Vec::new(), None);
                for _ in 0..below(3) {
                    // Mostly the two 4x4 targets, which fold; now and then one that must not.
                    let tex = &t[[0, 0, 0, 1, 1, 2, 3, 4][below(8) as usize]];
                    if !last.0.iter().any(|c| c.id == tex.id) {
                        last.0.push(tex);
                    }
                }
                last.1 = (below(2) == 0).then(|| &t[if below(4) == 0 { 6 } else { 5 }]);
            }
            let color: Vec<(&Tex, Option<f64>)> =
                last.0.iter().map(|&tex| (tex, (below(2) == 0).then(|| below(4) as f64))).collect();
            let depth = last
                .1
                .map(|tex| (tex, (below(2) == 0).then(|| below(4) as f32), (below(3) == 0).then(|| below(4) as u8)));
            let draws: Vec<u32> = (0..if below(5) < 2 { 0 } else { 1 + below(2) })
                .map(|_| {
                    draw_id += 1;
                    draw_id
                })
                .collect();
            passes.push(render(color, depth, &draws, below(3) == 0));
        }
        let n = passes.len();
        let (before, barriers_before) = (run(&passes), barriers(&passes));
        let (folded, map) = fold(passes);
        assert_eq!(run(&folded), before, "round {round}");
        folded_in_all += map.folded();
        let mut next = 0;
        for (j, pass) in folded.iter().enumerate() {
            let given = map.given(j);
            assert_eq!(given.start, next, "round {round}: the map covers the passes given in order");
            next = given.end;
            let barrier = matches!(pass, Pass::Render(rp) if rp.barrier_before);
            assert_eq!(barrier, given.clone().any(|i| barriers_before[i]), "round {round}: pass {j}'s barrier");
        }
        assert_eq!(next, n, "round {round}");
    }
    assert!(folded_in_all > 500, "the lists fold: {folded_in_all}");
}
