//! Cuts the compile-once stage's list (`native::compile_list`) from a PC run's record of the
//! title's pipeline creations, for the phone's `compile-once/` folder (`native::compile_once`).
//!
//! usage: compile_once_list <record folder> <out folder> [compute|all] [mesh|all] [--drawn <file>]
//!
//! Reads `created-pipelines.bin` and `created-shaders.bin` in `<record folder>` and writes, to
//! `<out folder>`, `compute` compute creations (default 250) and then `mesh` mesh creations
//! (default 250) that the stage can make (their containers recorded; a mesh stream that names its
//! targets), each kind spread evenly over its creation order, with only the containers they name.
//! With `--drawn`, the run's list of the graphics pipelines its draws used (`drawn-pipelines.txt`,
//! a key a line): those of them the stage can make go first, all of them, before the rest. The
//! key is worked out from each record as that run works it out ([`key`]); the count of drawn keys
//! found says whether it still is. Also says how many of the records' shader hashes are found among
//! the containers by the host's hash, which is the list's. The files are game data: they stay on
//! the PC or go to the phone through the sync, never into a repository.

use baremetal_gpu::native::compile_list::{self as list, Kind, Listed};
use std::collections::HashSet;
use std::path::PathBuf;

/// `n` of `items`, spread evenly; all of them if there are no more.
fn spread<T: Copy>(items: &[T], n: usize) -> Vec<T> {
    if n >= items.len() {
        return items.to_vec();
    }
    (0..n).map(|i| items[i * items.len() / n]).collect()
}

