//! A check of a lift made with BAREMETAL_LIFT_WRITE_SPILL=1 over every function of it, without running any.
//!
//! The option leaves a guest register out of a function's spills when the function's code never assigns it
//! (crates/baremetal-recomp/src/write_spill.rs reads the C the lifter wrote, macros unexpanded). This tool
//! asks the same question another way: it has clang expand every macro (`clang -E`), finds the assignments in
//! what comes out with its own reader, and checks each spill of each function against them:
//!
//! - a register counts as written when it is assigned (`=`, `+=`, `++`, a member or element of it) or its
//!   address is taken; loading it from its own `Cpu` slot (the prologue and the reloads) does not count;
//! - a spill before a `return`, a jump to another function or a runtime call must store every written register
//!   (the one inside `RT_DE`, the divide error, is the plain `SPILL()` with or without the option: it never
//!   stored the upper halves of the ymm registers, so only the others are asked of it);
//! - a spill at a call that is followed by the ABI reload (BAREMETAL_LIFT_ABI_SPILL: no reload of `rbx`) must
//!   store the written ones among `rax rcx rdx rsp rbp r8-r11 xmm0-5` (and their upper halves).
//!
//!     rustc -O --edition 2024 tools/lift-win/check/spill_check.rs -o <outside the repo>/spill_check.exe
//!     spill_check [--jobs N] <lift>/<image> [<lift>/<image>...] -- <clang> <the lift's compile flags>
//!
//! Prints one line per spill that leaves out a written register and a summary; exits 1 if there is any.
//! `spill_check --self-test` runs the reader over hand-written functions.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// Bits 0..16 `r0..r15`, 16..32 `x0..x15`, 32..48 `xh0..xh15`.
type Set = u64;
const CALL: Set = 0b0000_1111_0011_0111 | (0x3f << 16) | (0x3f << 32);
const RBX: Set = 1 << 3;

#[derive(Default, Clone, Copy)]
struct Totals {
    functions: usize,
    narrowed: usize,
    spills: usize,
    abi_sites: usize,
    stored: usize,
    full: usize,
    address_taken: usize,
    spare: usize,
}

struct Miss {
    function: String,
    missing: Set,
    abi: bool,
}

fn ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

fn ws(b: &[u8], mut k: usize) -> usize {
    while k < b.len() && (b[k] == b' ' || b[k] == b'\t' || b[k] == b'\n' || b[k] == b'\r') {
        k += 1;
    }
    k
}

fn eat(b: &[u8], k: usize, s: &[u8]) -> Option<usize> {
    b[k..].starts_with(s).then_some(k + s.len())
}

/// A register local at `k`: its bit and the index after its name.
fn register(b: &[u8], k: usize) -> Option<(u32, usize)> {
    let (base, mut e) = if b[k..].starts_with(b"xh") {
        (32, k + 2)
    } else if b[k] == b'x' {
        (16, k + 1)
    } else if b[k] == b'r' {
        (0, k + 1)
    } else {
        return None;
    };
    let digits = e;
    let mut n = 0u32;
    while e < b.len() && b[e].is_ascii_digit() {
        n = n * 10 + (b[e] - b'0') as u32;
        e += 1;
    }
    if e == digits || e - digits > 2 || (e - digits == 2 && b[digits] == b'0') || n > 15 || (e < b.len() && ident(b[e])) {
        return None;
    }
    Some((base + n, e))
}

/// `c->r[3]`, `c->x[3]` or `c->xh[3]` at `k`: its bit and the index after it.
fn slot(b: &[u8], k: usize) -> Option<(u32, usize)> {
    let k = eat(b, k, b"c->")?;
    let (base, k) = if let Some(k) = eat(b, k, b"xh[") {
        (32, k)
    } else if let Some(k) = eat(b, k, b"x[") {
        (16, k)
    } else {
        (0, eat(b, k, b"r[")?)
    };
    let mut e = k;
    let mut n = 0u32;
    while e < b.len() && b[e].is_ascii_digit() {
        n = n * 10 + (b[e] - b'0') as u32;
        e += 1;
    }
    if e == k || n > 15 {
        return None;
    }
    Some((base + n, eat(b, e, b"]")?))
}

