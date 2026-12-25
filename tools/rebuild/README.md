# The builder: your own game in, the iPhone version out

This folder is the source of the program that makes the iPhone version from your own, unchanged copy of the game on a
Windows PC. It works in four steps:

| Step | Source | State on 25 December 2026 |
| --- | --- | --- |
| 1. Select the game's folder, check version, room and every file | `whole.py`, `window/`, `rebuild.py` | the text way of `rebuild.py` works; the window opens, but does not start a run until the two one-click steps below are there |
| 2. Recompile: translate the game's program from x86-64 to ARM | [`tools/lift-win`](../lift-win/README.md), `crates/baremetal-recomp` | works as single commands, see below; the one-click step (`arm_program.py`) is not in here yet |
| 3. Make the game files for the phone | `rebuild.py`, `pack/`, `make_set.py` | 17 whole archives came out byte-equal to the finished set; all 79 in one go were never run |
| 4. Make the app package | [`tools/ios/package`](../ios/package/README.md) | works for the test app; the one-click step (`app_package.py`) is not in here yet |

No game file, no translated game code, no film and no app is in this repository.

## What you need

- The PC version of the game, 1.0.2.1, unchanged. You bring your own copy.
- Windows 10 or 11, 64 bit, 130 GB of free room for the game files.
- Rust (`rust-toolchain.toml` names the version), LLVM 19.1.7 with `clang` and `ld64.lld`, Python 3.
- Python packages. Other versions give other bytes: round 1 numpy 2.5.5, zstandard 0.26.0, deflate 0.9.0; round 2
  numpy 2.4.3, zstandard 0.25.0.
- For `pack/bcert`: Visual Studio 2022 with C++ and the source of
  [bc7enc_rdo](https://github.com/richgel999/bc7enc_rdo).
- An iPhone and a signing service, see the main README.

## Recompile the game's program

Set `BAREMETAL_IOS_LLVM` to the `bin` folder of LLVM, then name the folder of your game:

```powershell
$env:BAREMETAL_RENDER_SCALE = "0.5"
$env:BAREMETAL_LIFT_ABI_SPILL = "1"
$env:BAREMETAL_LIFT_WRITE_SPILL = "1"
python tools\lift-win\lift_win.py "D:\Games\YourGame" D:\lift --jobs 4 --dist D:\lift-dist
```

This reads the game's program and its libraries, writes them as C, compiles them for ARM and links them.
It took 52 minutes with 4 jobs (measured on 11 December 2026). `D:\lift-dist` then holds the libraries for the app.

The scripts beside it put this project's repairs and quicker forms into the translated units. They work on the units
made from your copy and stop when the game's version is another one: `tighten.py`, `stream_patch.py`, `sound_patch.py`,
`hot_patch.py`, `gc_patch.py`, `crt_patch.py`. `rebuild.py` in the same folder compiles the changed units and links again.
Each explains itself with `--help` or at its top. **The libraries of our own app were made in several rounds of these.
That one command chain gives exactly the same libraries has not been proved yet.** Take `gc_patch.py` in any case: without
it the game can crash.

## Make the game files

`rebuild.py` is the program behind "Rebuild the game files.cmd". It needs a prepared folder around it (Python, packages,
the small programs, the lists), which `gather.py` puts together:

```powershell
python tools\rebuild\build_tools.py D:\builder-tools --port D:\port
python tools\rebuild\gather.py --help
python tools\rebuild\rebuild.py --help
```

`gather.py` and `build_tools.py` still expect the folders of the PC they were written on (`--port`). The scripts they
collect lie in `pack/`, so nothing of ours is missing, but **from this repository alone the folder cannot be put together
yet.** These parts cannot come from here:

| Missing | Why |
| --- | --- |
| lists of streams, sounds and map order | they were taken from the game's files and from recorded runs |
| films in AV1, prepared graphics (`finished`) | they are made from the game, and the graphics need Apple's converter |
| Python, its packages, `opus.dll`, `libdeflate.dll` | programs of others, with their own licences |

## Files

| Path | What it is |
| --- | --- |
| `whole.py`, `stand_in.py`, `test_whole.py` | all steps in one run; stand-ins for steps that are missing; tests |
| `window/`, `build_window.py` | the window with "Select your game folder", and how it is built |
| `rebuild.py`, `HOW IT WORKS.md`, `READ ME FIRST.txt` | the game files; how; the page for the person who uses it |
| `pack/stage1`, `pack/stage2` | the two rounds of packing |
| `pack/ttsynth/halfpack`, `pack/bcert` | pictures at half size |
| `gather.py`, `build_tools.py`, `prove.py`, `test_rebuild.py` | puts the folder together; small programs; proofs; tests |
| `apps/baremetal-setup-pc` | "BareMetal VI Setup", copies the finished files to the iPhone |

## The compiled programs

The Releases page has them as a zip: "BareMetal VI Rebuild.exe" (the window, a preview) and "BareMetal VI Setup.exe"
(copies finished files to the iPhone). Make them yourself:

```powershell
python tools\rebuild\build_window.py D:\builder-out
cargo build --release -p baremetal-setup-pc
```

The window needs the folders `tools` and `finished` beside it.

Licence: GPL-3.0, as the whole repository. This is a fork of [BareMetalVI](https://github.com/BareMetalVI/BareMetalVI).
