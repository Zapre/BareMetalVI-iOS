//! `shader-replay mesh`: draws the translator's own counted mesh program
//! (`baremetal_shader::native::synthetic::counted_pair`, no title code or data) on this PC's
//! GPU with `BAREMETAL_SHADER_MESH_COUNTS` off and on, and compares the two pictures byte for
//! byte. With the option the program sets the output counts its allocation request carries and
//! writes nothing past them; without it, the declared maxima with every unused primitive culled:
//! the same triangles must come out.
//!
//! Each draw is one `DispatchMesh(1, 1, 1)` of a program without a loop into a 256 x 256 float
//! target, in a child process of its own under the job, the priority and the deadline of the
//! compute runs (`child.rs`).

use std::path::{Path, PathBuf};

use baremetal_shader::emit::host::Host;
use baremetal_shader::emit::translate_fitted;
use baremetal_shader::native::synthetic;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::child::{restrict_self, run_child};
use crate::{Common, REPLAY_ROOT, check_out, layered, usage};

const SWITCH: &str = "BAREMETAL_SHADER_MESH_COUNTS";
/// The target's width and height.
const SIZE: u32 = 256;
/// Seconds a child may take before it submits (device, translation, pipeline).
const SETUP_S: f64 = 120.0;
/// (vertices, primitives) drawn when none are given: one triangle's worth, a middle, the most a
/// group has, and the three requests for nothing (one vertex, none, too many).
const COUNTS: [(u16, u16); 6] = [(17, 1), (77, 50), (128, 128), (1, 1), (0, 9), (129, 5)];

fn err(e: windows::core::Error) -> String {
    e.message().to_string()
}

/// The parent: `shader-replay mesh [V,P]... [--out <dir>] [--timeout <s>]` and the settings
/// options. Exits 1 unless every pair of pictures is the same.
pub fn run(c: Common) {
    let out = check_out(
        &c.out
            .clone()
            .unwrap_or_else(|| Path::new(REPLAY_ROOT).join("mesh-counts")),
    );
    let counts: Vec<(u16, u16)> = if c.rest.is_empty() {
        COUNTS.to_vec()
    } else {
        let number = |x: &str| x.trim().parse::<u16>().ok();
        let pair = |a: &String| {
            a.split_once(',')
                .and_then(|(v, p)| Some((number(v)?, number(p)?)))
        };
        c.rest
            .iter()
            .map(|a| pair(a).unwrap_or_else(|| usage(&format!("{a}: not vertices,primitives"))))
            .collect()
    };
    let settings = layered(c.phone_env, &[], &c.settings, &[]);
    let exe = std::env::current_exe().expect("this program's path");
    let timeout = c.timeout.unwrap_or(10.0);
    let mut report = String::new();
    let mut failed = false;
    for (vertices, primitives) in counts {
        let mut pictures: Vec<Option<Vec<u8>>> = Vec::new();
        let mut line = format!("{vertices:>4} vertices {primitives:>4} primitives:");
        for on in [false, true] {
            let dir =
                out.join(format!("{vertices}_{primitives}"))
                    .join(if on { "on" } else { "off" });
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::remove_file(dir.join("result.txt"));
            let _ = std::fs::remove_file(dir.join("target.bin"));
            let mut args: Vec<String> = [
                "mesh-child",
                "--out",
                &dir.display().to_string(),
                "--counts",
            ]
            .map(String::from)
            .into();
            args.push(format!("{vertices},{primitives}"));
            args.extend(settings.args());
            args.extend(["--set".to_string(), format!("{SWITCH}={}", u8::from(on))]);
            let o = run_child(&exe, &args, true, SETUP_S, timeout, &dir);
            let get = |k: &str| o.get(k).unwrap_or("-").to_string();
            line.push_str(&format!(
                "  {} {} (counts {}, {} barriers, dxil {}, {} pixels lit{})",
                if on { "on" } else { "off" },
                o.status,
                get("counts"),
                get("barriers"),
                get("dxil"),
                get("lit"),
                o.get("error")
                    .map(|e| format!(", error: {e}"))
                    .unwrap_or_default(),
            ));
            pictures.push(
                (o.status == "completed")
                    .then(|| std::fs::read(dir.join("target.bin")).ok())
                    .flatten(),
            );
        }
        let verdict = match (&pictures[0], &pictures[1]) {
            (Some(off), Some(on)) if off == on => "the same picture".to_string(),
            (Some(off), Some(on)) => {
                failed = true;
                let differ = off
                    .chunks(16)
                    .zip(on.chunks(16))
                    .filter(|(a, b)| a != b)
                    .count();
                format!("DIFFERENT: {differ} pixels")
            }
            _ => {
                failed = true;
                "NOT DRAWN".to_string()
            }
        };
        line.push_str(&format!("  => {verdict}"));
        println!("{line}");
        report.push_str(&line);
        report.push('\n');
    }
    let _ = std::fs::write(out.join("report.txt"), &report);
    println!("written to {}", out.display());
    if failed {
        std::process::exit(1);
    }
}

