#!/usr/bin/env python3
"""Self-test of step_patch.py on text written here in the lifter's form (no code from a game).

    python tools/lift-win/check/step_patch_test.py

Each unit must be changed in each form it comes in, at the one place, and be its source again with the added lines taken
out; every unit that is not what the change was made for must be refused. Exit code 1 if not.
"""
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import step_patch as S  # noqa: E402

HEAD = '__attribute__((noinline)) void {}(Cpu *c) {{ FUNC_PROLOGUE_Y();'
END = ['return;', 'rt_trap("fell off end of function"); }']
HEADER = '/* the header */\n#ifdef SP_SMOOTH_UNIT\n#define SP_WHOLE_WAY() do { } while (0)\n#endif\n'
# The smoothing of a person's point: the product, its spreading over four floats, its use as the share of the way.
WAY = 'x1 = h_vmulss(x0, sldx32(H(0x14615d84cull))); xh1 = xz();'
SMOOTH = [HEAD.format('f_102ffa0'), 'L_1410301f6:;', 'x0 = a_ldx32(H(0x14abbef4cull)); xh0 = xz();', 'x2 = sld128((u8*)(r6 + (u64)(s64)5104ll)); xh2 = xz();',
          WAY, 'x0 = sld128((u8*)(r4 + (u64)(s64)48ll)); xh0 = xz();', 'x3 = h_vsubps(x0, x2); xh3 = xz();', '{ X128 t = h_bcd(x1); x1 = t; xh1 = xz(); }',
          'x3 = h_fma_ps(x1, x3, x2, 0, 0); xh3 = xz();', 'sst128((u8*)(r6 + (u64)(s64)5104ll), x3);', *END]
# The turn towards a line of points: the product, and the call that takes it in xmm1.
TURN_BY = 'x1 = h_vmulss(x1, sldx32(H(0x146159bd0ull))); xh1 = xz();'
CALL = '{ r4 -= 8; p_st64((u8*)r4, (u64)H(0x144b4fd38ull)); do { c->r[1]=r1; c->x[0]=x0; c->x[1]=x1; c->x[2]=x2; } while (0); f_43bebf0(c); RELOAD(); }'
TURN = [HEAD.format('f_4b4fc60'), 'x1 = a_ldx32(H(0x14abbef4cull)); xh1 = xz();', 'sst128((u8*)(r9 + (u64)(s64)0ll), x2);', TURN_BY,
        'sst128((u8*)(r8 + (u64)(s64)0ll), x0);', CALL, 'x0 = sld128((u8*)(r7 + (u64)(s64)0ll)); xh0 = xz();', *END]
# The direction somebody keeps: the product, its spreading, and its use far behind it.
AIM_BY = 'x0 = h_vmulss(x9, x0); xh0 = xz();'
AIM = [HEAD.format('f_2c8fe70'), 'L_142c9010b:;', 'x0 = a_ldx32(H(0x14abbef4cull)); xh0 = xz();', 'x1 = h_vaddss(x0, x0); xh1 = xz();', AIM_BY,
       '{ X128 t = h_bcd(x0); x0 = t; xh0 = xz(); }', *['x10 = h_vmulps(x4, x4); xh10 = xz();'] * 50, 'x2 = sld128((u8*)(r6 + (u64)(s64)12608ll)); xh2 = xz();',
       'x3 = h_vsubps(x1, x2); xh3 = xz();', 'x0 = h_fma_ps(x3, x0, x2, 0, 0); xh0 = xz();', *END]
# Another function of the unit with the same product: only the named function may be changed.
OTHER = [HEAD.format('f_1030400'), WAY, TURN_BY, AIM_BY, *END]
TOP = ['#define IMAGE_BASE 0x140000000ull', '#include "rt.h"', 'void f_1030400(Cpu *c);']
CASES = {'tu_00037.c': (SMOOTH, 'SP_WHOLE_WAY();', WAY), 'tu_00205.c': (TURN, 'SP_WHOLE_TURN();', TURN_BY), 'tu_00118.c': (AIM, 'SP_WHOLE_AIM();', AIM_BY)}


def result(unit, lines):
    """The changed text, or the reason it was refused."""
    part, functions = S.UNITS[unit]
    try:
        return S.patch(unit, '\n'.join(lines), part, functions, HEADER), None
    except SystemExit as e:
        return None, str(e.code)


def swap(lines, a, b):
    assert any(a in l for l in lines), a
    return [l.replace(a, b) for l in lines]


def cut(lines, part):
    assert any(part in l for l in lines), part
    return [l for l in lines if part not in l]


def after(lines, part, new):
    i = next(i for i, l in enumerate(lines) if part in l)
    return [*lines[:i + 1], *new, *lines[i + 1:]]


