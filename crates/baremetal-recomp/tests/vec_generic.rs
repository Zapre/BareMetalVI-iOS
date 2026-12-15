//! Exactness of the integer helpers `rt_vec.h` writes in clang's vector types (`RT_GV`): `fixtures/vec_generic.c`
//! compares each with its scalar helper bit for bit over edge and random inputs, built for this host with the
//! lifted code's flags (x86-64 SSE on a PC, arm64 NEON on a Mac), at -O2 and -O1. The differential tests
//! (`diff_vex`, `diff_forms`) compare the same helpers with the x86 CPU through lifted code.
#![cfg(any(target_os = "macos", all(windows, target_arch = "x86_64")))]

mod common;

use std::process::Command;

use common::*;

fn build_and_run(opt: &str) -> String {
    let dir = workdir(&format!("vec_generic{opt}"));
    write_runtime(&dir);
    std::fs::copy(repo_root().join("crates/baremetal-recomp/tests/fixtures/vec_generic.c"), dir.join("vec_generic.c"))
        .unwrap();
    let mut c = Command::new(clang());
    #[cfg(target_os = "macos")]
    c.args(["-arch", "arm64", "-ffp-contract=off", "-mcpu=apple-m1", "-DRT_TSO", "-DRT_NEON_HELPERS", "-w"]);
    #[cfg(windows)]
    c.args(["--target=x86_64-pc-windows-msvc", "-ffp-contract=off", "-w", "-mcx16", "-msse4.1", "-mf16c"])
        .args(["-D_CRT_SECURE_NO_WARNINGS", "-isystem"])
        .arg(repo_root().join("crates/baremetal-recomp/tests/win-compat"));
    c.arg(opt).arg("-I").arg(&dir).arg(dir.join("vec_generic.c"));
    #[cfg(windows)]
    c.arg(repo_root().join("crates/baremetal-recomp/tests/win-compat/win_compat.c"));
    let exe = dir.join(if cfg!(windows) { "vec_generic.exe" } else { "vec_generic" });
    run(c.arg("-o").arg(&exe));
    run(Command::new(&exe).arg("200000"))
}

#[test]
fn vector_type_integer_helpers_match_scalar_bits() {
    if !have_tools() {
        eprintln!("skipped: needs clang");
        return;
    }
    for opt in ["-O2", "-O1"] {
        let out = build_and_run(opt);
        eprintln!("{opt}:\n{out}");
        assert!(out.contains("mismatches 0"), "{opt}: {out}");
    }
}
