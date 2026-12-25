#!/usr/bin/env python3
"""The title's object loader with objects whose bytes are missing, run on this PC (x86-64 Windows).

    python tools/lift-win/check/objects_check.py <units> <title's executable> <work folder> [--cases 200] [--seed 1]
        [--runtime <crates/baremetal-recomp/src of the tree the units were made with>]

Takes the loader's lifted C out of the unit folder, builds objects_check.c around it with the runtime header, the phone build's flags and the host's own code for it (crates/baremetal-hle/src/modules/offline_objects/
loader.rs, compiled as it is), and runs it over the executable's image. objects_check.c says what is checked. The
work folder holds code made from the game: outside the repository.
"""
import argparse
import os
import re
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
RECOMP = ROOT / 'crates' / 'baremetal-recomp'
CLANG = os.environ.get('BAREMETAL_TEST_CLANG') or os.path.join(os.environ.get('BAREMETAL_IOS_LLVM', r'C:\Program Files\LLVM\bin'), 'clang.exe')
# The walk of a shard with the step of an entry, the merge behind it, the list of objects to give back, the removal
# of an entry, the step of an item, the queue and the worker for objects it decodes itself, and what they call.
REAL = '''258b150 258be00 5441dc0 5442100 9dafb0 9da750 e9520 2593560 2591de0 9db960 9db920 55ae730 4e4f360 4e4f4a0 4e4f490
4e4f4f0 4e4f4e0 4e4f4b0 4da2470 4d9df60 4d9e070 4d9e090 4d9eda0 4db64d0 4db6ef0 4db65a0 4f82ed0 14b2b20 14b2b40 2576980
25768c0 2576ce0 2577030 2577090 5245ac0 54bde90 e8c20 b87a0 5441bc0 507b460 4efc9f0 4efc8e0 1330ad0 c6950 4f60a40 4f60ab0
4f60a90 28ce0a0 28ce0b0 55aecb0 55b2780 55b1fb0 550db40
2a8a870 2a8ca50 19b4ec0 13315f0 1330a50 1331670 9df7f0 25945b0 f62e0 4f885c0 5523db0 4efca60 28ceb90 154f2b0 154f2d0'''.split()
START = re.compile(rb'^__attribute__\(\(noinline\)\) void f_([0-9a-f]+)\(Cpu \*c\) \{', re.M)


def take(folder: Path, names: set):
    found = {}
    for unit in sorted(folder.glob('tu_*.c')):
        b = unit.read_bytes()
        starts = [(m.start(), m[1].decode()) for m in START.finditer(b)]
        for i, (at, name) in enumerate(starts):
            if name in names:
                found[name] = b[at:starts[i + 1][0] if i + 1 < len(starts) else len(b)].decode()
        if len(found) == len(names):
            return found
    sys.exit(f'{folder}: not found: {" ".join(sorted(names - set(found)))}')


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument('units', type=lambda p: Path(p).resolve())
    ap.add_argument('title', type=lambda p: Path(p).resolve())
    ap.add_argument('work', type=lambda p: Path(p).resolve())
    ap.add_argument('--cases', type=int, default=200)
    ap.add_argument('--seed', type=int, default=1)
    ap.add_argument('--steps', action='store_true', help='how many frames an object takes, and with more walks in a frame: steps_check.c')
    ap.add_argument('--runtime', type=lambda p: Path(p).resolve(), default=RECOMP / 'src')
    a = ap.parse_args()
    if a.work == ROOT or ROOT in a.work.parents:
        sys.exit(f'{a.work} must be outside the repository.')
    a.work.mkdir(parents=True, exist_ok=True)
    real = take(a.units, set(REAL))
    source = (HERE / 'objects_check.c').read_text(encoding='utf-8')
    called = set()
    text = []
    for body in real.values():
        body = body.replace('__asm__ volatile("yield" ::: "memory");', '__asm__ volatile("pause" ::: "memory");')
        called |= set(re.findall(r'\bf_([0-9a-f]+)(?=\(c\))', body))
        text.append(body)
    stubs = set(re.findall(r'^(?:STUB\(|void f_)([0-9a-f]+)', source, re.M))
    # Anything else the functions could call ends the check: a path it was not built for.
    others = sorted(called - set(real) - stubs)
    head = ''.join(f'void f_{n}(Cpu *c);\n' for n in sorted(called | set(real)))
    head += ''.join(f'void f_{n}(Cpu *c) {{ rt_trap("f_{n} is not part of the check"); }}\n' for n in others)
    table = ''.join(f'  {{0x{n}, f_{n}}},\n' for n in sorted(set(real), key=lambda n: int(n, 16)))
    (a.work / 'functions.h').write_text(head + '\n'.join(text) + '\nstatic const struct { u64 rva; void (*f)(Cpu *); } REAL[] = {\n' + table + '};\n',
                                        encoding='utf-8')
    src = a.runtime
    (a.work / 'rt.h').write_bytes((src / 'rt.h').read_bytes() + (src / 'rt_vec.h').read_bytes())
    compat = RECOMP / 'tests' / 'win-compat'
    lib, exe = a.work / 'loader.lib', a.work / 'objects_check.exe'
    build = [
        ['rustc', '--edition', '2024', '--target', 'x86_64-pc-windows-msvc', '--crate-type', 'staticlib', '-C', 'opt-level=2', '-C', 'debug-assertions=on',
         '-C', 'panic=abort', '-C', 'target-feature=+crt-static', '-A', 'dead_code', *(['--cfg', 'steps'] if a.steps else []), HERE / 'objects_check.rs', '-o', lib],
        [CLANG, '--target=x86_64-pc-windows-msvc', '-O2', '-ffp-contract=off', '-w', '-mcx16', '-msse4.1', '-mf16c', '-D_CRT_SECURE_NO_WARNINGS',
         '-DIMAGE_BASE=0x140000000ull', '-DRT_TSO', '-DRT_TSO_ALL', '-DRT_LOCK_FENCE', '-isystem', compat, '-I', a.work,
         HERE / ('steps_check.c' if a.steps else 'objects_check.c'), compat / 'win_compat.c', lib, '-lntdll', '-luserenv', '-lws2_32', '-ldbghelp', '-ladvapi32', '-g', '-gcodeview', '-Wl,-map:' + str(a.work / 'objects_check.map'), '-o', exe]]
    for cmd in build:
        p = subprocess.run([str(c) for c in cmd], capture_output=True, text=True, cwd=ROOT)
        if p.returncode:
            sys.exit((p.stdout + p.stderr)[-6000:])
    sys.exit(subprocess.run([str(exe), str(a.title), str(a.cases), str(a.seed)], timeout=560).returncode)


if __name__ == '__main__':
    main()
