//! Starting the title: `baremetal_hle::launch` does the work (map the image, attach the recompiled
//! code from the bundle's `Frameworks`, bind imports, wire the GPU, run the entry point); this is
//! what the app adds around it: is everything on the phone, and how did it end.

use std::path::PathBuf;

use baremetal_hle::launch;

use crate::logln;

/// The title's executable in `Documents/game`, if exactly one is there.
fn exe_name() -> Result<String, String> {
    let dir = crate::data::game_dir();
    let mut found: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map_err(|_| {
            "Documents/game is missing: the title's loose files are not on the phone".to_owned()
        })?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")))
        .collect();
    found.sort();
    match found.len() {
        1 => Ok(found
            .remove(0)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()),
        0 => Err("no .exe in Documents/game".into()),
        n => Err(format!("{n} .exe files in Documents/game")),
    }
}

fn packs_under(dir: &std::path::Path, out: &mut Vec<PathBuf>, missing: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        if crate::data::offline() {
            missing.push(format!(
                "cannot read local pack directory {}",
                dir.display()
            ));
        }
        return;
    };
    for entry in entries {
        let Ok(entry) = entry else {
            if crate::data::offline() {
                missing.push(format!("cannot list all files under {}", dir.display()));
            }
            continue;
        };
        let path = entry.path();
        if path.is_dir() {
            packs_under(&path, out, missing);
        } else if path.extension().is_some_and(|e| e == "gpk") {
            out.push(path);
        } else if crate::data::offline()
            && path
                .file_name()
                .is_some_and(|n| n.to_string_lossy().ends_with(".gpk.done"))
            && !path.with_extension("").is_file()
        {
            missing.push(format!(
                "missing local pack {}",
                path.with_extension("").display()
            ));
        }
    }
}

/// What has to be on the phone before a boot can start; each missing piece is one line.
pub fn missing_pieces() -> Vec<String> {
    let mut missing = Vec::new();
    let frameworks = crate::data::frameworks();
    if !frameworks.join("librt.dylib").is_file() {
        missing.push("the lifted runtime (Frameworks/librt.dylib) is not in this build".to_owned());
    }
    match exe_name() {
        Err(e) => missing.push(e),
        Ok(name) => {
            let stem = name.to_ascii_lowercase();
            let stem = stem.strip_suffix(".exe").unwrap_or(&stem);
            if !frameworks.join(format!("lib{stem}.dylib")).is_file() {
                missing.push(format!(
                    "the lifted code of {name} (Frameworks/lib{stem}.dylib) is not in this build"
                ));
            }
        }
    }
    // The packed-data reader takes a pack only when its marker (`<pack>.gpk.done`) is beside it: a
    // pack without one looks absent to the title, which then stops at its first archive.
    let mut packs = Vec::new();
    packs_under(&crate::data::bootpack_dir(), &mut packs, &mut missing);
    if crate::data::offline() {
        let mut sparse = 0;
        for path in &packs {
            let marker = path.with_extension("gpk.done");
            if !marker.is_file() {
                continue; // reported below
            }
            match std::fs::read_to_string(&marker) {
                Ok(text) => sparse += usize::from(crate::offline::sparse_marker(&text)),
                Err(e) => missing.push(format!(
                    "cannot read local marker {} ({e})",
                    marker.display()
                )),
            }
        }
        if sparse > 0 {
            logln!(
                "OFFLINE WARNING. {sparse} of {} base packs are sparse. A range missing from both pack and local overlays can stop the title immediately.",
                packs.len()
            );
        }
    }
    let unmarked: Vec<_> = packs
        .iter()
        .filter(|p| !std::path::Path::new(&format!("{}.done", p.display())).is_file())
        .collect();
    if packs.is_empty() {
        missing.push("Documents/bootpack holds no packs (*.gpk)".to_owned());
    } else if !unmarked.is_empty() {
        let first = unmarked[0]
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        missing.push(format!(
            "{} of {} packs in Documents/bootpack have no marker file (<pack>.gpk.done), {first} for one.{}",
            unmarked.len(),
            packs.len(),
            if crate::data::offline() { " Restore the local markers before Boot." } else { " Tap Sync." }
        ));
    }
    if !crate::data::library_cache()
        .join(baremetal_metal::prebuilt::MANIFEST)
        .is_file()
    {
        missing.push("Documents/library-cache has no prebuilt shader libraries".to_owned());
    }
    missing
}

/// Starts the title on `layer` (the app's `CAMetalLayer`) and waits for it to end. Returns the
/// title's exit code, or why it did not start or stopped.
pub fn run(layer: *mut std::ffi::c_void) -> Result<u32, String> {
    logln!(
        "boot: footprint {} MB, available {} MB before the start",
        baremetal_platform::mem::footprint() >> 20,
        baremetal_platform::mem::available().map_or(0, |a| a >> 20)
    );
    crate::room_watch::game_starts();
    let mut start = launch::Start::new(
        layer,
        &crate::data::documents(),
        &crate::data::game_dir(),
        &crate::data::frameworks(),
    );
    // The shaders earlier runs bound, translated on every core before the title's timers start
    // (`BAREMETAL_PREWARM_FIRST`; the status line shows how far).
    start.before_title = Some(Box::new(baremetal_gpu::native::boot_warm::before_title));
    let running = launch::start(start)?;
    logln!(
        "boot: the title is running (the log continues below; footprint lines every few seconds)"
    );
    running.wait()
}