/// `c->r[3] = r3` at `k` (a store into the register's own slot).
fn own_store(b: &[u8], k: usize) -> Option<(u32, usize)> {
    let (bit, k) = slot(b, k)?;
    let k = eat(b, ws(b, k), b"=")?;
    let (reg, k) = register(b, ws(b, k))?;
    (reg == bit).then_some((bit, k))
}

/// `r3 = c->r[3]` at `k` (a load from the register's own slot), ended by `,` or `;`.
fn own_load(b: &[u8], k: usize) -> Option<(u32, usize)> {
    let (reg, k) = register(b, k)?;
    let k = eat(b, ws(b, k), b"=")?;
    let (bit, k) = slot(b, ws(b, k))?;
    let e = ws(b, k);
    (reg == bit && e < b.len() && (b[e] == b',' || b[e] == b';')).then_some((bit, k))
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Empty,
    Spill,
    Reload,
}

/// `do { c->r[0]=r0; ... } while (0)` at `k` (the stores of a spill, the loads of a reload, or nothing), nested
/// ones included: its kind, the registers and the index after it.
fn group(b: &[u8], k: usize) -> Option<(Kind, Set, usize)> {
    let mut k = eat(b, ws(b, eat(b, k, b"do")?), b"{")?;
    let (mut kind, mut set) = (Kind::Empty, 0);
    let mut merge = |new: Kind, bits: Set| {
        if new != Kind::Empty {
            if kind != Kind::Empty && kind != new {
                return false;
            }
            kind = new;
        }
        set |= bits;
        true
    };
    loop {
        k = ws(b, k);
        if let Some(e) = eat(b, k, b"}") {
            k = e;
            break;
        }
        let (new, bits, e) = if b[k..].starts_with(b"do") {
            group(b, k)?
        } else if let Some((bit, e)) = own_store(b, k) {
            (Kind::Spill, 1 << bit, e)
        } else if let Some((bit, e)) = own_load(b, k) {
            (Kind::Reload, 1 << bit, e)
        } else {
            return None;
        };
        if !merge(new, bits) {
            return None;
        }
        k = eat(b, ws(b, e), b";")?;
    }
    let k = eat(b, ws(b, k), b"while")?;
    let k = eat(b, ws(b, k), b"(")?;
    let k = eat(b, ws(b, k), b"0")?;
    let k = eat(b, ws(b, k), b")")?;
    Some((kind, set, k))
}

/// Whether the register that ends at `k` is assigned there: past members and indices, an assignment operator.
fn assigned(b: &[u8], mut k: usize) -> bool {
    loop {
        k = ws(b, k);
        if k < b.len() && b[k] == b'.' {
            k += 1;
            while k < b.len() && ident(b[k]) {
                k += 1;
            }
        } else if k < b.len() && b[k] == b'[' {
            let mut depth = 0;
            while k < b.len() {
                match b[k] {
                    b'[' => depth += 1,
                    b']' => depth -= 1,
                    _ => {}
                }
                k += 1;
                if depth == 0 {
                    break;
                }
            }
        } else {
            break;
        }
    }
    let r = &b[k..b.len().min(k + 3)];
    if r.starts_with(b"==") {
        return false;
    }
    r.starts_with(b"=")
        || r.starts_with(b"++")
        || r.starts_with(b"--")
        || r.starts_with(b"<<=")
        || r.starts_with(b">>=")
        || (r.len() >= 2 && r[1] == b'=' && b"+-*/%&|^".contains(&r[0]))
}

/// What comes before the register at `start`: `++`/`--` (a write), or a unary `&` (its address).
fn before(b: &[u8], start: usize) -> (bool, bool) {
    let mut k = start;
    while k > 0 && (b[k - 1] == b' ' || b[k - 1] == b'\t' || b[k - 1] == b'\n') {
        k -= 1;
    }
    if k >= 2 && (&b[k - 2..k] == b"++" || &b[k - 2..k] == b"--") {
        return (true, false);
    }
    if k >= 1 && b[k - 1] == b'&' && !(k >= 2 && b[k - 2] == b'&') {
        // Unary when what precedes the `&` cannot end an operand.
        let mut j = k - 1;
        while j > 0 && (b[j - 1] == b' ' || b[j - 1] == b'\t' || b[j - 1] == b'\n') {
            j -= 1;
        }
        let unary = j == 0 || !(ident(b[j - 1]) || b[j - 1] == b')' || b[j - 1] == b']');
        return (false, unary);
    }
    (false, false)
}

