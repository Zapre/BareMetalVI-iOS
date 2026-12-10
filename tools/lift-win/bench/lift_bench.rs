//! Speed and result check of lifted title code, for the app's Checks stage and for the PC.
//!
//! `tools/lift-win/bench/make_bench.py` builds one small image per lift option set
//! (`libbench_<variant>.dylib`): the same few hundred self-contained functions of the title in every
//! variant, with the runtime inside the image. This file runs them:
//!
//! - every case is called once on a block of scratch memory and its result (rax, xmm0, the scratch
//!   memory) is hashed and compared with the hash the PC recorded from an x86-64 build of the same C:
//!   a wrong result on the phone shows as a mismatch with the function's address;
//! - the cases that match in every variant are then called repeatedly and timed. The sum of the per-call
//!   times is a variant's score: lower is faster. Variants are comparable because they time the same cases.
//!
//! What it measures: straight-line lifted code and direct calls between lifted functions (register
//! spills, ordered memory accesses, flag bookkeeping). What it does not: loops, indirect calls, host
//! calls, cache behaviour of the real title.
//!
//! Use: `let o = lift_bench::bench(frameworks_dir, &mut |line| log(line));` then log `o.result`; `o.failed`
//! is the number of variants with a wrong result or a load error (0 when the bench could not run at all:
//! `o.result` then starts with "not run"). Needs nothing but std.
//!
//! The guest memory of the cases is one block wherever the system puts it, at an address whose low 32 bits
//! are the same on every machine. Results are hashed with pointers into the block made relative to it, and
//! the PC keeps only the cases whose result is the same at a dozen placements of the block. A case can still behave otherwise at this machine's placement (one that
//! uses an argument as a number): it then differs, or faults, the same way in every variant, and is
//! reported apart and left out. A fault or trap inside a case is caught by the image (`bench_call`), not
//! fatal. The stand-in for the title's image is read-only zeros: a case may read the title's constants
//! (all zero here) and cannot leave state behind.
#![allow(dead_code)] // a caller uses `bench` or `run_all`, the PC's recorder the pieces
use std::ffi::{CString, c_char, c_void};
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

