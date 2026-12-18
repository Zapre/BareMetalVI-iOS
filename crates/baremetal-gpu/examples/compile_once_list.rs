//! Cuts the compile-once stage's list (`native::compile_list`) from a PC run's record of the
//! title's pipeline creations, for the phone's `compile-once/` folder (`native::compile_once`).
//!
//! usage: compile_once_list <record folder> <out folder> [compute] [mesh]
//!
//! Reads `created-pipelines.bin` and `created-shaders.bin` in `<record folder>` and writes, to
//! `<out folder>`, `compute` compute creations (default 250) and then `mesh` mesh creations
//! (default 250) that the stage can make (their containers recorded; a mesh stream that names its
//! targets), each kind spread evenly over its creation order, with only the containers they name.
//! Also says how many of the records' shader hashes are found among the containers by the host's
//! hash, which is the list's. The files are game data: they stay on the PC or go to the phone
//! through the sync, never into a repository.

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

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [from, out, ..] = args.as_slice() else {
        return Err("usage: compile_once_list <record folder> <out folder> [compute] [mesh]".into());
    };
    let count = |i: usize| args.get(i).map_or(Ok(250), |n| n.parse::<usize>().map_err(|e| format!("{n}: {e}")));
    let (compute, mesh) = (count(2)?, count(3)?);
    let (from, out) = (PathBuf::from(from), PathBuf::from(out));
    let read = |name: &str| std::fs::read(from.join(name)).map_err(|e| format!("{}: {e}", from.join(name).display()));
    let (pipelines, shaders) = (read(list::PIPELINES)?, read(list::SHADERS)?);
    let containers = list::containers(&shaders);
    let listed = list::records(&pipelines);

    let named: HashSet<&str> = listed.iter().flat_map(|l| l.shaders.iter().map(|s| s.1.as_str())).collect();
    let found = named.iter().filter(|h| containers.contains_key(**h)).count();
    let makeable = |kind: Kind| -> Vec<&Listed> {
        listed
            .iter()
            .filter(|l| l.kind() == Some(kind) && l.shaders.iter().all(|s| containers.contains_key(&s.1)))
            .filter(|l| kind == Kind::Compute || l.state.as_deref().and_then(list::graphics).is_some_and(|g| g.names_targets()))
            .collect()
    };
    let (all_compute, all_mesh) = (makeable(Kind::Compute), makeable(Kind::Mesh));
    println!(
        "{} creations, {} containers; {} shader hashes named, {found} of them found by the host's hash; makeable: {} compute, {} mesh",
        listed.len(),
        containers.len(),
        named.len(),
        all_compute.len(),
        all_mesh.len()
    );

    let picked: Vec<&Listed> = spread(&all_compute, compute).into_iter().chain(spread(&all_mesh, mesh)).collect();
    let mut needed: Vec<&str> = Vec::new();
    for h in picked.iter().flat_map(|l| l.shaders.iter().map(|s| s.1.as_str())) {
        if !needed.contains(&h) {
            needed.push(h);
        }
    }
    std::fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
    let write = |name: &str, bytes: Vec<u8>| std::fs::write(out.join(name), &bytes).map(|()| bytes.len()).map_err(|e| format!("{name}: {e}"));
    let bytes = write(list::PIPELINES, list::records_file(picked.iter().copied()))?
        + write(list::SHADERS, list::containers_file(needed.iter().map(|h| containers[*h])))?;
    println!(
        "wrote {} creations ({} compute, then mesh) and {} containers, {} KiB, to {}",
        picked.len(),
        compute.min(all_compute.len()),
        needed.len(),
        bytes >> 10,
        out.display()
    );
    Ok(())
}
