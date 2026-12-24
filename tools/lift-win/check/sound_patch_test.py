#!/usr/bin/env python3
"""Self-test of sound_patch.py's check of the hand-over between the two mixing threads, and of its layer for the interpreter
of the synthesizer programs, on text written here in the lifter's form (no code from a game).

    python tools/lift-win/check/sound_patch_test.py

The ordered text must pass in both forms the units come in, and each planted fault must be found. Exit code 1 if not.
"""
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import sound_patch as S  # noqa: E402

HEAD = '__attribute__((noinline)) void {}(Cpu *c) {{ FUNC_PROLOGUE();'
SWAP = '{{ u32 *p = (u32*)({}); int ok = __atomic_compare_exchange_n(p, &exp, want, 0, __ATOMIC_SEQ_CST, __ATOMIC_SEQ_CST); }}'
ADD = '{{ u32 *p = (u32*)({}); u64 a = (u64)__atomic_fetch_add(p, (u32)1, __ATOMIC_SEQ_CST); }}'
JOB = '(u8*)(r6 + (u64)(s64){}ll)'
MIX = '{ r4 -= 8; f_6d8da0(c); RELOAD_CALL(); }'
WORKER = [HEAD.format('f_537f810'), SWAP.format(JOB.format(120)), MIX, f'sst8({JOB.format(124)}, 0x0ull);', ADD.format(JOB.format(128)), 'return;']
OUTPUT = [HEAD.format('f_43ae230'), 'r0 = (u8)((u64)sld8(H(0x149ae9a04ull)));', 'sst8(H(0x149ae9a04ull), 0x1ull);', ADD.format('H(0x149ae9a08ull)'),
          SWAP.format('H(0x149ae9a00ull)'), 'r0 = (u32)((u64)sld32(H(0x149ae9a08ull)));', MIX, 'return;']
OTHER = [HEAD.format('f_1000'), 'return;']
PLACES = {name: places for _, name, places in S.HANDOVER}


def check(lines):
    """The check on the function `lines` starts with, between two others that have everything."""
    name = lines[0].split('void ')[1].split('(')[0]
    return S.handover(name, '\n'.join(OTHER + lines + [HEAD.format('f_2000'), *WORKER[1:], *OUTPUT[1:]]), PLACES[name])


def with_line(lines, i, a, b):
    assert a in lines[i], (lines[i], a)
    return [*lines[:i], lines[i].replace(a, b), *lines[i + 1:]]


def main():
    good = {'worker': WORKER, 'output': OUTPUT, 'output, forms of tighten.py': [l.replace('sld32(', 'a_ld32(') for l in OUTPUT]}
    bad = {
        'worker: end of the job plain': with_line(WORKER, 3, 'sst8', 'p_st8'),
        'worker: end of the job with no order of its own': with_line(WORKER, 3, 'sst8', 'st8'),
        'worker: weak exchange': with_line(WORKER, 1, 'SEQ_CST, __ATOMIC_SEQ_CST', 'RELAXED, __ATOMIC_RELAXED'),
        'worker: weak addition': with_line(WORKER, 4, 'SEQ_CST', 'RELAXED'),
        'worker: job ended before the mixing': [WORKER[0], WORKER[1], WORKER[3], WORKER[2], *WORKER[4:]],
        'worker: no mixing': [*WORKER[:2], *WORKER[3:]],
        'worker: twice': WORKER + WORKER,
        'output: plain look': with_line(OUTPUT, 1, 'sld8', 'k_ld8'),
        'output: plain offer': with_line(OUTPUT, 2, 'sst8', 'p_st8'),
        'output: weak taking back': with_line(OUTPUT, 4, 'SEQ_CST, __ATOMIC_SEQ_CST', 'RELAXED, __ATOMIC_RELAXED'),
        'output: plain wait': with_line(OUTPUT, 5, 'sld32', 'k_ld32'),
        'output: other word': with_line(OUTPUT, 5, '0x149ae9a08', '0x149ae9a0c'),
    }
    failed = [f'{n}: refused: {check(l)}' for n, l in good.items() if check(l)] + [f'{n}: not found' for n, l in bad.items() if not check(l)]
    if S.handover('f_537f810', '\n'.join(OTHER), PLACES['f_537f810']) is None:
        failed.append('function missing: not found')
    failed += program()
    print('\n'.join(failed) or f'{len(good)} ordered texts pass, {len(bad) + 1} faults found; the program layer changes its function alone, and only by name')
    sys.exit(bool(failed))