/// After a spill that ends at `k`: `; f_<hex>(c);` or `; rt_dispatch(...);`, then the reload. Gives the reload's
/// registers when the spill is at such a call.
fn call_reload(b: &[u8], k: usize) -> Option<Set> {
    let k = ws(b, eat(b, ws(b, k), b";")?);
    let open = if b[k..].starts_with(b"f_") || b[k..].starts_with(b"fb_") {
        let mut e = k;
        while e < b.len() && ident(b[e]) {
            e += 1;
        }
        e
    } else {
        eat(b, k, b"rt_dispatch")?
    };
    let mut e = eat(b, ws(b, open), b"(")?;
    let mut depth = 1;
    while e < b.len() && depth > 0 {
        match b[e] {
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ => {}
        }
        e += 1;
    }
    let e = eat(b, ws(b, e), b";")?;
    match group(b, ws(b, e))? {
        (Kind::Reload, set, _) => Some(set),
        _ => None,
    }
}

/// Checks one function (its text from the signature to the next function).
fn check_function(text: &str, totals: &mut Totals, misses: &mut Vec<Miss>) {
    let b = text.as_bytes();
    let head = &text[..text.find('{').unwrap_or(0)];
    let name = head.split("(Cpu").next().unwrap_or("").rsplit(' ').next().unwrap_or("").to_string();
    totals.functions += 1;
    totals.narrowed += usize::from(head.contains("noinline"));
    let mut written: Set = 0;
    let mut spills: Vec<(Set, Option<Set>, bool)> = vec![];
    let mut k = 0;
    while k < b.len() {
        let c = b[k];
        if c == b'"' || c == b'\'' {
            k += 1;
            while k < b.len() && b[k] != c {
                k += if b[k] == b'\\' { 2 } else { 1 };
            }
            k += 1;
            continue;
        }
        if !(c.is_ascii_alphabetic() || c == b'_') || (k > 0 && ident(b[k - 1])) {
            k += 1;
            continue;
        }
        let member = k > 0 && (b[k - 1] == b'.' || (k > 1 && &b[k - 2..k] == b"->"));
        if !member && b[k..].starts_with(b"do") && !(k + 2 < b.len() && ident(b[k + 2])) {
            if let Some((kind, set, e)) = group(b, k) {
                if kind != Kind::Reload {
                    let de = eat(b, ws(b, e), b";").is_some_and(|e| b[ws(b, e)..].starts_with(b"rt_de("));
                    spills.push((set, call_reload(b, e), de));
                }
                k = e;
                continue;
            }
        }
        if !member {
            if let Some((_, e)) = own_load(b, k) {
                k = e;
                continue;
            }
            if let Some((bit, e)) = register(b, k) {
                let (stepped, address) = before(b, k);
                totals.address_taken += usize::from(address);
                if stepped || address || assigned(b, e) {
                    written |= 1 << bit;
                }
                k = e;
                continue;
            }
        }
        while k < b.len() && ident(b[k]) {
            k += 1;
        }
    }
    for (stored, reload, de) in spills {
        let abi = reload.is_some_and(|r| r & RBX == 0);
        let need = if abi { written & CALL } else if de { written & 0xffff_ffff } else { written };
        totals.spills += 1;
        totals.abi_sites += usize::from(abi);
        totals.stored += stored.count_ones() as usize;
        totals.full += if abi { 15 } else { 32 } + if written >> 32 != 0 || stored >> 32 != 0 { if abi { 6 } else { 16 } } else { 0 };
        totals.spare += (stored & !need).count_ones() as usize;
        if need & !stored != 0 {
            misses.push(Miss { function: name.clone(), missing: need & !stored, abi });
        }
    }
}

fn starts_function(line: &str) -> bool {
    let line = line.strip_prefix("__attribute__((noinline)) ").unwrap_or(line);
    (line.starts_with("void ") || line.starts_with("static void ")) && line.contains("(Cpu *c") && line.contains(") {")
}

