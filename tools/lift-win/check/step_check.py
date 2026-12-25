#!/usr/bin/env python3
"""The three functions step_patch.py changes, before and after, beside the title's own x86-64 code, on this PC (x86-64
Windows).

    python tools/lift-win/check/step_check.py --units <folder> [--units <folder> ...] <units after> <image.exe> <work folder>
        [--cases 200000] [--seed 1] [--runtime <folder>] [--dylib <lib<stem>.dylib>]

--units    the folders step_patch.py was given, in its order: a unit before the change is the last one among them.
--runtime  the folder with rt.h and rt_vec.h that go with the units. This checkout's by default.
--dylib    the finished library built from the changed units: the arm64 code of the three functions and of the two below
           them is taken out of it, written as C instruction by instruction (a64run.py's reading), and run as one more
           side, which must give the changed lifted C's results. So what is compared is what ships.

Takes the lifted C of the three functions from both sides and of the two below them that run as themselves, builds
step_check.c around them and runs it; step_check.c says what is compared. Given the same folder for both sides it must
fail: the unchanged code never comes to rest at long steps.

The work folder holds code made from the game: outside the repository.
"""
import argparse
import collections
import os
import re
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
RECOMP = ROOT / 'crates' / 'baremetal-recomp'
CLANG = os.environ.get('BAREMETAL_TEST_CLANG') or os.path.join(os.environ.get('BAREMETAL_IOS_LLVM', r'C:\Program Files\LLVM\bin'), 'clang.exe')
CHANGED = {'tu_00037.c': ['102ffa0'], 'tu_00205.c': ['4b4fc60'], 'tu_00118.c': ['2c8fe70']}  # taken from both sides
SHARED = {'tu_00228.c': ['5305350'], 'tu_00183.c': ['43bebf0']}       # run as themselves on both
START = re.compile(r'^__attribute__\(\(noinline\)\) void f_([0-9a-f]+)\(Cpu \*c\) \{', re.M)


def take(unit: Path, names: list):
    """The text of each function of the unit, and the forms the unit's own head defines for them (hot_patch.py's)."""
    text = unit.read_text(encoding='utf-8')
    starts = [(m.start(), m[1]) for m in START.finditer(text)]
    found = {name: text[at:starts[i + 1][0] if i + 1 < len(starts) else len(text)] for i, (at, name) in enumerate(starts) if name in names}
    if set(names) - set(found):
        sys.exit(f'{unit}: not found: {" ".join(sorted(set(names) - set(found)))}')
    head = text[:text.index('\nvoid f_')].split('\n')
    return found, [l for l in head if l.startswith(('#define HP_', 'RT_INL X128 hp_', 'RT_INL void hp_'))]


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument('--units', action='append', required=True, type=lambda p: Path(p).resolve())
    for name in ('after', 'exe', 'work'):
        ap.add_argument(name, type=lambda p: Path(p).resolve())
    ap.add_argument('--cases', type=int, default=200000)
    ap.add_argument('--seed', type=int, default=1)
    ap.add_argument('--runtime', type=lambda p: Path(p).resolve(), default=RECOMP / 'src')
    ap.add_argument('--dylib', type=lambda p: Path(p).resolve())
    a = ap.parse_args()
    if a.work == ROOT or ROOT in a.work.parents:
        sys.exit(f'{a.work} must be outside the repository.')
    a.work.mkdir(parents=True, exist_ok=True)

    def find(unit, folders):
        src = next((d / unit for d in reversed(folders) if (d / unit).exists()), None)
        if src is None:
            sys.exit(f'{unit} is in none of the folders')
        return src
    text, protos, forms = [], [], []
    for unit, names in CHANGED.items():
        for side, folders in (('b', a.units), ('a', [*a.units, a.after])):
            found, head = take(find(unit, folders), names)
            forms += [l for l in head if l not in forms]
            for name, body in found.items():
                text.append(body.replace(f'void f_{name}(Cpu *c)', f'void {side}_f_{name}(Cpu *c)', 1))
                protos.append(f'void {side}_f_{name}(Cpu *c);')
    for unit, names in SHARED.items():
        found, head = take(find(unit, a.units), names)
        forms += [l for l in head if l not in forms]
        text += found.values()
    called = sorted(set(re.findall(r'\bf_[0-9a-f]+(?=\(c\))', '\n'.join(text))))
    header = '#define SP_SMOOTH_UNIT 1\n#define SP_TURN_UNIT 1\n#define SP_AIM_UNIT 1\n' + (HERE.parent / 'step_patch.h').read_text(encoding='utf-8')
    (a.work / 'functions.h').write_text('\n'.join([*protos, *(f'void {n}(Cpu *c);' for n in called), *forms, header, *text]), encoding='utf-8')
    (a.work / 'rt.h').write_bytes((a.runtime / 'rt.h').read_bytes() + (a.runtime / 'rt_vec.h').read_bytes())
    compat = RECOMP / 'tests' / 'win-compat'
    exe = a.work / 'step_check.exe'
    cmd = [CLANG, '--target=x86_64-pc-windows-msvc', '-O2', '-ffp-contract=off', '-w', '-mcx16', '-msse4.1', '-mf16c', '-mfma', '-D_CRT_SECURE_NO_WARNINGS',
           '-DIMAGE_BASE=0x140000000ull', '-DRT_TSO', '-DRT_TSO_ALL', '-DRT_LOCK_FENCE', '-isystem', compat, '-I', a.work, HERE / 'step_check.c',
           compat / 'win_compat.c', '-o', exe]
    if a.dylib:
        cmd += arm_side(a)
    p = subprocess.run([str(c) for c in cmd], capture_output=True, text=True)
    if p.returncode:
        sys.exit((p.stdout + p.stderr)[-6000:])
    sys.exit(subprocess.run([str(exe), str(a.exe), str(a.cases), str(a.seed), *([str(a.dylib)] if a.dylib else [])]).returncode)


