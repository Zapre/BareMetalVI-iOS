#!/usr/bin/env python3
"""The change of gc_patch.py, checked in the finished libraries on this PC (x86-64 Windows).

    python tools/lift-win/check/gc_check.py <library before> <library after> <image.exe> <work folder> [--cases 3000] [--seed 1]

Takes the arm64 code of the functions around the title's collector out of both libraries, writes it as C instruction by
instruction (a64run.py's reading) and runs it in gc_check.c with a made-up heap, threads and stacks; gc_check.c says what
is checked. The library before must lose the object exactly as on the phone (a read of 0x6c), the one after must keep it
and every other word a thread holds, and must put nothing into the queue that no thread holds.

The work folder holds code made from the game: outside the repository.
"""
import argparse
import collections
import re
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import a64run as A  # noqa: E402
import step_check as K  # noqa: E402

RUN = ['f_138bfe0', 'f_3e1b0d0', 'f_845e20']
OWN = RUN + ['f_7cd470', 'f_53c7f30', 'f_3e1b1d0', 'f_4f50610', 'f_4f506c0']  # as themselves; the rest are models
A.IMPORTS.update({'pthread_self': ('g->x[0] = gc_self();', 1), 'pthread_get_stackaddr_np': ('g->x[0] = gc_top(g->x[0]);', 1),
                  'pthread_get_stacksize_np': ('g->x[0] = gc_size(g->x[0]);', 1)})
EXTRA = '''
u64 gc_self(void), gc_top(u64), gc_size(u64);
A64 G;
void a64_enter(u64 sp) { memset(&G, 0x5a, sizeof G); G.sp = sp; }
u64 a64_sp(void) { return G.sp; }
void a64_set(u64 sp) { G.sp = sp; }
void a64_get(void *p) { _Static_assert(sizeof G <= 0x600, "Thread.a64"); memcpy(p, &G, sizeof G); }
void a64_put(const void *p) { memcpy(&G, p, sizeof G); }
u64 *a64_x(void) { return G.x; }
u64 *a64_d(int i) { return &G.v[i].d[0]; }
'''


def build(dylib, side, a):
    d = a.work / side
    d.mkdir(parents=True, exist_ok=True)
    dl = A.Dylib(dylib, d / 'dylib.pkl')
    have, todo, unknown = {}, set(OWN), collections.Counter()
    while todo:
        for n, code in dl.disassemble(todo).items():
            have[n] = A.translate(dl, n, code, unknown, None)
        if todo - have.keys():
            sys.exit(f'{dylib}: not found: {" ".join(sorted(todo - have.keys()))}')
        todo = {c for _, calls in have.values() for c in calls if not re.fullmatch(r'f_[0-9a-f]+', c)} - have.keys()
    if unknown:
        sys.exit(f'{dylib}: arm64 code the reading does not know: {dict(unknown)}')
    models = sorted({c for _, calls in have.values() for c in calls} - have.keys())
    (d / 'arm.c').write_text(''.join([
        A.PRELUDE, EXTRA, ''.join(f'void A_{n}(void);\n' for n in [*have, *models]), ''.join(f'void {n}(Cpu *c);\n' for n in models),
        ''.join(f'void A_{n}(void) {{ {n}((Cpu *)g->x[0]); }}\n' for n in models), *(t for t, _ in have.values()),
        ''.join(f'void m_{n}(Cpu *c) {{ run(A_{n}, c); }}\n' for n in RUN)]), encoding='utf-8')
    (d / 'rt.h').write_bytes((K.RECOMP / 'src' / 'rt.h').read_bytes() + (K.RECOMP / 'src' / 'rt_vec.h').read_bytes())
    compat = K.RECOMP / 'tests' / 'win-compat'
    exe = d / 'gc_check.exe'
    cmd = [K.CLANG, '--target=x86_64-pc-windows-msvc', '-w', '-D_CRT_SECURE_NO_WARNINGS', '-DIMAGE_BASE=0x140000000ull', '-isystem', compat, '-O1',
           '-ffp-contract=off', '-fno-strict-aliasing', '-fasync-exceptions', '-mcx16', '-msse4.1', '-mf16c', '-mfma', '-DRT_TSO', '-DRT_TSO_ALL', '-DRT_LOCK_FENCE',
           f'-DARM_IMG={dl.of["IMG"]:#x}ull', f'-DARM_GUARD={A.guard(dl):#x}ull', f'-DARM_HOST={data_symbol(dl, "_rt_gc_host"):#x}ull',
           '-I', d, d / 'arm.c', HERE / 'gc_check.c', compat / 'win_compat.c', '-o', exe]
    p = subprocess.run([str(c) for c in cmd], capture_output=True, text=True)
    if p.returncode:
        sys.exit((p.stdout + p.stderr)[-6000:])
    print(f'{side}: {dylib}: {len(have)} functions as themselves ({", ".join(sorted(have.keys() - set(OWN))) or "no helpers"}), {len(models)} models')
    return exe


def data_symbol(dl, name):
    t = subprocess.run([str(A.NM), str(dl.path)], capture_output=True, text=True, check=True).stdout
    m = re.search(rf'^([0-9a-f]+) \S {name}$', t, re.M)
    return int(m[1], 16) if m else 0


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    for name in ('before', 'after', 'exe', 'work'):
        ap.add_argument(name, type=lambda p: Path(p).resolve())
    ap.add_argument('--cases', type=int, default=3000)
    ap.add_argument('--seed', type=int, default=1)
    a = ap.parse_args()
    if a.work == K.ROOT or K.ROOT in a.work.parents:
        sys.exit(f'{a.work} must be outside the repository.')
    bad = 0
    for dylib, side in ((a.before, 'old'), (a.after, 'new')):
        exe = build(dylib, side, a)
        bad |= subprocess.run([str(exe), str(a.exe), str(dylib), str(a.cases), str(a.seed), side], timeout=900).returncode
    sys.exit(1 if bad else 0)


if __name__ == '__main__':
    main()
