# Compiling the app's own code with a profile from the phone

`build_ipa.py --host-profile FILE` gives the compiler a sample profile (LLVM "AutoFDO"): it inlines and lays out
the app's Rust code by what ran on the phone. The profile comes from recordings that already exist
(`samples.kdbuf` of the USB recorder). No special build has to run on the phone.

| File | What it is |
|---|---|
| `phone_profile.py` | recordings + the program they show + its library with line tables -> `phone.prof` |
| `dwarf4.py` | the part of DWARF 4 this needs (functions, inlined calls, lines) |
| `with_profile.rs` | rustc wrapper: `-Zprofile-sample-use` for the phone's crates only (the option is unstable, so it sets `RUSTC_BOOTSTRAP` for those runs, not for cargo or build scripts); `-Cprofile-use` for the crates of `host.crates` |

Making a new profile, for the build that was on the phone while recording (commit C, build number B):

1. `git worktree add --detach W C`, then build the library as that release was built, with two additions:
   `BAREMETAL_IOS_BUILD=B` and `-Cdebuginfo=1` as the last rustc flag. Line tables do not change the code: for build
   202612222141 the program linked from it differed from the installed one in 180 bytes (identifiers and signature).
2. `python phone_profile.py --program <installed BareMetal> --library <libbaremetal_ios.a of step 1> --out phone.prof
   --tools <folder with trace_read.py and trace_report.py> --nm <llvm-nm> <recordings>`
3. `python tools/ios/build_ipa.py ... --host-profile phone.prof`

Names carry crate numbers that depend on the compiler, the target, the cargo profile settings and the crate's
dependencies (also those further down), not on the folder or on RUSTFLAGS. A profile fits later commits as long as those
stay; functions that changed since lose the part that moved. Make a new one after a compiler update, after a dependency was
added or updated, or after large changes to the submit path.
The profile is not kept in the repository.

## Counting instead of sampling

An instrumented build counts every branch, and fits better than samples. It needs one installation:

1. `python tools/ios/build_ipa.py --pgo-record ...`: `-Cprofile-generate`, the compiler's counting runtime linked in, and
   the app writes `Documents/pgo/host.profraw` once a minute. The program is 40 MB instead of 17 and its own code slower.
2. Play the scenes that matter for some minutes and copy the file to the PC.
3. `llvm-profdata merge -o host.profdata host.profraw` (from the same Rust toolchain), then build the release from the
   same commit with `--host-profile host.profdata`.

A profile counted on Windows does not fit the iPhone build as it is: crate numbers differ, and so does the shape of
functions that clean up when a panic passes through them. The compiler ignores a record under another name without a message,
and one of another shape with a warning (`hash mismatch`).

## Counts made on a PC

`--host-profile host.profdata` with a file `host.crates` beside it: counts that were made without a phone. No recording
build, no extra installation. The scripts are not in the repository, because they need the phone's recordings and the
folders of the PC they were written on. What they do:

1. Build the unit test programs for Windows with `-Cprofile-generate` and run them, with the frame studies of
   `mirror_tests.rs`. The counts say which way branches go.
2. Take the bitcode of every crate as the frontend writes it (`-Cno-prepopulate-passes`), for Windows and for the
   iPhone, and run LLVM's own pipeline on it up to the counting pass. The result names every function, its shape and
   its counters exactly as the real build will see them.
3. Pair the blocks of both shapes (control flow, block names, source lines) and carry the counts over.
4. Set how often a function runs by the phone's samples (`phone.prof`, above): a test loop is no measure for that.
   Code that only exists on the phone, such as the Metal encoder, gets its counts from the samples alone.
5. A function that neither the tests nor the samples show gets a small count: neither hot nor cold.

Four things the compiler does without a message, found while making this:

- With over 12,500 hot counts it takes the program for one with a large working set and builds everything that is only
  warm for size. The profile has to stay below (`llvm-profdata show --detailed-summary`, the line for 99%).
- In a crate with a profile, a function without a record loses the rules for calls that look hot or cold. So a profile
  must name every function of a crate, or the crate must not get it. `host.crates` lists the crates it is meant for;
  `with_profile.rs` leaves the others alone.
- A function whose counts are all zero is built as cold: small and slow.
- A loop that seems short gets no vectors. On the phone a loop with vectors did several rounds at once, so the samples
  show too few of them: one filter of the audio decoder lost all of its vector code. Raising the rounds in the counts did
  not bring it back. So a function that calculates with vectors in a build without a profile, and that the tests never
  ran, gets no record on purpose: it keeps its vectors, at the price of the second point. Code inlined into it still brings
  its own short loops along; a crate that consists mostly of such functions (`opus_pure`) is therefore left out of
  `host.crates`. The machine code of a crate that is left out is the same byte for byte as without a profile.

A profile fits the commit it was made for. In a later commit the functions that changed have no record, which costs them
the rules above; the build goes on. Worse is a new dependency: it gives the crate and all crates that use it new numbers, and
then none of their functions has a record. On 23 December `baremetal-zstd` did that to `baremetal_hle` and `baremetal_ios`.
Make a new profile for a release, or at least write the names again with the new numbers.
