#!/usr/bin/env python3
"""Self-test of step_patch.py on text written here in the lifter's form (no code from a game).

    python tools/lift-win/check/step_patch_test.py

The unit must be changed in each form it comes in, at the one place, and be its source again with the added lines taken
out; every unit that is not what the change was made for must be refused. Exit code 1 if not.
"""
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import step_patch as S  # noqa: E402

UNIT = 'tu_00037.c'
PART, FUNCTIONS = S.UNITS[UNIT]
HEAD = '__attribute__((noinline)) void {}(Cpu *c) {{ FUNC_PROLOGUE_Y();'
TOP = ['#define IMAGE_BASE 0x140000000ull', '#include "rt.h"', 'void f_102ffa0(Cpu *c);']
MUL = 'x1 = h_vmulss(x0, sldx32(H(0x14615d84cull))); xh1 = xz();'
BODY = ['L_1410301f6:;', 'x0 = a_ldx32(H(0x14abbef4cull)); xh0 = xz();', 'x2 = sld128((u8*)(r6 + (u64)(s64)5104ll)); xh2 = xz();', MUL,
        'x0 = sld128((u8*)(r4 + (u64)(s64)48ll)); xh0 = xz();', 'x3 = h_vsubps(x0, x2); xh3 = xz();', '{ X128 t = h_bcd(x1); x1 = t; xh1 = xz(); }',
        'x3 = h_fma_ps(x1, x3, x2, 0, 0); xh3 = xz();', 'sst128((u8*)(r6 + (u64)(s64)5104ll), x3);', 'return;',
        'rt_trap("fell off end of function"); }']
OTHER = [HEAD.format('f_1030400'), 'x1 = h_vmulss(x0, sldx32(H(0x14615d84cull))); xh1 = xz();', 'return;', 'rt_trap("fell off end of function"); }']
GOOD = [*TOP, HEAD.format('f_102ffa0'), *BODY, *OTHER]
HEADER = '/* the header */\n#ifdef SP_SMOOTH_UNIT\n#define SP_WHOLE_WAY() do { } while (0)\n#endif\n'


def result(lines):
    """The changed text, or the reason it was refused."""
    try:
        return S.patch(UNIT, '\n'.join(lines), PART, FUNCTIONS, HEADER), None
    except SystemExit as e:
        return None, str(e.code)


def swap(lines, a, b):
    assert any(a in l for l in lines), a
    return [l.replace(a, b) for l in lines]


def main():
    failed = []
    forms = {'the lifter\'s': GOOD, 'tighten.py\'s': swap(GOOD, 'sldx32(H(0x14615d84c', 'k_ldx32(H(0x14615d84c'),
             'hot_patch.py\'s': swap(swap(GOOD, 'sldx32(H(0x14615d84c', 'hp_ldx32(H(0x14615d84c'), 'x0 = sld128((u8*)(r4', 'x0 = hp_ld128((u8*)(r4')}
    for name, lines in forms.items():
        new, why = result(lines)
        if new is None:
            failed.append(f'{name} form: refused: {why}')
            continue
        out = new.split('\n')
        at = [i for i, l in enumerate(out) if l == 'SP_WHOLE_WAY();']
        mul = [i for i, l in enumerate(out) if 'h_vmulss(x0' in l and '0x14615d84c' in l]
        if len(at) != 1 or at[0] != mul[0] + 1 or '{ X128 t = h_bcd(x1)' not in out[at[0] + 3]:
            failed.append(f'{name} form: the line is not behind the product of the smoothing, once')
        if out[2] != f'#define {PART} 1' or out[1] != '#include "rt.h"' or '/* the header */' != out[3]:
            failed.append(f'{name} form: the header is not behind the include')
        if S.undone(new, f'#define {PART} 1\n{HEADER.rstrip()}', ['SP_WHOLE_WAY();']) != '\n'.join(lines):
            failed.append(f'{name} form: not its source again without the added lines')
        if result(out)[0] is not None:
            failed.append(f'{name} form: changed a second time')
    cut = lambda lines, part: [l for l in lines if part not in l]
    bad = {
        'the product twice in the function': [*GOOD[:8], MUL, *GOOD[8:]],
        'no product': cut(GOOD[:-4], '0x14615d84c') + OTHER,
        'another constant': swap(GOOD[:-4], '0x14615d84c', '0x14615d850') + OTHER,
        'the product in another register': swap(GOOD[:-4], 'x1 = h_vmulss(x0', 'x5 = h_vmulss(x0') + OTHER,
        'the product not spread over the four floats': cut(GOOD, 'h_bcd(x1)'),
        'the product not the share of the way': swap(GOOD, 'h_fma_ps(x1, x3, x2, 0, 0)', 'h_fma_ps(x3, x1, x2, 0, 0)'),
        'the share used before it is spread': [*GOOD[:10], GOOD[11], GOOD[10], *GOOD[12:]],
        'the uses far behind': [*GOOD[:9], *['r0 = r0;'] * 6, *GOOD[9:]],
        'the function missing': [*TOP, *OTHER],
        'no include': cut(GOOD, '#include "rt.h"'),
    }
    for name, lines in bad.items():
        if result(lines)[0] is not None:
            failed.append(f'{name}: not refused')
    print('\n'.join(failed) or f'{len(forms)} forms of the unit changed at the one place, {len(bad) + len(forms)} wrong units refused')
    sys.exit(bool(failed))


if __name__ == '__main__':
    main()
