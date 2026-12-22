//! Exactness of the float helpers `rt_vec.h` writes in vector form (`RT_FV`), of the late-check ones (`RT_NL`), of the
//! 256-bit pair helpers and of the access forms `tools/lift-win/tighten.py` uses: `fixtures/vec_float.c` compares each
//! with its scalar helper bit for bit, built for this host with the lifted code's flags (x86-64 on a PC, arm64 NEON on
//! a Mac). `every_input` (ignored: about a minute) runs `rcpps` and `rsqrtps` over all 2^32 inputs.
#![cfg(any(target_os = "macos", all(windows, target_arch = "x86_64")))]

mod common;

use std::path::PathBuf;
use std::process::Command;

use common::*;

fn build(opt: &str, defs: &[&str]) -> PathBuf {
    let dir = workdir(&format!("vec_float{opt}{}", defs.concat()));
    write_runtime(&dir);
    std::fs::copy(repo_root().join("crates/baremetal-recomp/tests/fixtures/vec_float.c"), dir.join("vec_float.c"))
        .unwrap();
    let mut c = Command::new(clang());
    #[cfg(target_os = "macos")]
    c.args(["-arch", "arm64", "-ffp-contract=off", "-mcpu=apple-m1", "-w"]);
    #[cfg(windows)]
    c.args(["--target=x86_64-pc-windows-msvc", "-ffp-contract=off", "-w", "-mcx16", "-msse4.1", "-mf16c"])
        .args(["-D_CRT_SECURE_NO_WARNINGS", "-isystem"])
        .arg(repo_root().join("crates/baremetal-recomp/tests/win-compat"));
    c.args(defs).arg(opt).arg("-I").arg(&dir).arg(dir.join("vec_float.c"));
    #[cfg(windows)]
    c.arg(repo_root().join("crates/baremetal-recomp/tests/win-compat/win_compat.c"));
    let exe = dir.join(if cfg!(windows) { "vec_float.exe" } else { "vec_float" });
    run(c.arg("-o").arg(&exe));
    exe
}

#[test]
fn vector_float_helpers_match_scalar_bits() {
    if !have_tools() {
        eprintln!("skipped: needs clang");
        return;
    }
    for (opt, defs) in [
        ("-O2", &["-DRT_TSO", "-DRT_NEON_HELPERS"][..]),
        ("-O1", &["-DRT_TSO", "-DRT_NEON_HELPERS"][..]),
        ("-O2", &["-DRT_TSO", "-DRT_TSO_ALL", "-DRT_NEON_HELPERS"][..]),
        ("-O2", &[][..]),
    ] {
        let out = run(Command::new(build(opt, defs)).arg("200000"));
        eprintln!("{opt} {defs:?}:\n{out}");
        assert!(out.contains("mismatches 0"), "{opt} {defs:?}: {out}");
    }
}

#[test]
#[ignore = "all 2^32 inputs of rcpps and rsqrtps: about a minute on 8 threads"]
fn every_input() {
    if !have_tools() {
        eprintln!("skipped: needs clang");
        return;
    }
    let exe = build("-O2", &["-DRT_TSO", "-DRT_NEON_HELPERS", "-DEVERY"]);
    let parts = 8;
    std::thread::scope(|s| {
        for p in 0..parts {
            let exe = &exe;
            s.spawn(move || {
                let out = run(Command::new(exe).args(["all", &p.to_string(), &parts.to_string()]));
                assert!(out.contains("mismatches 0"), "part {p}: {out}");
            });
        }
    });
}

/// The defines that keep the scalar bodies still do.
#[test]
fn scalar_switches_keep_the_plain_names() {
    let h = baremetal_recomp::lift::RT_HEADER;
    assert!(h.contains("#if defined(__clang__) && !defined(RT_SCALAR_FLOAT_HELPERS)"));
    assert!(h.contains("#define RT_FV(n) n\n"));
}
