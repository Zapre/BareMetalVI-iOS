//! Speed and result check of lifted title code, for the app's Checks stage and for the PC.
//!
//! `tools/lift-win/bench/make_bench.py` builds one small image per lift option set
//! (`libbench_<variant>.dylib`): the same few hundred self-contained functions of the title in every
//! variant, with the runtime inside the image. This file runs them:
//!
//! - every case is called once on a block of scratch memory and its result (rax, xmm0, the scratch
//!   memory) is hashed and compared with the hash the PC recorded from an x86-64 build of the same C:
//!   a wrong result on the phone shows as a mismatch with the function's address;
//! - every case is then called repeatedly and timed. The sum of the per-call times over all cases is
//!   the variant's score: lower is faster. Variants are comparable because they hold the same cases.
//!
//! What it measures: straight-line lifted code and direct calls between lifted functions (register
//! spills, ordered memory accesses, flag bookkeeping). What it does not: loops, indirect calls, host
//! calls, cache behaviour of the real title.
//!
//! Use: `lift_bench::run_all(frameworks_dir, &mut |line| log(line))`, before the title is loaded. Needs
//! nothing but std.
//!
//! The guest memory of the cases sits at fixed addresses, the same on the PC and on the phone, so a case
//! that uses an argument as a number (an index, a hash) still gives the recorded result. If the addresses
//! are taken, no image opens and `run_all` says so. The stand-in for the title's image is read-only zeros:
//! a case may read the title's constants (all zero here) and cannot leave state behind.
use std::ffi::{CString, c_char, c_void};
use std::path::Path;
use std::sync::OnceLock;
use std::time::Instant;

#[cfg(unix)]
mod os {
    use super::*;
    unsafe extern "C" {
        fn dlopen(path: *const c_char, mode: i32) -> *mut c_void;
        fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
        #[cfg(not(target_vendor = "apple"))]
        fn mmap(addr: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut c_void;
        #[cfg(not(target_vendor = "apple"))]
        fn munmap(addr: *mut c_void, len: usize) -> i32;
        fn sysctlbyname(name: *const c_char, old: *mut c_void, old_len: *mut usize, new: *mut c_void, new_len: usize) -> i32;
    }
    pub unsafe fn open(path: &CString) -> *mut c_void {
        unsafe { dlopen(path.as_ptr(), 0x2 | 0x4) } // RTLD_NOW | RTLD_LOCAL: each variant keeps its own runtime
    }
    pub unsafe fn symbol(lib: *mut c_void, name: &CString) -> *mut c_void {
        unsafe { dlsym(lib, name.as_ptr()) }
    }
    #[cfg(target_vendor = "apple")]
    unsafe extern "C" {
        static mach_task_self_: u32;
        fn mach_vm_allocate(task: u32, addr: *mut u64, size: u64, flags: i32) -> i32;
        fn mprotect(addr: *mut c_void, len: usize, prot: i32) -> i32;
    }
    /// Zeroed memory at exactly `addr`: an address in use is refused, never replaced. An iPhone ignores `mmap`'s
    /// address hint, so on Apple systems the address is asked for as fixed (`VM_FLAGS_FIXED`, 0, without the
    /// overwrite flag: the call fails where anything is mapped).
    #[cfg(target_vendor = "apple")]
    pub unsafe fn alloc_at(addr: usize, len: usize, writable: bool) -> bool {
        let mut at = addr as u64;
        // SAFETY: a fresh allocation in this task at an address this file owns; refused if anything is there.
        let made = unsafe { mach_vm_allocate(mach_task_self_, &mut at, len as u64, 0) } == 0 && at == addr as u64;
        made && (writable || unsafe { mprotect(addr as *mut c_void, len, 0x1) } == 0)
    }
    /// Zeroed memory at exactly `addr` (no MAP_FIXED: an address in use is refused, never replaced).
    #[cfg(not(target_vendor = "apple"))]
    pub unsafe fn alloc_at(addr: usize, len: usize, writable: bool) -> bool {
        let p = unsafe { mmap(addr as *mut c_void, len, if writable { 0x1 | 0x2 } else { 0x1 }, 0x0002 | 0x1000, -1, 0) };
        if p as usize == addr {
            return true;
        }
        if p as isize != -1 {
            unsafe { munmap(p, len) };
        }
        false
    }
    /// FEAT_AFP: what a lift built with BAREMETAL_LIFT_FPCR_AH needs (its runtime stops the process without it).
    pub fn has_afp() -> bool {
        let (mut v, mut n) = (0i32, 4usize);
        // SAFETY: a four-byte integer sysctl read into a four-byte integer.
        let rc = unsafe { sysctlbyname(c"hw.optional.arm.FEAT_AFP".as_ptr(), (&raw mut v).cast(), &raw mut n, std::ptr::null_mut(), 0) };
        rc == 0 && v != 0
    }
}

#[cfg(windows)]
mod os {
    use super::*;
    unsafe extern "system" {
        fn LoadLibraryA(path: *const c_char) -> *mut c_void;
        fn GetProcAddress(lib: *mut c_void, name: *const c_char) -> *mut c_void;
        fn VirtualAlloc(addr: *mut c_void, len: usize, kind: u32, protect: u32) -> *mut c_void;
    }
    pub unsafe fn open(path: &CString) -> *mut c_void {
        unsafe { LoadLibraryA(path.as_ptr()) }
    }
    pub unsafe fn symbol(lib: *mut c_void, name: &CString) -> *mut c_void {
        unsafe { GetProcAddress(lib, name.as_ptr()) }
    }
    pub unsafe fn alloc_at(addr: usize, len: usize, writable: bool) -> bool {
        unsafe { VirtualAlloc(addr as *mut c_void, len, 0x3000, if writable { 0x04 } else { 0x02 }) as usize == addr }
    }
    pub fn has_afp() -> bool {
        false
    }
}

/// One case of an image: `bench_cases[]` in the generated bench_table.c.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Case {
    pub rva: u32,
    /// Bit 0: the call baseline (the shortest case).
    pub flags: u32,
    /// The hash the PC recorded; 0 if none.
    pub expected: u64,
}

