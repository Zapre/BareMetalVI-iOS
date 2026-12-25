#!/usr/bin/env python3
r"""Build the iPhone app on a PC with no Mac and no Apple SDK: unsigned BareMetal.ipa.

    python tools/ios/build_ipa.py [--out DIR] [--target-dir DIR] [--features F] [-j N] [--lto fat|whole|off] [--host-profile FILE]
                                  [--lift DIR ...] [--data NAME=DIR ...] [--blob-mb N]
                                  [--offline] [--link-key FILE] [--server HOST[:PORT]] [--server-fallback ADDRESS]

1. cargo builds `baremetal-ios` for aarch64-apple-ios as a static library (tools/ios/ios_env.py sets
   the compiler, archiver and header root). By default with one codegen unit per crate (`--lto off`:
   the workspace's plain release profile): the release profile, overridden for this build only, so the
   repository's Cargo.toml and the PC tools built in the same target folder are unchanged.
2. ld64.lld links it once with undefined symbols allowed; what remains undefined is exactly what the
   app imports from the system. tools/ios/link_stubs.py turns that list into .tbd stubs.
3. ld64.lld links again, strictly, against the stubs: the app executable, with the linker's ad-hoc
   signature (a re-signer replaces it).
4. Payload/BareMetal.app is assembled and zipped with Unix permissions: Info.plist, icons,
   Frameworks/*.dylib from --lift (lifted title code: a flat folder, or one folder per image as the
   lift leaves them), data/NAME/ from each --data NAME=DIR (the app copies it to Documents/NAME at
   first launch; the same NAME may be given twice to merge folders), and with --blob-mb a generated
   code library of that size (NOPs) for the "does the phone take an image this large" check.
Pass --offline to force local reads and skip link setup even if a key file exists.
Otherwise the key file made by `transfer_server.py --new-key` (default
<BAREMETAL_IOS_WORK>/key.txt) is baked into the app, with the server's name (default port-pc) and
a numeric fallback address (default: this PC's tailnet address). Without a key file the app is
built with no link and uses local data. The builder discards inherited link settings.
Lifted code, packs and shader libraries are game-derived: an .ipa that holds them is for the
owner's phone only and never goes anywhere else.
The result is unsigned: sign it with the owner's signing service, or locally with zsign (README).
"""
import argparse
import hashlib
import plistlib
import re
import shutil
import struct
import subprocess
import sys
import time
import zipfile
import zlib
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import ios_env
import link_stubs

REPO = ios_env.REPO
APP_NAME = "BareMetal"
BUNDLE_ID = "org.baremetalvi.ios"
MIN_OS = ios_env.MIN_OS
SDK_VERSION = "17.0"  # recorded in LC_BUILD_VERSION; no SDK is used


def run(args, **kw):
    args = [str(a) for a in args]
    print("  $", " ".join(args))
    return subprocess.run(args, check=True, creationflags=getattr(subprocess, "BELOW_NORMAL_PRIORITY_CLASS", 0), **kw)


def lld(env, args, cwd):
    exe = ".exe" if sys.platform == "win32" else ""
    run([ios_env.llvm_bin() / f"ld64.lld{exe}", "-arch", "arm64", "-platform_version", "ios", MIN_OS, SDK_VERSION, *args],
        env=env, cwd=cwd)


def undefined(env, binary: Path):
    exe = ".exe" if sys.platform == "win32" else ""
    out = subprocess.run([str(ios_env.rust_llvm_tools() / f"llvm-nm{exe}"), "-u", "-j", str(binary)],
                         check=True, capture_output=True, text=True, env=env).stdout
    return [s.strip() for s in out.splitlines() if s.strip()]


def png(size: int) -> bytes:
    """A plain generated icon (dark tile, three bars); RGB, no alpha."""
    rows = bytearray()
    for y in range(size):
        rows.append(0)
        for x in range(size):
            u, v = x / size, y / size
            r, g, b = 16, 18, 24
            if 0.2 <= u < 0.8 and any(lo <= v < lo + 0.12 for lo in (0.24, 0.44, 0.64)):
                r, g, b = 230, 232, 236
            rows += bytes((r, g, b))

    def chunk(tag, data):
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data))

    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", size, size, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(bytes(rows), 9)) + chunk(b"IEND", b""))


