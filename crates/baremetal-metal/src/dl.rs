//! Loading the shader converter's library: `dlopen` on Apple hosts, `LoadLibraryExW` on Windows.
//!
//! Apple ships Metal Shader Converter for Windows with the same C API (`metalirconverter.dll`),
//! which is how libraries are converted ahead of time for a phone: an iOS app cannot load the
//! converter, so `msc` runs on a PC and the phone reads what it wrote (`msc::Msc::prebuilt`).

use std::ffi::{CStr, c_void};

/// Opens the library at `path`.
#[cfg(target_vendor = "apple")]
pub fn open(path: &str) -> Result<*mut c_void, String> {
    let c = std::ffi::CString::new(path).map_err(|_| format!("dlopen {path}: a NUL in the path"))?;
    // SAFETY: dlopen of a user-named library.
    let h = unsafe { libc::dlopen(c.as_ptr(), libc::RTLD_NOW) };
    if !h.is_null() {
        return Ok(h);
    }
    // SAFETY: dlerror returns a C string or null.
    let e = unsafe { libc::dlerror() };
    let e = if e.is_null() {
        "?".into()
    } else {
        // SAFETY: non-null NUL-terminated string from dlerror.
        unsafe { CStr::from_ptr(e) }.to_string_lossy().into_owned()
    };
    Err(format!("dlopen {path}: {e}"))
}

/// The address of `name` in the library `h`, null if it has none.
#[cfg(target_vendor = "apple")]
pub fn sym(h: *mut c_void, name: &CStr) -> *mut c_void {
    // SAFETY: h is a live dlopen handle.
    unsafe { libc::dlsym(h, name.as_ptr()) }
}

#[cfg(target_vendor = "apple")]
pub fn close(h: *mut c_void) {
    // SAFETY: h came from `open` and the caller keeps nothing from it.
    unsafe { libc::dlclose(h) };
}

#[cfg(windows)]
mod kernel32 {
    use std::ffi::{c_char, c_void};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
        pub fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
        pub fn FreeLibrary(module: *mut c_void) -> i32;
        pub fn GetLastError() -> u32;
    }
    /// The library's own folder is searched for what it imports.
    pub const LOAD_WITH_ALTERED_SEARCH_PATH: u32 = 0x8;
}

/// Opens the library at `path`.
#[cfg(windows)]
pub fn open(path: &str) -> Result<*mut c_void, String> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = std::ffi::OsStr::new(path).encode_wide().chain(Some(0)).collect();
    // SAFETY: a NUL-terminated path; no file handle.
    let h = unsafe { kernel32::LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), kernel32::LOAD_WITH_ALTERED_SEARCH_PATH) };
    if h.is_null() {
        // SAFETY: a plain read of the thread's last error.
        return Err(format!("LoadLibrary {path}: error {}", unsafe { kernel32::GetLastError() }));
    }
    Ok(h)
}

/// The address of `name` in the library `h`, null if it has none.
#[cfg(windows)]
pub fn sym(h: *mut c_void, name: &CStr) -> *mut c_void {
    // SAFETY: h is a live module handle.
    unsafe { kernel32::GetProcAddress(h, name.as_ptr()) }
}

#[cfg(windows)]
pub fn close(h: *mut c_void) {
    // SAFETY: h came from `open` and the caller keeps nothing from it.
    unsafe { kernel32::FreeLibrary(h) };
}
