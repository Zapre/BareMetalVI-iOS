# The iPhone app, built on Windows from nothing

This page takes the place [macos.md](macos.md) has in the original project. It goes from an empty PC to the test app on the phone, and then to reading logs and crashes. Folders like `D:/bmvi` are examples. Commands are for Git Bash unless they say otherwise, and `^` at a line's end is for `cmd`.

Everything made here from the game (lifted libraries, packs, converted programs, the `.ipa`) is game data. Keep it outside this repository and give it to nobody.

| Step | Made with | Time, where we measured it |
| --- | --- | --- |
| [1. Tools](#1-tools) | installers | |
| [2. Link stubs and C headers](#2-link-stubs-and-c-headers) | nothing to do | |
| [3. Lift the title](#3-lift-the-title) | `tools/lift-win` | 52 min with 4 jobs (11 December 2026) |
| [4. The package](#4-the-package-ipa) | `tools/ios/package` | 7 min 26 s with 3 jobs, from an empty target folder (25 December 2026) |
| [5. Signing](#5-signing-and-installing) | your signing service | |
| [6. The game files](#6-the-game-files) | `tools/gpk-pack`, `tools/gpk-check` | not measured for the whole game |
| [7. The graphics programs](#7-the-graphics-programs) | two examples of `baremetal-metal` | |
| [8. Settings and the first start](#8-settings-and-the-first-start) | the app | |

## What the phone must be

- **iPhone 17 Pro Max, iOS 27.0.1**: the only one that was tried. The converted graphics programs are made for iOS 26 or newer.
- **Memory.** On that phone an app that may use more memory gets about 6,655 MB (measured 10 December 2026). The phone has 12 GB. We do not expect a phone with 8 GB to work.
- **Address space.** With "extended virtual addressing" one stretch of 64 GB could be reserved (same day). The title's memory needs it.
- **Room.** Our set of packed game files is 121.9 GB, and the running game takes about 5.8 GB more (25 December 2026). The app does not start the title with less than 7,000 MB empty.

## 1. Tools

1. **Git** with Git Bash, and **Visual Studio's C++ build tools** with a Windows SDK (Rust needs its linker for the PC tools).
2. **LLVM 19.1.7**, the official release for Windows: `clang+llvm-19.1.7-x86_64-pc-windows-msvc.tar.xz` from the release page of llvm/llvm-project (tag `llvmorg-19.1.7`, 845 MB). Unpack `bin` and `lib/clang/19/include`. Needed are `clang`, `lld`, `ld64.lld`, `llvm-objdump`, `llvm-nm` and `llvm-readobj`. If the folder is not `C:/Program Files/LLVM/bin`, name it in `BAREMETAL_IOS_LLVM`. Other versions were not tried for a package.
3. **Rust**, with the version pinned in `rust-toolchain.toml`:

   ```bash
   rustup toolchain install 1.98.1
   rustup target add aarch64-apple-ios --toolchain 1.98.1
   rustup component add llvm-tools rustfmt --toolchain 1.98.1
   export PATH="$(rustup run 1.98.1 rustc --print sysroot)/bin:$PATH"
   ```
4. **Python 3.12 or newer** (3.14 was used). For packing: `numpy`, `zstandard` and a libdeflate DLL named in `LIBDEFLATE`. For the cable: `pymobiledevice3`.
5. **Metal Shader Converter for Windows**, which you download from Apple under Apple's terms (4.0.3 was used). Its files may not come into this repository.
6. Three settings for the tools:

   | Name | What |
   | --- | --- |
   | `BAREMETAL_IOS_LLVM` | the `bin` folder of LLVM |
   | `BAREMETAL_IOS_WORK` | a folder for logs, the link's key and other files of your own (default `BareMetalVI-iOS-work` in your home folder) |
   | `CARGO_TARGET_DIR` | where cargo builds; put it on a drive with room |

Does it all fit together? This compiles the whole workspace for the phone, without linking and without the game:

```bash
python tools/ios/ios_env.py cargo check --workspace --target aarch64-apple-ios -j 3
```

## 2. Link stubs and C headers

Apple's SDK exists only for the Mac, and its files may not be here. Two things stand in for it:

- **Stubs.** `tools/ios/build_ipa.py` links the app twice. The first time every unknown name is allowed, and the list of what is missing is the list of what iOS must give. `tools/ios/link_stubs.py` writes small `.tbd` files from it, one for each system library, and the second link is strict. A name that fits no rule stops the build, because in the wrong library it would only fail on the phone.
- **Headers.** `tools/ios/sysroot` holds our own declarations of the few C functions the lifted code and some crates use. They are no copy of Apple's.

There is nothing to do by hand. [tools/ios/README.md](../tools/ios/README.md) has the details.

## 3. Lift the title

iOS runs only code that was signed with the app. The title's x86-64 programs are therefore turned into C and compiled for arm64 on the PC:

```bat
set BAREMETAL_RENDER_SCALE=0.5
set BAREMETAL_LIFT_ABI_SPILL=1
set BAREMETAL_LIFT_WRITE_SPILL=1
python tools\lift-win\lift_win.py "<game folder>" D:\bmvi\lift-work\lift --jobs 4 --dist D:\bmvi\lift-work\dist
```

The game folder is the one with the title's `.exe`, and it is only read. The result is 18 libraries in `dist`, 561 MiB when we measured (11 December 2026). The render scale is baked in; a different one needs another lift.

**Then repair the garbage collector. Every lift with `BAREMETAL_LIFT_ABI_SPILL` needs it**, or the app can crash while a save loads:

```bat
python tools\lift-win\gc_patch.py <lift>\<stem> <lift>\input\<stem>.exe D:\bmvi\lift-work\gc
python tools\lift-win\rebuild.py D:\bmvi\lift-work\gc-build D:\bmvi\lift-work\dist D:\bmvi\lift-work\dist-gc ^
    --units <lift>\<stem> --units D:\bmvi\lift-work\gc --reuse <lift>
```

`<lift>` is `D:\bmvi\lift-work\lift` and `<stem>` the name of the title's main program without `.exe`, in lower case. More patches of our own can go in as further `--units` folders: a cheaper sound mixer, a streaming thread that waits instead of spinning (the setting `BAREMETAL_STREAM_WAIT_MS` needs it), and long steps of the world (`BAREMETAL_WORLD_STEP_MS` over 100 needs it). [tools/lift-win/README.md](../tools/lift-win/README.md) explains each, with its check. The test app has all of them.

## 4. The package (.ipa)

```bash
cp tools/ios/package/package.example.toml tools/ios/package/package.toml   # set your folders
python tools/ios/package/package.py build --dry-run                        # what it would do, what is missing
python tools/ios/package/package.py build
```

The result is `BareMetalVI-<build>.ipa`, unsigned, with a receipt: commit, SHA-256 of the package, the program and each library. The build then checks the package: arm64 for iOS, all libraries there, no settings, logs or folder names of the PC inside, every setting known. The app is an **offline** build: it reads its files on the phone only. On 25 December 2026 this made and passed a whole package from this repository (205,207,377 bytes); it was not installed.

A new library needs no new program: `package.py repack` exchanges it in a finished package. [tools/ios/package/README.md](../tools/ios/package/README.md) has more.

The app's own code can be compiled with a profile, which the installed test app was. That is optional and described in [tools/ios/host-profile](../tools/ios/host-profile/README.md); the program that ran the measured parts on the PC to make that profile is not in this repository.

## 5. Signing and installing

The package has no signature. Whatever signs it (a signing service, or your own developer account with a tool that signs on Windows) must put these two entitlements in:

- `com.apple.developer.kernel.increased-memory-limit`
- `com.apple.developer.kernel.extended-virtual-addressing`

Ask before you pay for a service. The app's identifier is `org.baremetalvi.app` in the example settings. A service may change it, and iOS takes an update only from the same signer. Another identifier or signer gives a second app beside the first, with an empty folder of its own: **never delete the old app before its files, above all your saves, have been moved**.

Keep certificates, profiles and passwords out of this repository. `.gitignore` has the usual names, but look yourself.

## 6. The game files

The app reads packs, not the game's archives. [tools/gpk-pack/README.md](../tools/gpk-pack/README.md) has the commands and says how our own, smaller set differs. In short:

```bash
python tools/gpk-pack/pack.py "<game folder>" D:/bmvi/packs --jobs 8
python tools/gpk-pack/make_set.py --game "<game folder>" --packs D:/bmvi/packs --out D:/bmvi/set --check <gpk_check.exe>
```

A pack counts only with its marker (`<pack>.gpk.done`) beside it. `whole_check` in [tools/gpk-check](../tools/gpk-check/README.md) says whether a set is the whole game.

What the app expects in its folder (Files app, "On My iPhone", the app's name):

| Folder or file | What |
| --- | --- |
| `game/` | the title's loose files: programs, libraries, `MicrosoftGame.config` |
| `bootpack/` | the packs, in the same tree as the game, each with its `.done` |
| `library-cache/` | converted graphics libraries (step 7) |
| `translations/` | translated graphics programs (step 7) |
| `baremetal.env` | the settings (step 8) |

Ways to get them there:

- **Cable:** `python -m pymobiledevice3 apps push <bundle id> <file or folder> <place>`, with places like `Documents/bootpack`, or the "Apple Devices" app of Windows, under Files.
- **A private network:** a build without `--offline` fetches from `tools/ios/transfer_server.py` over Tailscale, goes on where it stopped and compares every file. This is how our first files reached the phone.
- **Later changes:** [tools/phone-swap](../tools/phone-swap/README.md) exchanges single packs over the cable, reads each back and can undo it.

Films can be converted for the phone's video hardware ([films.md](films.md)) and sounds packed smaller ([tools/sound-pack](../tools/sound-pack/README.md)). Both are optional.

## 7. The graphics programs

The title brings graphics programs for the console. A Mac translates and converts them while the title runs. Apple's converter does not exist for iOS, so for the phone this happens on the PC, in two steps with two folders:

1. **Translate** (console code to DXIL). The phone can do this itself, but slowly. The PC does it ahead of time:

   ```bash
   cargo run --release -p baremetal-metal --example translation_map -- <containers> \
       --out D:/bmvi/map --env tools/ios/package/debug-settings.txt -j 3
   ```

   Copy the folder it prints, with that name, to `Documents/translations` on the phone. The name is made from the translator's source and from the settings that change its output. This repository with `debug-settings.txt` gives `a5bcc21b3d8580c7` (tried on 25 December 2026), the folder the test app reads. **Any edit under `crates/baremetal-shader`, and some settings, give another name, and the phone then starts from nothing.**

2. **Convert** (DXIL to a Metal library), with Apple's converter:

   ```bash
   cargo run --release -p baremetal-metal --example prebake -- <containers> \
       --converter "<folder>/metalirconverter.dll" --out D:/bmvi/library-cache -j 3
   ```

   Copy the folder to `Documents/library-cache`. The head of [prebake.rs](../crates/baremetal-metal/examples/prebake.rs) has the forms for mesh programs, pairs and dual blending. The phone never asks for a mesh program that was converted alone, so those need `--pairs <log> --mesh`.

**Where the containers come from.** They are the console programs as the title hands them over, and they are game data. The app keeps each one it meets, in a folder `containers` of its shader cache. What it had no library for it notes in `Documents/library-cache/missing`. So the way from nothing is a round: play, fetch `missing` from the phone, run `prebake -- --misses <folder> --converter <dll>`, copy the new libraries back, play again. Until a program is there, what it draws is not drawn. With the private network the PC answers such a miss while the title runs ([tools/ios/README.md](../tools/ios/README.md)).

## 8. Settings and the first start

1. Copy `tools/ios/package/debug-settings.txt` to the app's folder as `baremetal.env`. Each line is `NAME=VALUE`; [switches.md](switches.md) explains every name. The file is read at each start.
2. Open the app and tap **Checks**. It lists what is missing.
3. Tap **Boot**. The first start is slow, because the phone still compiles its pipelines.
4. The log is on the start page and in `logs/baremetal.log`.

A file named `autoboot` in the app's folder starts the title without a tap, once the checks have passed. After a run that ended badly the app starts nothing by itself.

Do not leave a frozen or finished run open: the phone gets hot for nothing. If nothing on the phone reacts any more, restart it.

## Logs, measuring and crashes

- **The log** says at each start how the last run ended: it crashed, ended itself, was closed, or was most likely ended by iOS for memory. If that line speaks of memory, still search the log for `FATAL` and `unhandled`: a crash of the title can look like it.
- **Over a cable:** [tools/ios/usb](../tools/ios/usb/README.md). `capture.py run --seconds 300 --set NAME=VALUE` starts a run with other settings, closes it, takes the logs and prints a summary. `report.py` reads a log without a phone. `trace.py` records threads, power and the graphics load.
- **How to compare.** The phone slows down as it warms up. Measure in turns (base, change, base) at one place, and give place, build, settings and time. A number from one run each says little.
- **Crash reports.** iOS gives the app its own reports (`logs/metrickit-*.json`), usually at the next start. `tools/lift-win/check/metrickit_profile.py` puts names to them, from the program and the lifted libraries of the same build. Keep both for every package you install.
- **On the PC, without the phone:** `tools/shader-replay` runs one graphics program on the PC's graphics card, `tools/pool-replay` plays a recorded memory trace, `tools/gpk-check` and `tools/film-check` read game files with the app's own code, and `tools/lift-win/check` runs lifted functions.

## Tests

```bash
cargo xtask policy                       # nothing of the game, no binaries
cargo xtask switches --check             # every switch has its row
python tools/ci/format_check.py          # rustfmt, all but the listed files
bash tools/ci/rust-tests.sh              # needs no game and no graphics card
bash tools/ci/python-tests.sh
cargo test -p baremetal-shader --features host -j 3   # needs Direct3D 12 with shader model 6.6
```

`baremetal-gpu` and its tests also build and run on Windows (`cargo test -p baremetal-gpu`), against a stand-in for Metal. `baremetal-metal` has parts that run there too. What needs Metal itself runs on the phone, from **Checks**.

## What is still missing

For somebody who clones this and has the game, these are the gaps we know of:

1. **Nobody has done it from nothing.** Every step ran on our PC, but never all of them in a row on a clean one.
2. **The first graphics programs.** A new phone starts without any and has to collect them in rounds (step 7). Ours come from weeks of runs and are game data, so they cannot be here.
3. **The small set of packs.** `pack.py` makes a lossless set, larger than ours, and its size for the whole game is not known. The packer that leaves out large texture levels and the program that finds them are not here, because they rest on tables read from the game.
4. **The compile profile** of the test app. Without it the app's own code is a little slower; by how much was not measured for this package.
5. **The live tool** that changed the title's own numbers in a running game. It fits one build of the game and one of the app, and it could not be tested without a phone.
6. **GitHub's runners.** The workflow in `.github` ran there for `main` on 25 December 2026 and passed. It does not build a package.
7. **Other phones**, other versions of iOS and other signing services.