#[cfg(unix)]
mod os {
    use super::*;
    unsafe extern "C" {
        fn dlopen(path: *const c_char, mode: i32) -> *mut c_void;
        fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
        fn mmap(addr: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut c_void;
        fn mprotect(addr: *mut c_void, len: usize, prot: i32) -> i32;
        fn munmap(addr: *mut c_void, len: usize) -> i32;
        fn sysctlbyname(name: *const c_char, old: *mut c_void, old_len: *mut usize, new: *mut c_void, new_len: usize) -> i32;
    }
    pub unsafe fn open(path: &CString) -> *mut c_void {
        unsafe { dlopen(path.as_ptr(), 0x2 | 0x4) } // RTLD_NOW | RTLD_LOCAL: each variant keeps its own runtime
    }
    pub unsafe fn symbol(lib: *mut c_void, name: &CString) -> *mut c_void {
        unsafe { dlsym(lib, name.as_ptr()) }
    }
    /// `len` bytes of zeroed memory wherever the system has room, at an address whose low 32 bits are `LOW32`
    /// (taken out of 4 GiB of address space asked for first; the rest is given back). The first `read_only`
    /// bytes cannot be written. Without room for that, anywhere (64 KiB aligned): more cases then depend on
    /// the placement.
    pub unsafe fn block(_want: usize, len: usize, read_only: usize) -> Option<usize> {
        const ANON: i32 = 0x0002 | 0x1000; // MAP_PRIVATE | MAP_ANON
        unsafe {
            let span = (1usize << 32) + len;
            let p = mmap(std::ptr::null_mut(), span, 0, ANON, -1, 0) as usize;
            let base = if p as isize != -1 {
                let mut base = (p & !0xFFFF_FFFF) | LOW32;
                if base < p {
                    base += 1 << 32;
                }
                if base > p {
                    munmap(p as *mut c_void, base - p);
                }
                munmap((base + len) as *mut c_void, p + span - (base + len));
                base
            } else {
                let p = mmap(std::ptr::null_mut(), len + 0x1_0000, 0, ANON, -1, 0) as usize;
                if p as isize == -1 {
                    return None;
                }
                (p + 0xFFFF) & !0xFFFF
            };
            (mprotect(base as *mut c_void, len, 0x1 | 0x2) == 0 && mprotect(base as *mut c_void, read_only, 0x1) == 0).then_some(base)
        }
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
        fn VirtualProtect(addr: *mut c_void, len: usize, protect: u32, old: *mut u32) -> i32;
    }
    pub unsafe fn open(path: &CString) -> *mut c_void {
        unsafe { LoadLibraryA(path.as_ptr()) }
    }
    pub unsafe fn symbol(lib: *mut c_void, name: &CString) -> *mut c_void {
        unsafe { GetProcAddress(lib, name.as_ptr()) }
    }
    /// As on unix; `want` (if not 0) is the address or nothing: the recorder chooses its placements.
    pub unsafe fn block(want: usize, len: usize, read_only: usize) -> Option<usize> {
        unsafe {
            let base = if want != 0 {
                want
            } else {
                // 4 GiB of address space, reserved only: the block is committed inside it
                let p = VirtualAlloc(std::ptr::null_mut(), (1usize << 32) + len, 0x2000, 0x01) as usize;
                if p == 0 {
                    return None;
                }
                let base = (p & !0xFFFF_FFFF) | LOW32;
                if base < p { base + (1 << 32) } else { base }
            };
            let kind = if want != 0 { 0x3000 } else { 0x1000 };
            if VirtualAlloc(base as *mut c_void, len, kind, 0x04) as usize != base {
                return None;
            }
            let mut old = 0u32;
            (VirtualProtect(base as *mut c_void, read_only, 0x02, &mut old) != 0).then_some(base)
        }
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

/// The guest memory block: the image stand-in at its start, then scratch, stack and thread block.
const BLOCK: usize = 0x1300_0000;
/// The low 32 bits of the block's address, on every machine: a case that reads half a pointer, or uses one as
/// a 32-bit number, then sees the same value everywhere. Only the upper half depends on the placement.
const LOW32: usize = 0x4000_0000;
const SCRATCH_AT: usize = 0x1000_0000;
const SCRATCH_WORDS: usize = 8192; // 64 KiB
const STACK_AT: usize = 0x1100_0000;
const STACK_SIZE: usize = 1 << 20;
const STACK_USED: usize = 1 << 16;
const TEB_AT: usize = 0x1200_0000;
/// Mixed into a pointer into the block when it is hashed as an offset.
const POINTER_TAG: u64 = 0x5EA1_0000_0000_0000;

static WANT: AtomicUsize = AtomicUsize::new(0);

/// Asks for the guest memory at `addr` (the PC's recorder, before the first image is opened).
pub fn place_at(addr: usize) {
    WANT.store(addr, Ordering::Relaxed);
}

/// The guest memory, mapped once for every image: its base.
fn memory(image_size: usize) -> Result<usize, String> {
    static MEMORY: OnceLock<Option<usize>> = OnceLock::new();
    // SAFETY: a fresh mapping only this file uses; a refused one is reported, not used.
    let base = *MEMORY.get_or_init(|| unsafe {
        if image_size > SCRATCH_AT {
            return None;
        }
        let base = os::block(WANT.load(Ordering::Relaxed), BLOCK, image_size)?;
        // the fields of a thread block the runtime itself fills for a thread it sets up: stack bounds, self
        let teb = base + TEB_AT;
        ((teb + 0x08) as *mut u64).write((base + STACK_AT + STACK_SIZE) as u64);
        ((teb + 0x10) as *mut u64).write((base + STACK_AT) as u64);
        ((teb + 0x30) as *mut u64).write(teb as u64);
        Some(base)
    });
    base.ok_or_else(|| format!("no room for the bench's guest memory ({} MiB of address space)", BLOCK >> 20))
}

type CallGuest = unsafe extern "C" fn(target: u64, args: *const u64, n: u32, fmask: u32, xmm0: *mut u64) -> u64;
type BenchCall = unsafe extern "C" fn(target: u64, args: *const u64, n: u32, fmask: u32, xmm0: *mut u64, fault: *mut i32) -> u64;

/// Why an image did not open.
pub enum OpenError {
    /// The guest memory could not be mapped: nothing can run.
    NoMemory(String),
    /// This image could not be loaded.
    Load(String),
}

/// What one call of a case left.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The hash of its result.
    Hash(u64),
    /// It faulted or trapped: the signal's number.
    Fault(i32),
}

/// A loaded bench image.
pub struct Image {
    call_guest: CallGuest,
    bench_call: BenchCall,
    cases: &'static [Case],
    base: usize,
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
    pub fn open(path: &Path) -> Result<Image, OpenError> {
        let load = |e: String| OpenError::Load(e);
        let c = CString::new(path.to_string_lossy().as_bytes()).map_err(|e| load(e.to_string()))?;
        // SAFETY: plain library loading; the symbols have the types the generated sources give them.
        unsafe {
            let lib = os::open(&c);
            if lib.is_null() {
                return Err(load(format!("cannot load {}", path.display())));
            }
            let sym = |name: &str| -> Result<*mut c_void, OpenError> {
                let p = os::symbol(lib, &CString::new(name).unwrap());
                if p.is_null() { Err(load(format!("{}: no symbol {name}", path.display()))) } else { Ok(p) }
            };
            let rt_init: unsafe extern "C" fn(*mut u8, u64) = std::mem::transmute(sym("rt_init")?);
            let rt_thread_init: unsafe extern "C" fn(*mut u8, *mut u8, *mut u8) = std::mem::transmute(sym("rt_thread_init")?);
            let call_guest: CallGuest = std::mem::transmute(sym("rt_call_guest")?);
            let bench_call: BenchCall = std::mem::transmute(sym("bench_call")?);
            let n = *(sym("bench_n")? as *const u32) as usize;
            let cases = std::slice::from_raw_parts(sym("bench_cases")? as *const Case, n);
            // the size of the title's image: the same in every variant, so the first one maps the stand-in
            let image_size = *(sym("bench_image_size")? as *const u64);
            let base = memory(image_size as usize).map_err(OpenError::NoMemory)?;
            rt_init(base as *mut u8, image_size);
            rt_thread_init((base + TEB_AT) as *mut u8, (base + STACK_AT) as *mut u8, (base + STACK_AT + STACK_SIZE) as *mut u8);
            // "pointer soup": every word points into the middle half of the scratch block, 16-aligned, so chains
            // of loads stay inside it whatever a case reads
            let mut state = 0x5EED_0001u64;
            let middle = (SCRATCH_WORDS * 8 / 2) as u64;
            let scratch = (base + SCRATCH_AT) as u64;
            let soup = (0..SCRATCH_WORDS).map(|_| scratch + middle / 2 + (splitmix(&mut state) % middle & !15)).collect();
            Ok(Image { call_guest, bench_call, cases, base, soup })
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
            let scratch = std::slice::from_raw_parts_mut((self.base + SCRATCH_AT) as *mut u64, SCRATCH_WORDS);
            scratch.copy_from_slice(&self.soup);
            std::ptr::write_bytes((self.base + STACK_AT + STACK_SIZE - STACK_USED) as *mut u8, 0, STACK_USED);
            scratch
        }
    }

    fn arguments(&self) -> [u64; 4] {
        let s = (self.base + SCRATCH_AT) as u64;
        [s + 0x5000, s + 0x7000, s + 0x9000, s + 0xB000]
    }

    /// A word as it is hashed: a pointer into the guest memory as its offset, anything else as it is.
    fn relative(&self, w: u64) -> u64 {
        let off = w.wrapping_sub(self.base as u64);
        if off < BLOCK as u64 { off ^ POINTER_TAG } else { w }
    }

    /// Calls a case once from the clean state and hashes what it left: rax, the low half of xmm0 and the
    /// scratch memory. Also returns the scratch words it changed.
    ///
    /// # Safety
    /// `case` is one of this image's cases, and the thread is the one that opened the image.
    pub unsafe fn result(&self, case: &Case) -> (Outcome, Vec<u32>) {
        let scratch = self.clean();
        let args = self.arguments();
        let (mut xmm0, mut fault) = (0u64, 0i32);
        let target = (self.base + case.rva as usize) as u64;
        let rax = unsafe { (self.bench_call)(target, args.as_ptr(), 4, 0, &mut xmm0, &mut fault) };
        if fault != 0 {
            return (Outcome::Fault(fault), Vec::new());
        }
        let mut hash = 0xCBF2_9CE4_8422_2325u64;
        let mut add = |w: u64| {
            for b in w.to_le_bytes() {
                hash = (hash ^ b as u64).wrapping_mul(0x0000_0100_0000_01B3);
            }
        };
        add(self.relative(rax));
        add(self.relative(xmm0)); // a 16-byte copy leaves a pointer here as often as a number
        let dirty: Vec<u32> = (0..SCRATCH_WORDS as u32).filter(|&i| scratch[i as usize] != self.soup[i as usize]).collect();
        // The scratch block in 4-byte steps, and only what the case changed: every word starts as a pointer,
        // so a 32-bit store leaves the other half of one beside it, and that half is the placement's. A
        // pointer the case stored (at any multiple of 4) is hashed as its offset, anything else as it is.
        const UNCHANGED: u64 = 0x0BAD_C0DE_0BAD_C0DE;
        let half = |words: &[u64], k: usize| (words[k / 2] >> (32 * (k % 2))) as u32;
        let changed = |k: usize| half(scratch, k) != half(&self.soup, k);
        let (mut k, halves) = (0, SCRATCH_WORDS * 2);
        while k < halves {
            let pair = if k + 1 < halves { half(scratch, k) as u64 | (half(scratch, k + 1) as u64) << 32 } else { 0 };
            if k + 1 < halves && (changed(k) || changed(k + 1)) && pair.wrapping_sub(self.base as u64) < BLOCK as u64 {
                add(self.relative(pair));
                k += 2;
            } else {
                add(if changed(k) { half(scratch, k) as u64 } else { UNCHANGED });
                k += 1;
            }
        }
        (Outcome::Hash(hash | 1), dirty) // never 0: 0 means "no expectation"
    }

    /// Nanoseconds per call of a case, from the clean scratch state each time (only the words it dirties are
    /// put back).
    ///
    /// # Safety
    /// As [`Image::result`]; `dirty` is what `result` returned for this case, which did not fault.
    pub unsafe fn time(&self, case: &Case, dirty: &[u32], budget_ns: u64) -> f64 {
        self.clean();
        let args = self.arguments();
        let target = (self.base + case.rva as usize) as u64;
        let scratch = (self.base + SCRATCH_AT) as *mut u64;
        let mut xmm0 = 0u64;
        let mut round = |calls: u32| -> u64 {
            let t = Instant::now();
            for _ in 0..calls {
                for &i in dirty {
                    // SAFETY: indices from `result`, inside the scratch block.
                    unsafe { scratch.add(i as usize).write(self.soup[i as usize]) };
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

/// What the bench found.
pub struct Summary {
    /// Variants with a wrong result, a fault of their own, or a load error. 0 if the bench did not run.
    pub failed: usize,
    /// One line for the log: `N variants, ...` or `not run: ...`.
    pub result: String,
}

struct Variant {
    name: String,
    image: Image,
    /// Per case: what it left and the scratch words it changed.
    outcomes: Vec<(Outcome, Vec<u32>)>,
}

fn variant_name(lib: &Path) -> String {
    lib.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Runs every `libbench_*.dylib` (or `bench_ref_*.dll`) of `dir`: results first, then times. Each step is
/// reported through `line`.
pub fn bench(dir: &Path, line: &mut dyn FnMut(&str)) -> Summary {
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
        return Summary { failed: 0, result: format!("not run: no bench images in {}", dir.display()) };
    }
    let (mut variants, mut failed): (Vec<Variant>, usize) = (Vec::new(), 0);
    for lib in &libs {
        let name = variant_name(lib);
        if name.ends_with("_ah") && !os::has_afp() {
            line(&format!("lift bench {name}: skipped, this CPU has no FEAT_AFP"));
            continue;
        }
        // said first: a fault outside a case (loading, the runtime's set-up) would end the process
        line(&format!("lift bench {name}: running"));
        let image = match Image::open(lib) {
            Ok(i) => i,
            Err(OpenError::NoMemory(e)) => return Summary { failed: 0, result: format!("not run: {e}") },
            Err(OpenError::Load(e)) => {
                failed += 1;
                line(&format!("lift bench {name}: {e}"));
                continue;
            }
        };
        if let Some(first) = variants.first()
            && !first.image.cases().iter().map(|c| c.rva).eq(image.cases().iter().map(|c| c.rva))
        {
            failed += 1;
            line(&format!("lift bench {name}: its cases are not those of {} (built from another selection)", first.name));
            continue;
        }
        // SAFETY: the image's own cases, on the thread that opened it.
        let outcomes = image.cases().iter().map(|c| unsafe { image.result(c) }).collect();
        variants.push(Variant { name, image, outcomes });
    }
    let Some(first) = variants.first() else {
        return Summary { failed, result: format!("{failed} variants with a load error, none ran") };
    };
    let cases = first.image.cases();
    let wrong = |v: &Variant, i: usize| {
        let expected = v.image.cases()[i].expected;
        expected != 0 && v.outcomes[i].0 != Outcome::Hash(expected)
    };
    // A case that is wrong the same way in every variant depends on where the memory is, not on a lift option
    // (with one variant there is nothing to compare with: it counts as wrong).
    let placed: Vec<usize> = (0..cases.len())
        .filter(|&i| variants.len() > 1 && variants.iter().all(|v| wrong(v, i) && v.outcomes[i].0 == first.outcomes[i].0))
        .collect();
    if !placed.is_empty() {
        let names: Vec<String> = placed.iter().take(12).map(|&i| format!("f_{:x}", cases[i].rva)).collect();
        line(&format!(
            "lift bench: {} of {} cases give another result at this placement of the memory, the same in every variant; left out: {}{}",
            placed.len(),
            cases.len(),
            names.join(" "),
            if placed.len() > names.len() { " ..." } else { "" }
        ));
    }
    // Timed: the cases right in every variant, so that the sums compare.
    let timed: Vec<usize> = (0..cases.len()).filter(|&i| variants.iter().all(|v| !wrong(v, i) && matches!(v.outcomes[i].0, Outcome::Hash(_)))).collect();
    line(&format!("lift bench: timing {} cases in {} variants", timed.len(), variants.len()));
    let mut scores = Vec::new();
    for v in &variants {
        let mut best = vec![f64::MAX; timed.len()];
        // three passes over all cases, the best time of each case: a slow stretch (another core, a lower clock)
        // spoils one pass of a case, not its number
        for _ in 0..3 {
            for (b, &i) in best.iter_mut().zip(&timed) {
                // SAFETY: the image's own case, which ran without a fault, on the thread that opened it.
                *b = b.min(unsafe { v.image.time(&cases[i], &v.outcomes[i].1, 100_000) });
            }
        }
        let pass: f64 = best.iter().sum();
        let baseline = timed.iter().position(|&i| cases[i].flags & 1 != 0).map_or(0.0, |k| best[k]);
        scores.push((pass, baseline, (pass - baseline * timed.len() as f64).max(0.0)));
    }
    let base = variants.iter().position(|v| v.name.ends_with("_base")).map(|k| scores[k]);
    for (v, &(pass, baseline, net)) in variants.iter().zip(&scores) {
        let own: Vec<usize> = (0..cases.len()).filter(|&i| wrong(v, i) && !placed.contains(&i)).collect();
        let faults = own.iter().filter(|&&i| matches!(v.outcomes[i].0, Outcome::Fault(_))).count();
        let relative = base.map_or(String::new(), |(b, _, n)| {
            format!(" ({:.0} % of base; {:.0} % without the call baseline)", 100.0 * pass / b.max(1.0), 100.0 * net / n.max(1.0))
        });
        line(&format!(
            "lift bench {}: {} of {} cases match, {} differ, {} fault; {:.0} ns per pass{relative}; call baseline {:.1} ns",
            v.name,
            cases.len() - own.len() - placed.len(),
            cases.len(),
            own.len() - faults,
            faults,
            pass,
            baseline
        ));
        for &i in own.iter().take(8) {
            match v.outcomes[i].0 {
                Outcome::Hash(h) => line(&format!("lift bench {}: f_{:x} gave {h:016x}, the PC {:016x}", v.name, cases[i].rva, v.image.cases()[i].expected)),
                Outcome::Fault(s) => line(&format!("lift bench {}: f_{:x} ended with signal {s}", v.name, cases[i].rva)),
            }
        }
        failed += (!own.is_empty()) as usize;
    }
    Summary {
        failed,
        result: format!(
            "{} variants, {} of {} cases timed, {} left out for the placement of the memory, {failed} variants with a wrong result or a load error",
            variants.len(),
            timed.len(),
            cases.len(),
            placed.len()
        ),
    }
}

/// [`bench`], for a caller that only wants the count of failed variants (0 also when it did not run: the last
/// line it logs then starts with "lift bench: not run").
pub fn run_all(dir: &Path, line: &mut dyn FnMut(&str)) -> usize {
    let s = bench(dir, line);
    line(&format!("lift bench: {}", s.result));
    s.failed
}