/// `shader-replay mesh-pipelines <folder> <list file> [--out <dir>]` and the settings options:
/// translates each mesh container the list names (a file of `<folder>`, one name a line) with
/// the settings given and has the GPU's driver build a mesh pipeline from it with a pixel
/// program that reads nothing. Nothing is drawn or submitted. Prints how many were built and
/// which were not; exits 1 if a pipeline was refused.
pub fn pipelines(c: Common) {
    let [folder, list] = &c.rest[..] else {
        usage("mesh-pipelines needs a folder of containers and a list file")
    };
    let out = check_out(
        &c.out
            .clone()
            .unwrap_or_else(|| Path::new(REPLAY_ROOT).join("mesh-pipelines")),
    );
    let settings = layered(c.phone_env, &[], &c.settings, &[]);
    settings.apply().unwrap_or_else(|e| usage(&e));
    restrict_self(true);
    let names = std::fs::read_to_string(list).unwrap_or_else(|e| usage(&format!("{list}: {e}")));
    let options = crate::translate::phone_options();
    let host = Host::new(false).unwrap_or_else(|e| usage(&e));
    let pixel = baremetal_shader::emit::host::stub_ps();
    let (mut built, mut refused, mut failed) = (0usize, Vec::new(), Vec::new());
    for name in names.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let container = std::fs::read(Path::new(folder).join(name))
            .unwrap_or_else(|e| usage(&format!("{name}: {e}")));
        let mesh = match baremetal_shader::emit::translate_with(&container, options) {
            Ok(mesh) => mesh,
            Err(e) => {
                refused.push(format!("{name}: {e}"));
                continue;
            }
        };
        let stages = [
            (&mesh, D3D12_SHADER_VISIBILITY_MESH),
            (&pixel, D3D12_SHADER_VISIBILITY_PIXEL),
        ];
        let made = host
            .root_signature_for(&stages)
            .and_then(|root| host.mesh_pipeline_with(&root, &mesh.dxil, &pixel.dxil));
        match made {
            Ok(_) => built += 1,
            Err(e) => failed.push(format!("{name}: {e}")),
        }
    }
    let mut report = format!(
        "mesh_counts {}: {built} pipelines built, {} translations refused, {} pipelines refused\n",
        options.mesh_counts,
        refused.len(),
        failed.len()
    );
    for line in refused.iter().chain(&failed) {
        report.push_str(line);
        report.push('\n');
    }
    print!("{report}");
    let _ = std::fs::write(out.join("pipelines.txt"), &report);
    if !failed.is_empty() {
        std::process::exit(1);
    }
}

/// The child: `mesh-child --out <dir> --counts V,P [--env f]... [--set N=V]...`.
pub fn child(args: Vec<String>) {
    let mut it = args.into_iter();
    let (mut out, mut counts) = (None, None);
    let mut settings = crate::settings::Settings::default();
    while let Some(a) = it.next() {
        let mut v = || it.next().expect("a value");
        match a.as_str() {
            "--out" => out = Some(PathBuf::from(v())),
            "--counts" => {
                let text = v();
                let (vertices, primitives) = text.split_once(',').expect("vertices,primitives");
                counts = Some((
                    vertices.parse::<u16>().expect("vertices"),
                    primitives.parse::<u16>().expect("primitives"),
                ));
            }
            "--env" => settings.files.push(PathBuf::from(v())),
            "--set" => settings.sets.extend(crate::settings::parse_line(&v())),
            other => panic!("mesh-child: {other}?"),
        }
    }
    restrict_self(true);
    let out = out.expect("--out");
    let _ = std::fs::create_dir_all(&out);
    let write = |status: &str, extra: &[(&str, String)]| {
        let mut t = format!("status={status}\n");
        for (k, v) in extra {
            t.push_str(&format!("{k}={v}\n"));
        }
        let _ = std::fs::write(out.join("result.txt"), t);
    };
    if let Err(e) = settings.apply() {
        return write("error", &[("error", e)]);
    }
    match draw(counts.expect("--counts"), &out) {
        Ok(fields) => write("completed", &fields),
        Err(e) => write("error", &[("error", e)]),
    }
}

