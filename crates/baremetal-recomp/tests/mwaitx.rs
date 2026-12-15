//! `rt_monitorx` and `rt_mwaitx` (`rt_host.c`), the runtime of lifted `monitorx` and `mwaitx`: `fixtures/mwaitx.c`
//! checks the returns at once (nothing armed, a word that already changed, a second mwaitx), the timer and its 1 ms
//! cap, a store by another thread ending the wait, and an unaligned address. Built with the lifted code's flags for
//! this host (on a PC the wait naps; on a Mac it parks with os_sync_wait_on_address_with_timeout).
#![cfg(any(target_os = "macos", all(windows, target_arch = "x86_64")))]

mod common;

use std::process::Command;

use common::*;

#[test]
fn mwaitx_parks_until_the_word_changes_or_its_timer_ends() {
    if !have_tools() {
        eprintln!("skipped: needs clang");
        return;
    }
    let dir = workdir("mwaitx");
    write_runtime(&dir);
    std::fs::copy(repo_root().join("crates/baremetal-recomp/tests/fixtures/mwaitx.c"), dir.join("mwaitx.c")).unwrap();
    let exe = if cfg!(windows) { "mwaitx.exe" } else { "mwaitx" };
    cc_lifted(&dir, exe, &["mwaitx.c", "rt_host.c"], &[]);
    // Timing cases: one retry for a loaded machine before a failure counts.
    let mut out = String::new();
    for _ in 0..2 {
        let o = Command::new(dir.join(exe)).output().unwrap();
        out = String::from_utf8_lossy(&o.stdout).into_owned();
        if o.status.success() {
            break;
        }
    }
    eprintln!("{out}");
    assert!(out.contains("failures 0"), "{out}");
}
