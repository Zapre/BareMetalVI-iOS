#!/usr/bin/env python3
"""The title's sound mixer functions before and after sound_patch.py, compared on this PC (x86-64 Windows).

    python tools/lift-win/check/sound_check.py <units before> <units after> <image.exe> <work folder>
        [--cases 20000] [--seed 1] [--runtime <folder>] [--time] [--asm]

Takes the functions' lifted C out of the two unit folders, builds sound_check.c around them and runs it; sound_check.c
says what is compared. The image gives the constants the functions read.

--runtime  the folder with rt.h and rt_vec.h that go with the units (tighten.py's units need the header with its forms).
           This checkout's by default.
--time     no comparison: the time of a call on this PC, before and after, both built with the phone's helpers.
--asm      no comparison: compiles both sides for the phone and writes the machine code as text, phone.s in the work folder.

The work folder holds code made from the game: outside the repository.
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
UNITS = ['tu_00213.c', 'tu_00214.c', 'tu_00219.c', 'tu_00228.c', 'tu_00234.c', 'tu_00235.c']
WANTED = ['4d9f6c0', '4dccdd0', '4dcd7d0', '4dcdfc0', '4e5eb50', '4e5f5e0', '4e5f640', '4dcd260', '4dcd540', '4dcd580', '4dcdff0',
          '4fc7ac0', '5594c50', '5336eb0', '5337000', '5337180', '55d6820', '55d6280', '55d7930', '55d71c0', '55d7120']
START = re.compile(r'^__attribute__\(\(noinline\)\) void f_([0-9a-f]+)\(Cpu \*c\) \{', re.M)
PHONE = ['--target=arm64-apple-ios17.0', '-O2', '-ffp-contract=off', '-mcpu=apple-m1', '-mllvm', '-disable-machine-sink', '-mllvm',
         '-enable-misched=false', '-mllvm', '-disable-vector-combine', '-w', '-isysroot', ROOT / 'tools' / 'ios' / 'sysroot', '-DRT_NEON_HELPERS',
         '-DRT_TSO', '-DRT_TSO_ALL', '-DRT_LOCK_FENCE', '-DRT_IMG_CONST', '-DIMAGE_BASE=0x140000000ull']   # rebuild.py's


def take(folder: Path, side: str):
    """The functions' text by name, each renamed to side_f_*."""
    found = {}
    for unit in UNITS:
        text = (folder / unit).read_text(encoding='utf-8')
        starts = [(m.start(), m[1]) for m in START.finditer(text)]
        for i, (at, name) in enumerate(starts):
            if name in WANTED:
                found[name] = text[at:starts[i + 1][0] if i + 1 < len(starts) else len(text)]
    if set(WANTED) - set(found):
        sys.exit(f'{folder}: not found: {" ".join(sorted(set(WANTED) - set(found)))}')
    own = re.compile(r'\bf_(' + '|'.join(WANTED) + r')(?=\((?:c\)|Cpu ))')
    return {n: own.sub(rf'{side}_f_\1', t) for n, t in found.items()}


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    for name in ('before', 'after', 'exe', 'work'):
        ap.add_argument(name, type=lambda p: Path(p).resolve())
    ap.add_argument('--cases', type=int, default=20000)
    ap.add_argument('--seed', type=int, default=1)
    ap.add_argument('--runtime', type=lambda p: Path(p).resolve(), default=RECOMP / 'src')
    ap.add_argument('--time', action='store_true')
    ap.add_argument('--asm', action='store_true')
    a = ap.parse_args()
    if a.work == ROOT or ROOT in a.work.parents:
        sys.exit(f'{a.work} must be outside the repository.')
    a.work.mkdir(parents=True, exist_ok=True)
    before, after = take(a.before, 'b'), take(a.after, 'a')
    outside = set(re.findall(r'(?<![ab]_)\bf_[0-9a-f]+(?=\(c\))', '\n'.join([*before.values(), *after.values()])))
    protos = ''.join(f'void {n}(Cpu *c);\n' for n in sorted(outside)) + ''.join(f'void {s}_f_{n}(Cpu *c);\n' for s in 'ab' for n in WANTED)
    header = '#define SF_FORMS 1\n#define SF_FILTER_UNIT 1\n#define SF_METER_UNIT 1\n' + (HERE.parent / 'sound_patch.h').read_text(encoding='utf-8')
    (a.work / 'functions.h').write_text('\n'.join([protos, header, *before.values(), *after.values()]), encoding='utf-8')
    (a.work / 'rt.h').write_bytes((a.runtime / 'rt.h').read_bytes() + (a.runtime / 'rt_vec.h').read_bytes())
    compat = RECOMP / 'tests' / 'win-compat'

    def run(cmd):
        p = subprocess.run([str(c) for c in cmd], capture_output=True, text=True)
        if p.returncode:
            sys.exit((p.stdout + p.stderr)[-6000:])
        return p.stdout
    if a.asm:
        (a.work / 'phone.c').write_text('#include "rt.h"\n#include "functions.h"\n', encoding='utf-8')
        run([CLANG, *PHONE, '-I', a.work, '-c', a.work / 'phone.c', '-o', a.work / 'phone.o'])
        text = run([Path(CLANG).with_name('llvm-objdump.exe'), '-d', '--no-show-raw-insn', a.work / 'phone.o'])
        (a.work / 'phone.s').write_text(text, encoding='utf-8')
        print(a.work / 'phone.s')
        return
    exe = a.work / 'sound_check.exe'
    cmd = [CLANG, '--target=x86_64-pc-windows-msvc', '-O2', '-ffp-contract=off', '-w', '-mcx16', '-msse4.1', '-mf16c', '-mfma', '-D_CRT_SECURE_NO_WARNINGS',
           '-DIMAGE_BASE=0x140000000ull', '-DRT_TSO', '-DRT_TSO_ALL', '-DRT_LOCK_FENCE', *(['-DRT_NEON_HELPERS', '-mavx2'] if a.time else []),
           '-isystem', compat, '-I', a.work, HERE / 'sound_check.c', compat / 'win_compat.c', '-o', exe]
    run(cmd)
    sys.exit(subprocess.run([str(exe), str(a.exe), str(a.cases), str(a.seed), *(['time'] if a.time else [])]).returncode)


if __name__ == '__main__':
    main()
