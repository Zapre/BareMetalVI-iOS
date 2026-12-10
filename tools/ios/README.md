# tools/ios: build, package and run the iPhone app from a PC (no Mac, no Apple SDK)

Everything here runs on Windows (and should run on Linux). Nothing from Apple's SDK is used or
stored: system libraries are named in generated link stubs, and the few C declarations builds
need are our own (`sysroot/`).

| File | What it does |
|---|---|
| `ios_env.py` | Runs a command with the cross-build environment: clang, ld64.lld, llvm-ar, `SDKROOT=tools/ios/sysroot`, deployment target 17.0 |
| `link_stubs.py` | Turns the list of symbols a binary imports into `.tbd` stubs, one per system library, classified by name |
| `build_ipa.py` | cargo build of `apps/baremetal-ios` (static library), two-pass link with ld64.lld, bundle, unsigned `.ipa` |
| `sysroot/usr/include` | Minimal hand-written C library declarations (string.h, stdlib.h, stdio.h, math.h, ...) for C compiled for the phone |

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
python tools/ios/build_ipa.py --target-dir D:\port\ios\bmvi\target --out D:\port\ios\bmvi\out
```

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
  Frameworks/*.dylib        lifted title code, from --lift DIR (never from the repository)
```

No `_CodeSignature`, no profile, no entitlements: the signer adds them. The phone test of
2026-12-10 showed this shape installs through the owner's signing service, nested dylib included,
and `zsign -a` (ad-hoc) accepts it on this PC.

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
pymobiledevice3 apps install signed.ipa
pymobiledevice3 apps pull --documents org.baremetalvi.ios baremetal.log .
pymobiledevice3 syslog live
pymobiledevice3 crash pull crashes
pymobiledevice3 mounter auto-mount
pymobiledevice3 developer dvt launch --stream --kill-existing org.baremetalvi.ios
```

Not tested yet: everything after `zsign` needs the phone attached. The bundle id on the phone is
whatever the profile dictates; if the profile is a wildcard the id stays `org.baremetalvi.ios`.
Note that zsign's own archive has no Unix file modes when made on Windows; if an install made
from it fails to start, sign the unpacked `Payload` folder and zip it with `build_ipa.write_ipa`.

## Lifted code in the bundle (agreed layout, see IOS_PORT.md)

iOS loads only code that is inside the signed app. The lifted dylibs therefore go to
`BareMetal.app/Frameworks/` (`build_ipa.py --lift DIR`), each with install name
`@rpath/<file name>`, minimum iOS 17.0, linked against stubs from `link_stubs.py`. The app's
executable has `@executable_path/Frameworks` as an rpath, and the runtime should look for the
lift folder next to the executable (`<bundle>/Frameworks`) before any path under Application
Support. They are game-derived: they never enter this repository and an `.ipa` that contains them
is for the owner's phone only.
