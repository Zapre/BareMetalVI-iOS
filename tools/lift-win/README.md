# Lifting and building the lifted code on a Windows PC (no Mac, no Apple SDK)

The Windows counterpart of `tools/macos/lift-all.sh`. Owner: the lifter track (`IOS_PORT.md`).

```
set BAREMETAL_RENDER_SCALE=0.5                    (the phone's display values: see below)
python tools\lift-win\lift_win.py "<game folder>" D:\port\bmvi-lift\lift --jobs 6
```

| step | what | tool |
|---|---|---|
| `tools` | builds `baremetal-recomp` and `lift_input` for Windows | cargo (`CARGO_TARGET_DIR`, default `D:\port\bmvi-lift\cargo-target`) |
| `input` | the main executable with the load-time patches applied, `<lift>\input\` | `tools/lift-win` (`lift_input`) |
| `lift` | `lift-split` per image into `<lift>\<stem>\` | `baremetal-recomp` |
| `runtime` | `<lift>\rt\librt.dylib` (`rt_host.c`, `-DRT_MULTI`) | clang, ld64.lld |
| `compile` | every `tu_*.c`, `table.c`, `rt_unit.c` to an arm64 Mach-O object | clang `--target=arm64-apple-ios17.0`, upstream's flags |
| `link` | `<lift>\<stem>\lib<stem>.dylib`, against `librt.dylib` and stubs from `tools/ios/link_stubs.py` | ld64.lld |
| `--dist DIR` | copies `librt.dylib` and every `lib<stem>.dylib` into one flat folder: the app's `Frameworks/` (`tools/ios/build_ipa.py --lift DIR`) | |

`--steps a,b` runs some of them, `--only stem,stem` some images, `--sample K` compiles every K-th unit
(to measure). Incremental like the Mac script: `lift-split` rewrites only changed units and only objects
older than their unit or `rt.h` are compiled. `<lift>\build.json` records CPU seconds, object size and
code size per unit, and the size of each dylib.

Differences from the Mac build, all in `lift_win.py`:

- **No SDK.** The C library declarations come from `tools/ios/sysroot` (`-isysroot`), the one set shared
  with the app build; the headers the lifted code and its runtime need (`setjmp.h`, `pthread.h`,
  `signal.h`, `sys/ucontext.h`, `sys/mman.h`, `time.h`, `dlfcn.h`) carry layout asserts. System symbols
  bind through the `.tbd` stubs `tools/ios/link_stubs.py` writes from each dylib's own import list
  (the lifted units need `memcpy`, `_setjmp`, the 128-bit division helpers `__udivti3`/`__divti3`/...,
  which libSystem exports).
- **Explicit linking.** Each image links against `librt.dylib` (install name `@rpath/librt.dylib`)
  instead of `-undefined dynamic_lookup`; install names are `@rpath/lib<stem>.dylib`. The app bundle
  needs those on its rpath (or loads `librt.dylib` first by path, as the Mac host does).
- **`lift_input`** is a package of its own here (`tools/lift-win/src/main.rs`): the example in
  `apps/baremetal` uses `baremetal_loader::resolution::{write, apply_asked}`, which are compiled for
  Apple targets only although they are plain byte edits. If their `cfg` is widened, this package can
  include the example instead. Until then the two must be kept in step.

## The checks-stage proof

`tools/lift-win/check/lift_check.rs` is a function for the app's "Run checks" stage: it opens `librt.dylib`
and one 118 KB lifted image from `Frameworks/` and calls one lifted function through the runtime
(expected result 1). Make the two dylibs with

```
python tools\lift-win\lift_win.py "<game folder>" D:\port\bmvi-lift\check-lift --only msvcp140_codecvt_ids --jobs 1 --dist D:\port\bmvi-lift\dist-check
```

and bundle them with `build_ipa.py --lift D:\port\bmvi-lift\dist-check`. It proves dlopen of lifted
code under the app's signature, `@rpath/librt.dylib`, thread-locals across the two dylibs and execution
of lifted arm64 code, before the large image exists.

## The lift bench: speed and results of lift options

`tools/lift-win/bench/` builds one small image per lift option set from the same four units of the main
executable, and `lift_bench.rs` (std only, like `lift_check.rs`) runs them in the app's "Run checks"
stage: `let s = lift_bench::bench(frameworks_dir, &mut |line| log(line));` (`s.result` is the line for
the log, `s.failed` the number of variants with a wrong result or a load error). Each
image holds the same cases, functions the lifted C shows to be self-contained (no indirect call, no
loop, no `gs:`, no write to a global). Every case runs once and its result (rax, xmm0, 64 KiB of scratch
memory) is compared with a hash recorded on this PC from an x86-64 build of the same C; then the cases
that are right in every variant are timed. One line per variant: cases that match, differ or fault (with
their addresses), nanoseconds for one pass over the timed cases, and that as a share of the `base` variant.

```
python tools\lift-win\bench\make_bench.py select        # the candidate cases, from the default lift
set BENCH_ONLY=base & python tools\lift-win\bench\make_bench.py ref   # an x86-64 DLL of the default lift
rustc -O --edition 2024 tools\lift-win\bench\bench_pc.rs -o D:\port\bmvi-lift\bench\bench_pc.exe
D:\port\bmvi-lift\bench\bench_pc.exe record D:\port\bmvi-lift\bench\ref\bench_ref_base.dll D:\port\bmvi-lift\bench\record.txt
python tools\lift-win\bench\make_bench.py expect D:\port\bmvi-lift\bench\record.txt
python tools\lift-win\bench\make_bench.py ref           # every lift for x86-64, with the expected hashes
D:\port\bmvi-lift\bench\bench_pc.exe run D:\port\bmvi-lift\bench\ref   # the PC's check: every lift gives the recorded results
python tools\lift-win\bench\make_bench.py ios           # libbench_<variant>.dylib in D:\port\bmvi-lift\bench\dist
```

The lifts it reads (`D:\port\bmvi-lift\opt\<name>\`, `BENCH_LIFTS`) are `lift-split` outputs of the main
executable, one per option set. The recorder runs the cases in child processes and drops the ones that
trap, fault or hang on the synthetic input, or whose result does not repeat.

The cases' guest memory is one block (304 MiB of address space, almost none of it touched) wherever the
system puts it; the first build asked for fixed addresses, and the phone had something there. Its
address has the same low 32 bits on every machine (it is cut out of 4 GiB of address space asked for
first), so a case that reads half a pointer or uses one as a 32-bit number sees the same value
everywhere. Results are hashed with pointers into the block as offsets, and of the scratch memory only
what the case changed. The recorder runs every case at twelve placements of the block (among them where
the phone has been seen to map) and keeps the cases that give one result at all of them: 688 of the 834
that finish. A case that still behaves otherwise at a machine's placement differs or faults the same
way in every variant: the bench reports those apart, leaves them out, and does not count them against a
variant. A fault or trap inside a case is caught by the image itself (`bench_call` in the generated
`bench_table.c`: signal handlers for the length of one call, `sigsetjmp`, the runtime's thread state put
back), so it is a line in the log, not the end of the app. The stand-in for the title's image is
read-only zeros. Everything under
`D:\port\bmvi-lift\bench` is game-derived and stays out of the repository.

## Building again after a change

`lift_win.py` on an existing lift folder does only what changed: `lift-split` leaves a unit's file alone
when its text is the same, a unit compiles when its `.c` or `rt.h` is newer than its object, an image
links when an object or `librt.dylib` is newer than its dylib, and `--dist` copies the dylibs that
changed. Measured on a copy of the phone's lift (4 jobs, beside other builds):

| | wall |
|---|---|
| nothing changed | 52 s (49 s of it the lifter going over the main executable again) |
| one unit of the main executable changed | 93 s (lift 56 s, the unit 29 s, link and nm 5 s, copy 2 s) |
| n units changed | about 60 s + 60 CPU s a unit (the slowest unit 178 s) |
| `rt.h` changed, or a lift option | every unit: 5.6 CPU-hours, an hour at 6 jobs |

## Display values baked into the lift

`lift_input` bakes `BAREMETAL_OUTPUT`, `BAREMETAL_UPSCALER`, `BAREMETAL_RENDER_SCALE` and the watchdog
patch into the main executable; a run that asks for other values needs another lift (the changed units
only). The phone lift uses the GPU track's `crates/baremetal-metal/ios/phone-defaults.txt`:
`BAREMETAL_OUTPUT=1280x720`, `BAREMETAL_RENDER_SCALE=0.5`, and the title's own upscaler
(`BAREMETAL_UPSCALER=6`, the script's default). They are recorded in `<lift>\.settings`.

## Differential tests on this PC

`crates/baremetal-recomp/tests/win-compat/README.md`: the same snippets as on the Mac, with the real
CPU as the oracle instead of Rosetta 2.

## Measured (2026-12-10, this PC, 6 jobs beside other work)

| | |
|---|---|
| lift, 17 images | about 2 minutes (the main executable: 440,610 functions, 280 units, 1.7 GB of C) |
| compile, main executable | 5.55 CPU-hours, 1 hour wall; mean 71 CPU s a unit, slowest 178 s; 1.46 GB of objects |
| compile, 16 DLLs | 325 CPU s |
| link (`ld64.lld`) | 3 to 6 s for the main image, under a second for each DLL |
| `libgame_scarlett_master.dylib` | 1,323,289,832 bytes; 1,285,853,404 of code; 18 imported symbols |
| all 18 dylibs (`--dist`) | 1,348.6 MB |