def info_plist(build_id: str, bundle_id: str = BUNDLE_ID, name: str = APP_NAME) -> dict:
    return {
        "CFBundleDevelopmentRegion": "en",
        "CFBundleExecutable": APP_NAME,
        "CFBundleIdentifier": bundle_id,
        "CFBundleInfoDictionaryVersion": "6.0",
        "CFBundleName": APP_NAME,
        "CFBundleDisplayName": name,
        "CFBundlePackageType": "APPL",
        "CFBundleShortVersionString": "0.1.0",
        "CFBundleVersion": build_id,
        "CFBundleSupportedPlatforms": ["iPhoneOS"],
        "DTPlatformName": "iphoneos",
        "MinimumOSVersion": MIN_OS,
        "LSRequiresIPhoneOS": True,
        "UIDeviceFamily": [1],
        "UIRequiredDeviceCapabilities": ["arm64", "metal"],
        # Documents (log, title data) shows up in the Files app and in file sharing over USB.
        "UIFileSharingEnabled": True,
        "LSSupportsOpeningDocumentsInPlace": True,
        "UILaunchScreen": {},
        "UISupportedInterfaceOrientations": [
            "UIInterfaceOrientationPortrait", "UIInterfaceOrientationLandscapeLeft", "UIInterfaceOrientationLandscapeRight"],
        "CADisableMinimumFrameDurationOnPhone": True,  # allow 120 Hz presentation
        # Game Mode (iOS 18.6 and later): less background work beside the game while it is on screen.
        "LSSupportsGameMode": True,
        "GCSupportsGameMode": True,
        "LSApplicationCategoryType": "public.app-category.games",
        "GCSupportsControllerUserInteraction": True,
        "GCSupportedGameControllers": [{"ProfileName": "ExtendedGamepad"}],
        "UIApplicationSceneManifest": {
            "UIApplicationSupportsMultipleScenes": False,
            "UISceneConfigurations": {
                "UIWindowSceneSessionRoleApplication": [{
                    "UISceneConfigurationName": "Default",
                    "UISceneDelegateClassName": "BMSceneDelegate",
                }],
            },
        },
        "CFBundleIcons": {"CFBundlePrimaryIcon": {"CFBundleIconFiles": ["AppIcon60x60"]}},
        # The link to the PC is plain TCP inside a private (VPN) network, encrypted by the app itself.
        # Plain sockets are outside App Transport Security; the keys are here so that a later move to
        # the system's HTTP stack, or a prompt for local network access, does not need a new look.
        "NSLocalNetworkUsageDescription": "Fetches the app's data from, and sends its logs to, the owner's own PC on their private network.",
        "NSAppTransportSecurity": {
            "NSAllowsLocalNetworking": True,
            "NSExceptionDomains": {"port-pc": {"NSExceptionAllowsInsecureHTTPLoads": True, "NSIncludesSubdomains": True}},
        },
    }


MIB_INSNS = 1024 * 1024 // 4


def write_blob(env, work: Path, out: Path, mib: int, stubs: Path):
    """A dylib of `mib` MiB of NOPs with a function at every MiB that returns its index."""
    exe = ".exe" if sys.platform == "win32" else ""
    src = work / "blob.s"
    lines = ["\t.section __TEXT,__text,regular,pure_instructions", "\t.globl _blob_start", "\t.globl _blob_end",
             "\t.p2align 14", "_blob_start:"]
    for i in range(mib):
        lines += [f"\tmov w0, #{i}", "\tret", f"\t.fill {MIB_INSNS - 2}, 4, 0xd503201f"]
    lines += ["_blob_end:", "\tret", ""]
    src.write_text("\n".join(lines), newline="\n")
    run([ios_env.llvm_bin() / f"clang{exe}", f"--target=arm64-apple-ios{MIN_OS}", "-c", src, "-o", work / "blob.o"], env=env)
    lld(env, ["-adhoc_codesign", "-headerpad", "0x4000", "-dylib", "-install_name", "@rpath/libblob.dylib",
              "-o", out.name, work / "blob.o", stubs / "libSystem.tbd"], cwd=out.parent)
    (work / "blob.o").unlink()
    src.unlink()


