//! Translating a container as the phone does (`baremetal_shader::emit::translate_with` with the
//! native host's options, `crates/baremetal-gpu/src/native/options.rs`, built in here by
//! `#[path]` as `baremetal-metal/examples/translation_map.rs` does), and the human-readable
//! summary of what the translation asks the host to bind.

use std::fmt::Write as _;
use std::path::Path;

use baremetal_shader::emit::{HostShader, Options};
use baremetal_shader::native::StageIo;
use baremetal_shader::{Container, FourCC, HwStage, NativeProgram, RootType};

use crate::options;

/// The native host's options as the phone has them: its GPU has 64-bit image atomics, so locks
/// only with `BAREMETAL_ATOMIC_LOCKS=1` (as `translation_map.rs` decides).
pub fn phone_options() -> Options {
    let locks = options::locks_wanted(
        std::env::var("BAREMETAL_ATOMIC_LOCKS").ok().as_deref(),
        true,
    );
    options::native_options(locks)
}

pub fn translate(container: &[u8]) -> Result<HostShader, String> {
    baremetal_shader::emit::translate_with(container, phone_options()).map_err(|e| e.to_string())
}

/// The container's native program (the one `translate_with` picks).
pub fn native(container: &[u8]) -> Result<NativeProgram, String> {
    let c = Container::parse(container).map_err(|e| e.to_string())?;
    let part = c
        .part(FourCC::DXIL)
        .or(c.part(FourCC::ACCC))
        .ok_or("no DXIL part")?;
    baremetal_shader::native_programs(part.data)
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|p| {
            matches!(
                p.stage,
                HwStage::Vs | HwStage::Ps | HwStage::Cs | HwStage::Ms
            )
        })
        .ok_or_else(|| "no vertex, pixel, compute or mesh program".into())
}

/// Thread-group size of a compute program.
pub fn group_size(p: &NativeProgram) -> Option<[u32; 3]> {
    match &p.io {
        StageIo::Cs(cs) => Some(cs.threads),
        _ => None,
    }
}

/// What a root parameter of the replay's root signature is (the order
/// `baremetal_shader::emit::host::Host::root_signature_for` makes them in, for one stage).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RootParam {
    UserData,
    /// A title root CBV/SRV/UAV (`b`/`t`/`u` in ROOT_CBV_SPACE), kind 0 CBV, 1 SRV, 2 UAV.
    Title {
        slot: u8,
        kind: u8,
    },
    PageTable,
    PageMarks,
    ViewAddresses,
    ViewMarks,
    ViewWrites,
}

/// The root parameters in order. Mirrors `Host::root_signature_for`
/// (crates/baremetal-shader/src/emit/host.rs, lines 181-226 at the time of copying): user data,
/// then views sorted by (slot, kind) and deduplicated, then the title-memory tables.
pub fn root_params(s: &HostShader) -> Vec<RootParam> {
    let mut out = vec![RootParam::UserData];
    let mut views: Vec<(u8, u8)> = s
        .root_cbvs
        .iter()
        .map(|&r| (r, 0))
        .chain(s.root_srvs.iter().map(|&r| (r, 1)))
        .chain(s.root_uavs.iter().map(|&r| (r, 2)))
        .collect();
    views.sort_unstable();
    views.dedup();
    out.extend(
        views
            .into_iter()
            .map(|(slot, kind)| RootParam::Title { slot, kind }),
    );
    if s.memory {
        out.push(RootParam::PageTable);
    }
    if s.memory_writes {
        out.push(RootParam::PageMarks);
    }
    if s.view_addresses {
        out.push(RootParam::ViewAddresses);
    }
    if s.view_marks {
        out.push(RootParam::ViewMarks);
        out.push(RootParam::ViewWrites);
    }
    out
}

fn root_name(r: RootType) -> String {
    match r {
        RootType::Constants => "constants".into(),
        RootType::Descriptor => "descriptor".into(),
        RootType::Table => "table".into(),
        RootType::ImmediateSampler => "immediate-sampler".into(),
        RootType::ResourceHeap => "resource-heap".into(),
        RootType::SamplerHeap => "sampler-heap".into(),
        RootType::Other(n) => format!("other({n})"),
    }
}

