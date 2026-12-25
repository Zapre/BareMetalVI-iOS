#!/usr/bin/env python3
r"""Environment for building this workspace for the iPhone on a PC with no Mac and no Apple SDK.

    python tools/ios/ios_env.py cargo check --workspace --target aarch64-apple-ios -j 4

runs the given command with:
  - clang, ld64.lld and llvm-ar on PATH (LLVM 19 from BAREMETAL_IOS_LLVM, default C:\Program Files\LLVM\bin;
    llvm-ar from the pinned Rust toolchain's llvm-tools component);
  - CC/AR for aarch64-apple-ios, so build scripts that compile C (the `cc` crate) use them;
  - SDKROOT = tools/ios/sysroot: our own minimal C declarations, so nothing asks for `xcrun` or Xcode;
  - IPHONEOS_DEPLOYMENT_TARGET = 17.0.
These are set here and not in .cargo/config.toml because SDKROOT there would also reach macOS builds.
"""
import os
import subprocess
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
TARGET = "aarch64-apple-ios"
MIN_OS = "17.0"


def llvm_bin() -> Path:
    return Path(os.environ.get("BAREMETAL_IOS_LLVM", r"C:\Program Files\LLVM\bin"))


def work_dir() -> Path:
    """Where keys, received logs and other files of this PC live: never in the repository."""
    return Path(os.environ.get("BAREMETAL_IOS_WORK", Path.home() / "BareMetalVI-iOS-work"))


def rust_llvm_tools() -> Path:
    sysroot = subprocess.run(["rustc", "--print", "sysroot"], cwd=REPO, check=True, capture_output=True, text=True).stdout.strip()
    host = subprocess.run(["rustc", "-vV"], cwd=REPO, check=True, capture_output=True, text=True).stdout
    host = next(l.split(": ", 1)[1] for l in host.splitlines() if l.startswith("host: "))
    return Path(sysroot) / "lib" / "rustlib" / host / "bin"


def env() -> dict:
    e = dict(os.environ)
    llvm, tools = llvm_bin(), rust_llvm_tools()
    exe = ".exe" if os.name == "nt" else ""
    for needed in (llvm / f"clang{exe}", llvm / f"ld64.lld{exe}", tools / f"llvm-ar{exe}"):
        if not needed.exists():
            sys.exit(f"missing {needed}: see tools/ios/README.md, Toolchain")
    e["PATH"] = os.pathsep.join([str(llvm), str(tools), e.get("PATH", "")])
    key = TARGET.replace("-", "_")
    e[f"CC_{key}"] = str(llvm / f"clang{exe}")
    e[f"CXX_{key}"] = str(llvm / f"clang{exe}")
    e[f"AR_{key}"] = str(tools / f"llvm-ar{exe}")
    e["SDKROOT"] = str(REPO / "tools" / "ios" / "sysroot")
    e["IPHONEOS_DEPLOYMENT_TARGET"] = MIN_OS
    return e


if __name__ == "__main__":
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    sys.exit(subprocess.run(sys.argv[1:], env=env(), cwd=os.getcwd()).returncode)