/// Where the cases' guest memory is, on every machine: 48 GiB up, clear of what a fresh process maps.
const BASE: usize = 0xC_0000_0000;
const SCRATCH: usize = BASE + 0x1000_0000;
const SCRATCH_WORDS: usize = 8192; // 64 KiB
const STACK: usize = BASE + 0x1100_0000;
const STACK_SIZE: usize = 1 << 20;
const STACK_USED: usize = 1 << 16;
const TEB: usize = BASE + 0x1200_0000;

/// The guest memory, mapped once for every image.
fn memory(image_size: usize) -> Result<(), String> {
    static MEMORY: OnceLock<bool> = OnceLock::new();
    // SAFETY: fresh mappings at addresses this file owns; a refused one is reported, not used.
    let ok = *MEMORY.get_or_init(|| unsafe {
        let ok = image_size <= SCRATCH - BASE
            && os::alloc_at(BASE, image_size, false)
            && os::alloc_at(SCRATCH, SCRATCH_WORDS * 8, true)
            && os::alloc_at(STACK, STACK_SIZE, true)
            && os::alloc_at(TEB, 0x4000, true);
        if ok {
            // the fields of a thread block the runtime itself fills for a thread it sets up: stack bounds, self
            ((TEB + 0x08) as *mut u64).write((STACK + STACK_SIZE) as u64);
            ((TEB + 0x10) as *mut u64).write(STACK as u64);
            ((TEB + 0x30) as *mut u64).write(TEB as u64);
        }
        ok
    });
    if ok { Ok(()) } else { Err(format!("the fixed addresses of the bench's guest memory ({BASE:#x}..) are in use")) }
}

type CallGuest = unsafe extern "C" fn(target: u64, args: *const u64, n: u32, fmask: u32, xmm0: *mut u64) -> u64;

/// A loaded bench image.
pub struct Image {
    call_guest: CallGuest,
    cases: &'static [Case],
    soup: Vec<u64>,
}

