//! RUSTC_WRAPPER: gives the sample profile named by HOST_PROFILE to rustc for the phone's crates only.
//! `-Zprofile-sample-use` needs RUSTC_BOOTSTRAP; it is set for those rustc runs and not for cargo or
//! the build scripts, some of which switch code on when they find a nightly compiler.
use std::{env, process::{Command, exit}};
fn main() {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let text: Vec<_> = args.iter().map(|a| a.to_string_lossy()).collect();
    let mut run = Command::new(&args[0]);
    run.args(&args[1..]);
    if let Some(profile) = env::var("HOST_PROFILE").ok().filter(|p| !p.is_empty()) {
        let phone = text.windows(2).any(|w| w[0] == "--target" && w[1] == "aarch64-apple-ios");
        let named = text.windows(2).any(|w| w[0] == "--crate-name" && w[1] != "___");
        if phone && named && text.iter().any(|a| a.ends_with(".rs")) {
            run.arg(format!("-Zprofile-sample-use={profile}")).env("RUSTC_BOOTSTRAP", "1");
        }
    }
    exit(run.status().map_or(101, |s| s.code().unwrap_or(101)));
}