/// The binding summary (text) of a translation.
pub fn summary(
    hash: &str,
    container: &[u8],
    s: &HostShader,
    settings: &[(String, String)],
) -> String {
    let mut t = String::new();
    let _ = writeln!(t, "container     {hash} ({} bytes)", container.len());
    let _ = writeln!(
        t,
        "dxil          {} bytes, blake3 {}",
        s.dxil.len(),
        &blake3::hash(&s.dxil).to_hex()[..16]
    );
    let _ = writeln!(t, "stage         {:?}", s.stage);
    match native(container) {
        Ok(p) => {
            let _ = writeln!(
                t,
                "wave          {} (host runs wave32: {})",
                if p.wave64 { 64 } else { 32 },
                phone_options().wave32_host
            );
            if let Some(g) = group_size(&p) {
                let _ = writeln!(
                    t,
                    "group size    {} x {} x {} ({} threads)",
                    g[0],
                    g[1],
                    g[2],
                    g[0] * g[1] * g[2]
                );
            }
            let _ = writeln!(t, "vgprs         {}", p.vgprs);
            let _ = writeln!(
                t,
                "\nnative root layout (title root signature): slot, type, user-data dword, sgprs, base register, table offset dwords"
            );
            for l in &p.layout {
                let _ = writeln!(
                    t,
                    "  slot {:>2}  {:<16} ud {:>2}  sgprs {}  reg {:>3}  table+{}",
                    l.slot,
                    root_name(l.root),
                    l.user_data,
                    l.sgprs,
                    l.base_register,
                    l.table_offset_dwords
                );
            }
            let _ = writeln!(
                t,
                "\nnative used resources: kind, root, slot, user-data dword, register, table offset dwords, stride, descriptor dwords"
            );
            for u in &p.used {
                let _ = writeln!(
                    t,
                    "  {:?} {:<14} slot {:>2}  ud {:>2}  reg {:>3}  table+{:<4} stride {} dwords {}",
                    u.kind,
                    root_name(u.root),
                    u.slot,
                    u.user_data,
                    u.lower_bound,
                    u.table_offset_dwords,
                    u.stride,
                    u.dwords
                );
            }
        }
        Err(e) => {
            let _ = writeln!(t, "native program: {e}");
        }
    }
    let _ = writeln!(
        t,
        "\nuser data     {} dwords (root constants, parameter 0)",
        s.user_data_dwords()
    );
    for u in &s.user_data {
        let meaning = match (u.root, u.slot, u.dword) {
            (_, baremetal_shader::emit::DISPATCH_THREADS, d) => {
                format!("dispatch thread count, dimension {d}")
            }
            (RootType::Constants, slot, d) => format!("root constant: title slot {slot} dword {d}"),
            (RootType::Table, slot, _) => format!(
                "table: title slot {slot}, byte offset (heap index x 32) of its first descriptor"
            ),
            (RootType::Descriptor, slot, 0) => format!("root view address low: title slot {slot}"),
            (RootType::Descriptor, slot, 1) => format!("root view address high: title slot {slot}"),
            (RootType::Descriptor, slot, baremetal_shader::emit::ROOT_SRV_VIEW) => {
                format!("heap index of the raw SRV of title slot {slot}")
            }
            (RootType::Descriptor, slot, baremetal_shader::emit::ROOT_UAV_VIEW) => {
                format!("heap index of the raw UAV of title slot {slot}")
            }
            (RootType::Descriptor, slot, baremetal_shader::emit::ROOT_VIEW_OFFSET) => {
                format!("byte offset in the view of title slot {slot}")
            }
            (r, slot, d) => format!("{}: title slot {slot} dword {d}", root_name(r)),
        };
        let _ = writeln!(t, "  [{:>3}] {meaning}", u.index);
    }
    let _ = writeln!(
        t,
        "\nroot parameters of the replay (as Host::root_signature_for makes them):"
    );
    for (i, r) in root_params(s).iter().enumerate() {
        let what = match r {
            RootParam::UserData => "user data, 32-bit constants b0 space 0".to_string(),
            RootParam::Title { slot, kind } => {
                let k = ["CBV b", "SRV t", "UAV u"][*kind as usize];
                let extra = if *kind == 1 && *slot == baremetal_shader::emit::VIEW_STRIDES {
                    "  (view-stride table)"
                } else {
                    ""
                };
                format!("root {k}{slot} space 1{extra}")
            }
            RootParam::PageTable => "title-memory page table, root SRV t0 space 2".into(),
            RootParam::PageMarks => "page marks/bitmap, root UAV u0 space 2".into(),
            RootParam::ViewAddresses => "view addresses, root SRV t1 space 2".into(),
            RootParam::ViewMarks => "view-mark table, root SRV t2 space 2".into(),
            RootParam::ViewWrites => "view writes bitmap, root UAV u1 space 2".into(),
        };
        let _ = writeln!(t, "  {i}: {what}");
    }
    let _ = writeln!(
        t,
        "\ntitle memory  reads/writes at computed addresses: {}  (page table t0)",
        s.memory
    );
    let _ = writeln!(t, "page marks    u0 bound: {}", s.memory_writes);
    let _ = writeln!(t, "view addrs    {}", s.view_addresses);
    let _ = writeln!(
        t,
        "heap          descriptors at computed indices: {}  (unordered among them: {})",
        s.heap, s.heap_writes
    );
    let _ = writeln!(t, "view marks    {}", s.view_marks);
    let _ = writeln!(t, "table entries {:?}", s.table_entries);
    let _ = writeln!(t, "samplers      {} immediate", s.static_samplers.len());
    let _ = writeln!(t, "\ntranslation settings");
    let _ = writeln!(
        t,
        "  loop limit  {} (default {})",
        baremetal_shader::emit::loop_limit(),
        baremetal_shader::emit::DEFAULT_LOOP_LIMIT
    );
    let o = phone_options();
    let _ = writeln!(
        t,
        "  heap_kind_guard {}  memory_uses {}  mesh_counts {}  zero_copy_memory {}  wave32_host {}  paired_waves {}",
        o.heap_kind_guard,
        o.memory_uses,
        o.mesh_counts,
        o.zero_copy_memory,
        o.wave32_host,
        o.paired_waves
    );
    let _ = writeln!(t, "  options     {o:?}");
    let sw = baremetal_shader::emit::translation_switches();
    if !sw.is_empty() {
        let _ = writeln!(
            t,
            "  translation switches:\n{}",
            sw.lines()
                .map(|l| format!("    {l}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
    let _ = writeln!(t, "  settings applied: {} (later wins)", settings.len());
    for name in [
        "BAREMETAL_SHADER_HEAP_KIND_GUARD",
        "BAREMETAL_SHADER_MESH_COUNTS",
        "BAREMETAL_POOL_RUNS_IDLE",
        "BAREMETAL_SHADER_LOOP_LIMIT",
    ] {
        let _ = writeln!(t, "    {name}={}", crate::settings::current(name));
    }
    t
}

/// The program's GFX10 code in SP3 syntax, one instruction a line with its byte offset.
pub fn gfx10_text(container: &[u8]) -> String {
    let Ok(p) = native(container) else {
        return "no native program\n".into();
    };
    match baremetal_shader::gfx10::decode(&p.patched_code()) {
        Ok(insts) => insts
            .iter()
            .map(|i| format!("{:>6x}: {}\n", i.offset, i.text(p.wave64)))
            .collect(),
        Err(e) => format!("decode: {e}\n"),
    }
}

/// `dxc -dumpbin` of the DXIL, when the Windows SDK's dxc is on this machine.
pub fn dxil_text(dxil_file: &Path) -> Option<String> {
    let sdk = Path::new("C:/Program Files (x86)/Windows Kits/10/bin");
    let mut candidates: Vec<_> = std::fs::read_dir(sdk)
        .ok()?
        .flatten()
        .map(|e| e.path().join("x64/dxc.exe"))
        .filter(|p| p.is_file())
        .collect();
    candidates.sort();
    let dxc = candidates.pop()?;
    let out = std::process::Command::new(dxc)
        .arg("-dumpbin")
        .arg(dxil_file)
        .output()
        .ok()?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    Some(text)
}
