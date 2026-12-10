//! Checks-stage proof that lifted code loads and runs from the signed bundle, before the 1.3 GB image
//! exists: opens `librt.dylib` and one small lifted image from `<bundle>/Frameworks` and calls one lifted
//! function through the runtime, exactly as the host will (`rt_image_add`, then `rt_call_guest`).
//!
//! The image is `libmsvcp140_codecvt_ids.dylib` (54 functions, 118 KB; `lift_win.py --only
//! msvcp140_codecvt_ids --dist <folder>` makes it with `librt.dylib`, and `build_ipa.py --lift <folder>`
//! bundles both). The function is the one at RVA 0x1b28, lifted from `mov eax, 1; ret`: it touches no
//! memory but the guest stack, so a zeroed stand-in for the image is enough and nothing of the DLL itself
//! has to be on the phone. Expected result: 1. The same sequence over the same lifted C built for x86-64
//! returns 1 on the PC.
//!
//! What a pass proves: dyld accepts both dylibs under the app's signature, `@rpath/librt.dylib` resolves
//! from the image, thread-locals shared between the two work, the runtime's guest stack and TEB set-up
//! runs, and lifted arm64 code executes. Copy this file into the app or `include!` it; it needs nothing
//! but std.
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::Path;

unsafe extern "C" {
    fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    fn dlerror() -> *const c_char;
    fn mmap(addr: *mut c_void, len: usize, prot: c_int, flags: c_int, fd: c_int, offset: i64) -> *mut c_void;
}
const RTLD_NOW: c_int = 0x2;
const RTLD_GLOBAL: c_int = 0x8;
const PROT_READ_WRITE: c_int = 0x1 | 0x2;
const MAP_PRIVATE_ANON: c_int = 0x0002 | 0x1000;

const IMAGE: &str = "libmsvcp140_codecvt_ids.dylib";
const FUNCTION_RVA: u64 = 0x1b28;
const STAND_IN_SIZE: usize = 0x1_0000;

fn open(path: &Path) -> Result<*mut c_void, String> {
    let c = CString::new(path.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
    // SAFETY: a NUL-terminated path; dlerror's string is read at once.
    unsafe {
        let h = dlopen(c.as_ptr(), RTLD_NOW | RTLD_GLOBAL);
        if h.is_null() {
            let why = dlerror();
            let why = if why.is_null() { "?".into() } else { CStr::from_ptr(why).to_string_lossy().into_owned() };
            return Err(format!("dlopen {}: {why}", path.display()));
        }
        Ok(h)
    }
}

fn symbol(handle: *mut c_void, name: &CStr) -> Result<*mut c_void, String> {
    // SAFETY: a valid handle and name.
    let p = unsafe { dlsym(handle, name.as_ptr()) };
    if p.is_null() { Err(format!("no symbol {}", name.to_string_lossy())) } else { Ok(p) }
}

/// Returns a line for the log, or what failed. Call it once, on any thread.
pub fn lift_check(frameworks: &Path) -> Result<String, String> {
    let rt = open(&frameworks.join("librt.dylib"))?;
    let image = open(&frameworks.join(IMAGE))?;
    type ImageAdd = unsafe extern "C" fn(base: *mut u8, size: u64, unit: *const c_void);
    type CallGuest = unsafe extern "C" fn(target: u64, args: *const u64, n: u32, fmask: u32, xmm0: *mut u64) -> u64;
    // SAFETY: the runtime exports these with these signatures (crates/baremetal-recomp/src/rt.h).
    let (image_add, call_guest) = unsafe {
        (
            std::mem::transmute::<*mut c_void, ImageAdd>(symbol(rt, c"rt_image_add")?),
            std::mem::transmute::<*mut c_void, CallGuest>(symbol(rt, c"rt_call_guest")?),
        )
    };
    let unit = symbol(image, c"rt_unit")?;
    // A zeroed stand-in for the mapped DLL: the function reads nothing from it.
    // SAFETY: an anonymous private mapping.
    let base = unsafe { mmap(std::ptr::null_mut(), STAND_IN_SIZE, PROT_READ_WRITE, MAP_PRIVATE_ANON, -1, 0) };
    if base as isize == -1 {
        return Err("mmap of the stand-in image failed".into());
    }
    // SAFETY: the unit record of the image just opened, over memory of the size given; the target is a
    // lifted function start of that unit and takes no arguments.
    let result = unsafe {
        image_add(base.cast(), STAND_IN_SIZE as u64, unit);
        call_guest(base as u64 + FUNCTION_RVA, std::ptr::null(), 0, 0, std::ptr::null_mut())
    };
    if result == 1 {
        Ok(format!("lifted code: {IMAGE} loaded, f_{FUNCTION_RVA:x} returned 1 through rt_call_guest"))
    } else {
        Err(format!("lifted code: f_{FUNCTION_RVA:x} returned {result:#x}, expected 1"))
    }
}