/// Translates the counted pair as the phone would (the settings are in the environment), draws
/// one group and writes the target's bytes to `target.bin`.
fn draw(counts: (u16, u16), out: &Path) -> Result<Vec<(&'static str, String)>, String> {
    let (mesh, pixel) = synthetic::counted_pair(Some(counts));
    let options = crate::translate::phone_options();
    let fitted = translate_fitted(&mesh, Some(&pixel), options)
        .map_err(|e| format!("translation refused: {e}"))?;
    let [ms] = &fitted.passes[..] else {
        return Err(format!("{} passes", fitted.passes.len()));
    };
    let ps = fitted.pixel.as_ref().ok_or("no pixel program")?;
    let file = out.join("mesh.dxil");
    let _ = std::fs::write(&file, &ms.dxil);
    // How the program sets its counts and how many group barriers it has, from its listing.
    let text = crate::translate::dxil_text(&file).unwrap_or_default();
    let _ = std::fs::write(out.join("mesh.txt"), &text);
    let call = text
        .lines()
        .find(|l| l.contains("call void @dx.op.setMeshOutputCounts"))
        .unwrap_or("");
    let own = !call.is_empty() && !call.contains("i32 168, i32 128, i32 128)");
    let barriers = text
        .lines()
        .filter(|l| l.contains("call void @dx.op.barrier"))
        .count();
    let mut fields = vec![
        ("option", format!("{}", options.mesh_counts)),
        (
            "counts",
            if call.is_empty() {
                "?"
            } else if own {
                "own"
            } else {
                "declared"
            }
            .to_string(),
        ),
        (
            "barriers",
            if text.is_empty() {
                "?".into()
            } else {
                barriers.to_string()
            },
        ),
        ("dxil", blake3::hash(&ms.dxil).to_hex()[..16].to_string()),
    ];
    let host = Host::new(false)?;
    let root = host
        .root_signature_for(&[
            (ms, D3D12_SHADER_VISIBILITY_MESH),
            (ps, D3D12_SHADER_VISIBILITY_PIXEL),
        ])
        .map_err(|e| format!("root signature: {e}"))?;
    let pso = host
        .mesh_pipeline_with(&root, &ms.dxil, &ps.dxil)
        .map_err(|e| format!("pipeline: {e}"))?;
    let constants = [ms.user_data_dwords().max(1), ps.user_data_dwords().max(1)];
    // SAFETY: D3D12 calls with descriptions that outlive them; every resource lives until the
    // fence says the GPU is done.
    let target = unsafe { submit(&host.device, &root, &pso, constants) }?;
    let lit = target
        .chunks(16)
        .filter(|texel| texel.iter().any(|&b| b != 0))
        .count();
    fields.push(("lit", lit.to_string()));
    std::fs::write(out.join("target.bin"), &target).map_err(|e| e.to_string())?;
    Ok(fields)
}

