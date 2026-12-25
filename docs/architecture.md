# Architecture

A program for the console becomes an iPhone app in two places. The **PC** does everything that takes long, needs Apple's
converter, or is forbidden on a phone. The **phone** runs the result.

```
 PC (Windows)                                              iPhone
 ─────────────────────────────                             ───────────────────────────────────────────
 title's programs ─► lift_input, baremetal-recomp ─► C     BareMetal.app (signed)
                     clang, ld64.lld ─► libraries ───────►   Frameworks/  lifted title code, librt
 this source ──────► cargo, ld64.lld, own stubs ─────────►   BareMetal    app + runtime (Rust)
                                                               │
 game archives ────► pack.py, make_set.py ─► packs ──────►   Documents/bootpack ─► gpk reader ─┐
                                                               │                                │
 console shaders ──► translation_map (DXIL) ─────────────►   Documents/translations ─┐          │
                     prebake + Apple's converter ────────►   Documents/library-cache ┤          │
                                                               │                     ▼          ▼
                                                             lifted code ─► baremetal-hle ─► baremetal-gpu ─► Metal
```

## What is different from the Mac

| | Mac (the original) | iPhone (this fork) |
|---|---|---|
| Lifted code | made on the Mac, loaded from a folder | made on Windows, signed inside the app; iOS loads no other code |
| System libraries | Apple's SDK | link stubs made from the app's own list of missing names, and our own C declarations |
| Graphics converter | Apple's library, called while the title runs | not there on iOS: every library is made on the PC |
| Game files | the original archives | packs (GPK2), read in pieces, in one reader for all ways the title reads |
| Memory | 16 GB and more | about 6.6 GB for everything: the title's memory is shown to the GPU in pieces, pools lie in files, textures shrink, the streaming budget is lowered |
| Screen, input, sound | AppKit, keyboard and mouse, Core Audio | UIKit without compiled Objective-C, controllers and Apple's on-screen pad, an audio session that survives calls |
| Threads | many equal cores | 2 fast and 4 small cores: who may run where is asked of iOS by thread class |
| End of a run | exit code, crash report | iOS may end the app at any time: a heartbeat, a last log line and MetricKit say afterwards how it ended |

The rest of the page, from the crates on, is the original's and holds for both. Where it speaks of host Windows and host
D3D12, on the phone these are `baremetal-hle/src/host_posix` and `baremetal-gpu/src/native` with `baremetal-metal`.

## One picture on the phone

1. The title's threads, as lifted arm64 code, work out the world and write console commands into their memory.
2. At a submission `baremetal-gpu` reads these commands, finds the pipelines, and brings descriptors, tables and textures to
   what Metal needs. In town this is the longest part of a picture (222 to 337 ms on 25 December 2026, [status.md](status.md)).
3. `baremetal-metal` encodes and commits it.
4. The picture, 640x360 with the lowest look, is made larger by the title's own upscaler or ours, and shown. Optionally the
   smoother puts pictures between two real ones (`BAREMETAL_SMOOTH`).

## The game files

A pack holds the ranges of one archive as entries: the original's bytes, or a stream unpacked and packed again with xz or
zstd. The reader (`baremetal-hle/src/modules/gpk.rs`) answers in the original's offsets, so the title never knows. A stream
asked for in packed form is packed again, bit for bit as the original was. Beside a pack may lie layers that fill gaps. The
same reader is compiled for the PC in `tools/gpk-check`, which proves a set against the original.

## The graphics programs