def main():
    failed, good, refused = [], 0, 0
    if set(CASES) != set(S.UNITS):
        failed.append(f'the units of the tool are {sorted(S.UNITS)}')
    for unit, (body, added, product) in CASES.items():
        part = S.UNITS[unit][0]
        whole = [*TOP, *body, *OTHER]
        tight = [l.replace('sldx32(H(0x146', 'k_ldx32(H(0x146') for l in whole]
        hot = [l.replace('sldx32(H(0x146', 'hp_ldx32(H(0x146').replace(' = sld128(', ' = hp_ld128(') for l in whole]
        forms = {'the lifter\'s': whole, 'tighten.py\'s': tight, 'hot_patch.py\'s': hot}
        for name, lines in forms.items():
            new, why = result(unit, lines)
            if new is None:
                failed.append(f'{unit}, {name} form: refused: {why}')
                continue
            good += 1
            out = new.split('\n')
            at = [i for i, l in enumerate(out) if l == added]
            body_product = next(l for l in lines if re.search(r'x\d = h_vmulss\(', l))
            first = next(i for i, l in enumerate(out) if l == body_product)
            if len(at) != 1 or at[0] != first + 1:
                failed.append(f'{unit}, {name} form: the line is not behind the product of the named function, once')
            if out[1:4] != ['#include "rt.h"', f'#define {part} 1', '/* the header */']:
                failed.append(f'{unit}, {name} form: the header is not behind the include')
            if S.undone(new, f'#define {part} 1\n{HEADER.rstrip()}', [added]) != '\n'.join(lines):
                failed.append(f'{unit}, {name} form: not its source again without the added lines')
            if result(unit, out)[0] is not None:
                failed.append(f'{unit}, {name} form: changed a second time')
        bad = {
            'the product twice in the function': after(whole, product, [product]),
            'no product': [*TOP, *cut(body, product), *OTHER],
            'another rate': [*TOP, *swap(body, *{'tu_00037.c': ('d84cull)', 'd84eull)'), 'tu_00205.c': ('9bd0ull', '9bd4ull'),
                                                 'tu_00118.c': ('vmulss(x9', 'vmulss(x8')}[unit]), *OTHER],
            'the product in another register': [*TOP, *swap(body, product[:5] + 'h_vmulss(', 'x5 = h_vmulss('), *OTHER],
            'a way in between the product and its use': after(whole, product, ['L_140000001:;']),
            'the function missing': [*TOP, *OTHER],
            'no include': cut(whole, '#include "rt.h"'),
        }
        if unit == 'tu_00037.c':
            bad.update({
                'the product not spread over the four floats': cut(whole, 'h_bcd(x1)'),
                'the product not the share of the way': swap(whole, 'h_fma_ps(x1, x3, x2, 0, 0)', 'h_fma_ps(x3, x1, x2, 0, 0)'),
                'the share used before it is spread': after(cut(whole, 'h_fma_ps(x1'), 'h_vsubps(x0, x2)', ['x3 = h_fma_ps(x1, x3, x2, 0, 0); xh3 = xz();']),
                'the uses far behind': after(whole, product, ['r0 = r0;'] * 6),
                'another value in the register before its use': after(whole, product, ['x1 = h_vxorps(x1, x1); xh1 = xz();']),
            })
        elif unit == 'tu_00118.c':
            bad.update({
                'the product not spread over the four floats': cut(whole, 'h_bcd(x0)'),
                'the product not the share of the way': swap(whole, 'h_fma_ps(x3, x0, x2, 0, 0)', 'h_fma_ps(x0, x3, x2, 0, 0)'),
                'the use far behind': after(whole, product, ['r0 = r0;'] * 8),
                'another value in the register before it is spread': after(whole, product, ['x0 = h_vxorps(x0, x0); xh0 = xz();']),
                'another value in the register before its use': after(whole, 'h_bcd(x0)', ['{ X128 t = h_bcd(x1); x0 = t; xh0 = xz(); }']),
            })
        else:
            bad.update({
                'the call does not take the product': swap(whole, 'c->x[1]=x1; ', ''),
                'another function is called': swap(whole, 'f_43bebf0(c)', 'f_43bebf8(c)'),
                'another value in the register before the call': after(whole, product, ['x1 = h_vxorps(x1, x1); xh1 = xz();']),
                'the call far behind': after(whole, product, ['r0 = r0;'] * 6),
            })
        for name, lines in bad.items():
            refused += 1
            if result(unit, lines)[0] is not None:
                failed.append(f'{unit}, {name}: not refused')
    print('\n'.join(failed) or f'{good} forms of the {len(CASES)} units changed at the one place, {refused + good} wrong units refused')
    sys.exit(bool(failed))


if __name__ == '__main__':
    main()
