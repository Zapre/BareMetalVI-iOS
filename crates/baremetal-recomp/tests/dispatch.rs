//! `rt_dispatch` (`rt_host.c`): `fixtures/dispatch.c` calls it for every address of two images, between and outside them
//! and for an import, and checks what is entered against the images' tables.
#![cfg(any(target_os = "macos", all(windows, target_arch = "x86_64")))]

mod common;

use std::process::Command;

use common::*;

#[test]
fn dispatch_enters_what_the_tables_say() {
    if !have_tools() {
        eprintln!("skipped: needs clang");
        return;
    }
    let dir = workdir("dispatch");
    write_runtime(&dir);
    std::fs::copy(repo_root().join("crates/baremetal-recomp/tests/fixtures/dispatch.c"), dir.join("dispatch.c")).unwrap();
    let exe = if cfg!(windows) { "dispatch.exe" } else { "dispatch" };
    cc_lifted(&dir, exe, &["dispatch.c", "rt_host.c"], &["-DRT_MULTI"]);
    let o = Command::new(dir.join(exe)).output().unwrap();
    let out = String::from_utf8_lossy(&o.stdout);
    eprintln!("{out}");
    assert!(o.status.success() && out.contains("failures 0"), "{out}");
}