/// The key the PC run (the D3D12 host the records come from) gives a title pipeline across runs:
/// the BLAKE3 of its shaders' stages and hashes and of its graphics state described as text, the
/// first 32 hex digits. The text is the `Debug` form of the D3D12 structures that run reads the
/// state into (windows-rs 0.62), so these mirror them, names and layout; the state starts from that
/// run's defaults and reads each recorded subobject over them as it does. Its GPU may have stood
/// in for three target formats it refused (`stand_ins`).
#[allow(non_camel_case_types, non_snake_case, clippy::upper_case_acronyms)]
pub mod key {
    macro_rules! newtypes {
        ($($n:ident),*) => {$(
            #[repr(transparent)]
            #[derive(Clone, Copy, Debug, Default)]
            pub struct $n(pub i32);
        )*};
    }
    newtypes!(
        BOOL, D3D12_BLEND, D3D12_BLEND_OP, D3D12_LOGIC_OP, D3D12_FILL_MODE, D3D12_CULL_MODE,
        D3D12_CONSERVATIVE_RASTERIZATION_MODE, D3D12_DEPTH_WRITE_MASK, D3D12_COMPARISON_FUNC,
        D3D12_STENCIL_OP, DXGI_FORMAT
    );

    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default)]
    pub struct D3D12_RENDER_TARGET_BLEND_DESC {
        BlendEnable: BOOL,
        LogicOpEnable: BOOL,
        SrcBlend: D3D12_BLEND,
        DestBlend: D3D12_BLEND,
        BlendOp: D3D12_BLEND_OP,
        SrcBlendAlpha: D3D12_BLEND,
        DestBlendAlpha: D3D12_BLEND,
        BlendOpAlpha: D3D12_BLEND_OP,
        LogicOp: D3D12_LOGIC_OP,
        RenderTargetWriteMask: u8,
    }
    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default)]
    pub struct D3D12_BLEND_DESC {
        AlphaToCoverageEnable: BOOL,
        IndependentBlendEnable: BOOL,
        RenderTarget: [D3D12_RENDER_TARGET_BLEND_DESC; 8],
    }
    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default)]
    pub struct D3D12_RASTERIZER_DESC {
        FillMode: D3D12_FILL_MODE,
        CullMode: D3D12_CULL_MODE,
        FrontCounterClockwise: BOOL,
        DepthBias: i32,
        DepthBiasClamp: f32,
        SlopeScaledDepthBias: f32,
        DepthClipEnable: BOOL,
        MultisampleEnable: BOOL,
        AntialiasedLineEnable: BOOL,
        ForcedSampleCount: u32,
        ConservativeRaster: D3D12_CONSERVATIVE_RASTERIZATION_MODE,
    }
    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default)]
    pub struct D3D12_DEPTH_STENCILOP_DESC {
        StencilFailOp: D3D12_STENCIL_OP,
        StencilDepthFailOp: D3D12_STENCIL_OP,
        StencilPassOp: D3D12_STENCIL_OP,
        StencilFunc: D3D12_COMPARISON_FUNC,
    }
    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default)]
    pub struct D3D12_DEPTH_STENCIL_DESC {
        DepthEnable: BOOL,
        DepthWriteMask: D3D12_DEPTH_WRITE_MASK,
        DepthFunc: D3D12_COMPARISON_FUNC,
        StencilEnable: BOOL,
        StencilReadMask: u8,
        StencilWriteMask: u8,
        FrontFace: D3D12_DEPTH_STENCILOP_DESC,
        BackFace: D3D12_DEPTH_STENCILOP_DESC,
    }
    /// `D3D12_DEPTH_STENCIL_DESC1`: the same, then the depth bounds test.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct DepthStencil1 {
        desc: D3D12_DEPTH_STENCIL_DESC,
        bounds: BOOL,
    }
    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default)]
    pub struct D3D12_RT_FORMAT_ARRAY {
        RTFormats: [DXGI_FORMAT; 8],
        NumRenderTargets: u32,
    }
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct DXGI_SAMPLE_DESC {
        Count: u32,
        Quality: u32,
    }

    fn pc_format(f: u32) -> u32 {
        match f {
            118 => 45,
            119 => 46,
            120 => 47,
            other => other,
        }
    }

    fn target_format(f: u32, stand_ins: bool) -> u32 {
        match f {
            86 | 115 if stand_ins => 28,
            67 if stand_ins => 10,
            other => other,
        }
    }

    /// A `T` from the front of `data`, zeros past its end.
    fn read<T: Copy>(data: &[u8]) -> T {
        let mut room = [0u8; 4 + 336];
        room[..data.len().min(336)].copy_from_slice(&data[..data.len().min(336)]);
        // SAFETY: `room` is larger than every `T` read here, all of plain integers and floats.
        unsafe { room.as_ptr().cast::<T>().read_unaligned() }
    }

    fn u32s(data: &[u8]) -> impl Iterator<Item = u32> + '_ {
        data.as_chunks::<4>().0.iter().map(|w| u32::from_le_bytes(*w))
    }

    /// A recorded input layout's elements, as that run's description writes each.
    fn inputs(data: &[u8]) -> Option<Vec<String>> {
        let mut at = data;
        let mut take = |n: usize| -> Option<&[u8]> {
            let (head, rest) = (at.get(..n)?, at.get(n..)?);
            at = rest;
            Some(head)
        };
        let count = u32::from_le_bytes(take(4)?.try_into().ok()?);
        let mut out = Vec::new();
        for _ in 0..count {
            let len = u32::from_le_bytes(take(4)?.try_into().ok()?) as usize;
            let name = std::ffi::CString::new(take(len)?).ok()?;
            let f: Vec<u32> = u32s(take(24)?).collect();
            out.push(format!("{name:?} {} {} {} {} {} {}", f[0], pc_format(f[1]) as i32, f[2], f[3], f[4] as i32, f[5]));
        }
        Some(out)
    }

    /// The description of a stream's recorded subobjects.
    pub fn describe(state: &[(u32, &[u8])], stand_ins: bool) -> String {
        let target = D3D12_RENDER_TARGET_BLEND_DESC {
            SrcBlend: D3D12_BLEND(2),
            DestBlend: D3D12_BLEND(1),
            BlendOp: D3D12_BLEND_OP(1),
            SrcBlendAlpha: D3D12_BLEND(2),
            DestBlendAlpha: D3D12_BLEND(1),
            BlendOpAlpha: D3D12_BLEND_OP(1),
            LogicOp: D3D12_LOGIC_OP(4),
            RenderTargetWriteMask: 15,
            ..Default::default()
        };
        let keep = D3D12_DEPTH_STENCILOP_DESC {
            StencilFailOp: D3D12_STENCIL_OP(1),
            StencilDepthFailOp: D3D12_STENCIL_OP(1),
            StencilPassOp: D3D12_STENCIL_OP(1),
            StencilFunc: D3D12_COMPARISON_FUNC(8),
        };
        let mut blend = D3D12_BLEND_DESC { RenderTarget: [target; 8], ..Default::default() };
        let mut sample_mask = u32::MAX;
        let mut rasterizer = D3D12_RASTERIZER_DESC {
            FillMode: D3D12_FILL_MODE(3),
            CullMode: D3D12_CULL_MODE(3),
            DepthClipEnable: BOOL(1),
            ..Default::default()
        };
        let mut depth = D3D12_DEPTH_STENCIL_DESC {
            DepthEnable: BOOL(1),
            DepthWriteMask: D3D12_DEPTH_WRITE_MASK(1),
            DepthFunc: D3D12_COMPARISON_FUNC(2),
            StencilReadMask: 0xff,
            StencilWriteMask: 0xff,
            FrontFace: keep,
            BackFace: keep,
            ..Default::default()
        };
        let (mut bounds, mut elements, mut strip_cut, mut topology) = (false, Vec::new(), 0i32, 0i32);
        let mut targets = D3D12_RT_FORMAT_ARRAY::default();
        let (mut depth_format, mut samples) = (0i32, DXGI_SAMPLE_DESC { Count: 1, Quality: 0 });
        for &(kind, data) in state {
            match kind {
                8 => blend = read(data),
                9 => sample_mask = read(data),
                10 => rasterizer = read(data),
                11 => (depth, bounds) = (read(data), false),
                21 => {
                    let d: DepthStencil1 = read(data);
                    (depth, bounds) = (d.desc, d.bounds.0 != 0);
                }
                12 => {
                    if let Some(e) = inputs(data) {
                        elements = e;
                    }
                }
                13 => strip_cut = read(data),
                14 => topology = read(data),
                15 => {
                    targets = read(data);
                    for f in &mut targets.RTFormats {
                        f.0 = target_format(pc_format(f.0 as u32), stand_ins) as i32;
                    }
                }
                16 => depth_format = pc_format(read(data)) as i32,
                17 => samples = read(data),
                _ => {}
            }
        }
        let bounds = if bounds { " depth-bounds" } else { "" };
        format!(
            "{blend:?} {sample_mask} {rasterizer:?} {depth:?}{bounds} {elements:?} {strip_cut} {topology} {targets:?} {depth_format} {samples:?}"
        )
    }

    /// The key of a record: its shaders in order, then its description (none for no stream).
    pub fn of(shaders: &[(&str, String)], state: Option<&[(u32, &[u8])]>, stand_ins: bool) -> String {
        let mut h = blake3::Hasher::new();
        for (stage, hash) in shaders {
            h.update(stage.as_bytes()).update(hash.as_bytes());
        }
        if let Some(state) = state {
            h.update(describe(state, stand_ins).as_bytes());
        }
        h.finalize().to_hex()[..32].to_owned()
    }
}