# The layer of its own: the interpreter of the synthesizer programs, in a unit with a function that is not listed.
INTERPRETER = [HEAD.format('f_40ec0').replace('PROLOGUE', 'PROLOGUE_Y'), '{ u64 v = r15; r4 -= 8; p_st64((u8*)r4, v); }',
               'x1 = sld128((u8*)(r0 + (u64)(s64)608ll)); xh1 = xz();', 'x1 = h_fma_ps(x1, x0, x0, 0, 0); xh1 = xz();',
               'sst128((u8*)(r0 + (u64)(s64)592ll), x1);', 'r5 = (u32)(((u64)sld16((u8*)(r3 + r6*2 + (u64)(s64)0ll))) & 0xffffffffull);',
               '{ r4 -= 8; p_st64((u8*)r4, (u64)H(0x140040f80ull)); SPILLY(); f_4d9f670(c); RELOADY(); }', 'x0 = h_vxorps(x0, x0); xh0 = xz();',
               'r4 += 8; do { c->r[0]=r0; } while (0); return;', 'rt_trap("fell off end of function"); }']
NEIGHBOUR = [HEAD.format('f_45f20'), 'x1 = sld128((u8*)(r0 + (u64)(s64)608ll)); xh1 = xz();', 'x1 = h_vmulps(x1, x0); xh1 = xz();', 'return;', '}']
PLAIN = ['{ u64 v = r15; r4 -= 8; sf_st64((u8*)r4, v); }', 'x1 = sf_ld128((u8*)(r0 + (u64)(s64)608ll)); xh1 = xz();',
         'x1 = sf_h_fma_ps(x1, x0, x0, 0, 0); xh1 = xz();', 'sf_st128((u8*)(r0 + (u64)(s64)592ll), x1);',
         'r5 = (u32)(((u64)sf_ld16((u8*)(r3 + r6*2 + (u64)(s64)0ll))) & 0xffffffffull);',
         '{ r4 -= 8; sf_st64((u8*)r4, (u64)H(0x140040f80ull)); SPILLY(); SF_OUT(); f_4d9f670(c); RELOADY(); }', 'x0 = h_vxorps(x0, x0); xh0 = xz();',
         'r4 += 8; do { c->r[0]=r0; } while (0); SF_OUT(); return;']


def program():
    """What is wrong with the layer of the interpreter, as a list."""
    unit = lambda body: '\n'.join(['#include "rt.h"', *OTHER, '}', *body, *NEIGHBOUR])
    failed = []
    new, fast, own = S.patch('tu_00000.c', unit(INTERPRETER), '/* header */', 'program')
    want = '\n'.join(['#include "rt.h"', '#define SF_FORMS 1', '/* header */', *OTHER, '}', INTERPRETER[0], *PLAIN, INTERPRETER[-1], *NEIGHBOUR])
    if (new, fast, list(own)) != (want, ['40ec0'], []):
        failed.append('program layer: not the plain forms in f_40ec0 alone')
    # Without --only the interpreter stays as the lift made it, and its unit is not among those written: the layer
    # was never run against the unchanged function, so a library gets it only when it is asked for by name.
    whole = S.patch('tu_00000.c', unit(INTERPRETER), '/* header */', None)
    if whole[1] or whole[0] != '\n'.join(['#include "rt.h"', '/* header */', *OTHER, '}', *INTERPRETER, *NEIGHBOUR]):
        failed.append('program layer: in the patch without --only, where nobody asked for it')
    if 'tu_00000.c' in S.units() or S.units('program') != ['tu_00000.c'] or set(S.units()) != {*S.FAST, *S.OWN}:
        failed.append('program layer: its unit is written without --only program, or not with it')
    if S.patch('tu_00000.c', unit(INTERPRETER), '/* header */', 'fast')[1] or S.patch('tu_00213.c', unit(INTERPRETER), '/* header */', 'program')[1]:
        failed.append('program layer: in another layer, or another unit')
    for what, line in (('a lock', '{ u32 *p = (u32*)(r1); (void)__atomic_fetch_add(p, (u32)1, __ATOMIC_SEQ_CST); }'), ("another thread's data", 'r0 = sld64((u8*)(c->gs_base + (u64)(s64)88ll));'),
                       ('a return behind a bare if', 'if (fl_zf(&F)) return;')):
        try:
            S.patch('tu_00000.c', unit([*INTERPRETER[:3], line, *INTERPRETER[3:]]), '/* header */', 'program')
            failed.append(f'program layer: {what} in the function: not refused')
        except SystemExit:
            pass
    return failed


if __name__ == '__main__':
    main()
