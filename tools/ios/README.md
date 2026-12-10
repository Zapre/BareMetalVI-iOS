# tools/ios: build, package and run the iPhone app from a PC (no Mac, no Apple SDK)

Everything here runs on Windows (and should run on Linux). Nothing from Apple's SDK is used or
stored: system libraries are named in generated link stubs, and the few C declarations builds
need are our own (`sysroot/`).

| File | What it does |
|---|---|
| `ios_env.py` | Runs a command with the cross-build environment: clang, ld64.lld, llvm-ar, `SDKROOT=tools/ios/sysroot`, deployment target 17.0 |
| `link_stubs.py` | Turns the list of symbols a binary imports into `.tbd` stubs, one per system library, classified by name |
| `build_ipa.py` | cargo build of `apps/baremetal-ios` (static library), two-pass link with ld64.lld, bundle (lifted code, data folders), unsigned `.ipa` |
| `device.py` | the phone over USB (pymobiledevice3): install, push data into Documents, pull logs and shader misses back |
| `sysroot/usr/include` | Minimal hand-written C library declarations (string.h, stdlib.h, stdio.h, math.h, ...) for C compiled for the phone; the lifted code's build uses the same set |

## One-time setup on the PC

1. **LLVM 19** (clang, ld64.lld). On this PC it is unpacked in `D:\port\ios\toolchain` (official
   LLVM 19.1.7 release, steps in `D:\port\ios\README.md`). Elsewhere set `BAREMETAL_IOS_LLVM` to
   its `bin` folder.
2. **Rust target and archiver**, for the toolchain pinned in `rust-toolchain.toml`:

   ```
   rustup target add aarch64-apple-ios --toolchain 1.98.1
   rustup component add llvm-tools --toolchain 1.98.1
   ```

## Check and build

```
python tools/ios/ios_env.py cargo check --workspace --target aarch64-apple-ios -j 4
python tools/ios/build_ipa.py --target-dir D:\port\ios\bmvi\target --out D:\port\ios\bmvi\out ^
    --lift D:\port\bmvi-lift\lift ^
    --data library-cache=D:\port\bmvi-data\metal-cache-tests ^
    --blob-mb 1300
```

| Option | Effect |
|---|---|
| `--lift DIR` | every lifted dylib of DIR goes to `Frameworks/`, flat. DIR may be the lift folder itself (`rt/librt.dylib`, `<stem>/lib<stem>.dylib`) or a flat `--dist` folder |
| `--data NAME=DIR` | DIR is shipped as `data/NAME` in the bundle; at first launch the app copies it to `Documents/NAME` (a clone on the phone: no time, no extra space). Repeat a NAME to merge folders |
| `--blob-mb N` | adds `Frameworks/libblob.dylib`, N MiB of generated NOP code, for the check "does the phone accept and page an image as large as the main executable's lift". Leave it out once the real lift is in the bundle |
| `--features F`, `-j N` | passed to cargo |

Use your own `--target-dir` when several people share this working copy: cargo holds a lock on
the target folder for the whole build.

`build_ipa.py` writes `<out>/BareMetal.ipa` (unsigned), `<out>/imports.txt` (every system symbol
the app imports) and `<out>/stubs/*.tbd`.

