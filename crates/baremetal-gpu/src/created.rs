//! `BAREMETAL_TRACE_CREATE=<n>`: one line for each texture the title creates that is `n` or more
//! wide or high, with its size, format and flags and the title code that asked for it: the
//! functions on the calling thread's stack, innermost first, as `image symbol+offset` (a lifted
//! function's symbol carries its address in the title). For finding where a size comes from
//! when no answer of the host's changes it: a phone has no use for display-sized targets at
//! 3840x2160, and nothing else says who makes them.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

/// Lines in a run at the most.
const MOST: u32 = 256;
/// Title frames named in a line.
const NAMED: usize = 8;

/// The least width or height that gets a line; `None`: no lines.
fn least() -> Option<u64> {
    static LEAST: OnceLock<Option<u64>> = OnceLock::new();
    *LEAST.get_or_init(|| least_asked(baremetal_core::switches::TRACE_CREATE.var().ok().as_deref()))
}

/// [`least`] for the switch's value `asked`: a count of texels, 1 or more.
fn least_asked(asked: Option<&str>) -> Option<u64> {
    asked.and_then(|v| v.trim().parse::<u64>().ok()).filter(|&n| n != 0)
}

/// The title made a texture (`backing`: how it is backed, as the device method says).
pub(crate) fn texture(width: u64, height: u32, layers: u16, mips: u16, format: u32, flags: u32, backing: &'static str) {
    let Some(least) = least() else { return };
    if width.max(u64::from(height)) < least {
        return;
    }
    static SAID: AtomicU32 = AtomicU32::new(0);
    if SAID.fetch_add(1, Relaxed) >= MOST {
        return;
    }
    let at = title_frames(&callers());
    tracing::info!(
        width,
        height,
        layers,
        mips,
        format,
        flags = format_args!("{flags:#x}"),
        backing,
        "texture created by the title (BAREMETAL_TRACE_CREATE) at: {at}"
    );
}

/// The frames to say of a stack, innermost first, each `(text, lifted)`: from the first lifted
/// function on ([`NAMED`] of them), the host's own frames between the title and here left out;
/// all of them where none is lifted (an image without symbols).
fn title_frames(frames: &[(String, bool)]) -> String {
    let from = frames.iter().position(|f| f.1).unwrap_or(0);
    frames[from..].iter().take(NAMED).map(|f| f.0.as_str()).collect::<Vec<_>>().join(" < ")
}

/// Whether `symbol` is a lifted title function's (`f_<address in the title>`).
fn lifted(symbol: &str) -> bool {
    symbol.strip_prefix("f_").is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The return addresses on this thread's stack by name. Read through the kernel, so a frame
/// chain that is not one ends the walk and faults nothing.
#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
#[inline(never)]
fn callers() -> Vec<(String, bool)> {
    use std::ffi::{CStr, c_char, c_void};
    #[repr(C)]
    struct DlInfo {
        file: *const c_char,
        base: *mut c_void,
        symbol: *const c_char,
        at: *mut c_void,
    }
    unsafe extern "C" {
        static mach_task_self_: u32;
        fn mach_vm_read_overwrite(task: u32, address: u64, size: u64, data: u64, read: *mut u64) -> i32;
        fn dladdr(address: *const c_void, info: *mut DlInfo) -> i32;
    }
    /// Frames walked: the host's own between the title and here, then the title's.
    const WALKED: usize = 48;
    let mut fp: u64;
    // SAFETY: reads the frame pointer register.
    unsafe { std::arch::asm!("mov {}, x29", out(reg) fp, options(nomem, nostack, preserves_flags)) };
    let mut out = Vec::new();
    for _ in 0..WALKED {
        let mut frame = [0u64; 2];
        let mut read = 0u64;
        // SAFETY: the kernel copies 16 bytes of this task into `frame`, or fails.
        let failed = unsafe { mach_vm_read_overwrite(mach_task_self_, fp, 16, frame.as_mut_ptr() as u64, &mut read) };
        if fp == 0 || fp % 8 != 0 || failed != 0 || read != 16 {
            break;
        }
        let [next, ret] = frame;
        // The address bits of a return address (a signed one keeps its signature above them).
        let ret = ret & 0x0000_007f_ffff_ffff;
        if ret == 0 {
            break;
        }
        let mut info = DlInfo { file: std::ptr::null(), base: std::ptr::null_mut(), symbol: std::ptr::null(), at: std::ptr::null_mut() };
        // SAFETY: `info` is writable; the strings it is given live as long as their image.
        let known = unsafe { dladdr(ret as *const c_void, &mut info) } != 0;
        let text = |p: *const c_char| {
            // SAFETY: a string of a loaded image, from `dladdr`.
            (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
        };
        let image = known.then(|| text(info.file)).flatten().map(|f| f.rsplit('/').next().unwrap_or("").to_owned());
        let symbol = known.then(|| text(info.symbol)).flatten();
        out.push(match (image, symbol) {
            (Some(image), Some(symbol)) => {
                let is_lifted = lifted(&symbol);
                (format!("{image} {symbol}+{:#x}", ret.wrapping_sub(info.at as u64)), is_lifted)
            }
            (Some(image), None) => (format!("{image} +{:#x}", ret.wrapping_sub(info.base as u64)), false),
            _ => (format!("{ret:#x}"), false),
        });
        if next <= fp {
            break;
        }
        fp = next;
    }
    out
}

#[cfg(not(all(target_vendor = "apple", target_arch = "aarch64")))]
fn callers() -> Vec<(String, bool)> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_least_size_is_a_count_and_nothing_else_asks() {
        assert_eq!(least_asked(None), None);
        assert_eq!(least_asked(Some("0")), None);
        assert_eq!(least_asked(Some("on")), None);
        assert_eq!(least_asked(Some(" 2048 ")), Some(2048));
    }

    #[test]
    fn a_lifted_function_is_named_by_its_address_in_the_title() {
        assert!(lifted("f_43a6110"));
        assert!(!lifted("f_") && !lifted("f_main") && !lifted("_RNvNtCs6bKa41j4GoE_13baremetal_hle5title4call"));
    }

    #[test]
    fn the_line_starts_at_the_title_and_leaves_the_hosts_own_frames_out() {
        let f = |s: &str, l: bool| (s.to_owned(), l);
        let stack = [f("host a", false), f("host b", false), f("title f_10+0x4", true), f("host c", false), f("title f_20+0x8", true)];
        assert_eq!(title_frames(&stack), "title f_10+0x4 < host c < title f_20+0x8");
        // Without symbols nothing is known to be the title's: everything is said.
        assert_eq!(title_frames(&[f("app +0x10", false), f("app +0x20", false)]), "app +0x10 < app +0x20");
        assert_eq!(title_frames(&[]), "");
        let long: Vec<_> = (0..20).map(|i| f(&format!("t{i}"), true)).collect();
        assert_eq!(title_frames(&long).split(" < ").count(), NAMED);
    }
}
