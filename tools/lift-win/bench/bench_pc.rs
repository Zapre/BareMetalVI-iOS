//! The PC's side of the lift bench (x86-64 Windows): records the expected results and runs the same check
//! and timing the phone runs. Build: `rustc -O --edition 2024 bench_pc.rs -o <dir>\bench_pc.exe`.
//!
//!     bench_pc record <bench_ref_base.dll> <record.txt>   every case, at each placement of the guest memory
//!     bench_pc run <folder of bench_ref_*.dll>            check and time every image, as the app does
//!
//! `record` runs the cases in child processes, one pass per placement of the guest memory: a case that
//! traps, faults or hangs on its synthetic input ends the child and is left out; the next child goes on
//! after it. The record has a line `rva hash hash` per case that finished at every placement; the second
//! hash is the first again only if every placement gave it. `make_bench.py expect` keeps those.
#[path = "lift_bench.rs"]
mod lift_bench;

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// Where the recorder puts the guest memory, pass by pass: where a phone has been seen to map (a little
/// above 4 GiB, 0x70_0000_0000), other heights, and wherever Windows likes (0). The low 32 bits are the
/// block's everywhere (`LOW32` in lift_bench.rs).
const PLACEMENTS: &[usize] = &[
    0,
    0x1_4000_0000,
    0x2_4000_0000,
    0x3_4000_0000,
    0x5_4000_0000,
    0x7_4000_0000,
    0xC_4000_0000,
    0x10_4000_0000,
    0x70_4000_0000,
    0x71_4000_0000,
    0x123_4000_0000,
    0x1E5_4000_0000,
];

/// Child: runs the cases from `start` on, one line before each (`B index`) and one after (`R index rva hash hash`).
fn child(dll: &Path, start: usize, base: usize) {
    lift_bench::place_at(base);
    let image = match lift_bench::Image::open(dll) {
        Ok(i) => i,
        Err(lift_bench::OpenError::NoMemory(_)) => return println!("X"),
        Err(lift_bench::OpenError::Load(e)) => panic!("{e}"),
    };
    let out = std::io::stdout();
    for (i, case) in image.cases().iter().enumerate().skip(start) {
        writeln!(out.lock(), "B {i}").unwrap();
        // SAFETY: the image's own case on the thread that opened it.
        let (first, dirty) = unsafe { image.result(case) };
        // also what the timing does: the case again and again, with only its scratch words put back
        unsafe { image.time(case, &dirty, 20_000) };
        let (again, _) = unsafe { image.result(case) };
        if let (lift_bench::Outcome::Hash(a), lift_bench::Outcome::Hash(b)) = (first, again) {
            writeln!(out.lock(), "R {i} {:x} {a:016x} {b:016x}", case.rva).unwrap();
        }
    }
    writeln!(out.lock(), "E").unwrap();
}

/// One whole pass over the cases at a placement: RVA to hash, for the cases that finished and repeat their
/// result. `None` if the placement is taken in this process.
fn pass(dll: &Path, base: usize) -> Option<BTreeMap<u32, String>> {
    let (mut done, mut start, mut dropped) = (BTreeMap::new(), 0usize, 0);
    loop {
        let mut c = Command::new(std::env::current_exe().unwrap())
            .args(["child", &dll.to_string_lossy(), &start.to_string(), &format!("{base:x}")])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let (tx, rx) = mpsc::channel();
        let pipe = c.stdout.take().unwrap();
        std::thread::spawn(move || {
            for l in BufReader::new(pipe).lines().map_while(Result::ok) {
                if tx.send(l).is_err() {
                    break;
                }
            }
        });
        let (mut running, mut ended, mut taken) = (None, false, false);
        // ten seconds without a line: the case hangs
        while let Ok(l) = rx.recv_timeout(Duration::from_secs(10)) {
            let p: Vec<&str> = l.split_whitespace().collect();
            match p.as_slice() {
                ["B", i] => running = i.parse::<usize>().ok(),
                ["R", _, rva, hash, again] => {
                    if hash == again {
                        done.insert(u32::from_str_radix(rva, 16).unwrap(), hash.to_string());
                    } else {
                        dropped += 1;
                    }
                    running = None;
                }
                ["E"] => ended = true,
                ["X"] => taken = true,
                _ => {}
            }
        }
        let _ = c.kill();
        let _ = c.wait();
        if taken {
            eprintln!("placement {base:#x}: taken in this process, skipped");
            return None;
        }
        match running {
            _ if ended => break,
            Some(i) => {
                dropped += 1;
                start = i + 1;
            }
            None => panic!("the recorder's child ended without running a case"),
        }
    }
    eprintln!("placement {base:#x}: {} cases finished, {dropped} left out (trap, fault, hang or a result that does not repeat)", done.len());
    Some(done)
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    match a.get(1).map(String::as_str) {
        Some("child") => child(Path::new(&a[2]), a[3].parse().unwrap(), usize::from_str_radix(&a[4], 16).unwrap()),
        Some("record") => {
            let dll = Path::new(&a[2]);
            let passes: Vec<_> = PLACEMENTS.iter().filter_map(|&b| pass(dll, b)).collect();
            assert!(passes.len() >= 8, "too few placements were free");
            let (mut out, mut same) = (String::new(), 0);
            for (rva, h) in &passes[0] {
                let others: Vec<_> = passes[1..].iter().map(|p| p.get(rva)).collect();
                if others.iter().all(|o| o.is_some()) {
                    let all = others.iter().all(|o| *o == Some(h));
                    same += all as usize;
                    out.push_str(&format!("{rva:x} {h} {}\n", if all { h } else { "differs" }));
                }
            }
            eprintln!("{same} cases give one result at all {} placements", passes.len());
            std::fs::write(&a[3], out).unwrap();
        }
        Some("run") => {
            let s = lift_bench::bench(Path::new(&a[2]), &mut |l| println!("{l}"));
            println!("RESULT lift bench: {}", s.result);
            std::process::exit(s.failed as i32);
        }
        _ => eprintln!("usage: bench_pc record <dll> <record.txt> | bench_pc run <folder>"),
    }
}
