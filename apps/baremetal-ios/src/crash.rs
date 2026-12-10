//! Last words. A process that dies without a line leaves a log that simply stops, and then an
//! exit, a crash and a kill by the system look the same. This writes, straight to the log file:
//!
//! - on a fatal signal: which one, the address it was about, the host instruction and its caller
//!   with the image each is in and the nearest symbol (in a lifted dylib that symbol is the lifted
//!   function, named by its guest address), the thread, and the memory left;
//! - on `exit()`: that the process is leaving by a call, not by a fault.
//!
//! A kill by the system (memory) can be told from both by having neither line: the last
//! `footprint:` line before the log stops is then the evidence.
//!
//! The lifted runtime installs its own handlers for faults in lifted code when a title starts
//! (guest exceptions are ordinary there). It hands a fault that is not the title's back to the
//! handler that was there before, which is this one, so the two do not compete.
//!
//! Everything the handler does is a plain system call on memory it owns, except `dladdr` and the
//! thread name, which are safe enough for a process that is about to die anyway and are done after
//! the essential line is already written.

use std::ffi::{CStr, c_int, c_void};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

/// Where the last words go: the log file's descriptor (standard error until the log is open).
static LOG_FD: AtomicI32 = AtomicI32::new(2);
static FIRED: AtomicBool = AtomicBool::new(false);

const SIGNALS: [(c_int, &str); 7] = [
    (libc::SIGSEGV, "SIGSEGV (bad memory access)"),
    (libc::SIGBUS, "SIGBUS (bad memory access)"),
    (libc::SIGILL, "SIGILL (illegal instruction)"),
    (libc::SIGFPE, "SIGFPE (arithmetic)"),
    (libc::SIGTRAP, "SIGTRAP (trap)"),
    (
        libc::SIGABRT,
        "SIGABRT (abort: a panic, an assertion, or a deliberate stop)",
    ),
    (libc::SIGSYS, "SIGSYS (bad system call)"),
];

/// A line assembled without allocating.
struct Line {
    bytes: [u8; 512],
    len: usize,
}

impl Line {
    fn new() -> Line {
        Line {
            bytes: [0; 512],
            len: 0,
        }
    }
    fn text(&mut self, s: &str) -> &mut Line {
        self.raw(s.as_bytes())
    }
    fn raw(&mut self, s: &[u8]) -> &mut Line {
        let n = s.len().min(self.bytes.len() - self.len - 1);
        self.bytes[self.len..self.len + n].copy_from_slice(&s[..n]);
        self.len += n;
        self
    }
    fn hex(&mut self, v: u64) -> &mut Line {
        let mut digits = [0u8; 18];
        digits[0] = b'0';
        digits[1] = b'x';
        for i in 0..16 {
            digits[2 + i] = b"0123456789abcdef"[((v >> (60 - 4 * i)) & 15) as usize];
        }
        // Skip leading zeros, keep at least one digit.
        let first = (2..17).find(|&i| digits[i] != b'0').unwrap_or(17);
        self.raw(b"0x").raw(&digits[first..])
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
        // SAFETY: a write of bytes this function owns to an open descriptor.
        unsafe {
            libc::write(
                LOG_FD.load(Ordering::Relaxed),
                self.bytes.as_ptr().cast(),
                self.len + 1,
            );
        }
        self.len = 0;
    }
}

/// `label: address, in <image>+<offset>, at <symbol>+<offset>`.
unsafe fn place(line: &mut Line, label: &str, addr: u64) {
    line.text(label).text(" ").hex(addr);
    // SAFETY: dladdr fills the structure it is given; its strings live as long as the images.
    unsafe {
        let mut info: libc::Dl_info = std::mem::zeroed();
        if addr != 0 && libc::dladdr(addr as *const c_void, &mut info) != 0 {
            if !info.dli_fname.is_null() {
                let name = CStr::from_ptr(info.dli_fname).to_bytes();
                let base = name.iter().rposition(|&b| b == b'/').map_or(0, |i| i + 1);
                line.text(" in ")
                    .raw(&name[base..])
                    .text("+")
                    .hex(addr - info.dli_fbase as u64);
            }
            if !info.dli_sname.is_null() {
                line.text(", at ")
                    .raw(CStr::from_ptr(info.dli_sname).to_bytes())
                    .text("+")
                    .hex(addr - info.dli_saddr as u64);
            }
        }
    }
    line.send();
}

extern "C" fn on_signal(sig: c_int, info: *mut libc::siginfo_t, context: *mut c_void) {
    // SAFETY (whole function): the kernel passes valid pointers for a handler installed with
    // SA_SIGINFO; everything else is system calls on this function's own memory.
    unsafe {
        // Back to the default action first: whatever happens below, the process then ends the
        // way it would have (and iOS writes its own crash report).
        libc::signal(sig, libc::SIG_DFL);
        if FIRED.swap(true, Ordering::SeqCst) {
            return;
        }
        let name = SIGNALS
            .iter()
            .find(|(s, _)| *s == sig)
            .map_or("signal", |(_, n)| n);
        let (mut pc, mut lr, mut sp, mut esr) = (0u64, 0u64, 0u64, 0u64);
        let uc = context.cast::<libc::ucontext_t>();
        if !uc.is_null() && !(*uc).uc_mcontext.is_null() {
            let m = &*(*uc).uc_mcontext;
            pc = m.__ss.__pc;
            lr = m.__ss.__lr;
            sp = m.__ss.__sp;
            esr = u64::from(m.__es.__esr);
        }
        let mut line = Line::new();
        line.text("FATAL: ").text(name).text(", code ");
        if !info.is_null() {
            line.dec((*info).si_code as u64)
                .text(", address ")
                .hex((*info).si_addr as u64);
        }
        line.text(", pc ")
            .hex(pc)
            .text(", lr ")
            .hex(lr)
            .text(", sp ")
            .hex(sp)
            .text(", esr ")
            .hex(esr);
        line.send();
        // The essential line is out. The rest is description.
        let mut thread = [0u8; 64];
        if libc::pthread_getname_np(
            libc::pthread_self(),
            thread.as_mut_ptr().cast(),
            thread.len(),
        ) == 0
        {
            let n = thread.iter().position(|&b| b == 0).unwrap_or(0);
            line.text("FATAL: on thread '")
                .raw(&thread[..n])
                .text("', memory available ");
            line.dec(os_proc_available_memory() as u64 >> 20)
                .text(" MB");
            line.send();
        }
        place(&mut line, "FATAL: instruction", pc);
        place(&mut line, "FATAL: called from", lr);
        line.text("FATAL: (in a lifted dylib the symbol is the lifted function, named by its guest address)");
        line.send();
    }
}

unsafe extern "C" {
    fn os_proc_available_memory() -> usize;
}

extern "C" fn on_exit() {
    let mut line = Line::new();
    line.text("EXIT: the process is ending through exit() (the title or the host asked for it; not a crash)");
    line.send();
}

/// Sends the last words to `fd` from now on (the log file, once it is open).
pub fn set_log_fd(fd: c_int) {
    LOG_FD.store(fd, Ordering::Relaxed);
}

/// Installs the handlers. Call once, early in `main`.
pub fn install() {
    // SAFETY: plain signal set-up with a handler that keeps to the rules above.
    unsafe {
        // A write to a connection the other side closed must be an error, not the end of the app.
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = on_signal as *const () as usize;
        action.sa_flags = libc::SA_SIGINFO;
        libc::sigemptyset(&mut action.sa_mask);
        for (sig, _) in SIGNALS {
            libc::sigaction(sig, &action, std::ptr::null_mut());
        }
        libc::atexit(on_exit);
    }
}