fn splitmix(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

impl Image {
    /// Opens `path` and attaches it to the guest memory. Call from the thread that will run the cases.
    pub fn open(path: &Path) -> Result<Image, String> {
        let c = CString::new(path.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
        // SAFETY: plain library loading; the symbols have the types the generated sources give them.
        unsafe {
            let lib = os::open(&c);
            if lib.is_null() {
                return Err(format!("cannot load {}", path.display()));
            }
            let sym = |name: &str| -> Result<*mut c_void, String> {
                let p = os::symbol(lib, &CString::new(name).unwrap());
                if p.is_null() { Err(format!("{}: no symbol {name}", path.display())) } else { Ok(p) }
            };
            let rt_init: unsafe extern "C" fn(*mut u8, u64) = std::mem::transmute(sym("rt_init")?);
            let rt_thread_init: unsafe extern "C" fn(*mut u8, *mut u8, *mut u8) = std::mem::transmute(sym("rt_thread_init")?);
            let call_guest: CallGuest = std::mem::transmute(sym("rt_call_guest")?);
            let n = *(sym("bench_n")? as *const u32) as usize;
            let cases = std::slice::from_raw_parts(sym("bench_cases")? as *const Case, n);
            // the size of the title's image: the same in every variant, so the first one maps the stand-in
            let image_size = *(sym("bench_image_size")? as *const u64);
            memory(image_size as usize)?;
            rt_init(BASE as *mut u8, image_size);
            rt_thread_init(TEB as *mut u8, STACK as *mut u8, (STACK + STACK_SIZE) as *mut u8);
            // "pointer soup": every word points into the middle half of the scratch block, 16-aligned, so chains
            // of loads stay inside it whatever a case reads
            let mut state = 0x5EED_0001u64;
            let middle = (SCRATCH_WORDS * 8 / 2) as u64;
            let soup = (0..SCRATCH_WORDS).map(|_| SCRATCH as u64 + middle / 2 + (splitmix(&mut state) % middle & !15)).collect();
            Ok(Image { call_guest, cases, soup })
        }
    }

    pub fn cases(&self) -> &[Case] {
        self.cases
    }

    /// The clean state every case starts from: the scratch block as first filled, and the part of the guest
    /// stack a case can reach zeroed, whatever ran before.
    fn clean(&self) -> &mut [u64] {
        // SAFETY: the scratch block and the stack, mapped by `memory`; only this thread uses them.
        unsafe {
            let scratch = std::slice::from_raw_parts_mut(SCRATCH as *mut u64, SCRATCH_WORDS);
            scratch.copy_from_slice(&self.soup);
            std::ptr::write_bytes((STACK + STACK_SIZE - STACK_USED) as *mut u8, 0, STACK_USED);
            scratch
        }
    }

    fn arguments(&self) -> [u64; 4] {
        let s = SCRATCH as u64;
        [s + 0x5000, s + 0x7000, s + 0x9000, s + 0xB000]
    }

    /// Calls a case once from the clean state and hashes what it left: rax, the low half of xmm0 and the
    /// scratch memory. Also returns the scratch words it changed.
    ///
    /// # Safety
    /// `case` is one of this image's cases, and the thread is the one that opened the image.
    pub unsafe fn result(&self, case: &Case) -> (u64, Vec<u32>) {
        let scratch = self.clean();
        let args = self.arguments();
        let mut xmm0 = 0u64;
        let rax = unsafe { (self.call_guest)((BASE + case.rva as usize) as u64, args.as_ptr(), 4, 0, &mut xmm0) };
        let mut hash = 0xCBF2_9CE4_8422_2325u64;
        let mut add = |w: u64| {
            for b in w.to_le_bytes() {
                hash = (hash ^ b as u64).wrapping_mul(0x0000_0100_0000_01B3);
            }
        };
        add(rax);
        add(xmm0);
        let mut dirty = Vec::new();
        for (i, (&now, &before)) in scratch.iter().zip(&self.soup).enumerate() {
            add(now);
            if now != before {
                dirty.push(i as u32);
            }
        }
        (hash | 1, dirty) // never 0: 0 means "no expectation"
    }

    /// Nanoseconds per call of a case, from the clean scratch state each time (only the words it dirties are
    /// put back).
    ///
    /// # Safety
    /// As [`Image::result`]; `dirty` is what `result` returned for this case.
    pub unsafe fn time(&self, case: &Case, dirty: &[u32], budget_ns: u64) -> f64 {
        self.clean();
        let args = self.arguments();
        let target = (BASE + case.rva as usize) as u64;
        let mut xmm0 = 0u64;
        let mut round = |calls: u32| -> u64 {
            let t = Instant::now();
            for _ in 0..calls {
                for &i in dirty {
                    // SAFETY: indices from `result`, inside the scratch block.
                    unsafe { (SCRATCH as *mut u64).add(i as usize).write(self.soup[i as usize]) };
                }
                unsafe { (self.call_guest)(target, args.as_ptr(), 4, 0, &mut xmm0) };
            }
            t.elapsed().as_nanos() as u64
        };
        let probe = round(32).max(1);
        let calls = ((budget_ns * 32 / probe) as u32).clamp(32, 50_000);
        // the better of two rounds: the scheduler and frequency steps add time, never remove it
        (0..2).map(|_| round(calls)).min().unwrap() as f64 / calls as f64
    }
}

/// One variant's outcome.
pub struct Report {
    pub variant: String,
    pub cases: usize,
    pub matched: usize,
    /// (RVA, hash found) of the cases whose result differs from the recorded one.
    pub mismatched: Vec<(u32, u64)>,
    /// Sum over the cases of nanoseconds per call.
    pub ns_per_pass: f64,
    /// Nanoseconds per call of the baseline case (the cost of entering and leaving lifted code).
    pub baseline_ns: f64,
}

impl Report {
    /// The pass time without the cost of entering lifted code once per case: what the lifted code itself takes.
    pub fn net_ns(&self) -> f64 {
        (self.ns_per_pass - self.baseline_ns * self.matched as f64).max(0.0)
    }
}

/// Checks and times every case of one image.
pub fn run(path: &Path, budget_ns: u64) -> Result<Report, String> {
    let image = Image::open(path)?;
    let variant = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let mut r = Report { variant, cases: image.cases().len(), matched: 0, mismatched: Vec::new(), ns_per_pass: 0.0, baseline_ns: 0.0 };
    let mut timed = Vec::new();
    for case in image.cases() {
        // SAFETY: the image's own cases, on the thread that opened it.
        let (hash, dirty) = unsafe { image.result(case) };
        if case.expected != 0 && hash != case.expected {
            r.mismatched.push((case.rva, hash));
            continue; // a case with a wrong result is not timed: its time would mean nothing
        }
        timed.push((case, dirty, f64::MAX));
    }
    r.matched = timed.len();
    // three passes over all cases, the best time of each case: a slow stretch (another core, a lower clock)
    // spoils one pass of a case, not its number
    for _ in 0..3 {
        for (case, dirty, best) in &mut timed {
            *best = best.min(unsafe { image.time(case, dirty, budget_ns) });
        }
    }
    for (case, _, best) in &timed {
        r.ns_per_pass += best;
        if case.flags & 1 != 0 {
            r.baseline_ns = *best;
        }
    }
    Ok(r)
}

/// Runs every `libbench_*.dylib` (or `bench_ref_*.dll`) of `dir` and reports each through `line`, with the time of
/// each variant relative to the one named `base`. Returns the number of variants with a mismatch or a load error.
pub fn run_all(dir: &Path, line: &mut dyn FnMut(&str)) -> usize {
    let mut libs: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().is_some_and(|n| {
            let n = n.to_string_lossy();
            (n.starts_with("libbench_") && n.ends_with(".dylib")) || (n.starts_with("bench_ref_") && n.ends_with(".dll"))
        }))
        .collect();
    libs.sort();
    if libs.is_empty() {
        line(&format!("lift bench: no bench images in {}", dir.display()));
        return 0;
    }
    let (mut reports, mut bad) = (Vec::new(), 0);
    for lib in &libs {
        let name = lib.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        if name.ends_with("_ah") && !os::has_afp() {
            line(&format!("lift bench {name}: skipped, this CPU has no FEAT_AFP"));
            continue;
        }
        // said first: a fault inside lifted code ends the process, and this line then names the variant
        line(&format!("lift bench {name}: running"));
        match run(lib, 100_000) {
            Ok(r) => reports.push(r),
            Err(e) => {
                bad += 1;
                line(&format!("lift bench: {e}"));
            }
        }
    }
    let base = reports.iter().find(|r| r.variant.ends_with("_base")).map(|r| (r.ns_per_pass, r.net_ns()));
    for r in &reports {
        let relative = base.map_or(String::new(), |(b, n)| {
            format!(" ({:.0} % of base), without the call baseline {:.0} % of base", 100.0 * r.ns_per_pass / b, 100.0 * r.net_ns() / n.max(1.0))
        });
        line(&format!(
            "lift bench {}: {} of {} cases match, {} differ; {:.0} ns per pass{relative}; call baseline {:.1} ns",
            r.variant,
            r.matched,
            r.cases,
            r.mismatched.len(),
            r.ns_per_pass,
            r.baseline_ns
        ));
        for (rva, hash) in r.mismatched.iter().take(8) {
            line(&format!("lift bench {}: f_{rva:x} gave {hash:016x}", r.variant));
        }
        bad += (!r.mismatched.is_empty()) as usize;
    }
    bad
}
