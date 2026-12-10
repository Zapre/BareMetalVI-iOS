#!/usr/bin/env python3
"""Link stubs (.tbd) for Apple's system libraries, generated from what our own binaries import.

The Apple SDK is not used (and not redistributable). A .tbd is a text file that names a system
library and the symbols it exports; the linker needs nothing else to record "this symbol comes from
that library". We write one per library with exactly the symbols we use, classified by name.

    python tools/ios/link_stubs.py --out DIR SYMBOLS.txt      (one symbol per line, as `llvm-nm -u` prints)

`classify()` is the single place that decides which library a symbol belongs to. A symbol it cannot
place stops the build: add a rule, do not guess, because a symbol filed under the wrong library links
here and then fails when the app starts on the phone ("symbol not found, expected in ...").
"""
import argparse
import re
import sys
from pathlib import Path

FRAMEWORK = "/System/Library/Frameworks/{0}.framework/{0}"
LIBRARIES = {
    "libSystem": "/usr/lib/libSystem.B.dylib",
    "libobjc": "/usr/lib/libobjc.A.dylib",
    "libc++": "/usr/lib/libc++.1.dylib",
    "libiconv": "/usr/lib/libiconv.2.dylib",
    "libresolv": "/usr/lib/libresolv.9.dylib",
    "libz": "/usr/lib/libz.1.dylib",
    **{name: FRAMEWORK.format(name) for name in (
        "Foundation", "CoreFoundation", "UIKit", "Metal", "MetalFX", "QuartzCore", "CoreGraphics",
        "AudioToolbox", "AVFAudio", "CoreAudio", "GameController", "IOSurface", "CoreVideo", "Security",
        "CoreHaptics", "IOKit")},
}

# First match wins. Checked against the symbol as the linker sees it (leading underscore included).
RULES = [
    # Objective-C runtime. NSObject itself lives in libobjc, not Foundation.
    (r"^_(objc|sel|class|object|method|protocol|ivar|property|imp)_|^__objc_", "libobjc"),
    (r"^_OBJC_(CLASS|METACLASS)_\$_(NSObject|Protocol)$", "libobjc"),
    # CommonCrypto (CCRandomGenerateBytes, digests) is re-exported by libSystem.
    (r"^_CC[A-Z]", "libSystem"),
    # Blocks runtime and the unwinder are parts of libSystem.
    (r"^__NSConcrete\w*Block$|^__Block_|^__Unwind_", "libSystem"),
    # C++ runtime (only if some dependency brings C++ in).
    (r"^__Z|^___cxa_|^___gxx_", "libc++"),
    (r"^_(lib)?iconv", "libiconv"),
    (r"^_res_9_", "libresolv"),
    (r"^_(inflate|deflate|crc32|adler32|compress|uncompress|zlib)", "libz"),
    # Frameworks, by their name prefixes.
    (r"^_MTLFX|^_OBJC_CLASS_\$_MTLFX", "MetalFX"),
    (r"^_MTL|^_OBJC_CLASS_\$_MTL", "Metal"),
    (r"^_UI|^_OBJC_CLASS_\$_UI", "UIKit"),
    (r"^_(k)?CF[A-Z]|^___CFConstantStringClassReference$|^_OBJC_CLASS_\$_(__)?CF", "CoreFoundation"),
    (r"^_(k)?CG[A-Z]", "CoreGraphics"),
    (r"^_(k)?CA[A-Z]|^_OBJC_CLASS_\$_CA", "QuartzCore"),
    (r"^_(k)?CV[A-Z]", "CoreVideo"),
    (r"^_(k)?IOSurface", "IOSurface"),
    (r"^_GC|^_OBJC_CLASS_\$_GC", "GameController"),
    (r"^_CH|^_OBJC_CLASS_\$_CH", "CoreHaptics"),
    (r"^_AV|^_OBJC_CLASS_\$_AV", "AVFAudio"),
    (r"^_(k)?Audio(Queue|File|Converter|Format|Unit|Component|Services|Session|Output)|^_AU[A-Z]|^_ExtAudio|^_MusicDevice", "AudioToolbox"),
    (r"^_(k)?AudioObject|^_(k)?AudioDevice|^_(k)?AudioHardware", "CoreAudio"),
    (r"^_(k)?Sec[A-Z]", "Security"),
    (r"^_IO[A-Z]|^_kIO[A-Z]", "IOKit"),
    (r"^_NS[A-Z]|^_OBJC_CLASS_\$_NS", "Foundation"),
]
RULES = [(re.compile(p), lib) for p, lib in RULES]

