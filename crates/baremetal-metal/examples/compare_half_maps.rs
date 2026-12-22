//! Compare two maps of the same input folder, differing only in native half arithmetic.
//! Print one result per input in sorted order. No program names or payloads are logged.
#[allow(dead_code)]
#[path = "../../baremetal-gpu/src/native_entry.rs"]
mod native_entry;
#[allow(dead_code)]
#[path = "../../baremetal-gpu/src/native/options.rs"]
mod options;

use std::path::{Path, PathBuf};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let folders = std::env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    let [source, old, new] = folders.as_slice() else {
        return Err("usage: compare_half_maps <containers> <off> <on>".into());
    };
    let locks = options::locks_wanted(
        std::env::var("BAREMETAL_ATOMIC_LOCKS").ok().as_deref(),
        true,
    );
    let base = options::native_options(locks);
    let mut files = std::fs::read_dir(source)?
        .map(|e| e.map(|v| v.path()))
        .collect::<Result<Vec<_>, _>>()?;
    files.sort();
    for file in files {
        let input = std::fs::read(file)?;
        let entry = |folder: &Path, half: bool| {
            let mut o = options::for_container(&input, base);
            o.native_f16 = half;
            let name = native_entry::map_name(&input, &format!("{o:?}"));
            std::fs::read(folder.join(native_entry::build_folder()).join(name))
        };
        let a = entry(old, false)?;
        let b = entry(new, true)?;
        for bytes in [&a, &b] {
            if !matches!(
                native_entry::unseal(bytes).and_then(native_entry::decode),
                Some(Ok(_))
            ) {
                return Err("damaged entry or refusal".into());
            }
        }
        println!("{}", if a == b { "same" } else { "changed" });
    }
    Ok(())
}
