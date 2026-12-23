//! Finds, in a PC run's record of the title's pipeline creations, the pipelines whose pixel
//! program exports a depth value though no depth format is named: Metal refuses such a pipeline
//! where D3D12 makes it (`BAREMETAL_DEPTH_EXPORT_TARGET`).
//!
//! usage: depth_exports <record folder>
//!
//! Reads `created-pipelines.bin` and `created-shaders.bin` there (see `compile_once_list`) and
//! prints counts and the pairs of program hashes. The files are game data and stay on the PC.

use baremetal_gpu::native::compile_list as list;
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// `Z_EXPORT_ENABLE` of `DB_SHADER_CONTROL`.
const Z_EXPORT: u32 = 1;

/// Whether the pixel program of title container `bytes` exports depth; `None`: not readable.
fn exports_depth(bytes: &[u8]) -> Option<bool> {
    let container = baremetal_shader::Container::parse(bytes).ok()?;
    let part = container.part(baremetal_shader::FourCC::DXIL)?;
    let programs = baremetal_shader::native_programs(part.data).ok()?;
    programs.iter().find_map(|p| match &p.io {
        baremetal_shader::native::StageIo::Ps { db_shader_control, .. } => Some(db_shader_control & Z_EXPORT != 0),
        _ => None,
    })
}

fn main() {
    let Some(dir) = std::env::args().nth(1).map(std::path::PathBuf::from) else {
        eprintln!("usage: depth_exports <record folder>");
        std::process::exit(2);
    };
    let read = |name: &str| std::fs::read(dir.join(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
    let (pipelines, shaders) = (read("created-pipelines.bin"), read("created-shaders.bin"));
    let containers = list::containers(&shaders);
    let records = list::records(&pipelines);
    let mut unread = 0;
    let exporting: HashSet<&str> = records
        .iter()
        .filter_map(|r| r.shader("pixel"))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|hash| match containers.get(*hash).map(|c| exports_depth(c)) {
            Some(Some(exports)) => exports,
            _ => {
                unread += 1;
                false
            }
        })
        .collect();
    // By what the pipeline names: colour targets, and a depth target.
    let mut kinds: BTreeMap<(bool, bool), usize> = BTreeMap::new();
    let mut pairs = BTreeSet::new();
    for r in &records {
        let Some(pixel) = r.shader("pixel").filter(|p| exporting.contains(p)) else { continue };
        // Not the input layout (12), which the reader refuses and says nothing about targets.
        let state: Option<Vec<_>> = r.state.as_ref().map(|s| s.iter().copied().filter(|s| s.0 != 12).collect());
        let Some(g) = state.and_then(|s| list::graphics(&s)) else { continue };
        let color = g.color_formats().map_or(0, |c| c.len());
        let depth = !matches!(g.depth_format(), Ok(None));
        *kinds.entry((color != 0, depth)).or_default() += 1;
        if !depth {
            let first = r.shader("vertex").or_else(|| r.shader("mesh")).unwrap_or("-");
            pairs.insert((first.to_string(), pixel.to_string(), color));
        }
    }
    println!("{} pipelines, {} pixel programs export depth, {unread} not read", records.len(), exporting.len());
    for ((color, depth), n) in kinds {
        println!("  colour targets {color}, depth target {depth}: {n} pipelines");
    }
    for (first, pixel, color) in pairs {
        println!("no depth target: {first} {pixel} with {color} colour targets");
    }
}