/// Checks every function of one preprocessed unit.
fn check_unit(src: &str, totals: &mut Totals, misses: &mut Vec<Miss>) {
    let mut chunk = String::new();
    let mut inside = false;
    for line in src.split_inclusive('\n') {
        if starts_function(line) {
            if inside {
                check_function(&chunk, totals, misses);
            }
            chunk.clear();
            inside = true;
        }
        if inside {
            chunk.push_str(line);
        }
    }
    if inside {
        check_function(&chunk, totals, misses);
    }
}

fn names(set: Set) -> String {
    (0..48)
        .filter(|b| set >> b & 1 != 0)
        .map(|b| match b {
            0..16 => format!("r{b}"),
            16..32 => format!("x{}", b - 16),
            _ => format!("xh{}", b - 32),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn self_test() {
    const PROLOGUE: &str = "u64 r0=c->r[0],r1=c->r[1],r3=c->r[3]; X128 x0=c->x[0],x7=c->x[7];";
    let run = |body: &str| {
        let (mut t, mut m) = (Totals::default(), vec![]);
        check_unit(&format!("static int other(void) {{ return 0; }}\n__attribute__((noinline)) void f_10(Cpu *c) {{ {PROLOGUE}\n{body}\n}}\n"), &mut t, &mut m);
        (t, m.iter().map(|m| (names(m.missing), m.abi)).collect::<Vec<_>>())
    };
    // Every written register stored at the return.
    let (t, m) = run("r0 = r1 + 1; x7.q[0] = 5; { do { c->r[0]=r0; c->x[7]=x7; } while (0); return; }");
    assert!(m.is_empty() && t.spills == 1 && t.functions == 1 && t.narrowed == 1, "{m:?}");
    // One left out: by `=`, by `+=`, by `++`, by a member, by its address.
    for write in ["r3 = 1;", "r3 += 2;", "r3++;", "++r3;", "r3 <<= 1;", "memcpy(&r3, p, 8);", "f(1, &r3);"] {
        let (_, m) = run(&format!("{write} {{ do {{ c->r[0]=r0; }} while (0); return; }}"));
        assert_eq!(m, [("r3".to_string(), false)], "{write}");
    }
    let (_, m) = run("x0.f[r1 & 3] = 1.0f; { do { } while (0); return; }");
    assert_eq!(m, [("x0".to_string(), false)]);
    // Reads, comparisons, a bitwise and, a load from the own slot and a string are not writes.
    let (_, m) = run("if (r3 == 1 && (r1 & r3) != 0) rt_trap(\"r3 = 1\"); do { r3=c->r[3]; } while (0); { do { } while (0); return; }");
    assert!(m.is_empty(), "{m:?}");
    // A call with the ABI reload: rbx may stay out, rax may not.
    let abi = "{ do { c->r[1]=r1; } while (0); f_20(c); do { r0=c->r[0]; r1=c->r[1]; } while (0); }";
    let (t, m) = run(&format!("r3 = 5; r1 = 2; {abi} {{ do {{ c->r[1]=r1; c->r[3]=r3; }} while (0); return; }}"));
    assert!(m.is_empty() && t.abi_sites == 1 && t.spills == 2, "{m:?}");
    let (_, m) = run(&format!("r3 = 5; r0 = 2; r1 = 1; {abi} {{ do {{ c->r[0]=r0; c->r[1]=r1; c->r[3]=r3; }} while (0); return; }}"));
    assert_eq!(m, [("r0".to_string(), true)]);
    // A call with the full reload: rbx must be stored.
    let full = "{ do { c->r[1]=r1; } while (0); rt_dispatch(c, (u64)(IMG + (r1))); do { r0=c->r[0]; r1=c->r[1]; r3=c->r[3]; } while (0); }";
    let (_, m) = run(&format!("r3 = 5; r1 = 2; {full}"));
    assert_eq!(m, [("r3".to_string(), false)]);
    // The divide error's spill has no upper halves.
    let (_, m) = run("xh0 = x7; r3 = 1; do { do { c->r[3]=r3; } while (0); rt_de(c, 5, (0)); } while (0); { do { c->r[3]=r3; c->xh[0]=xh0; } while (0); return; }");
    assert!(m.is_empty(), "{m:?}");
    // The whole macro, nested as SPILLY is.
    let (_, m) = run("r3 = 5; x0 = x7; { do { do { c->r[0]=r0; c->r[3]=r3; c->x[0]=x0; } while (0); c->xh[0]=xh0; } while (0); return; }");
    assert!(m.is_empty(), "{m:?}");
    println!("self-test passed");
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--self-test") {
        return self_test();
    }
    let split = args.iter().position(|a| a == "--").unwrap_or_else(|| {
        eprintln!("usage: spill_check [--jobs N] <lift>/<image>... -- <clang> <compile flags>");
        std::process::exit(2);
    });
    let (mut dirs, clang) = (args[..split].to_vec(), &args[split + 1..]);
    let mut jobs = 4;
    if let Some(k) = dirs.iter().position(|a| a == "--jobs") {
        jobs = dirs[k + 1].parse().expect("--jobs N");
        dirs.drain(k..k + 2);
    }
    let mut units: Vec<PathBuf> = vec![];
    for d in &dirs {
        let mut found: Vec<PathBuf> = std::fs::read_dir(d)
            .unwrap_or_else(|e| panic!("{d}: {e}"))
            .filter_map(|e| Some(e.ok()?.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "c") && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("tu_")))
            .collect();
        found.sort();
        units.extend(found);
    }
    let next = AtomicUsize::new(0);
    let all = Mutex::new((Totals::default(), Vec::<(PathBuf, Miss)>::new()));
    let failed = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..jobs {
            s.spawn(|| {
                loop {
                    let k = next.fetch_add(1, Relaxed);
                    let Some(unit) = units.get(k) else { break };
                    let dir = unit.parent().unwrap_or(Path::new("."));
                    let mut child = Command::new(&clang[0])
                        .args(&clang[1..])
                        .args(["-E", "-P", "-w", "-I"])
                        .arg(dir)
                        .arg(unit)
                        .stdout(Stdio::piped())
                        .stderr(Stdio::inherit())
                        .spawn()
                        .unwrap_or_else(|e| panic!("{}: {e}", clang[0]));
                    let mut src = String::new();
                    child.stdout.take().unwrap().read_to_string(&mut src).expect("clang -E output");
                    if !child.wait().is_ok_and(|s| s.success()) {
                        eprintln!("{}: clang -E failed", unit.display());
                        failed.fetch_add(1, Relaxed);
                        continue;
                    }
                    let (mut t, mut m) = (Totals::default(), vec![]);
                    check_unit(&src, &mut t, &mut m);
                    let mut all = all.lock().unwrap();
                    let a = &mut all.0;
                    a.functions += t.functions;
                    a.narrowed += t.narrowed;
                    a.spills += t.spills;
                    a.abi_sites += t.abi_sites;
                    a.stored += t.stored;
                    a.full += t.full;
                    a.address_taken += t.address_taken;
                    a.spare += t.spare;
                    all.1.extend(m.into_iter().map(|m| (unit.clone(), m)));
                }
            });
        }
    });
    let (t, mut misses) = all.into_inner().unwrap();
    misses.sort_by(|a, b| (&a.0, &a.1.function).cmp(&(&b.0, &b.1.function)));
    for (unit, m) in &misses {
        println!(
            "MISS {} {}: a spill {} leaves out {}",
            unit.display(),
            m.function,
            if m.abi { "at a call" } else { "before a return, a jump or a runtime call" },
            names(m.missing)
        );
    }
    println!(
        "{} units, {} functions ({} with narrowed spills), {} spills ({} at calls with the ABI reload), {} register stores where the \
         macros have {} ({} of them of registers this reader finds no write of), {} registers with their address taken",
        units.len(),
        t.functions,
        t.narrowed,
        t.spills,
        t.abi_sites,
        t.stored,
        t.full,
        t.spare,
        t.address_taken
    );
    let bad = failed.load(Relaxed);
    println!("RESULT spill check: {} spills leave out a written register, {} units failed to preprocess", misses.len(), bad);
    if !misses.is_empty() || bad != 0 {
        std::process::exit(1);
    }
}
