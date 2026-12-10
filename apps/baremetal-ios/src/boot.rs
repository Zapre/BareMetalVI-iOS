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
    let start = launch::Start::new(
        layer,
        &crate::data::documents(),
        &crate::data::game_dir(),
        &crate::data::frameworks(),
    );
    let running = launch::start(start)?;
    logln!(
        "boot: the title is running (the log continues below; footprint lines every few seconds)"
    );
    running.wait()
}