/// One `DispatchMesh(1, 1, 1)` into a cleared RGBA32F target of [`SIZE`] squared; its texels.
unsafe fn submit(
    dev: &ID3D12Device,
    root: &ID3D12RootSignature,
    pso: &ID3D12PipelineState,
    constants: [u32; 2],
) -> Result<Vec<u8>, String> {
    // SAFETY: the caller's contract; the calls below are the body of this unsafe function.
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
            .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, pso)
            .map_err(err)?;
        let sample = DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        };
        let heap = |t| D3D12_HEAP_PROPERTIES {
            Type: t,
            ..Default::default()
        };
        let make = |props, desc: &D3D12_RESOURCE_DESC, state, clear: Option<&D3D12_CLEAR_VALUE>| {
            let mut r: Option<ID3D12Resource> = None;
            dev.CreateCommittedResource(
                &heap(props),
                D3D12_HEAP_FLAG_NONE,
                desc,
                state,
                clear.map(|c| c as *const _),
                &mut r,
            )
            .map_err(err)?;
            r.ok_or_else(|| "no resource".to_string())
        };
        let clear = D3D12_CLEAR_VALUE {
            Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
            Anonymous: D3D12_CLEAR_VALUE_0 { Color: [0.0; 4] },
        };
        let target = make(
            D3D12_HEAP_TYPE_DEFAULT,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(SIZE),
                Height: SIZE,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                SampleDesc: sample,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..Default::default()
            },
            D3D12_RESOURCE_STATE_RENDER_TARGET,
            Some(&clear),
        )?;
        let heap_of = |kind, visible: bool| -> Result<ID3D12DescriptorHeap, String> {
            dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: 1,
                Flags: if visible {
                    D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE
                } else {
                    D3D12_DESCRIPTOR_HEAP_FLAG_NONE
                },
                ..Default::default()
            })
            .map_err(err)
        };
        let rtv_heap = heap_of(D3D12_DESCRIPTOR_HEAP_TYPE_RTV, false)?;
        let rtv = rtv_heap.GetCPUDescriptorHandleForHeapStart();
        dev.CreateRenderTargetView(&target, None, rtv);
        // The root signature indexes the heaps directly; the program reads neither.
        let views = heap_of(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, true)?;
        let samplers = heap_of(D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER, true)?;
        list.SetDescriptorHeaps(&[Some(views.clone()), Some(samplers.clone())]);
        list.SetGraphicsRootSignature(root);
        for (param, dwords) in constants.into_iter().enumerate() {
            let zeros = vec![0u32; dwords as usize];
            list.SetGraphicsRoot32BitConstants(param as u32, dwords, zeros.as_ptr().cast(), 0);
        }
        list.ClearRenderTargetView(rtv, &[0.0; 4], None);
        list.OMSetRenderTargets(1, Some(&rtv), false, None);
        list.RSSetViewports(&[D3D12_VIEWPORT {
            Width: SIZE as f32,
            Height: SIZE as f32,
            MaxDepth: 1.0,
            ..Default::default()
        }]);
        list.RSSetScissorRects(&[RECT {
            right: SIZE as i32,
            bottom: SIZE as i32,
            ..Default::default()
        }]);
        let list6: ID3D12GraphicsCommandList6 = list.cast().map_err(err)?;
        list6.DispatchMesh(1, 1, 1);
        list.ResourceBarrier(&[crate::d3d::transition(
            &target,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
        let pitch = (SIZE as usize * 16).next_multiple_of(256);
        let readback = make(
            D3D12_HEAP_TYPE_READBACK,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: (pitch * SIZE as usize) as u64,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: sample,
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            },
            D3D12_RESOURCE_STATE_COPY_DEST,
            None,
        )?;
        let dst = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer; the copy location never releases it.
            pResource: std::mem::transmute_copy(&readback),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                        Width: SIZE,
                        Height: SIZE,
                        Depth: 1,
                        RowPitch: pitch as u32,
                    },
                },
            },
        };
        let src = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above.
            pResource: std::mem::transmute_copy(&target),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        };
        list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
        list.Close().map_err(err)?;
        let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err)?;
        println!("SUBMITTED one mesh group");
        use std::io::Write;
        let _ = std::io::stdout().flush();
        queue.ExecuteCommandLists(&[Some(list.cast().map_err(err)?)]);
        queue.Signal(&fence, 1).map_err(err)?;
        while fence.GetCompletedValue() < 1 {
            if let Err(e) = dev.GetDeviceRemovedReason() {
                return Err(format!("device removed: {}", err(e)));
            }
            std::thread::sleep(std::time::Duration::from_micros(500));
        }
        if let Err(e) = dev.GetDeviceRemovedReason() {
            return Err(format!("device removed: {}", err(e)));
        }
        let mut p = std::ptr::null_mut();
        readback.Map(0, None, Some(&mut p)).map_err(err)?;
        let mut texels = Vec::with_capacity((SIZE * SIZE * 16) as usize);
        for y in 0..SIZE as usize {
            texels.extend_from_slice(std::slice::from_raw_parts(
                p.cast::<u8>().add(y * pitch),
                SIZE as usize * 16,
            ));
        }
        readback.Unmap(0, None);
        Ok(texels)
    }
}
