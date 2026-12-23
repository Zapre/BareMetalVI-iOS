//! RUSTC_WRAPPER of build_ipa.py --host-profile: gives the profile named by HOST_PROFILE to rustc for the phone's crates only.
//! A sample profile needs `-Zprofile-sample-use` and so RUSTC_BOOTSTRAP; it is set for those rustc runs and not for cargo or the
//! build scripts, some of which switch code on when they find a nightly compiler.
//! A counted profile made on a PC (*.profdata with HOST_PROFILE_CRATES, "a,b,c") goes only to the crates it has counts for. In any
//! other crate it would only take away the compiler's own rules for calls that look hot or cold.
//! HOST_PROFILE_TARGET is the target meant, "host" for a build without --target; the phone if it is not set.
use std::{
    env,
    process::{Command, exit},
};
fn main() {
    let args: Vec<String> = env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let var = |n: &str| env::var(n).ok().filter(|p| !p.is_empty());
    let after = |n: &str| {
        args.windows(2)
            .find(|w| w[0] == n)
            .map_or("host", |w| w[1].as_str())
    };
    let name = after("--crate-name");
    let ours = after("--target")
        == var("HOST_PROFILE_TARGET")
            .as_deref()
            .unwrap_or("aarch64-apple-ios")
        && name != "___"
        && name != "host"
        && name != "build_script_build"
        && args.iter().any(|a| a.ends_with(".rs"));
    let mut run = Command::new(&args[0]);
    run.args(&args[1..]);
    if let Some(profile) = var("HOST_PROFILE").filter(|_| ours) {
        if !profile.ends_with(".profdata") {
            run.arg(format!("-Zprofile-sample-use={profile}"))
                .env("RUSTC_BOOTSTRAP", "1");
        } else if var("HOST_PROFILE_CRATES").is_some_and(|l| l.split(',').any(|c| c.trim() == name))
        {
            // Such a profile has no statistics of values, for example the sizes of copies. Without the second flag the compiler
            // calls it stale, once for every function that copies something.
            run.arg(format!("-Cprofile-use={profile}"))
                .arg("-Cllvm-args=-disable-vp");
        }
    }
    exit(run.status().map_or(101, |s| s.code().unwrap_or(101)));
}
