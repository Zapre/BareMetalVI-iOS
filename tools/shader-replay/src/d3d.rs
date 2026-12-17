//! One dispatch of a translated compute program on D3D12, bound as a run spec says.
//!
//! The device, root signature and pipeline are the translator's own
//! (`baremetal_shader::emit::host::Host::new`, `root_signature_for`, `compute_pipeline_with`,
//! feature `host`). The dispatch itself is adapted from `Host::dispatch` and its test-only helpers
//! (`transition`, `View`, `Root`, `Dispatch`), which are `#[cfg(test)]` and so not reachable from
//! here: crates/baremetal-shader/src/emit/host.rs, lines 1240-1259 (`transition`, copied
//! verbatim below) and 1359-1986 (`dispatch`: committed resources, upload and readback buffers,
//! raw SRV/UAV descriptions, the null raw views at `NULL_BUFFER_VIEW`, root arguments, the fence
//! wait with its device-removed check). Changed here: the heap is filled with null views first
//! (a slot no view takes must not be read uninitialised on a GPU), title memory goes behind a page
//! table, timestamps time the dispatch, and every unordered buffer is read back to a file.

use std::path::Path;
use std::time::Instant;

use baremetal_shader::emit::{
    DISPATCH_THREADS, HEAP_VIEWS, HostShader, NULL_BUFFER_VIEW, VIEW_KINDS, VIEW_MARK_NONE,
    VIEW_STRIDES, VIEW_WRITES_BYTES, host::Host,
};
use baremetal_shader::{NativeProgram, ResourceType, RootType};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::spec::{Rng, Spec};
use crate::translate::{RootParam, root_params};

/// The replay's own heap entries, at the top of the heap it makes (`heap` entries): the null
/// pair the page table names for pages with no copy, and title memory's pair below it.
fn null_pair(heap: u32) -> u32 {
    heap - 4
}
fn memory_pair(heap: u32) -> u32 {
    heap - 6
}

/// The resource heap's size: the translator's [`HEAP_VIEWS`] where the device allows a
/// shader-visible heap that large, else the most it allows (NVIDIA: 1,000,000).
fn heap_size(dev: &ID3D12Device) -> u32 {
    let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS19::default();
    // SAFETY: the query writes the structure of the given size.
    let ok = unsafe {
        dev.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS19,
            (&raw mut o).cast(),
            size_of_val(&o) as u32,
        )
    }
    .is_ok();
    if ok && o.MaxViewDescriptorHeapSize > 0 {
        o.MaxViewDescriptorHeapSize.min(HEAP_VIEWS)
    } else {
        1_000_000
    }
}
/// Bytes of a title page (the page table's granularity).
const PAGE: u64 = 1 << 16;
/// Where the view-address table says buffer views start, in title addresses (made up: a view
/// at heap index i is at `FAKE_VIEW_BASE + i * 2^24`).
const FAKE_VIEW_BASE: u64 = 0x40_0000_0000;

pub struct Replayed {
    pub status: String,
    pub fields: Vec<(&'static str, String)>,
}

fn err(e: windows::core::Error) -> String {
    e.message().to_string()
}

/// Copied verbatim from crates/baremetal-shader/src/emit/host.rs, lines 1240-1259 (test-only there).
pub fn transition(
    r: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: a borrowed pointer; the barrier never releases it.
                pResource: unsafe { std::mem::transmute_copy(r) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

/// A view the replay puts in the heap.
struct HeapView {
    index: u32,
    kind: String,
    words: Vec<u32>,
    stride: u32,
    size: (u32, u32),
    label: String,
}

struct Ctx<'a> {
    dev: &'a ID3D12Device,
    list: ID3D12GraphicsCommandList,
    keep: Vec<ID3D12Resource>,
    /// (file name, resource in UNORDERED_ACCESS, bytes, readback, texture size).
    reads: Vec<(
        String,
        ID3D12Resource,
        u64,
        ID3D12Resource,
        Option<(u32, u32)>,
    )>,
}

impl Ctx<'_> {
    unsafe fn make(
        &self,
        heap: D3D12_HEAP_TYPE,
        desc: &D3D12_RESOURCE_DESC,
        state: D3D12_RESOURCE_STATES,
    ) -> Result<ID3D12Resource, String> {
        let mut r: Option<ID3D12Resource> = None;
        // SAFETY: valid descriptions and out pointer.
        unsafe {
            self.dev
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: heap,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    desc,
                    state,
                    None,
                    &mut r,
                )
                .map_err(err)?;
        }
        r.ok_or_else(|| "no resource".into())
    }