fn main() -> Result<(), String> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let drawn_file = args.iter().position(|a| a == "--drawn").map(|i| {
        let file = args.get(i + 1).cloned();
        args.drain(i..(i + 2).min(args.len()));
        file
    });
    let [from, out, ..] = args.as_slice() else {
        return Err("usage: compile_once_list <record folder> <out folder> [compute|all] [mesh|all] [--drawn <file>]".into());
    };
    let count = |i: usize| match args.get(i).map(String::as_str) {
        None => Ok(250),
        Some("all") => Ok(usize::MAX),
        Some(n) => n.parse::<usize>().map_err(|e| format!("{n}: {e}")),
    };
    let (compute, mesh) = (count(2)?, count(3)?);
    let (from, out) = (PathBuf::from(from), PathBuf::from(out));
    let read = |name: &str| std::fs::read(from.join(name)).map_err(|e| format!("{}: {e}", from.join(name).display()));
    let (pipelines, shaders) = (read(list::PIPELINES)?, read(list::SHADERS)?);
    let containers = list::containers(&shaders);
    let listed = list::records(&pipelines);

    let named: HashSet<&str> = listed.iter().flat_map(|l| l.shaders.iter().map(|s| s.1.as_str())).collect();
    let found = named.iter().filter(|h| containers.contains_key(**h)).count();
    let makeable = |l: &&Listed| {
        l.kind().is_some()
            && l.shaders.iter().all(|s| containers.contains_key(&s.1))
            && (l.kind() == Some(Kind::Compute) || l.state.as_deref().and_then(list::graphics).is_some_and(|g| g.names_targets()))
    };
    // The drawn ones first, when the run's list of them is given.
    let mut drawn: Vec<&Listed> = Vec::new();
    if let Some(file) = drawn_file {
        let file = file.ok_or("--drawn needs a file")?;
        let text = std::fs::read_to_string(&file).map_err(|e| format!("{file}: {e}"))?;
        let keys: HashSet<&str> = text.lines().map(str::trim).filter(|k| !k.is_empty()).collect();
        let (mut matched, mut by_stand_in) = (HashSet::new(), 0usize);
        for l in &listed {
            let plain = key::of(&l.shaders, l.state.as_deref(), false);
            let stood = key::of(&l.shaders, l.state.as_deref(), true);
            let hit = [&plain, &stood].into_iter().find(|k| keys.contains(k.as_str()));
            if let Some(k) = hit {
                by_stand_in += usize::from(*k != plain);
                if matched.insert(k.clone()) && makeable(&l) {
                    drawn.push(l);
                }
            }
        }
        println!(
            "drawn: {} keys listed, {} found among the records ({by_stand_in} with stood-in target formats); {} of them makeable here ({} mesh)",
            keys.len(),
            matched.len(),
            drawn.len(),
            drawn.iter().filter(|l| l.kind() == Some(Kind::Mesh)).count()
        );
    }
    let first: HashSet<*const Listed> = drawn.iter().map(|l| *l as *const Listed).collect();
    let rest = |kind: Kind| -> Vec<&Listed> {
        listed.iter().filter(|l| l.kind() == Some(kind) && makeable(l) && !first.contains(&(*l as *const Listed))).collect()
    };
    let (all_compute, all_mesh) = (rest(Kind::Compute), rest(Kind::Mesh));
    println!(
        "{} creations, {} containers; {} shader hashes named, {found} of them found by the host's hash; makeable besides the drawn: {} compute, {} mesh",
        listed.len(),
        containers.len(),
        named.len(),
        all_compute.len(),
        all_mesh.len()
    );

    let picked: Vec<&Listed> =
        drawn.iter().copied().chain(spread(&all_compute, compute)).chain(spread(&all_mesh, mesh)).collect();
    let (mut needed, mut seen): (Vec<&str>, HashSet<&str>) = Default::default();
    for h in picked.iter().flat_map(|l| l.shaders.iter().map(|s| s.1.as_str())) {
        if seen.insert(h) {
            needed.push(h);
        }
    }
    std::fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
    let write = |name: &str, bytes: Vec<u8>| std::fs::write(out.join(name), &bytes).map(|()| bytes.len()).map_err(|e| format!("{name}: {e}"));
    let bytes = write(list::PIPELINES, list::records_file(picked.iter().copied()))?
        + write(list::SHADERS, list::containers_file(needed.iter().map(|h| containers[*h])))?;
    println!(
        "wrote {} creations ({} drawn first, then {} compute, then mesh) and {} containers, {} MiB, to {}",
        picked.len(),
        drawn.len(),
        compute.min(all_compute.len()),
        needed.len(),
        bytes >> 20,
        out.display()
    );
    Ok(())
}
