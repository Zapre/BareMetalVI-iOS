//! With the `pgo-record` feature, in a build made with `-Cprofile-generate`: writes the counters the
//! compiler put into the app to `Documents/pgo/host.profraw`, once a minute. The app is closed by
//! iOS, so nothing written "at exit" would ever be written. Each write replaces the one before it.
//! `tools/ios/host-profile/README.md` says how to build it and what to do with the file.

use std::ffi::{CString, c_char, c_int};
use std::time::Duration;

use crate::logln;

unsafe extern "C" {
    // The compiler's profiling runtime, linked in by `-Cprofile-generate`.
    fn __llvm_profile_set_filename(name: *const c_char);
    fn __llvm_profile_write_file() -> c_int;
}

pub fn start() {
    let folder = crate::data::documents().join("pgo");
    let made = std::fs::create_dir_all(&folder);
    let file = folder.join("host.profraw");
    let Ok(name) = CString::new(file.to_string_lossy().into_owned()) else { return };
    // SAFETY: a C string that is never freed; the runtime keeps the pointer.
    unsafe { __llvm_profile_set_filename(name.into_raw()) };
    logln!("pgo: counters go to {} once a minute (folder: {made:?})", file.display());
    let _ = std::thread::Builder::new().name("pgo-record".into()).spawn(|| {
        loop {
            std::thread::sleep(Duration::from_secs(60));
            // SAFETY: reads the app's own counters and writes the file named above.
            let result = unsafe { __llvm_profile_write_file() };
            logln!("pgo: counters written, result {result}");
        }
    });
}