Both folders are looked up by content. A translation's folder is named by the translator's source and the options, a
library by the bytes it was made from and the converter's version. What the phone finds in neither is noted, so that the PC
can make it ([ios.md](ios.md#7-the-graphics-programs)).

## A PC beside the phone, or none

A build may fetch what it lacks from a PC in the owner's private network while the title runs. The test app is built with
`--offline`: it opens no such connection, and what is not on the phone is missing in the picture or waited for
(`BAREMETAL_OFFLINE_GAPS`, `BAREMETAL_OFFLINE_OBJECTS`).

## Crates

| Crate | Role |
|-------|------|
| `baremetal-core` | config, asset-policy guard, logging |
| `baremetal-pe` | read-only PE32+ and import-library analysis |
| `baremetal-loader` | prepare, map, bind and start the title image |
| `baremetal-hle` | console API implementations, host pass-through policy |
| `baremetal-gpu` | D3D12.X objects, command lists and GPU memory → host D3D12 |
| `baremetal-shader` | Xbox shader containers → host shaders |
| `baremetal-formats` | the GPU's texture layouts (sizes, tiling, detiling), BCPack, audio codecs |
| `baremetal-metal` | Metal: buffers, encoders, pipelines, the shader library cache; on the PC the two converting programs |
| `baremetal-backend` | what the GPU host asks of a graphics backend, a stand-in for tests, the smoother |
| `baremetal-platform` | memory, threads and waiting on Apple systems |
| `baremetal-recomp`, `baremetal-rt` | x86-64 to C for arm64, and the runtime that code needs |
| `baremetal-zstd`, `baremetal-inflate` | fast decoders for the packs (Zstandard, libdeflate) |
| `baremetal-pipeline` | converter trait, content-addressed cache |
| `baremetal-game` | title-specific formats, build identities, hooks |
| `apps/baremetal-ios` | the iPhone app |
| `apps/baremetal` | command-line front end, the Mac app |
| `xtask` | asset-policy check, git hooks |
| `tests/fixtures/hle-probe` | a stand-in "title" (our own code) for loader tests |

Everything except `baremetal-game` is platform-level and can be tested with
any Xbox Series title.

## Import resolution

For every `dll!function` the title imports, in order:

1. our implementation in `baremetal-hle::modules` (always wins);
2. the host's own function, if `HostPolicy` allows that DLL;
3. an export of a DLL the title ships beside its executable, mapped like
   the executable (only DLLs neither of the above serves);
4. a generated stub that names the import when called (`--unimplemented
   trap` breaks into the debugger and aborts; `zero` logs once and returns 0).

`LoadLibrary*` of a console-only DLL we implement (e.g. `xgameruntime.dll`)
returns a pseudo handle; `GetProcAddress` on it finds our functions.
`LoadLibrary*` of a title DLL returns its mapped image, mapping it first if
nothing imports it. By name, as by import, a title gets only host DLLs
`HostPolicy` passes through, and `GetProcAddress` on one returns our
override where import binding would.
`QueryApiImpl` hands out our runtime objects by provider and interface id
(`baremetal-hle::modules::xgameruntime` lists the areas); online areas answer
as an offline console. Game saves are files under `BAREMETAL_DATA_DIR`.

Title storage is a drive on the console, and titles build paths on that.
`baremetal-hle::modules::files` binds every path-taking title import
(kernel32 and the C/C++ runtime) and rewrites paths on a virtual drive to
the host folder behind it; persistent local storage is one such drive over
a folder under `BAREMETAL_DATA_DIR`. Other paths reach the host unchanged.

An exe's code reaches its static TLS as slot 0; mapped as a DLL it gets
another slot, so the loader redirects those loads (`baremetal-loader::tls`).
`baremetal run --execute` installs a crash reporter that names faults as
`module+rva` and unwinds the faulting thread's stack
(`baremetal-loader::crash`).

`baremetal census` shows this classification without running anything (it
does not map title DLLs; `baremetal run` without `--execute` does).

## Shaders

`baremetal_shader::ir::build` turns a native program into SSA, one
instruction per machine instruction. `baremetal_shader::structure` then
removes EXEC: lane masks become per-lane booleans, wave-wide mask tests
become per-lane branches, and vector instructions keep a guard only where
a lane can reach them with its EXEC bit clear. `baremetal_shader::range::build`
runs both, again where a bound on the index of a register-relative move
(`v_movrel*`) is proven on the per-lane form, so the move names only the
registers it can reach. `baremetal_shader::resource`
traces each descriptor and scalar memory address to the root parameter it
comes from (table, heap, root descriptor or constant). A descriptor a
waterfall loop reads from the first lane (`v_readfirstlane_b32`) is traced
to the per-lane load or choice that gives each lane its own (a mask's
`v_cndmask_b32`, or an if/else whose arms each set it: traced on the paths
the lanes take, from structurisation), and accessed with a non-uniform heap
index in one pass. `baremetal translate`
runs every shader it finds (containers, SGD5 files) through these and
lists what they cannot handle yet.