    fn buffer_desc(bytes: u64, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: flags,
            ..Default::default()
        }
    }

    /// A default-heap buffer holding `words` (at least 256 bytes), left in `state`; with
    /// `read`, read back after the dispatch into `<read>.bin` (then `state` must be
    /// UNORDERED_ACCESS).
    unsafe fn buffer(
        &mut self,
        words: &[u32],
        state: D3D12_RESOURCE_STATES,
        read: Option<String>,
    ) -> Result<ID3D12Resource, String> {
        let bytes = ((words.len() * 4) as u64).max(256).next_multiple_of(256);
        // SAFETY: resources and mappings of the sizes made here.
        unsafe {
            let b = self.make(
                D3D12_HEAP_TYPE_DEFAULT,
                &Self::buffer_desc(bytes, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS),
                D3D12_RESOURCE_STATE_COPY_DEST,
            )?;
            let up = self.make(
                D3D12_HEAP_TYPE_UPLOAD,
                &Self::buffer_desc(bytes, D3D12_RESOURCE_FLAG_NONE),
                D3D12_RESOURCE_STATE_GENERIC_READ,
            )?;
            let mut p = std::ptr::null_mut();
            up.Map(0, None, Some(&mut p)).map_err(err)?;
            std::ptr::write_bytes(p.cast::<u8>(), 0, bytes as usize);
            std::ptr::copy_nonoverlapping(words.as_ptr(), p.cast::<u32>(), words.len());
            up.Unmap(0, None);
            self.list.CopyBufferRegion(&b, 0, &up, 0, bytes);
            self.list
                .ResourceBarrier(&[transition(&b, D3D12_RESOURCE_STATE_COPY_DEST, state)]);
            self.keep.push(up);
            if let Some(name) = read {
                let rb = self.make(
                    D3D12_HEAP_TYPE_READBACK,
                    &Self::buffer_desc(bytes, D3D12_RESOURCE_FLAG_NONE),
                    D3D12_RESOURCE_STATE_COPY_DEST,
                )?;
                self.reads
                    .push((name, b.clone(), (words.len() * 4) as u64, rb, None));
            }
            self.keep.push(b.clone());
            Ok(b)
        }
    }

    /// An RGBA32F texture of `texels` (zeros or random words), as SRV or UAV.
    unsafe fn texture(
        &mut self,
        w: u32,
        h: u32,
        words: &[u32],
        uav: bool,
        read: Option<String>,
    ) -> Result<ID3D12Resource, String> {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(w),
            Height: h,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Flags: if uav {
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
            } else {
                D3D12_RESOURCE_FLAG_NONE
            },
            ..Default::default()
        };
        let pitch = (w * 16).next_multiple_of(256);
        let footprint = |r: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(r) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                        Width: w,
                        Height: h,
                        Depth: 1,
                        RowPitch: pitch,
                    },
                },
            },
        };
        let sub = |r: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above.
            pResource: unsafe { std::mem::transmute_copy(r) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        };
        // SAFETY: as in `buffer`.
        unsafe {
            let t = self.make(
                D3D12_HEAP_TYPE_DEFAULT,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )?;
            let bytes = u64::from(pitch * h);
            let up = self.make(
                D3D12_HEAP_TYPE_UPLOAD,
                &Self::buffer_desc(bytes, D3D12_RESOURCE_FLAG_NONE),
                D3D12_RESOURCE_STATE_GENERIC_READ,
            )?;
            let mut p = std::ptr::null_mut();
            up.Map(0, None, Some(&mut p)).map_err(err)?;
            std::ptr::write_bytes(p.cast::<u8>(), 0, bytes as usize);
            for y in 0..h as usize {
                let row = &words[(y * w as usize * 4).min(words.len())
                    ..((y + 1) * w as usize * 4).min(words.len())];
                std::ptr::copy_nonoverlapping(
                    row.as_ptr(),
                    p.cast::<u8>().add(y * pitch as usize).cast::<u32>(),
                    row.len(),
                );
            }
            up.Unmap(0, None);
            self.list
                .CopyTextureRegion(&sub(&t), 0, 0, 0, &footprint(&up), None);
            let state = if uav {
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS
            } else {
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
            };
            self.list
                .ResourceBarrier(&[transition(&t, D3D12_RESOURCE_STATE_COPY_DEST, state)]);
            self.keep.push(up);
            if let Some(name) = read {
                let rb = self.make(
                    D3D12_HEAP_TYPE_READBACK,
                    &Self::buffer_desc(bytes, D3D12_RESOURCE_FLAG_NONE),
                    D3D12_RESOURCE_STATE_COPY_DEST,
                )?;
                self.reads.push((name, t.clone(), bytes, rb, Some((w, h))));
            }
            self.keep.push(t.clone());
            Ok(t)
        }
    }
}

