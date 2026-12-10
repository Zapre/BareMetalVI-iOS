//! Shared helpers for the differential tests: build C with clang, run the original x86-64 flavour and
//! the lifted flavour, compare.
//! - macOS: the original runs under Rosetta 2, the lifted code is arm64.
//! - x86-64 Windows: the original runs on the CPU itself and the lifted C is compiled for x86-64 too
//!   (`tests/win-compat/README.md`); clang is `BAREMETAL_TEST_CLANG` or `clang` on PATH.
#![cfg(any(target_os = "macos", all(windows, target_arch = "x86_64")))]
#![allow(dead_code)]

#[macro_use]
pub mod difftest;
#[allow(unused_imports)]
pub use difftest::*;

use std::path::{Path, PathBuf};
use std::process::Command;

pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

pub fn workdir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Runs a command, panicking with its output on failure.
pub fn run(cmd: &mut Command) -> String {
    let out = cmd
        .output()
        .unwrap_or_else(|e| panic!("spawn {cmd:?}: {e}"));
    assert!(
        out.status.success(),
        "{cmd:?} failed ({}):\n{}{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    // BAREMETAL_LIFT_WRITE_SPILL=check (#745): a spill that left out a register the function changed fails the run.
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("BAREMETAL_LIFT_WRITE_SPILL=check:"), "{cmd:?}:\n{err}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// True when the toolchain pieces the tests need are present (Rosetta, clang).
#[cfg(target_os = "macos")]
pub fn have_tools() -> bool {
    Command::new("arch")
        .args(["-x86_64", "/usr/bin/true"])
        .status()
        .is_ok_and(|s| s.success())
        && Command::new("clang").arg("--version").output().is_ok()
}

/// True when clang is there (the original bytes run on this CPU).
#[cfg(windows)]
pub fn have_tools() -> bool {
    Command::new(clang()).arg("--version").output().is_ok()
}

/// The C compiler: `BAREMETAL_TEST_CLANG`, else `clang` on PATH.
pub fn clang() -> std::ffi::OsString {
    std::env::var_os("BAREMETAL_TEST_CLANG").unwrap_or_else(|| "clang".into())
}

#[cfg(windows)]
fn win_compat() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("win-compat")
}

/// Compiles `srcs` (in `dir`) into `dir/out` as the original x86-64 flavour: the driver executes the
/// assembled bytes of the image.
pub fn cc_original(dir: &Path, out: &str, srcs: &[&str], extra: &[&str]) {
    let mut c = Command::new(clang());
    #[cfg(target_os = "macos")]
    c.args(["-arch", "x86_64", "-O1"]);
    #[cfg(windows)]
    c.args(["--target=x86_64-pc-windows-msvc", "-O1", "-w", "-D_CRT_SECURE_NO_WARNINGS", "-isystem"]).arg(win_compat());
    c.args(extra).arg("-I").arg(dir);
    for s in srcs {
        c.arg(dir.join(s));
    }
    run(c.arg("-o").arg(dir.join(out)));
}

/// Compiles `srcs` (in `dir`: the driver, the lifted unit, the runtime) into `dir/out` as the lifted
/// flavour: arm64 on a Mac, x86-64 on a Windows PC.
pub fn cc_lifted(dir: &Path, out: &str, srcs: &[&str], extra: &[&str]) {
    let mut c = Command::new(clang());
    #[cfg(target_os = "macos")]
    c.args(["-arch", "arm64", "-O2", "-ffp-contract=off", "-Wno-unused", "-DLIFTED"]);
    #[cfg(windows)]
    {
        // -mcx16: the lifted cmpxchg16b is a 128-bit atomic, a library call without it.
        // -msse4.1, -mf16c: roundeven() and the half-float conversions become instructions; the MSVC runtime
        // has neither the function nor compiler-rt's helpers.
        c.args(["--target=x86_64-pc-windows-msvc", "-O2", "-ffp-contract=off", "-w", "-mcx16", "-msse4.1", "-mf16c", "-DLIFTED"]);
        c.args(["-D_CRT_SECURE_NO_WARNINGS", "-isystem"]).arg(win_compat());
    }
    c.args(env_cflags());
    c.args(extra).arg("-I").arg(dir);
    for s in srcs {
        c.arg(dir.join(s));
    }
    #[cfg(windows)]
    c.arg(win_compat().join("win_compat.c"));
    run(c.arg("-o").arg(dir.join(out)));
}

pub fn write_runtime(dir: &Path) {
    std::fs::write(dir.join("rt.h"), baremetal_recomp::lift::RT_HEADER).unwrap();
    std::fs::write(dir.join("rt_host.c"), baremetal_recomp::RT_HOST_C).unwrap();
    std::fs::write(dir.join("harness.h"), baremetal_recomp::HARNESS_H).unwrap();
}

/// Extra clang flags for every lifted arm64 build of the differential tests, from `RECOMP_TEST_CFLAGS` (split at
/// spaces): runs a whole suite as a lift option builds it, e.g. `RECOMP_TEST_CFLAGS="-DRT_TSO -mcpu=apple-m4"`.
pub fn env_cflags() -> Vec<String> {
    std::env::var("RECOMP_TEST_CFLAGS")
        .map(|v| v.split_whitespace().map(String::from).collect())
        .unwrap_or_default()
}

/// Builds `driver.c` twice (x86-64 original, arm64 + lifted unit) and returns both outputs.
pub fn run_both(dir: &Path, driver: &str, unit: &str, args: &[&str]) -> (String, String) {
    run_both_with(dir, driver, unit, args, &[])
}

/// [`run_both`], with `flags` added to the lifted arm64 build (after [`env_cflags`]).
pub fn run_both_with(dir: &Path, driver: &str, unit: &str, args: &[&str], flags: &[&str]) -> (String, String) {
    write_runtime(dir);
    cc_original(dir, "drv_x86", &[driver], &[]);
    cc_lifted(dir, "drv_arm", &[driver, unit, "rt_host.c"], flags);
    let x86 = run(Command::new(dir.join("drv_x86"))
        .args(args)
        .current_dir(dir));
    let arm = run(Command::new(dir.join("drv_arm"))
        .args(args)
        .current_dir(dir));
    (x86, arm)
}
