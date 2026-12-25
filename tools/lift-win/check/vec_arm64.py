"""Builds and runs vec_arm64.c: the vector helpers' arm64 machine code against this PC's own SSE instructions.

  vec_arm64.py <work folder> [--clang <folder of clang and ld64.lld>] [--header <rt.h to test>] [--cases 200000] [--quick]

Without --header the test takes rt.h and rt_vec.h of this checkout. --quick leaves out the 2^32 cases of vpmaddubsw.
Exit code 0: no input gave another result."""
import os
import argparse
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]


def main():
    ap = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    ap.add_argument('work', type=Path)
    ap.add_argument('--clang', type=Path, default=Path(os.environ.get('LIFT_LLVM') or os.environ.get('BAREMETAL_IOS_LLVM', r'C:\Program Files\LLVM\bin')))
    ap.add_argument('--header', type=Path)
    ap.add_argument('--cases', type=int, default=200000)
    ap.add_argument('--quick', action='store_true')
    a = ap.parse_args()
    w = a.work
    w.mkdir(parents=True, exist_ok=True)
    for f in ('v.o', 'v.dylib', 'v.c', 'v.exe'):
        (w / f).unlink(missing_ok=True)
    src = REPO / 'crates/baremetal-recomp/src'
    (w / 'rt.h').write_bytes(a.header.read_bytes() if a.header else (src / 'rt.h').read_bytes() + (src / 'rt_vec.h').read_bytes())

    def run(*c, **k):
        return subprocess.run([str(x) for x in c], check=True, **k)
    clang = a.clang / 'clang.exe'
    run(clang, '--target=arm64-apple-ios17.0', '-O2', '-ffp-contract=off', '-mcpu=apple-m1', '-w', '-isysroot', REPO / 'tools/ios/sysroot',
        '-DLIB', '-DRT_NEON_HELPERS', '-DRT_TSO', '-I', w, '-c', HERE / 'vec_arm64.c', '-o', w / 'v.o')
    run(a.clang / 'ld64.lld.exe', '-dylib', '-arch', 'arm64', '-platform_version', 'ios', '17.0', '17.0', '-install_name', '@rpath/v.dylib',
        '-undefined', 'dynamic_lookup', '-o', w / 'v.dylib', w / 'v.o')
    run(sys.executable, HERE / 'a64_to_c.py', w / 'v.dylib', w / 'v.c')
    run(clang, '--target=x86_64-pc-windows-msvc', '-O2', '-fno-strict-aliasing', '-msse4.1', '-w', '-D_CRT_SECURE_NO_WARNINGS', '-I', HERE,
        HERE / 'vec_arm64.c', w / 'v.c', '-o', w / 'v.exe')
    return subprocess.run([str(w / 'v.exe'), str(w / 'v.dylib'), str(a.cases), '0' if a.quick else '1']).returncode


if __name__ == '__main__':
    sys.exit(main())
