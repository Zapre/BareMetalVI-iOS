# Compiling the app's own code with a profile from the phone

`build_ipa.py --host-profile FILE` gives the compiler a sample profile (LLVM "AutoFDO"): it inlines and lays out
the app's Rust code by what ran on the phone. The profile comes from recordings that already exist
(`samples.kdbuf` of the USB recorder). No special build has to run on the phone.

| File | What it is |
|---|---|
| `phone_profile.py` | recordings + the program they show + its library with line tables -> `phone.prof` |
| `dwarf4.py` | the part of DWARF 4 this needs (functions, inlined calls, lines) |
| `with_profile.rs` | rustc wrapper: `-Zprofile-sample-use` for the phone's crates only (the option is unstable, so it sets `RUSTC_BOOTSTRAP` for those runs, not for cargo or build scripts) |

Making a new profile, for the build that was on the phone while recording (commit C, build number B):

1. `git worktree add --detach W C`, then build the library as that release was built, with two additions:
   `BAREMETAL_IOS_BUILD=B` and `-Cdebuginfo=1` as the last rustc flag. Line tables do not change the code: for build
   202612222141 the program linked from it differed from the installed one in 180 bytes (identifiers and signature).
2. `python phone_profile.py --program <installed BareMetal> --library <libbaremetal_ios.a of step 1> --out phone.prof
   --tools <folder with trace_read.py and trace_report.py> --nm <llvm-nm> <recordings>`
3. `python tools/ios/build_ipa.py ... --host-profile phone.prof`

Names carry crate numbers that depend on the compiler, the target and the cargo profile settings, not on the
folder or on RUSTFLAGS. A profile fits later commits as long as those stay; functions that changed since lose the
part that moved. Make a new one after a compiler update, or after large changes to the submit path.
The profile is not kept in the repository.

## Counting instead of sampling

An instrumented build counts every branch, and fits better than samples. It needs one installation:

1. `python tools/ios/build_ipa.py --pgo-record ...`: `-Cprofile-generate`, the compiler's counting runtime linked in, and
   the app writes `Documents/pgo/host.profraw` once a minute. The program is 40 MB instead of 17 and its own code slower.
2. Play the scenes that matter for some minutes and copy the file to the PC.
3. `llvm-profdata merge -o host.profdata host.profraw` (from the same Rust toolchain), then build the release from the
   same commit with `--host-profile host.profdata`.

A profile counted on Windows fits the iPhone build only in part: crate numbers differ, and so does the shape of
functions that clean up when a panic passes through them.