def arm_side(a):
    """Writes and compiles arm.c, the library's arm64 code of the five functions as C; returns what the build of
    step_check.c needs for it."""
    sys.path.insert(0, str(HERE))
    import a64run as A
    dl = A.Dylib(a.dylib, a.work / 'dylib.pkl')
    run = [f'f_{n}' for names in CHANGED.values() for n in names]
    roots = set(run) | {f'f_{n}' for names in SHARED.values() for n in names}
    have, todo, unknown = {}, set(roots), collections.Counter()
    while todo:
        for n, code in dl.disassemble(todo).items():
            have[n] = A.translate(dl, n, code, unknown, None)
        if todo - have.keys():
            sys.exit(f'{a.dylib}: not found: {" ".join(sorted(todo - have.keys()))}')
        # The helpers a unit brings with it are part of the code; the title's functions below are the models.
        todo = {c for _, calls in have.values() for c in calls if not re.fullmatch(r'f_[0-9a-f]+', c)} - have.keys()
    if unknown:
        sys.exit(f'{a.dylib}: arm64 code the reading does not know: {dict(unknown)}')
    models = sorted({c for _, calls in have.values() for c in calls} - have.keys())
    text = [A.PRELUDE, 'A64 G;\nvoid a64_enter(u64 sp) { memset(&G, 0x5a, sizeof G); G.sp = sp; }\n',
            ''.join(f'void A_{n}(void);\n' for n in [*have, *models]), ''.join(f'void {n}(Cpu *c);\n' for n in models),
            ''.join(f'void A_{n}(void) {{ {n}((Cpu *)g->x[0]); }}\n' for n in models), *(t for t, _ in have.values()),
            ''.join(f'void m_{n}(Cpu *c) {{ run(A_{n}, c); }}\n' for n in run)]
    (a.work / 'arm.c').write_text(''.join(text), encoding='utf-8')
    compat = RECOMP / 'tests' / 'win-compat'
    obj = a.work / 'arm.obj'
    cmd = [CLANG, '--target=x86_64-pc-windows-msvc', '-w', '-D_CRT_SECURE_NO_WARNINGS', '-isystem', compat, '-O1', '-ffp-contract=off', '-fno-strict-aliasing',
           '-mcx16', '-msse4.1', '-mf16c', '-mfma', '-DRT_TSO', '-DRT_TSO_ALL', '-DRT_LOCK_FENCE', '-I', a.work, '-c', a.work / 'arm.c', '-o', obj]
    p = subprocess.run([str(c) for c in cmd], capture_output=True, text=True)
    if p.returncode:
        sys.exit((p.stdout + p.stderr)[-6000:])
    print(f'{a.dylib.name}: the arm64 code of {" ".join(sorted(roots))} and of {len(have) - len(roots)} helpers; models below: {len(models)}')
    return ['-DARM_SIDE', f'-DARM_IMG={dl.of["IMG"]:#x}ull', f'-DARM_GUARD={A.guard(dl):#x}ull', obj]


if __name__ == '__main__':
    main()