Why `ios_env.py` and not `.cargo/config.toml`: a build script that compiles C (blake3's NEON file)
asks the `cc` crate for a compiler and an SDK path; on a Mac that is `xcrun`. Here `SDKROOT` points
at `tools/ios/sysroot`, and that must not leak into macOS builds, which a `[env]` entry would do.

## How linking works without the SDK

The app crate is a static library with a C `main`. `ld64.lld` links it twice:

1. with `-undefined dynamic_lookup`, so that every symbol the system must provide stays undefined;
   `llvm-nm -u` on the result is then the exact import list (after dead-stripping);
2. strictly, against stubs generated from that list.

`link_stubs.classify()` decides the library of each symbol from its name (`_MTL*` Metal, `_UI*`
UIKit, `_objc_*` libobjc, C names libSystem, ...). A symbol no rule places stops the build. That
is deliberate: a symbol filed under the wrong library links here and fails at launch on the phone.
Objective-C classes are looked up by name at run time (objc2's default), so they do not appear as
link symbols at all.

The lifted title code (dylibs built by the lifter owner) uses the same stubs: run
`link_stubs.py --out DIR symbols.txt` on its import list.

## The bundle

```
Payload/BareMetal.app/
  BareMetal                 arm64, minimum iOS 17.0, linker ad-hoc signature (replaced by the signer)
  Info.plist                bundle id org.baremetalvi.ios, scene manifest (BMSceneDelegate), file sharing on
  AppIcon60x60@2x.png, @3x.png, PkgInfo
  Frameworks/librt.dylib, lib<stem>.dylib    lifted title code, from --lift (never from the repository)
  Frameworks/libblob.dylib                   optional generated code for the size check
  data/<name>/...                            from --data; copied to Documents/<name> at first launch
```

No `_CodeSignature`, no profile, no entitlements: the signer adds them. The phone test of
2026-12-10 showed this shape installs through the owner's signing service, nested dylib included.
`zsign -a` (ad-hoc) on this PC accepts the bundle with all 17 lifted dylibs and a 1.3 GB generated
library (5 s). The lifted dylibs have no signature slot of their own (they are linked without
`-adhoc_codesign`); zsign adds one.

## What the app does

| Button | Stage |
|---|---|
| **Checks** (also runs by itself at launch, unless the last run did not end in order) | copies bundle data to Documents; inventory of what is on the phone; Metal device values and 3 s of frames through the layer; the GPU host's device report and constructor; the GPU tests (`baremetal_metal::selftest::run`) over `Documents/library-cache`; memory checks through `baremetal_platform::mem` (reservation, commit/protect, a page pool mapped twice over the reservation, a walked fixed address, the title's 6.1 GiB pool, address space left, a 16 GiB sparse file from tmp mapped twice); every lifted dylib loaded; the large generated library loaded and paged; one lifted function called (the lifter's `lift_check`, only when a boot is not possible anyway, because the runtime can serve one main image per process) |
| **Boot** (starts by itself after passing checks if `Documents/autoboot` exists) | `baremetal_hle::launch::start` with the app's `CAMetalLayer`, `Documents` as the data root, `Documents/game` as the title folder and the bundle's `Frameworks` as the lift folder; waits for the title and logs how it ended |
| **Share log** | the share sheet for `Documents/logs/baremetal.log` |
| **Share zip** | writes `Documents/logs/*`, `Documents/library-cache/missing/*` and the two settings files into one zip and opens the share sheet for it: the way back for shader misses without a cable |
| **Up Down Left Right Enter Esc** | one live key each for the running title (`BAREMETAL_KEYS_FILE`), until controllers are wired |

Every log line is written to the file at once. `Documents/logs/state.txt` names the stage in
progress; if a stage is still named there at the next launch, the app says that the last run did
not finish it (killed by iOS, crashed or closed) and starts nothing by itself.

Before any thread starts, `main` reads `Documents/baremetal.env` (the owner's switches) and then
sets what is still unset: the GPU side's phone defaults (`crates/baremetal-metal/ios/phone-defaults.txt`),
`BAREMETAL_MSC_PREBUILT=Documents/library-cache`, `BAREMETAL_GPK_DIR` / `BAREMETAL_GPK_GAME` when a
pack folder is there, Enter every 2 s from 4 s to 80 s (`BAREMETAL_KEYS`, as upstream's launcher),
and the live key file.

## Folders on the phone

| Folder | What | How it gets there |
|---|---|---|
| `Documents/logs` | log, previous log, state, live keys | written by the app |
| `Documents/game` | the title's loose files: executable, DLLs, `MicrosoftGame.config` | `--data game=DIR` or `device.py push game=DIR` |
| `Documents/bootpack` | packed title data (GPK2) | `--data bootpack=DIR` or `device.py push bootpack=DIR` |
| `Documents/library-cache` | Metal libraries converted on the PC, with `PREBUILT`; the app writes `missing/` inside | `--data library-cache=DIR` or `device.py push library-cache=DIR` |
| `Documents/baremetal.env`, `baremetal.toml`, `autoboot` | settings the owner may add | Files app, or `device.py push` |
| `Documents/runtime-seeds.txt` | functions the lift missed, for the next lift | written by the runtime |

## Getting data onto the phone: two routes

| | (a) inside the `.ipa` (`--data`) | (b) over USB (`device.py push`) |
|---|---|---|
| Owner's effort | none beyond the usual sign and install | once: install Apple Devices, trust the PC |
| Size of each sideload | lifted code + all data: about 3 to 4 GB, uploaded to the signing service every time anything changes | lifted code only (the app with the 16 DLLs is 17 MB; the main executable's lift adds about 1.3 GB of code) |
| Changing data (a new shader library set after a miss round, a rebuilt pack) | a full re-sign and reinstall | one push, no re-sign: the app keeps Documents across updates |
| Getting misses back | Share zip | `device.py pull`, or Share zip |
| Risk | unknown upload limit and time at the signing service; an archive over 4 GB needs zip64, which installers may not read | pymobiledevice3 against iOS 27 is untested here |

Recommendation: **(b) for everything that is data**, with (a) kept working as the fallback for a
first run before the cable is set up. The miss loop is what decides it: every round of it would
otherwise be a multi-gigabyte upload.

## Signing and the device loop from Windows

Two tools, both installed under `D:\port\ios\devtools` on this PC (outside the repository):

| Tool | Source | Licence | Use |
|---|---|---|---|
| zsign 1.1.3 | github.com/zhlynn/zsign release `zsign-windows-x64.zip`, SHA-256 checked against the release's `SHA256SUMS.txt` | MIT | sign an `.ipa` locally |
| pymobiledevice3 11.75.0 | PyPI, in its own venv | GPL-3.0 | install, file push/pull, syslog, crash reports, launch |

What works today without the phone: both tools run; `zsign -a` re-signs the probe app's bundle;
`pymobiledevice3 doctor` reports one missing piece, the USB service (below).

### What only the owner can do (once)

1. **Install Apple's device support**: the "Apple Devices" app from the Microsoft Store (or iTunes
   for Windows from apple.com). It brings the USB driver and the service pymobiledevice3 talks to.
   Check: `pymobiledevice3 doctor` no longer says "usbmux daemon not reachable".
2. **Connect and trust**: plug the phone in, unlock it, tap Trust, enter the passcode.
   Check: `pymobiledevice3 usbmux list` shows the phone.
3. **Developer Mode** on the phone (Settings, Privacy & Security, Developer Mode), if it is not
   already on. Launching with console output and mounting the developer disk image need it.
4. **Signing files, if the signing service lets you download them**: the certificate with its
   private key (`.p12`) and the provisioning profile (`.mobileprovision`) that lists this phone.
   Put them in `D:\port\ios\signing\` (never in a repository). Then convert the `.p12` once, so
   that no password has to be stored or typed by anyone else:

   ```
   openssl pkcs12 -in cert.p12 -nodes -nocerts -out key.pem
   openssl pkcs12 -in cert.p12 -nokeys -out cert.pem
   ```

   (You type the `.p12` password yourself; nothing else needs it afterwards.)
   If the service does not hand these out, keep uploading the `.ipa` to it as before: the build
   and everything else here still work.

### The loop, once those are done

```
set S=D:\port\ios\signing
D:\port\ios\devtools\zsign\bin\zsign.exe -k %S%\key.pem -c %S%\cert.pem -m %S%\profile.mobileprovision -o signed.ipa BareMetal.ipa
python tools/ios/device.py install signed.ipa
python tools/ios/device.py push game=<loose files> bootpack=D:\port\bootpack library-cache=D:\port\bmvi-data\metal-cache-boot
python tools/ios/device.py launch
python tools/ios/device.py pull D:\port\ios\from-phone
```

Not tested yet: everything after `zsign` needs the phone attached. The bundle id on the phone is
whatever the profile dictates (`device.py apps` lists it; pass `--bundle-id`). zsign's own archive
has no Unix file modes when made on Windows; if an install made from it fails to start, sign the
unpacked `Payload` folder and zip it with `build_ipa.write_ipa`.

## Lifted code in the bundle (agreed layout, see IOS_PORT.md)

iOS loads only code that is inside the signed app. The lifted dylibs therefore go to
`BareMetal.app/Frameworks/` (`build_ipa.py --lift DIR`), each with install name
`@rpath/<file name>`, minimum iOS 17.0, linked against stubs from `link_stubs.py`. The app's
executable has `@executable_path/Frameworks` as an rpath, and the runtime should look for the
lift folder next to the executable (`<bundle>/Frameworks`) before any path under Application
Support. They are game-derived: they never enter this repository and an `.ipa` that contains them
is for the owner's phone only.
