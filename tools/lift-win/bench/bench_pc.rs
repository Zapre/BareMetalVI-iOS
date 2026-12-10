//! The PC's side of the lift bench (x86-64 Windows): records the expected results and runs the same check
//! and timing the phone runs. Build: `rustc -O --edition 2024 bench_pc.rs -o <dir>\bench_pc.exe`.
//!
//!     bench_pc record <bench_ref_base.dll> <record.txt>   every case, twice
//!     bench_pc run <folder of bench_ref_*.dll>            check and time every image, as the app does
//!
//! `record` runs the cases in child processes: a case that traps, faults or hangs on its synthetic input ends
//! the child and is left out; the next child goes on after it. The record has a line `rva hash hash` per
//! case that finished both times; `make_bench.py expect` keeps those whose two hashes agree.
#[path = "lift_bench.rs"]
mod lift_bench;

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// Child: runs the cases from `start` on, one line before each (`B index`) and one after (`R index rva hash hash`).
fn child(dll: &Path, start: usize) {
    let image = lift_bench::Image::open(dll).unwrap_or_else(|e| panic!("{e}"));
    let out = std::io::stdout();
    for (i, case) in image.cases().iter().enumerate().skip(start) {
        writeln!(out.lock(), "B {i}").unwrap();
        // SAFETY: the image's own case on the thread that opened it.
        let (hash, dirty) = unsafe { image.result(case) };
        // also what the timing does: the case again and again, with only its scratch words put back
        unsafe { image.time(case, &dirty, 20_000) };
        let (again, _) = unsafe { image.result(case) };
        writeln!(out.lock(), "R {i} {:x} {hash:016x} {again:016x}", case.rva).unwrap();
    }
    writeln!(out.lock(), "E").unwrap();
}

/// One whole pass over the cases: RVA to hash, for the cases that finished and repeat their result.
fn pass(dll: &Path) -> BTreeMap<u32, String> {
    let (mut done, mut start, mut dropped) = (BTreeMap::new(), 0usize, 0);
    loop {
        let mut c = Command::new(std::env::current_exe().unwrap())
            .args(["child", &dll.to_string_lossy(), &start.to_string()])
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
        let (mut running, mut ended) = (None, false);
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
                _ => {}
            }
        }
        let _ = c.kill();
        let _ = c.wait();
        match running {
            _ if ended => break,
            Some(i) => {
                dropped += 1;
                start = i + 1;
            }
            None => panic!("the recorder's child ended without running a case"),
        }
    }
    eprintln!("{} cases finished, {dropped} left out (trap, fault, hang or a result that does not repeat)", done.len());
    done
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    match a.get(1).map(String::as_str) {
        Some("child") => child(Path::new(&a[2]), a[3].parse().unwrap()),
        Some("record") => {
            let dll = Path::new(&a[2]);
            let (first, second) = (pass(dll), pass(dll));
            let mut out = String::new();
            for (rva, h) in &first {
                if let Some(h2) = second.get(rva) {
                    out.push_str(&format!("{rva:x} {h} {h2}\n"));
                }
            }
            std::fs::write(&a[3], out).unwrap();
        }
        Some("run") => {
            let bad = lift_bench::run_all(Path::new(&a[2]), &mut |l| println!("{l}"));
            std::process::exit(bad as i32);
        }
        _ => eprintln!("usage: bench_pc record <dll> <record.txt> | bench_pc run <folder>"),
    }
}