fn raw_srv(n: u32) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_SRV {
                NumElements: n,
                Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                ..Default::default()
            },
        },
    }
}

fn raw_uav(n: u32) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_UAV {
                NumElements: n,
                Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                ..Default::default()
            },
        },
    }
}

fn texture_srv() -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MipLevels: 1,
                ..Default::default()
            },
        },
    }
}

/// The heap index a used table resource is read at for a table whose first descriptor is heap
/// index `base`: console descriptors are 32 bytes (8 dwords), so the range's offset in the table
/// in dwords / 8 (the translator's `createHandleFromHeap` index is `(user data + offset bytes) / 32`).
pub fn table_index(base: u32, table_offset_dwords: u32) -> u32 {
    base + table_offset_dwords / 8
}

/// Builds the views a spec asks for, the automatic ones for table resources it does not name, and
/// the user data. Returns (views, user data, notes).
fn plan(
    s: &HostShader,
    native: Option<&NativeProgram>,
    spec: &Spec,
    groups: [u32; 3],
    heap: u32,
    rng: &mut Rng,
) -> Result<(Vec<HeapView>, Vec<u32>, Vec<String>), String> {
    let mut notes = Vec::new();
    let mut views = Vec::new();
    for v in &spec.view {
        let n = match v.kind.as_str() {
            "texture_srv" | "texture_uav" => (v.width * v.height * 4) as usize,
            _ => v.dwords.max(1) as usize,
        };
        let mut words = v.data.make(n, rng)?;
        if spec.faults.zero_views.contains(&v.index) {
            words.iter_mut().for_each(|w| *w = 0);
            notes.push(format!("fault: view {} zeroed", v.index));
        }
        for [i, first, count] in &spec.faults.zero_ranges {
            if *i == v.index {
                for w in words.iter_mut().skip(*first as usize).take(*count as usize) {
                    *w = 0;
                }
                notes.push(format!(
                    "fault: view {i} dwords {first}..{} zeroed",
                    first + count
                ));
            }
        }
        views.push(HeapView {
            index: v.index,
            kind: v.kind.clone(),
            words,
            stride: v.stride,
            size: (v.width, v.height),
            label: format!("heap_{}", v.index),
        });
    }
    // Table bases by title slot.
    let base_of = |slot: u8| {
        spec.table
            .iter()
            .find(|t| t.slot == slot)
            .map_or(0, |t| t.base)
    };
    if spec.auto_views
        && let Some(p) = native
    {
        for u in p.used.iter().filter(|u| u.root == RootType::Table) {
            let index = table_index(base_of(u.slot), u.table_offset_dwords);
            if views
                .iter()
                .any(|v| v.index == index || (v.kind == "raw_pair" && v.index + 1 == index))
            {
                continue;
            }
            let kind = match u.kind {
                ResourceType::Uav => "raw_uav",
                _ => "raw_srv",
            };
            let mut words = vec![0; spec.auto_view_dwords.max(1) as usize];
            if spec.faults.zero_views.contains(&index) {
                words.iter_mut().for_each(|w| *w = 0);
            }
            // The element size the title's view has (structured), else 4 (raw).
            let stride = if u.stride > 1 { u.stride } else { 4 };
            notes.push(format!("auto view: heap {index} {kind} {} dwords zeroed, stride {stride} (title slot {} table+{} reg {} {:?})", words.len(), u.slot, u.table_offset_dwords, u.lower_bound, u.kind));
            views.push(HeapView {
                index,
                kind: kind.into(),
                words,
                stride,
                size: (0, 0),
                label: format!("heap_{index}"),
            });
        }
    }
    for v in &views {
        if v.index + 1 >= memory_pair(heap) {
            return Err(format!(
                "heap index {} is past the views a spec may set (below {})",
                v.index,
                memory_pair(heap)
            ));
        }
    }
    // User data.
    let n = s.user_data_dwords().max(1) as usize;
    let mut ud = match spec.user_data.fill.as_deref().unwrap_or("zero") {
        "zero" => vec![0; n],
        "const" => vec![spec.user_data.value; n],
        "random" => (0..n).map(|_| rng.next()).collect(),
        o => return Err(format!("user_data fill {o:?}")),
    };
    let threads = native
        .and_then(crate::translate::group_size)
        .unwrap_or([1, 1, 1]);
    for u in &s.user_data {
        let at = u.index as usize;
        if at >= ud.len() {
            continue;
        }
        if u.slot == DISPATCH_THREADS {
            ud[at] = groups[u.dword as usize % 3] * threads[u.dword as usize % 3];
        } else if u.root == RootType::Table && spec.table.iter().any(|t| t.slot == u.slot) {
            ud[at] = base_of(u.slot) * 32;
        }
    }
    if let Some(tm) = &spec.title_memory {
        for [lo, hi, off] in &spec.user_data.title_address {
            let a = tm.base + off;
            if let Some(w) = ud.get_mut(*lo as usize) {
                *w = a as u32;
            }
            if let Some(w) = ud.get_mut(*hi as usize) {
                *w = (a >> 32) as u32;
            }
        }
    }
    for (k, v) in &spec.user_data.values {
        let i: usize = k
            .parse()
            .map_err(|_| format!("user_data.values key {k:?}"))?;
        if i < ud.len() {
            ud[i] = *v;
        } else {
            notes.push(format!(
                "user data dword {i} is past the {} the program reads; ignored",
                ud.len()
            ));
        }
    }
    Ok((views, ud, notes))
}

