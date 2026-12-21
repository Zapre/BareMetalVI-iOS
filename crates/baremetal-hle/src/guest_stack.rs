//! The guest call stack of a thread that is about to end the process.
//!
//! A lifted function is a host function named by its guest address (`f_<rva>`, or `fb_<rva>` for the body of one
//! with landing pads), and lifted functions call each other as host functions. So the host frames of a title thread
//! are its guest call stack, and walking them needs nothing from the runtime. When the lifted runtime traps
//! (`rt_trap`: the title's own `int3`, an unlifted function, a jump table out of range), when an import that is not
//! implemented is called, or when an exception nobody handles ends the run, the process aborts; a fault in host code
//! under a title call ends it too. [`install`] writes, at that moment and to standard error:
//!
//! ```text
//! guest stack: SIGABRT on thread 'title-main', innermost first (guest = a lifted function, by image and rva)
//! guest stack: #3 guest game_scarlett_master 0x2236e00 (f_2236e00+0x1b4c)
//! guest stack: #4 guest game_scarlett_master 0x2236c90 (f_2236c90+0x90)
//! guest stack: #12 host BareMetal baremetal_loader::native::thread::entry+0x1c8
//! guest stack: guest calls, innermost first: game_scarlett_master 2236e00 < 2236c90 < 2240da0 < ...
//! ```
//!
//! The offset after a lifted function's name is into its arm64 code, not a guest address: the exact guest
//! instruction is in the trap's own message when the lifter puts it there. The handler then hands the signal to
//! whatever handler was installed before it, so a host application's own last words still come out.
//!
//! This runs in a signal handler of a process that is ending. It allocates nothing and takes no lock of ours; frames
//! are read through the kernel (`mach_vm_read_overwrite`), so a broken frame chain ends the walk instead of faulting.
//! Naming a frame uses `dladdr`, which is not async-signal-safe: every address is therefore written first, raw, and
//! named afterwards.

use std::ffi::{CStr, c_int, c_void};
use std::sync::atomic::{AtomicBool, Ordering};

const SIGNALS: [(c_int, &str); 6] = [
    (libc::SIGABRT, "SIGABRT"),
    (libc::SIGSEGV, "SIGSEGV"),
    (libc::SIGBUS, "SIGBUS"),
    (libc::SIGILL, "SIGILL"),
    (libc::SIGFPE, "SIGFPE"),
    (libc::SIGTRAP, "SIGTRAP"),
];

/// Frames walked at most, and of those the ones written one per line (the summary line has every guest frame that
/// fits).
pub(crate) const MAX_FRAMES: usize = 400;
const MAX_LINES: usize = 96;

struct Previous(std::cell::UnsafeCell<[libc::sigaction; 32]>);
// SAFETY: written once per signal in `install`, before the handler for that signal exists; read only by the handler.
unsafe impl Sync for Previous {}
// SAFETY: an all-zero `sigaction` is a valid one (the default action, no flags).
static PREVIOUS: Previous = Previous(std::cell::UnsafeCell::new(unsafe { std::mem::zeroed() }));
static INSTALLED: AtomicBool = AtomicBool::new(false);
static FIRED: AtomicBool = AtomicBool::new(false);

unsafe extern "C" {
    static mach_task_self_: u32;
    fn mach_vm_read_overwrite(
        task: u32,
        address: u64,
        size: u64,
        data: u64,
        out_size: *mut u64,
    ) -> c_int;
}

/// Text assembled without allocating, written to standard error when sent.
struct Line {
    bytes: [u8; 1024],
    len: usize,
}

impl Line {
    fn new() -> Line {
        Line {
            bytes: [0; 1024],
            len: 0,
        }
    }

    fn room(&self) -> usize {
        self.bytes.len() - 1 - self.len
    }

    fn raw(&mut self, s: &[u8]) -> &mut Line {
        let n = s.len().min(self.room());
        self.bytes[self.len..self.len + n].copy_from_slice(&s[..n]);
        self.len += n;
        self
    }

    fn text(&mut self, s: &str) -> &mut Line {
        self.raw(s.as_bytes())
    }

    /// Hexadecimal without leading zeros or a prefix.
    fn hex(&mut self, v: u64) -> &mut Line {
        let mut digits = [0u8; 16];
        for (i, d) in digits.iter_mut().enumerate() {
            *d = b"0123456789abcdef"[((v >> (60 - 4 * i)) & 15) as usize];
        }
        let first = digits.iter().position(|&d| d != b'0').unwrap_or(15);
        self.raw(&digits[first..])
    }

    fn dec(&mut self, mut v: u64) -> &mut Line {
        let mut digits = [0u8; 20];
        let mut at = digits.len();
        loop {
            at -= 1;
            digits[at] = b'0' + (v % 10) as u8;
            v /= 10;
            if v == 0 {
                break;
            }
        }
        self.raw(&digits[at..])
    }