# Everything else must be a C library, Mach, pthread, dispatch, dyld or math name: libSystem. To catch a
# typo or a library nobody expected, a name has to look like one (lower case after the underscore, or
# one of the known odd ones).
LIBSYSTEM = re.compile(r"^_{1,3}[a-z]|^__NSGet|^_NXArgc|^_NXArgv|^__DefaultRuneLocale$|^__tlv_|^dyld_stub_binder$|^__dispatch_|^___[a-z]")
OBJC_CLASS = re.compile(r"^_OBJC_(CLASS|METACLASS)_\$_(.+)$")
LINKER_DEFINED = {"__mh_execute_header", "__mh_dylib_header", "___dso_handle"}
ALWAYS = {"libSystem": {"dyld_stub_binder"}}


def classify(symbols):
    """{library: sorted symbols}; exits listing the symbols no rule places."""
    out, unknown = {}, []
    for s in sorted(set(symbols) - LINKER_DEFINED):
        lib = next((lib for rx, lib in RULES if rx.search(s)), None)
        if lib is None and LIBSYSTEM.search(s):
            lib = "libSystem"
        if lib is None:
            unknown.append(s)
        else:
            out.setdefault(lib, set()).add(s)
    if unknown:
        sys.exit("link_stubs: no rule places these symbols (add one in tools/ios/link_stubs.py):\n  " + "\n  ".join(unknown))
    for lib, extra in ALWAYS.items():
        out.setdefault(lib, set()).update(extra)
    return {lib: sorted(syms) for lib, syms in out.items()}


def write_tbds(out_dir: Path, by_lib: dict):
    """Writes DIR/<lib>.tbd and returns their paths."""
    out_dir.mkdir(parents=True, exist_ok=True)
    for old in out_dir.glob("*.tbd"):
        old.unlink()
    paths = []
    for lib, syms in sorted(by_lib.items()):
        plain = [s for s in syms if not OBJC_CLASS.match(s)]
        classes = sorted({OBJC_CLASS.match(s).group(2) for s in syms if OBJC_CLASS.match(s)})
        lines = [
            "--- !tapi-tbd",
            f"# Link stub for {LIBRARIES[lib]}: names only, generated by tools/ios/link_stubs.py from the",
            "# symbols our binaries import. Bound at load time to the system library on the phone.",
            "tbd-version:     4",
            "targets:         [ arm64-ios ]",
            f"install-name:    '{LIBRARIES[lib]}'",
            "current-version: 1",
            "compatibility-version: 1",
            "exports:",
            "  - targets:     [ arm64-ios ]",
        ]
        if plain:
            lines.append(f"    symbols:     [ {', '.join(quote(s) for s in plain)} ]")
        if classes:
            lines.append(f"    objc-classes: [ {', '.join(classes)} ]")
        lines += ["...", ""]
        p = out_dir / f"{lib}.tbd"
        p.write_text("\n".join(lines), newline="\n")
        paths.append(p)
    return paths


def quote(symbol: str) -> str:
    return f"'{symbol}'" if "$" in symbol else symbol


def report(by_lib: dict) -> str:
    return "\n".join(f"  {lib}: {len(syms)} symbols" for lib, syms in sorted(by_lib.items()))


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--out", required=True, type=Path)
    ap.add_argument("symbols", type=Path, help="file with one undefined symbol per line")
    a = ap.parse_args()
    by_lib = classify(l.split()[-1] for l in a.symbols.read_text().splitlines() if l.strip())
    write_tbds(a.out, by_lib)
    print(report(by_lib))


if __name__ == "__main__":
    main()
