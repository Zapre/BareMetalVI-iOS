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
| `link` | `<lift>\<stem>\lib<stem>.dylib`, against `librt.dylib` and a generated `libSystem.tbd` | ld64.lld |

`--steps a,b` runs some of them, `--only stem,stem` some images, `--sample K` compiles every K-th unit
(to measure). Incremental like the Mac script: `lift-split` rewrites only changed units and only objects
older than their unit or `rt.h` are compiled. `<lift>\build.json` records CPU seconds, object size and
code size per unit, and the size of each dylib.

Differences from the Mac build, all in `lift_win.py`:

- **No SDK.** The C library declarations come from `crates/baremetal-recomp/ios-sdkless/include`
  (hand-written for the arm64 Darwin ABI, with layout asserts). System symbols bind through a
  `libSystem.tbd` that lists exactly what the objects import (the lifted units need `memcpy`,
  `_setjmp`, the 128-bit division helpers `__udivti3`/`__divti3`/..., which libSystem exports).
- **Explicit linking.** Each image links against `librt.dylib` (install name `@rpath/librt.dylib`)
  instead of `-undefined dynamic_lookup`; install names are `@rpath/lib<stem>.dylib`. The app bundle
  needs those on its rpath (or loads `librt.dylib` first by path, as the Mac host does).
- **`lift_input`** is a package of its own here (`tools/lift-win/src/main.rs`): the example in
  `apps/baremetal` uses `baremetal_loader::resolution::{write, apply_asked}`, which are compiled for
  Apple targets only although they are plain byte edits. If their `cfg` is widened, this package can
  include the example instead. Until then the two must be kept in step.

## Display values baked into the lift

`lift_input` bakes `BAREMETAL_OUTPUT`, `BAREMETAL_UPSCALER`, `BAREMETAL_RENDER_SCALE` and the watchdog
patch into the main executable; a run that asks for other values needs another lift (the changed units
only). The phone lift uses the GPU track's `crates/baremetal-metal/ios/phone-defaults.txt`:
`BAREMETAL_OUTPUT=1280x720`, `BAREMETAL_RENDER_SCALE=0.5`, and the title's own upscaler
(`BAREMETAL_UPSCALER=6`, the script's default). They are recorded in `<lift>\.settings`.

## Differential tests on this PC

`crates/baremetal-recomp/tests/win-compat/README.md`: the same snippets as on the Mac, with the real
CPU as the oracle instead of Rosetta 2.