    fn send(&mut self) {
        self.bytes[self.len] = b'\n';
        // SAFETY: a write of this value's own bytes to standard error.
        unsafe { libc::write(2, self.bytes.as_ptr().cast(), self.len + 1) };
        self.len = 0;
    }
}

/// The guest address a lifted function's symbol names: `f_2236e00` and `fb_2236e00` give `0x2236e00`. A symbol
/// that only looks like one (`f_open`, `f_`) gives `None`. The symbol may carry the leading underscore of a
/// Mach-O name.
pub(crate) fn lifted_rva(symbol: &[u8]) -> Option<u64> {
    let symbol = symbol
        .strip_prefix(b"_")
        .filter(|s| s.starts_with(b"f"))
        .unwrap_or(symbol);
    let digits = symbol
        .strip_prefix(b"fb_")
        .or_else(|| symbol.strip_prefix(b"f_"))?;
    if digits.is_empty() || digits.len() > 16 {
        return None;
    }
    digits.iter().try_fold(0u64, |v, &d| {
        Some((v << 4) | (d as char).to_digit(16)? as u64)
    })
}

/// The title image a lifted dylib holds: `.../libgame.dylib` gives `game`; any other file gives its file name.
pub(crate) fn image_of(path: &[u8]) -> &[u8] {
    let file = &path[path.iter().rposition(|&b| b == b'/').map_or(0, |i| i + 1)..];
    file.strip_prefix(b"lib")
        .and_then(|f| f.strip_suffix(b".dylib"))
        .unwrap_or(file)
}

/// Fills `out` with the 64-bit words at `address`, if all of them can be read: the kernel does the read, so an
/// address that is not mapped is an answer, not a fault.
pub(crate) fn read_words(address: u64, out: &mut [u64]) -> bool {
    let (bytes, mut got) = (8 * out.len() as u64, 0u64);
    // SAFETY: the kernel copies `bytes` bytes into `out`, or reports that it cannot read them.
    let status = unsafe {
        mach_vm_read_overwrite(
            mach_task_self_,
            address,
            bytes,
            out.as_mut_ptr() as u64,
            &mut got,
        )
    };
    status == 0 && got == bytes
}

/// The frame record at `fp` (the caller's frame pointer, the return address), if it can be read.
fn frame_at(fp: u64) -> Option<(u64, u64)> {
    let mut record = [0u64; 2];
    read_words(fp, &mut record).then_some((record[0], record[1]))
}

/// The return addresses of the frames from `fp` outwards, after `first` (the interrupted instruction and, when it is
/// not also the first record's, its link register). Returns how many of `out` were filled.
pub(crate) fn walk(first: &[u64], fp: u64, out: &mut [u64; MAX_FRAMES]) -> usize {
    walk_up_to(first, fp, out, MAX_FRAMES)
}

/// The first `most` return addresses of the frames from `fp` outwards (see [`walk`]).
pub(crate) fn walk_some(fp: u64, out: &mut [u64; MAX_FRAMES], most: usize) -> usize {
    walk_up_to(&[], fp, out, most.min(MAX_FRAMES))
}

fn walk_up_to(first: &[u64], mut fp: u64, out: &mut [u64; MAX_FRAMES], most: usize) -> usize {
    // A return address in a process without pointer authentication is a plain address; the mask drops what a
    // signing system library may leave in the top bits.
    const ADDRESS: u64 = 0x0000_7fff_ffff_ffff;
    let mut n = 0;
    for &a in first {
        if a != 0 && n < most {
            out[n] = a & ADDRESS;
            n += 1;
        }
    }
    while n < most && fp != 0 && fp.is_multiple_of(8) {
        let Some((next, ret)) = frame_at(fp) else {
            break;
        };
        let ret = ret & ADDRESS;
        if ret == 0 {
            break;
        }
        // The link register repeats the first record's return address when the interrupted function had already
        // saved it.
        if !(n == first.len() && n >= 2 && out[n - 1] == ret) {
            out[n] = ret;
            n += 1;
        }
        // Frames go towards higher addresses; anything else is not a frame chain.
        if next <= fp {
            break;
        }
        fp = next;
    }
    n
}

