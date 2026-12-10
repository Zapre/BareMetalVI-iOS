//! The lifted code shipped in the bundle: is it there, does the system load it, and does each unit
//! say which image it was made from. Loading here is plain `dlopen`, the same call the runtime
//! makes later; nothing of the title runs.

use std::ffi::{CStr, CString, c_void};
use std::path::Path;
use std::time::Instant;

use crate::logln;

/// What `rt_image_id` in a unit holds (`baremetal_rt`'s `ImageId`): which build of the image the
/// unit was lifted from.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct ImageId {
    timestamp: u32,
    size_of_image: u32,
    header_hash: u64,
}

fn open(path: &Path, mode: i32) -> Result<*mut c_void, String> {
    let c = CString::new(path.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
    // SAFETY: a plain dlopen of a library in our own bundle.
    let handle = unsafe { libc::dlopen(c.as_ptr(), mode) };
    if handle.is_null() {
        // SAFETY: dlerror returns a NUL-terminated string after a failed dlopen.
        let e = unsafe { CStr::from_ptr(libc::dlerror()) }
            .to_string_lossy()
            .into_owned();
        // The message carries the container path; the file name is enough.
        Err(e
            .rsplit('/')
            .next()
            .unwrap_or(&e)
            .chars()
            .take(300)
            .collect())
    } else {
        Ok(handle)
    }
}

/// The lifter's own proof (`tools/lift-win/check/lift_check.rs`): one lifted function called
/// through the runtime.
#[rustfmt::skip] // the lifter owner's file: formatted there, not from here
#[path = "../../../tools/lift-win/check/lift_check.rs"]
mod check;

/// The lifter's bench (`tools/lift-win/bench/lift_bench.rs`): 829 functions of the title in each
/// `libbench_*.dylib` of the bundle, compared with x86-64 results and timed.
#[rustfmt::skip] // the lifter owner's file: formatted there, not from here
#[path = "../../../tools/lift-win/bench/lift_bench.rs"]
mod lift_bench;

/// Whether the bench's libraries are in the bundle.
pub fn bench_present() -> bool {
    std::fs::read_dir(crate::data::frameworks()).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with("libbench_"))
    })
}

/// Runs the lift bench if its libraries are in the bundle. Returns the number of variants with a
/// wrong result or a load error (a bench that could not run is not a failure). The bench catches
/// a fault inside a case itself; that path has its first real run on the phone, so this stays the
/// last check.
pub fn bench() -> u32 {
    if !bench_present() {
        return 0;
    }
    let dir = crate::data::frameworks();
    logln!("--- lift bench (the lifter's variants against x86-64 results, then timed) ---");
    let summary = lift_bench::bench(&dir, &mut |line| logln!("{line}"));
    logln!("RESULT lift bench: {}", summary.result);
    summary.failed as u32
}

/// Calls one lifted function through the runtime. It registers a stand-in image with the runtime,
/// and the first image registered is the main one, so a title cannot be started in the same
/// process afterwards: the app runs this only when a boot is not possible anyway.
pub fn call_lifted_function() -> bool {
    match check::lift_check(&crate::data::frameworks()) {
        Ok(line) => {
            logln!("RESULT {line}");
            true
        }
        Err(e) => {
            logln!(
                "RESULT lifted code: FAILED: {}",
                e.rsplit('/').next().unwrap_or(&e)
            );
            false
        }
    }
}