def lifted_dylibs(lift: Path):
    """The dylibs of a lift folder: flat (`--dist`), or `rt/librt.dylib` and `<stem>/lib<stem>.dylib`."""
    found = sorted(lift.glob("*.dylib")) + sorted(lift.glob("*/lib*.dylib"))
    names = [p.name for p in found]
    dup = {n for n in names if names.count(n) > 1}
    if dup:
        sys.exit(f"--lift: the same dylib twice in {lift}: {sorted(dup)}")
    return found


def has_signature_slot(env, dylib: Path) -> bool:
    exe = ".exe" if sys.platform == "win32" else ""
    out = subprocess.run([str(ios_env.rust_llvm_tools() / f"llvm-objdump{exe}"), "--macho", "--private-headers", str(dylib)],
                         check=True, capture_output=True, text=True, env=env).stdout
    return "LC_CODE_SIGNATURE" in out


def write_ipa(payload: Path, ipa: Path):
    """Zip Payload/ with Unix modes (NTFS has none): 0755 for directories and Mach-O files."""
    def is_macho(p: Path):
        with open(p, "rb") as f:
            return f.read(4) in (b"\xcf\xfa\xed\xfe", b"\xca\xfe\xba\xbe")

    stamp = (2026, 1, 1, 0, 0, 0)
    entries = [payload] + sorted(payload.rglob("*"), key=lambda p: p.relative_to(payload.parent).as_posix())
    tmp = ipa.with_suffix(".ipa.part")
    with zipfile.ZipFile(tmp, "w", zipfile.ZIP_DEFLATED, compresslevel=6) as z:
        for p in entries:
            name = p.relative_to(payload.parent).as_posix()
            if p.name.startswith("._") or p.name == ".DS_Store":
                continue
            if p.is_dir():
                zi = zipfile.ZipInfo(name + "/", stamp)
                zi.create_system = 3
                zi.external_attr = (0o040755 << 16) | 0x10
                z.writestr(zi, b"")
            else:
                zi = zipfile.ZipInfo(name, stamp)
                zi.create_system = 3
                zi.external_attr = (0o100755 if is_macho(p) else 0o100644) << 16
                zi.compress_type = zipfile.ZIP_DEFLATED
                with open(p, "rb") as src, z.open(zi, "w") as dst:
                    shutil.copyfileobj(src, dst, 1 << 20)
    tmp.replace(ipa)


def configure_link(env, a):
    """Only explicit build settings and the selected key file can enable a link."""
    for variable in ("BAREMETAL_IOS_LOCAL_ONLY", "BAREMETAL_IOS_TRANSFER_KEY",
                     "BAREMETAL_IOS_SERVER", "BAREMETAL_IOS_SERVER_FALLBACK"):
        env.pop(variable, None)
    if a.offline:
        env["BAREMETAL_IOS_LOCAL_ONLY"] = "1"
        print("link disabled for this offline build")
    elif a.link_key.is_file():
        key = a.link_key.read_text().strip()
        if len(key) != 64 or any(c not in "0123456789abcdefABCDEF" for c in key):
            sys.exit(f"{a.link_key}: expected 64 hex digits")
        fallback = a.server_fallback
        if fallback is None:
            tailscale = r"C:\Program Files\Tailscale\tailscale.exe"
            try:
                fallback = subprocess.run([tailscale if Path(tailscale).exists() else "tailscale", "ip", "-4"],
                                          capture_output=True, text=True, timeout=10).stdout.split()[0]
            except (OSError, IndexError, subprocess.TimeoutExpired):
                fallback = ""
        env["BAREMETAL_IOS_TRANSFER_KEY"] = key
        env["BAREMETAL_IOS_SERVER"] = a.server
        env["BAREMETAL_IOS_SERVER_FALLBACK"] = fallback
        print(f"link: key from {a.link_key}, server {a.server}, fallback {fallback or '(none)'}")
    else:
        print(f"link: no key file at {a.link_key}: this build has no network link")


