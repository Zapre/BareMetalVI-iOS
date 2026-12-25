#!/usr/bin/env python3
"""The title's streaming functions before and after stream_patch.py, compared on this PC (x86-64 Windows).

    python tools/lift-win/check/stream_check.py <units before> <units after> <work folder> [--cases 1000000] [--seed 1]

Takes the functions' lifted C out of the two unit folders, builds stream_check.c around them with this checkout's
runtime header and the phone build's flags, and runs it. stream_check.c says what is compared. The work folder holds
code made from the game: outside the repository.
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
CHANGED = ['50141e0', '1b2e60', '1b2cd0', '2592c50', '2591de0', '2594620', '3e44840']      # taken from both folders
SHARED = ['f7bd0', '5014330', '5014370', '50143f0', '14c640', '4f8ea40', '4f8eb60', '4dab690', '4dab6b0', '4dab720', '3e43ea0',
          '67e510', '67e520', '3e449c0', '3e44a00', '3e44a50', '3e44d20', '3e44d30', '3e44d50', '3e45000', '3e450e0', '3e450f0', '3e45110',
          '3e45150', '3e45170', '3e45190', '3e452c0', '3e452d0']
START = re.compile(rb'^__attribute__\(\(noinline\)\) void f_([0-9a-f]+)\(Cpu \*c\) \{', re.M)


def take(folder: Path, names: list, units=None):
    """The text of each function. units: look only there."""
    found = {}
    for unit in sorted(folder.glob('tu_*.c')):
        if units and unit.name not in units:
            continue
        b = unit.read_bytes()
        starts = [(m.start(), m[1].decode()) for m in START.finditer(b)]
        for i, (at, name) in enumerate(starts):
            if name in names:
                end = starts[i + 1][0] if i + 1 < len(starts) else len(b)
                found[name] = b[at:end].decode()
        if len(found) == len(names):
            break
    missing = set(names) - set(found)
    if missing:
        sys.exit(f'{folder}: not found: {" ".join(sorted(missing))}')
    return found


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument('before', type=lambda p: Path(p).resolve())
    ap.add_argument('after', type=lambda p: Path(p).resolve())
    ap.add_argument('work', type=lambda p: Path(p).resolve())
    ap.add_argument('--cases', type=int, default=1000000)
    ap.add_argument('--seed', type=int, default=1)
    ap.add_argument('--wait', type=int, default=4, help='BAREMETAL_STREAM_WAIT_MS; 0 = not set')
    a = ap.parse_args()
    if a.work == ROOT or ROOT in a.work.parents:
        sys.exit(f'{a.work} must be outside the repository.')
    a.work.mkdir(parents=True, exist_ok=True)
    before, after, shared = take(a.before, CHANGED), take(a.after, CHANGED), take(a.before, SHARED)
    text = []
    names = set()
    for side, functions in (('b_', before), ('a_', after), ('', shared)):
        for name, body in functions.items():
            body = body.replace('__asm__ volatile("yield" ::: "memory");', '__asm__ volatile("pause" ::: "memory");')
            names |= set(re.findall(r'\bf_[0-9a-f]+(?=\(c\))', body))
            text.append(body.replace(f'void f_{name}(Cpu *c)', f'void {side}f_{name}(Cpu *c)', 1))
    protos = ''.join(f'void {n}(Cpu *c);\n' for n in sorted(names | {f'f_{n}' for n in SHARED}))
    (a.work / 'functions.h').write_text(protos + '\n'.join(text), encoding='utf-8')
    src = RECOMP / 'src'
    (a.work / 'rt.h').write_bytes((src / 'rt.h').read_bytes() + (src / 'rt_vec.h').read_bytes())
    exe = a.work / 'stream_check.exe'
    compat = RECOMP / 'tests' / 'win-compat'
    cmd = [CLANG, '--target=x86_64-pc-windows-msvc', '-O2', '-ffp-contract=off', '-w', '-mcx16', '-msse4.1', '-mf16c', '-D_CRT_SECURE_NO_WARNINGS',
           '-DIMAGE_BASE=0x140000000ull', f'-DWAIT_MS={a.wait}', '-DRT_TSO', '-DRT_TSO_ALL', '-DRT_LOCK_FENCE', '-isystem', compat, '-I', a.work, '-I', HERE.parent,
           HERE / 'stream_check.c', compat / 'win_compat.c', '-o', exe]
    p = subprocess.run([str(c) for c in cmd], capture_output=True, text=True)
    if p.returncode:
        sys.exit((p.stdout + p.stderr)[-6000:])
    sys.exit(subprocess.run([str(exe), str(a.cases), str(a.seed)]).returncode)


if __name__ == '__main__':
    main()