/// Loads the runtime and every unit. Returns (units loaded, failures).
pub fn run() -> (u32, u32) {
    logln!("--- lifted code ---");
    let dir = crate::data::frameworks();
    let mut libs: Vec<_> = std::fs::read_dir(&dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|e| e == "dylib"))
                // The bench's libraries carry their own runtime and are run by `bench`.
                .filter(|p| {
                    !p.file_name()
                        .is_some_and(|n| n.to_string_lossy().starts_with("libbench_"))
                })
                .collect()
        })
        .unwrap_or_default();
    libs.sort();
    if libs.is_empty() {
        logln!("RESULT lift: no dylibs in the bundle's Frameworks folder (this build ships none)");
        return (0, 0);
    }
    let (mut loaded, mut failed) = (0u32, 0u32);
    // The runtime first, global, as `baremetal_rt::open` does: the units bind its symbols.
    let rt = dir.join("librt.dylib");
    if rt.is_file() {
        match open(&rt, libc::RTLD_NOW | libc::RTLD_GLOBAL) {
            Ok(handle) => {
                // SAFETY: a live handle.
                let entry = unsafe { libc::dlsym(handle, c"rt_call_guest".as_ptr()) };
                logln!(
                    "RESULT lift: librt.dylib loaded; rt_call_guest {}",
                    if entry.is_null() { "MISSING" } else { "found" }
                );
            }
            Err(e) => {
                failed += 1;
                logln!("RESULT lift: librt.dylib FAILED to load: {e}");
            }
        }
    } else {
        logln!("lift: no librt.dylib in Frameworks");
    }
    for lib in &libs {
        let name = lib
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if name == "librt.dylib" || name == "libblob.dylib" {
            continue;
        }
        let size = std::fs::metadata(lib).map_or(0, |m| m.len());
        let started = Instant::now();
        match open(lib, libc::RTLD_NOW | libc::RTLD_LOCAL) {
            Ok(handle) => {
                let ms = started.elapsed().as_secs_f64() * 1000.0;
                // SAFETY: a live handle; `rt_image_id` is the unit's ImageId record, plain data.
                let (id, unit) = unsafe {
                    let id = libc::dlsym(handle, c"rt_image_id".as_ptr());
                    let unit = libc::dlsym(handle, c"rt_unit".as_ptr());
                    (
                        (!id.is_null()).then(|| id.cast::<ImageId>().read_unaligned()),
                        !unit.is_null(),
                    )
                };
                match id {
                    Some(id) if unit => {
                        loaded += 1;
                        logln!(
                            "lift: {name} ({} KB) loaded in {ms:.1} ms; image timestamp {:#x}, size {:#x}",
                            size >> 10,
                            id.timestamp,
                            id.size_of_image
                        );
                    }
                    _ => {
                        failed += 1;
                        logln!("lift: {name} loaded but has no rt_image_id / rt_unit record");
                    }
                }
            }
            Err(e) => {
                failed += 1;
                logln!("lift: {name} ({} KB) FAILED to load: {e}", size >> 10);
            }
        }
    }
    logln!("RESULT lift: {loaded} units loaded, {failed} failed");
    big_code(&dir);
    (loaded, failed)
}

/// A synthetic code library of the main executable's expected size (`libblob.dylib`, generated
/// NOPs, shipped only until the real lift is in the bundle): does the system accept and page an
/// image that large?
fn big_code(dir: &Path) {
    let blob = dir.join("libblob.dylib");
    if !blob.is_file() {
        return;
    }
    let size = std::fs::metadata(&blob).map_or(0, |m| m.len());
    let started = Instant::now();
    match open(&blob, libc::RTLD_NOW | libc::RTLD_LOCAL) {
        Err(e) => logln!(
            "RESULT big code: {} MB library FAILED to load: {e}",
            size >> 20
        ),
        Ok(handle) => {
            let load_ms = started.elapsed().as_secs_f64() * 1000.0;
            // SAFETY: a live handle; the two symbols bound the library's code, which is readable,
            // and every MiB of it starts with a function that returns its index.
            unsafe {
                let start = libc::dlsym(handle, c"blob_start".as_ptr()) as usize;
                let end = libc::dlsym(handle, c"blob_end".as_ptr()) as usize;
                if start == 0 || end <= start {
                    logln!(
                        "RESULT big code: loaded in {load_ms:.1} ms, but its symbols are missing"
                    );
                    return;
                }
                let page = baremetal_platform::mem::page_size();
                let touch = Instant::now();
                let mut sum = 0u64;
                let mut at = start;
                while at < end {
                    sum += u64::from((at as *const u8).read_volatile());
                    at += page;
                }
                let touch_s = touch.elapsed().as_secs_f64();
                let mib = (end - start) >> 20;
                let mut wrong = 0;
                for i in 0..mib {
                    let f: extern "C" fn() -> i32 = std::mem::transmute(start + (i << 20));
                    if f() != i as i32 {
                        wrong += 1;
                    }
                }
                logln!(
                    "RESULT big code: {mib} MiB library loaded in {load_ms:.1} ms; every page touched in {:.2} s ({:.0} MiB/s); {mib} functions called, {wrong} wrong [{sum}]",
                    touch_s,
                    mib as f64 / touch_s.max(1e-9)
                );
            }
        }
    }
}