/// The page table (translator notes, "Title memory") for the spec's title memory, whose raw view
/// pair is at [`memory_pair`]; block 0 and every page not mapped name the null pair.
fn page_table(spec: &Spec, heap: u32) -> Result<(Vec<u32>, u32, Vec<String>), String> {
    let (null, memory) = (null_pair(heap), memory_pair(heap));
    let mut t = vec![0u32; 4096];
    let null_block = || std::iter::repeat_n([null, 0], 4096).flatten();
    t.extend(null_block());
    let mut notes = Vec::new();
    let mut blocks = 1u32;
    if let Some(tm) = &spec.title_memory {
        if tm.base % PAGE != 0 {
            return Err("title_memory.base must be 64 KiB aligned".into());
        }
        let end = tm.base + u64::from(tm.pages) * PAGE;
        if end > 1 << 40 || (tm.base >> 32) != ((end - 1) >> 32) {
            return Err("title memory must lie below 2^40 and inside one 4 GiB span (the page table's start is a low dword)".into());
        }
        let dropped = crate::spec::pages(&tm.drop_pages)?;
        let mut l1_block = std::collections::HashMap::new();
        for p in 0..tm.pages {
            let a = tm.base + u64::from(p) * PAGE;
            let l1 = (a >> 28) as usize;
            let block = *l1_block.entry(l1).or_insert_with(|| {
                let b = blocks;
                blocks += 1;
                t[l1] = b;
                t.extend(null_block());
                b
            });
            let entry = 4096 + 2 * (block as usize * 4096 + ((a >> 16) & 0xFFF) as usize);
            if dropped.contains(&p) {
                continue;
            }
            t[entry..entry + 2].copy_from_slice(&[memory, tm.base as u32]);
        }
        if !dropped.is_empty() {
            notes.push(format!(
                "fault: title pages {:?} dropped from the page table (null view)",
                dropped
            ));
        }
    }
    Ok((t, blocks, notes))
}