/// A symbol and the offset of an address into it.
pub(crate) type Symbol = (&'static [u8], u64);

/// What `dladdr` knows of `addr`: the file of its image, its nearest symbol and the offset into it.
pub(crate) unsafe fn named(addr: u64) -> Option<(&'static [u8], Option<Symbol>)> {
    // SAFETY: dladdr fills the structure it is given; the strings it points to live as long as the images do.
    unsafe {
        let mut info: libc::Dl_info = std::mem::zeroed();
        if libc::dladdr(addr as *const c_void, &mut info) == 0 || info.dli_fname.is_null() {
            return None;
        }
        let symbol = (!info.dli_sname.is_null()).then(|| {
            (
                CStr::from_ptr(info.dli_sname).to_bytes(),
                addr - info.dli_saddr as u64,
            )
        });
        Some((CStr::from_ptr(info.dli_fname).to_bytes(), symbol))
    }
}

/// The interrupted PC is exact. The saved LR and caller records point
/// past each ARM64 call, sometimes at the first byte of the next symbol.
/// Adjust only symbol lookup. The raw register dump stays unchanged.
fn symbol_pc(pc: u64, index: usize, address: u64) -> u64 {
    if index == 0 && pc != 0 { address } else { address.saturating_sub(4) }
}

/// Writes the stack of the thread this runs on, which a signal interrupted at `pc` with link register `lr` and
/// frame pointer `fp`.
unsafe fn write_stack(signal: &str, pc: u64, lr: u64, fp: u64) {
    let mut frames = [0u64; MAX_FRAMES];
    let n = walk(&[pc, lr], fp, &mut frames);
    let mut line = Line::new();
    line.text("guest stack: ").text(signal).text(" on thread '");
    let mut thread = [0u8; 64];
    // SAFETY: the name is copied into `thread`, which is as long as the length given.
    if unsafe {
        libc::pthread_getname_np(
            libc::pthread_self(),
            thread.as_mut_ptr().cast(),
            thread.len(),
        )
    } == 0
    {
        line.raw(&thread[..thread.iter().position(|&b| b == 0).unwrap_or(0)]);
    }
    line.text("', innermost first (guest = a lifted function, by image and rva): ")
        .dec(n as u64)
        .text(" frames");
    line.send();
    // Raw first: these lines need nothing but the kernel.
    line.text("guest stack: addresses");
    for &a in &frames[..n] {
        if line.room() < 20 {
            line.send();
            line.text("guest stack: addresses");
        }
        line.text(" ").hex(a);
    }
    line.send();
    // Then by name. A run of host frames below the first few is not the title's business: it is counted, not listed.
    let mut lines = 0;
    for (i, &a) in frames[..n].iter().enumerate() {
        // SAFETY: see `named`.
        let Some((file, symbol)) = (unsafe { named(symbol_pc(pc, i, a)) }) else {
            continue;
        };
        let guest = symbol.and_then(|(s, off)| lifted_rva(s).map(|rva| (rva, s, off)));
        if lines == MAX_LINES {
            line.text("guest stack: (more frames follow; the summary line has the guest ones)")
                .send();
        }
        lines += 1;
        if lines > MAX_LINES {
            continue;
        }
        line.text("guest stack: #").dec(i as u64);
        match (guest, symbol) {
            (Some((rva, s, off)), _) => {
                line.text(" guest ")
                    .raw(image_of(file))
                    .text(" 0x")
                    .hex(rva)
                    .text(" (")
                    .raw(&s[..s.len().min(40)])
                    .text("+0x")
                    .hex(off)
                    .text(")");
            }
            (None, Some((s, off))) => {
                line.text(" host ")
                    .raw(image_of(file))
                    .text(" ")
                    .raw(&s[..s.len().min(160)])
                    .text("+0x")
                    .hex(off);
            }
            (None, None) => {
                line.text(" host ").raw(image_of(file)).text(" ").hex(a);
            }
        }
        line.send();
    }
    // The guest frames alone, on one line (the image is named when it changes).
    line.text("guest stack: guest calls, innermost first:");
    let mut image: &[u8] = b"";
    let mut any = false;
    for (i, &a) in frames[..n].iter().enumerate() {
        // SAFETY: see `named`.
        let Some((file, Some((s, _)))) = (unsafe { named(symbol_pc(pc, i, a)) }) else {
            continue;
        };
        let Some(rva) = lifted_rva(s) else { continue };
        let this = image_of(file);
        if line.room() < this.len() + 24 {
            line.text(" < ...");
            break;
        }
        if any {
            line.text(" <");
        }
        if this != image {
            line.text(" ").raw(this);
            image = this;
        }
        line.text(" ").hex(rva);
        any = true;
    }
    if !any {
        line.text(" none (the thread was not in title code)");
    }
    line.send();
}

extern "C" fn on_signal(sig: c_int, info: *mut libc::siginfo_t, context: *mut c_void) {
    // SAFETY: the kernel passes valid pointers to a handler installed with SA_SIGINFO; the previous action was
    // stored before this handler was installed.
    unsafe {
        if !FIRED.swap(true, Ordering::SeqCst) {
            let uc = context.cast::<libc::ucontext_t>();
            if !uc.is_null() && !(*uc).uc_mcontext.is_null() {
                let state = &(*(*uc).uc_mcontext).__ss;
                let name = SIGNALS
                    .iter()
                    .find(|(s, _)| *s == sig)
                    .map_or("signal", |(_, n)| n);
                write_stack(name, state.__pc, state.__lr, state.__fp);
            }
        }
        let previous = (*PREVIOUS.0.get())[sig as usize];
        let handler = previous.sa_sigaction;
        if handler == libc::SIG_DFL || handler == libc::SIG_IGN {
            // The default action: an abort raises again when this returns, a fault repeats.
            libc::signal(sig, libc::SIG_DFL);
        } else if previous.sa_flags & libc::SA_SIGINFO != 0 {
            let f: extern "C" fn(c_int, *mut libc::siginfo_t, *mut c_void) =
                std::mem::transmute(handler);
            f(sig, info, context);
        } else {
            let f: extern "C" fn(c_int) = std::mem::transmute(handler);
            f(sig);
        }
    }
}

/// From now on a thread that aborts or faults writes its guest call stack to standard error first (module docs),
/// and the signal then goes to the handler that was installed before this call. Install it before the lifted
/// runtime's fault handlers (they hand a fault that is not the title's back to the handler they replaced, which is
/// then this one). Later calls do nothing.
pub fn install() {
    if INSTALLED.swap(true, Ordering::SeqCst) {
        return;
    }
    // SAFETY: plain signal set-up; each previous action is stored before the handler that reads it is installed.
    unsafe {
        for (sig, _) in SIGNALS {
            let slot = &raw mut (*PREVIOUS.0.get())[sig as usize];
            if libc::sigaction(sig, std::ptr::null(), slot) != 0 {
                continue;
            }
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_signal as *const () as usize;
            action.sa_flags = libc::SA_SIGINFO;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(sig, &action, std::ptr::null_mut());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_returns_are_named_at_the_call_site_even_when_the_pc_was_missing() {
        let boundary = 0x41c4;
        assert_eq!(symbol_pc(boundary, 0, boundary), boundary);
        assert_eq!(symbol_pc(boundary, 1, boundary), 0x41c0);
        assert_eq!(symbol_pc(0, 0, boundary), 0x41c0);
        assert_eq!(symbol_pc(1, 3, 2), 0);
    }

    #[test]
    fn a_lifted_symbol_gives_its_guest_address() {
        assert_eq!(lifted_rva(b"f_2236e00"), Some(0x2236e00));
        assert_eq!(lifted_rva(b"fb_56a1d54"), Some(0x56a1d54));
        assert_eq!(lifted_rva(b"_f_1d109b0"), Some(0x1d109b0));
        assert_eq!(lifted_rva(b"f_open"), None);
        assert_eq!(lifted_rva(b"f_"), None);
        assert_eq!(lifted_rva(b"rt_trap"), None);
        assert_eq!(lifted_rva(b"_fopen"), None);
    }

    #[test]
    fn a_lifted_dylib_is_named_by_its_title_image() {
        assert_eq!(
            image_of(
                b"/private/var/containers/Bundle/App.app/Frameworks/libgame_scarlett_master.dylib"
            ),
            b"game_scarlett_master"
        );
        assert_eq!(
            image_of(b"/usr/lib/system/libsystem_kernel.dylib"),
            b"system_kernel"
        );
        assert_eq!(
            image_of(b"/var/containers/Bundle/App.app/BareMetal"),
            b"BareMetal"
        );
    }

    #[test]
    fn the_walk_follows_frame_records_and_stops_at_a_broken_one() {
        // Three records on this test's own stack: the last points nowhere readable.
        let mut records = [[0u64; 2]; 3];
        let at = |r: &[[u64; 2]; 3], i: usize| r[i].as_ptr() as u64;
        records[0] = [at(&records, 1), 0x1000];
        records[1] = [at(&records, 2), 0x2000];
        records[2] = [8, 0x3000];
        let mut out = [0u64; MAX_FRAMES];
        let n = walk(&[0x10, 0x20], at(&records, 0), &mut out);
        assert_eq!(&out[..n], &[0x10, 0x20, 0x1000, 0x2000, 0x3000]);
        // The link register is not repeated when the first record holds the same address.
        let n = walk(&[0x10, 0x1000], at(&records, 0), &mut out);
        assert_eq!(&out[..n], &[0x10, 0x1000, 0x2000, 0x3000]);
        // A chain that goes back down ends the walk.
        records[1][0] = at(&records, 0);
        let n = walk(&[], at(&records, 0), &mut out);
        assert_eq!(&out[..n], &[0x1000, 0x2000]);
    }
}