def use_profile(env, profile, work):
    """Compile the phone's crates with a profile: *.profdata has counts, any other file is a sample profile. Counts from
    a --pgo-record build go to every crate; counts made on a PC (a file *.crates beside them names the crates they
    know) only to those. Returns the rustc flag, which also makes cargo rebuild for a new profile."""
    crates = profile.with_suffix(".crates")
    if profile.suffix == ".profdata" and not crates.is_file():
        return f"-Cprofile-use={profile.as_posix()}"
    exe = work / ("with_profile.exe" if sys.platform == "win32" else "with_profile")
    work.mkdir(parents=True, exist_ok=True)
    run(["rustc", "-O", REPO / "tools/ios/host-profile/with_profile.rs", "-o", exe], cwd=REPO)
    env["RUSTC_WRAPPER"] = str(exe.resolve())
    env["HOST_PROFILE"] = profile.as_posix()
    stamp = hashlib.sha256(profile.read_bytes())
    if profile.suffix == ".profdata":
        env["HOST_PROFILE_CRATES"] = ",".join(crates.read_text(encoding="utf-8").split())
        stamp.update(env["HOST_PROFILE_CRATES"].encode())
    return "--cfg=host_profile_" + stamp.hexdigest()[:12]


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--out", type=Path, default=REPO / "target" / "ios", help="work and output folder")
    ap.add_argument("--target-dir", type=Path, default=None, help="cargo target dir (default: cargo's own)")
    ap.add_argument("--features", default="", help="cargo features of baremetal-ios")
    ap.add_argument("--bundle-id", default=BUNDLE_ID, help="another one installs beside an app already on the phone")
    ap.add_argument("--name", default=APP_NAME, help="the name under the icon")
    ap.add_argument("--lift", type=Path, action="append", default=[],
                    help="folder of lifted dylibs to put in Frameworks/ (never in the repo); may be given more than once")
    ap.add_argument("--variant", action="append", default=[], metavar="NAME=DIR",
                    help="one .ipa per variant from the same compile and link: the bundle plus the lifted dylibs of "
                         "DIR, named NAME on the app's screen and in its log (BareMetal-<build>-<NAME>.ipa); "
                         "--lift folders go into every variant")
    ap.add_argument("--data", action="append", default=[], metavar="NAME=DIR",
                    help="ship DIR as data/NAME in the bundle; the app copies it to Documents/NAME (repeatable, merges)")
    ap.add_argument("--blob-mb", type=int, default=0, help="add Frameworks/libblob.dylib: this many MiB of generated code")
    ap.add_argument("--offline", action="store_true", help="build without a transfer key and always use read-only local overlays")
    ap.add_argument("--link-key", type=Path, default=ios_env.work_dir() / "key.txt",
                    help="key file shared with transfer_server.py (never in the repository)")
    ap.add_argument("--server", default="port-pc", help="the PC's name on the private network, optionally :port")
    ap.add_argument("--server-fallback", default=None, help="numeric address tried after the name (default: tailscale ip -4)")
    ap.add_argument("-j", type=int, default=4)
    ap.add_argument("--lto", choices=("fat", "whole", "off"), default="fat",
                    help="fat (default): codegen-units=1; cargo is asked for fat LTO too but does none, see below; "
                         "whole: really one LTO across all crates; off: the plain release profile")
    ap.add_argument("--host-profile", type=Path, default=None, metavar="FILE",
                    help="profile of the app's own code from the phone (tools/ios/host-profile/README.md)")
    ap.add_argument("--pgo-record", action="store_true",
                    help="a build that counts its own branches and writes Documents/pgo/host.profraw (slow, for one recording)")
    a = ap.parse_args()
    if a.host_profile and not a.host_profile.is_file():
        sys.exit(f"--host-profile {a.host_profile}: no such file")
    if a.host_profile and a.lto == "whole":
        sys.exit("--host-profile with --lto whole: the last rustc passed 11 GB and 19 minutes unfinished; use --lto fat")
    variants = []
    for item in a.variant:
        name, _, src = item.partition("=")
        if not re.fullmatch(r"[A-Za-z0-9._-]{1,24}", name) or not Path(src).is_dir():
            sys.exit(f"--variant {item}: expected NAME=DIR, NAME of letters, digits, '.', '_', '-' (24 at most)")
        if name in [n for n, _ in variants]:
            sys.exit(f"--variant {name}: named twice")
        variants.append((name, Path(src)))
    env = ios_env.env()
    build_id = time.strftime("%Y%m%d%H%M")
    env["BAREMETAL_IOS_BUILD"] = build_id
    configure_link(env, a)
    # Panic messages carry source paths. Keep this machine's folders (and the user name in them) out
    # of the binary.
    cargo_home = Path(env.get("CARGO_HOME", Path.home() / ".cargo"))
    rustup_home = Path(env.get("RUSTUP_HOME", Path.home() / ".rustup"))
    remaps = [(cargo_home, "/cargo"), (rustup_home, "/rustup"), (REPO, "/baremetal")]
    if a.target_dir:
        remaps.append((a.target_dir.resolve(), "/target"))
    flags = [f"--remap-path-prefix={old}={new}" for old, new in remaps]
    if a.host_profile:
        flags.append(use_profile(env, a.host_profile.resolve(), a.out))
    if a.pgo_record:
        flags.append("-Cprofile-generate")
        a.features = " ".join(filter(None, [a.features, "pgo-record"]))
    env["CARGO_ENCODED_RUSTFLAGS"] = "".join(flags)

    # The app's own code is CPU-bound under the title lock: one optimisation unit per crate, and with
    # `--lto whole` one across all our crates.
    # Set for this cargo run only, through cargo's profile variables.
    if a.lto != "off":
        env["CARGO_PROFILE_RELEASE_LTO"] = "fat"
        env["CARGO_PROFILE_RELEASE_CODEGEN_UNITS"] = "1"
    else:
        env.pop("CARGO_PROFILE_RELEASE_LTO", None)
        env.pop("CARGO_PROFILE_RELEASE_CODEGEN_UNITS", None)
    print(f"cargo build (lto {a.lto})")
    cargo = ["cargo", "build", "--release", "-p", "baremetal-ios", "--target", ios_env.TARGET, "-j", a.j]
    if a.lto == "whole":
        # The crate is also an rlib (for its tests on the PC), and cargo silently leaves LTO out of
        # every library that has an rlib form. Asked for the static library alone, it does it.
        cargo[1:2] = ["rustc", "--lib", "--crate-type", "staticlib"]
    if a.features:
        cargo += ["--features", a.features]
    if a.target_dir:
        cargo += ["--target-dir", a.target_dir]
    run(cargo, env=env, cwd=REPO)
    target_dir = a.target_dir or REPO / "target"
    lib = target_dir / ios_env.TARGET / "release" / "libbaremetal_ios.a"

    print("link")
    work = a.out
    app = work / "Payload" / f"{APP_NAME}.app"
    if app.parent.exists():
        shutil.rmtree(app.parent)
    (app / "Frameworks").mkdir(parents=True)
    common = ["-dead_strip", "-e", "_main", "-rpath", "@executable_path/Frameworks", lib]
    if a.pgo_record:
        # rustc leaves its counting runtime out of a static library.
        common += sorted((ios_env.rust_llvm_tools().parents[1] / ios_env.TARGET / "lib").glob("libprofiler_builtins-*.rlib"))
    # Pass 1: let everything the system provides stay undefined, then read back what that was.
    lld(env, ["-undefined", "dynamic_lookup", "-o", "probe_link.bin", *common], cwd=work)
    imports = undefined(env, work / "probe_link.bin")
    (work / "probe_link.bin").unlink()
    (work / "imports.txt").write_text("\n".join(imports) + "\n", newline="\n")
    by_lib = link_stubs.classify(imports)
    tbds = link_stubs.write_tbds(work / "stubs", by_lib)
    print(link_stubs.report(by_lib))
    # Pass 2: strict. The output name is relative (cwd = the bundle): lld copies it into the signature.
    # -S: no debug map. It would only list object and source paths of this PC (there is no dsymutil here).
    lld(env, ["-adhoc_codesign", "-headerpad", "0x4000", "-S", "-o", APP_NAME, *common, *tbds], cwd=app)

    print("bundle")
    with open(app / "Info.plist", "wb") as f:
        plistlib.dump(info_plist(build_id, a.bundle_id, a.name), f, fmt=plistlib.FMT_BINARY)
    (app / "PkgInfo").write_bytes(b"APPL????")
    (app / "AppIcon60x60@2x.png").write_bytes(png(120))
    (app / "AppIcon60x60@3x.png").write_bytes(png(180))
    def add_lift(folders):
        """Copies the folders' dylibs into Frameworks; returns the copies."""
        added, unsigned = [], []
        for dylib in [d for folder in folders for d in lifted_dylibs(folder)]:
            target = app / "Frameworks" / dylib.name
            if target.exists():
                sys.exit(f"--lift/--variant: {dylib.name} is in two of the folders")
            shutil.copy2(dylib, target)
            added.append(target)
            print(f"  + Frameworks/{dylib.name} ({dylib.stat().st_size / 1e6:.1f} MB)")
            if not has_signature_slot(env, dylib):
                unsigned.append(dylib.name)
        if unsigned:
            print(f"  note: {len(unsigned)} lifted dylibs have no code signature slot (link them with -adhoc_codesign);"
                  " re-signers add one, but a slot is what the tested bundles had")
        return added

    add_lift(a.lift)
    if a.blob_mb:
        write_blob(env, work, app / "Frameworks" / "libblob.dylib", a.blob_mb, work / "stubs")
        print(f"  + Frameworks/libblob.dylib ({a.blob_mb} MiB of generated code)")
    if not variants and not any((app / "Frameworks").iterdir()):
        (app / "Frameworks").rmdir()
    for item in a.data:
        name, _, src = item.partition("=")
        src = Path(src)
        if not name or not src.is_dir():
            sys.exit(f"--data {item}: expected NAME=DIR with DIR an existing folder")
        count = size = 0
        for f in sorted(src.rglob("*")):
            if f.is_file():
                target = app / "data" / name / f.relative_to(src)
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(f, target)
                count, size = count + 1, size + f.stat().st_size
        print(f"  + data/{name}: {count} files, {size / 1e6:.1f} MB from {src}")

    def package(ipa: Path, what: str):
        write_ipa(app.parent, ipa)
        with zipfile.ZipFile(ipa) as z:
            infos = z.infolist()
            for i in infos:
                if len(infos) <= 60 or i.filename.count("/") <= 3 and not i.filename.startswith(f"Payload/{APP_NAME}.app/data/"):
                    print(f"  {i.external_attr >> 16:o} {i.file_size:>13,} {i.filename}")
            print(f"  {len(infos)} entries, {sum(i.file_size for i in infos) / 1e6:.1f} MB unpacked")
        print(f"done: {ipa} ({ipa.stat().st_size / 1e6:.2f} MB, {ipa.stat().st_size:,} bytes, {what})")

    if not variants:
        package(work / f"{APP_NAME}.ipa", f"build {build_id}")
    # One .ipa per variant: the same executable, bundle and data; the variant's lifted dylibs and its
    # name (lift.txt: the app shows it and files its uploads under <build>-<name>).
    for name, folder in variants:
        print(f"variant {name}: lifted code from {folder}")
        added = add_lift([folder])
        (app / "lift.txt").write_text(name + "\n", newline="\n")
        package(work / f"{APP_NAME}-{build_id}-{name}.ipa", f"build {build_id}, lift {name}; uploads as {build_id}-{name}")
        for path in added:
            path.unlink()
        (app / "lift.txt").unlink()


if __name__ == "__main__":
    main()