/// Runs the dispatch; writes outputs under `out/out/`.
pub fn replay(
    s: &HostShader,
    native: Option<&NativeProgram>,
    spec: &Spec,
    groups: [u32; 3],
    hardware: bool,
    out: &Path,
) -> Result<Replayed, String> {
    let setup = Instant::now();
    let mut rng = Rng::new(spec.seed);
    let host = Host::new(!hardware)?;
    let heap = heap_size(&host.device);
    if heap < HEAP_VIEWS && s.heap {
        return Err(format!(
            "refused: the program takes descriptors at heap indices it computes (up to {}) and this device's heap holds {heap}: an index past it is undefined on a GPU",
            HEAP_VIEWS - 1
        ));
    }
    let (views, ud, mut notes) = plan(s, native, spec, groups, heap, &mut rng)?;
    let (table, blocks, n2) = page_table(spec, heap)?;
    notes.extend(n2);
    if heap < HEAP_VIEWS {
        notes.push(format!("heap of {heap} entries (the device's most), not {HEAP_VIEWS}: the translator's null buffer views at {} are not in it", NULL_BUFFER_VIEW));
    }
    let root = host
        .root_signature_for(&[(s, D3D12_SHADER_VISIBILITY_ALL)])
        .map_err(|e| format!("root signature: {e}"))?;
    let pso = host
        .compute_pipeline_with(&root, &s.dxil)
        .map_err(|e| format!("pipeline: {e}"))?;
    let dev = &host.device;
    let outs = out.join("out");
    let _ = std::fs::create_dir_all(&outs);
    // SAFETY: D3D12 calls with descriptions that outlive them; every resource is kept until the
    // fence says the GPU is done (as `Host::dispatch`).
    unsafe {
        let queue: ID3D12CommandQueue = dev
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                ..Default::default()
            })
            .map_err(err)?;
        let alloc: ID3D12CommandAllocator = dev
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
            .map_err(err)?;
        let list: ID3D12GraphicsCommandList = dev
            .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, &pso)
            .map_err(err)?;
        let mut cx = Ctx {
            dev,
            list: list.clone(),
            keep: Vec::new(),
            reads: Vec::new(),
        };

        // The heap: every slot a null view first, then the views.
        let heap_desc = |visible: bool| D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: heap,
            Flags: if visible {
                D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE
            } else {
                D3D12_DESCRIPTOR_HEAP_FLAG_NONE
            },
            ..Default::default()
        };
        let staging: ID3D12DescriptorHeap = dev
            .CreateDescriptorHeap(&heap_desc(false))
            .map_err(|e| format!("staging heap of {heap}: {}", err(e)))?;
        let visible: ID3D12DescriptorHeap = dev
            .CreateDescriptorHeap(&heap_desc(true))
            .map_err(|e| format!("shader-visible heap of {heap}: {}", err(e)))?;
        let samplers: ID3D12DescriptorHeap = dev
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER,
                NumDescriptors: 1,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                ..Default::default()
            })
            .map_err(err)?;
        let step =
            dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        let at = |i: u32| {
            let mut h = staging.GetCPUDescriptorHandleForHeapStart();
            h.ptr += i as usize * step;
            h
        };
        match spec.heap_fill.as_str() {
            "raw_srv" => dev.CreateShaderResourceView(None, Some(&raw_srv(0)), at(0)),
            "raw_uav" => dev.CreateUnorderedAccessView(None, None, Some(&raw_uav(0)), at(0)),
            "texture2d" => dev.CreateShaderResourceView(None, Some(&texture_srv()), at(0)),
            o => return Err(format!("heap_fill {o:?}: raw_srv, raw_uav or texture2d")),
        }
        let mut filled = 1u32;
        while filled < heap {
            let n = filled.min(heap - filled);
            dev.CopyDescriptorsSimple(n, at(filled), at(0), D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            filled += n;
        }
        // The translator's null buffer views, and the replay's null pair.
        if heap == HEAP_VIEWS {
            dev.CreateShaderResourceView(None, Some(&raw_srv(1)), at(NULL_BUFFER_VIEW));
            dev.CreateUnorderedAccessView(None, None, Some(&raw_uav(1)), at(NULL_BUFFER_VIEW - 1));
        }
        dev.CreateShaderResourceView(None, Some(&raw_srv(0)), at(null_pair(heap)));
        dev.CreateUnorderedAccessView(None, None, Some(&raw_uav(0)), at(null_pair(heap) + 1));

        // The view-stride table (with image metadata and view kinds), view addresses, marks.
        let mut strides = vec![0u32; (VIEW_KINDS + HEAP_VIEWS) as usize];
        let mut addresses = vec![0u32; HEAP_VIEWS as usize * 8];
        let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let srv_state = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        for v in &views {
            let n = v.words.len() as u32;
            let i = v.index;
            // The view-stride table's element size of a raw view (4 unless the spec says).
            let rs = if v.stride > 0 { v.stride } else { 4 };
            let mut address = |i: u32, stride: u32| {
                let a = FAKE_VIEW_BASE + (u64::from(i) << 24);
                addresses[i as usize * 8..i as usize * 8 + 3].copy_from_slice(&[
                    a as u32,
                    (a >> 32) as u32 & 0xFFFF | stride << 16,
                    n * 4,
                ]);
            };
            match v.kind.as_str() {
                "raw_srv" => {
                    let b = cx.buffer(&v.words, srv_state, None)?;
                    dev.CreateShaderResourceView(&b, Some(&raw_srv(n)), at(i));
                    strides[i as usize] = rs;
                    address(i, rs);
                }
                "raw_uav" => {
                    let b = cx.buffer(&v.words, uav, Some(v.label.clone()))?;
                    dev.CreateUnorderedAccessView(&b, None, Some(&raw_uav(n)), at(i));
                    strides[i as usize] = rs;
                    address(i, rs);
                }
                "raw_pair" => {
                    let b = cx.buffer(&v.words, uav, Some(v.label.clone()))?;
                    dev.CreateShaderResourceView(&b, Some(&raw_srv(n)), at(i));
                    dev.CreateUnorderedAccessView(&b, None, Some(&raw_uav(n)), at(i + 1));
                    strides[i as usize] = rs;
                    strides[i as usize + 1] = rs;
                    address(i, rs);
                    address(i + 1, rs);
                }
                "structured_srv" => {
                    let stride = v.stride.max(4);
                    let b = cx.buffer(&v.words, srv_state, None)?;
                    let mut d = raw_srv(n * 4 / stride);
                    d.Format = DXGI_FORMAT_UNKNOWN;
                    d.Anonymous.Buffer.Flags = D3D12_BUFFER_SRV_FLAG_NONE;
                    d.Anonymous.Buffer.StructureByteStride = stride;
                    dev.CreateShaderResourceView(&b, Some(&d), at(i));
                    strides[i as usize] = stride;
                    address(i, stride);
                }
                "typed_srv" | "typed_uav" => {
                    // An RGBA32F typed buffer view (`buffer_load_format` reads): 16-byte elements.
                    let elements = (n / 4).max(1);
                    if v.kind == "typed_srv" {
                        let b = cx.buffer(&v.words, srv_state, None)?;
                        let mut d = raw_srv(elements);
                        d.Format = DXGI_FORMAT_R32G32B32A32_FLOAT;
                        d.Anonymous.Buffer.Flags = D3D12_BUFFER_SRV_FLAG_NONE;
                        dev.CreateShaderResourceView(&b, Some(&d), at(i));
                    } else {
                        let b = cx.buffer(&v.words, uav, Some(v.label.clone()))?;
                        let mut d = raw_uav(elements);
                        d.Format = DXGI_FORMAT_R32G32B32A32_FLOAT;
                        d.Anonymous.Buffer.Flags = D3D12_BUFFER_UAV_FLAG_NONE;
                        dev.CreateUnorderedAccessView(&b, None, Some(&d), at(i));
                    }
                    strides[i as usize] = 16;
                    address(i, 16);
                }
                "texture_srv" => {
                    let (w, h) = v.size;
                    let t = cx.texture(w.max(1), h.max(1), &v.words, false, None)?;
                    dev.CreateShaderResourceView(&t, None, at(i));
                    strides[(VIEW_KINDS + i) as usize] = 2;
                }
                "texture_uav" => {
                    let (w, h) = v.size;
                    let t =
                        cx.texture(w.max(1), h.max(1), &v.words, true, Some(v.label.clone()))?;
                    dev.CreateUnorderedAccessView(&t, None, None, at(i));
                }
                o => return Err(format!("view kind {o:?}")),
            }
        }

        // Title memory and its raw pair.
        if let Some(tm) = &spec.title_memory {
            let dwords = tm.pages as usize * (PAGE as usize / 4);
            let mut words = tm.data.make(dwords, &mut rng)?;
            for p in crate::spec::pages(&tm.zero_pages)? {
                let from = p as usize * PAGE as usize / 4;
                for w in words.iter_mut().skip(from).take(PAGE as usize / 4) {
                    *w = 0;
                }
                notes.push(format!("fault: title page {p} zeroed"));
            }
            let b = cx.buffer(&words, uav, Some("title_memory".into()))?;
            dev.CreateShaderResourceView(&b, Some(&raw_srv(dwords as u32)), at(memory_pair(heap)));
            dev.CreateUnorderedAccessView(
                &b,
                None,
                Some(&raw_uav(dwords as u32)),
                at(memory_pair(heap) + 1),
            );
        }
        dev.CopyDescriptorsSimple(
            heap,
            visible.GetCPUDescriptorHandleForHeapStart(),
            staging.GetCPUDescriptorHandleForHeapStart(),
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
        );

        list.SetDescriptorHeaps(&[Some(visible.clone()), Some(samplers.clone())]);
        list.SetComputeRootSignature(&root);
        let mut bound = Vec::new();
        for (param, what) in root_params(s).iter().enumerate() {
            let param = param as u32;
            match *what {
                RootParam::UserData => {
                    list.SetComputeRoot32BitConstants(param, ud.len() as u32, ud.as_ptr().cast(), 0)
                }
                RootParam::Title { slot, kind } if kind == 1 && slot == VIEW_STRIDES => {
                    let b = cx.buffer(&strides, srv_state, None)?;
                    list.SetComputeRootShaderResourceView(param, b.GetGPUVirtualAddress());
                    bound.push(format!("{param}: view-stride table"));
                }
                RootParam::Title { slot, kind } => {
                    let mut words = spec
                        .root_views
                        .data
                        .make(spec.root_views.dwords.max(64) as usize, &mut rng)?;
                    if spec.faults.zero_root_views.contains(&slot) {
                        words.iter_mut().for_each(|w| *w = 0);
                        notes.push(format!("fault: root view of slot {slot} zeroed"));
                    }
                    match kind {
                        0 => {
                            let b = cx.buffer(
                                &words,
                                D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER,
                                None,
                            )?;
                            list.SetComputeRootConstantBufferView(param, b.GetGPUVirtualAddress());
                        }
                        1 => {
                            let b = cx.buffer(&words, srv_state, None)?;
                            list.SetComputeRootShaderResourceView(param, b.GetGPUVirtualAddress());
                        }
                        _ => {
                            let b = cx.buffer(&words, uav, Some(format!("root_{slot}_uav")))?;
                            list.SetComputeRootUnorderedAccessView(param, b.GetGPUVirtualAddress());
                        }
                    }
                    bound.push(format!(
                        "{param}: title root slot {slot} kind {kind}, {} dwords",
                        words.len()
                    ));
                }
                RootParam::PageTable => {
                    let b = cx.buffer(&table, srv_state, None)?;
                    list.SetComputeRootShaderResourceView(param, b.GetGPUVirtualAddress());
                    bound.push(format!("{param}: page table, {blocks} blocks"));
                }
                RootParam::PageMarks => {
                    // Two dwords per page-table entry with use marks; generous either way.
                    let b = cx.buffer(
                        &vec![0; 2 * 4096 * (blocks as usize + 1)],
                        uav,
                        Some("page_marks".into()),
                    )?;
                    list.SetComputeRootUnorderedAccessView(param, b.GetGPUVirtualAddress());
                    bound.push(format!("{param}: page marks"));
                }
                RootParam::ViewAddresses => {
                    let b = cx.buffer(&addresses, srv_state, None)?;
                    list.SetComputeRootShaderResourceView(param, b.GetGPUVirtualAddress());
                    bound.push(format!("{param}: view addresses"));
                }
                RootParam::ViewMarks => {
                    let b = cx.buffer(
                        &vec![VIEW_MARK_NONE; 2 * HEAP_VIEWS as usize],
                        srv_state,
                        None,
                    )?;
                    list.SetComputeRootShaderResourceView(param, b.GetGPUVirtualAddress());
                    bound.push(format!("{param}: view marks (none)"));
                }
                RootParam::ViewWrites => {
                    let b = cx.buffer(
                        &vec![0; VIEW_WRITES_BYTES as usize / 4],
                        uav,
                        Some("view_writes".into()),
                    )?;
                    list.SetComputeRootUnorderedAccessView(param, b.GetGPUVirtualAddress());
                    bound.push(format!("{param}: view writes"));
                }
            }
        }

        // Timestamps around the dispatch.
        let mut qh: Option<ID3D12QueryHeap> = None;
        dev.CreateQueryHeap(
            &D3D12_QUERY_HEAP_DESC {
                Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                Count: 2,
                NodeMask: 0,
            },
            &mut qh,
        )
        .map_err(|e| format!("query heap: {}", err(e)))?;
        let qh = qh.ok_or("no query heap")?;
        let stamps = cx.make(
            D3D12_HEAP_TYPE_READBACK,
            &Ctx::buffer_desc(256, D3D12_RESOURCE_FLAG_NONE),
            D3D12_RESOURCE_STATE_COPY_DEST,
        )?;
        list.EndQuery(&qh, D3D12_QUERY_TYPE_TIMESTAMP, 0);
        let [x, y, z] = groups;
        list.Dispatch(x, y, z);
        list.EndQuery(&qh, D3D12_QUERY_TYPE_TIMESTAMP, 1);
        list.ResolveQueryData(&qh, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &stamps, 0);
        for (_, r, bytes, rb, size) in &cx.reads {
            list.ResourceBarrier(&[transition(r, uav, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            match size {
                None => list.CopyBufferRegion(rb, 0, r, 0, *bytes),
                Some((w, h)) => {
                    let from = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(r),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            SubresourceIndex: 0,
                        },
                    };
                    let to = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(rb),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                                Offset: 0,
                                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                    Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                                    Width: *w,
                                    Height: *h,
                                    Depth: 1,
                                    RowPitch: (w * 16).next_multiple_of(256),
                                },
                            },
                        },
                    };
                    list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                }
            }
        }
        list.Close()
            .map_err(|e| format!("command list close: {}", err(e)))?;
        let notes_text = notes.join("\n");
        let _ = std::fs::write(
            out.join("bindings.txt"),
            format!(
                "user data: {:x?}\nviews:\n{}\nroot:\n{}\nnotes:\n{}\n",
                ud,
                views
                    .iter()
                    .map(|v| format!("  heap {} {} {} dwords", v.index, v.kind, v.words.len()))
                    .collect::<Vec<_>>()
                    .join("\n"),
                bound.join("\n"),
                notes_text
            ),
        );
        let setup_ms = setup.elapsed().as_secs_f64() * 1e3;
        let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err)?;
        println!("SUBMITTED groups={x},{y},{z} setup_ms={setup_ms:.0}");
        use std::io::Write;
        let _ = std::io::stdout().flush();
        let submitted = Instant::now();
        queue.ExecuteCommandLists(&[Some(list.cast().map_err(err)?)]);
        queue.Signal(&fence, 1).map_err(err)?;
        while fence.GetCompletedValue() < 1 {
            if let Err(e) = dev.GetDeviceRemovedReason() {
                let wall = submitted.elapsed().as_secs_f64() * 1e3;
                return Ok(Replayed {
                    status: "device_removed".into(),
                    fields: vec![("error", err(e)), ("wall_ms", format!("{wall:.3}"))],
                });
            }
            std::thread::sleep(std::time::Duration::from_micros(500));
        }
        let wall_ms = submitted.elapsed().as_secs_f64() * 1e3;
        if let Err(e) = dev.GetDeviceRemovedReason() {
            return Ok(Replayed {
                status: "device_removed".into(),
                fields: vec![("error", err(e)), ("wall_ms", format!("{wall_ms:.3}"))],
            });
        }
        let freq = queue.GetTimestampFrequency().unwrap_or(0);
        let mut p = std::ptr::null_mut();
        stamps.Map(0, None, Some(&mut p)).map_err(err)?;
        let t = std::slice::from_raw_parts(p.cast::<u64>(), 2);
        let gpu_ms = if freq > 0 {
            t[1].saturating_sub(t[0]) as f64 * 1e3 / freq as f64
        } else {
            -1.0
        };
        stamps.Unmap(0, None);
        let mut written = Vec::new();
        for (name, _, bytes, rb, size) in &cx.reads {
            let mut p = std::ptr::null_mut();
            rb.Map(0, None, Some(&mut p)).map_err(err)?;
            let data = match size {
                None => std::slice::from_raw_parts(p.cast::<u8>(), *bytes as usize).to_vec(),
                Some((w, h)) => {
                    let pitch = (*w * 16).next_multiple_of(256) as usize;
                    (0..*h as usize)
                        .flat_map(|y| {
                            std::slice::from_raw_parts(
                                p.cast::<u8>().add(y * pitch),
                                *w as usize * 16,
                            )
                            .to_vec()
                        })
                        .collect()
                }
            };
            rb.Unmap(0, None);
            let nonzero = data.chunks(4).filter(|c| c.iter().any(|&b| b != 0)).count();
            let _ = std::fs::write(outs.join(format!("{name}.bin")), &data);
            written.push(format!("{name}:{}dw:{nonzero}nz", data.len() / 4));
        }
        drop(cx);
        Ok(Replayed {
            status: "completed".into(),
            fields: vec![
                ("gpu_ms", format!("{gpu_ms:.3}")),
                ("wall_ms", format!("{wall_ms:.3}")),
                ("setup_ms", format!("{setup_ms:.0}")),
                ("outputs", written.join(" ")),
            ],
        })
    }
}
