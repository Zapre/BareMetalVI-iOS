#!/usr/bin/env python3
"""Puts our changes for long steps of the title's world (step_patch.h) into the lifted units that hold them.

    python tools/lift-win/step_patch.py --units <folder> [--units <folder> ...] <image.exe> <out folder>

--units   folders with the lift's tu_*.c. A file in a later folder stands in for the one of the same name in an earlier
          one, as in rebuild.py: give the folders of the other patches after the lift's own.

Writes the three changed units into the out folder and nothing else; rebuild.py takes them with a last --units <out
folder>. A unit may be the lifter's, tighten.py's or hot_patch.py's. What changes is in step_patch.h, how it was checked
in check/step_check.py. A library built with them exports rt_step_most_ms; the host asks only such a library for a step
of the world over 100 ms (BAREMETAL_WORLD_STEP_MS).

The changes rest on what the title's functions do and on their constants, so the tool compares them with a digest and
stops when the image is another version. Each anchor must be there exactly once, followed by the lines that use its
value, and with the added lines taken out a unit must be its source again. check/step_patch_test.py tests those
refusals.

Input and output hold code made from the game: outside the repository.
"""
import argparse
import hashlib
import re
import struct
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
# unit: (the part of step_patch.h it needs, {function: [(anchor, the lines that must follow it, the line to add, the
# register, how far behind the anchor the last of those lines may be)]}).
# The anchor is the whole line that works out the rate times the step; the access helper's name differs between the
# forms of a unit. What follows it: the lines that use its value, in their order, with no other value put into its
# register before the last of them, and no way into or out of the lines between.
UNITS = {
    'tu_00037.c': ('SP_SMOOTH_UNIT', {
        'f_102ffa0': [(r'x1 = h_vmulss\(x0, \w+\(H\(0x14615d84cull\)\)\); xh1 = xz\(\);',
                       [r'\{ X128 t = h_bcd\(x1\); x1 = t; xh1 = xz\(\); \}', r'x3 = h_fma_ps\(x1, x3, x2, 0, 0\); xh3 = xz\(\);'],
                       'SP_WHOLE_WAY();', 'x1', 6)]}),
    'tu_00205.c': ('SP_TURN_UNIT', {
        'f_4b4fc60': [(r'x1 = h_vmulss\(x1, \w+\(H\(0x146159bd0ull\)\)\); xh1 = xz\(\);',
                       [r'\{ r4 -= 8; .*\bc->x\[1\]=x1; .*\bf_43bebf0\(c\); .*'],
                       'SP_WHOLE_TURN();', 'x1', 6)]}),
    'tu_00118.c': ('SP_AIM_UNIT', {
        'f_2c8fe70': [(r'x0 = h_vmulss\(x9, x0\); xh0 = xz\(\);',
                       [r'\{ X128 t = h_bcd\(x0\); x0 = t; xh0 = xz\(\); \}', r'x0 = h_fma_ps\(x3, x0, x2, 0, 0\); xh0 = xz\(\);'],
                       'SP_WHOLE_AIM();', 'x0', 60)]}),
}
# What the changes were derived from: the smoothing, its 18, the 0.75 and its square; the turn towards a line of
# points, the turn by a share below it, and the 10; the direction somebody keeps, and its 2 beside that 10. (rva, bytes).
READ = [(0x102ffa0, 0x327), (0x615d84c, 4), (0x6159cc4, 4), (0x615d380, 4), (0x4b4fc60, 0x13c), (0x43bebf0, 0x5e0), (0x6159bd0, 4),
        (0x2c8fe70, 0x4bc), (0x6159bd4, 4)]
DIGEST = '1ec559941be4300fecbd4c0f63c5bfa50fb4a7d93caeed8b0a8174212b3804c3'
START = re.compile(r'^__attribute__\(\(noinline\)\) void (f_[0-9a-f]+)\(Cpu \*c\) \{ FUNC_PROLOGUE(?:_Y)?\(\);$')


def digest(exe: Path):
    """SHA-256 over the bytes in READ, from the file (no load-time patch touches them)."""
    d = exe.read_bytes()
    pe = struct.unpack_from('<I', d, 0x3c)[0]
    n, opt = struct.unpack_from('<H', d, pe + 6)[0], struct.unpack_from('<H', d, pe + 20)[0]
    sections = [struct.unpack_from('<IIII', d, pe + 24 + opt + 40 * i + 8) for i in range(n)]
    h = hashlib.sha256()
    for rva, size in READ:
        at = next(raw + rva - va for vsize, va, rawsize, raw in sections if va <= rva and rva + size <= va + rawsize)
        h.update(d[at:at + size])
    return h.hexdigest()


def patch(unit: str, text: str, part: str, functions: dict, header: str):
    """The unit's text with the header behind its #include "rt.h" and the lines at their anchors. Exits when the unit
    is not what the change was made for."""
    lines = text.split('\n')
    if any(l.startswith('#define SP_') or 'SP_WHOLE_' in l for l in lines):
        sys.exit(f'{unit}: the change is in it already')
    at = {m[1]: i for i, l in enumerate(lines) if (m := START.match(l))}
    order = sorted(at.values()) + [len(lines)]
    add = {}
    for name, places in functions.items():
        if name not in at:
            sys.exit(f'{unit}: {name} is not there')
        lo = at[name]
        hi = order[order.index(lo) + 1]
        for anchor, uses, line, register, near in places:
            found = [i for i in range(lo, hi) if re.fullmatch(anchor, lines[i])]
            if len(found) != 1:
                sys.exit(f'{unit}: {name}: the anchor is there {len(found)} times')
            i, used = found[0], set()
            for use in uses:
                i = next((j for j in range(i + 1, min(found[0] + near + 1, hi)) if re.fullmatch(use, lines[j])), None)
                if i is None:
                    sys.exit(f'{unit}: {name}: the anchor\'s value is not used as the change expects')
                used.add(i)
            between = [lines[j] for j in range(found[0] + 1, i) if j not in used]
            if any(re.search(rf'\b{register} = ', l) for l in between):
                sys.exit(f'{unit}: {name}: another value comes between the anchor and its use')
            if any(l.startswith('L_') or 'goto ' in l for l in between):
                sys.exit(f'{unit}: {name}: a branch comes between the anchor and its use')
            add[found[0]] = line
    inc = [i for i, l in enumerate(lines[:20]) if l == '#include "rt.h"']
    if len(inc) != 1:
        sys.exit(f'{unit}: no #include "rt.h" at the top')
    head = f'#define {part} 1\n{header.rstrip()}'
    add[inc[0]] = head
    out = []
    for i, l in enumerate(lines):
        out.append(l)
        if i in add:
            out.append(add[i])
    new = '\n'.join(out)
    if undone(new, head, [place[2] for places in functions.values() for place in places]) != text:
        sys.exit(f'{unit}: more than the added lines changed')
    return new


def undone(text: str, head: str, added: list):
    """A changed unit's text without what patch() added."""
    lines = text.replace('\n' + head + '\n', '\n', 1).split('\n')
    return '\n'.join(l for l in lines if l not in added)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument('--units', action='append', required=True, type=lambda p: Path(p).resolve())
    ap.add_argument('exe', type=Path)
    ap.add_argument('out', type=lambda p: Path(p).resolve())
    a = ap.parse_args()
    if a.out == ROOT or ROOT in a.out.parents or a.out in a.units:
        sys.exit(f'{a.out} must be outside the repository and not an input folder.')
    got = digest(a.exe)
    if got != DIGEST:
        sys.exit(f'{a.exe}: the functions are not the ones these changes were made for (digest {got})')
    header = (HERE / 'step_patch.h').read_text(encoding='utf-8')
    a.out.mkdir(parents=True, exist_ok=True)
    for unit, (part, functions) in UNITS.items():
        src = next((d / unit for d in reversed(a.units) if (d / unit).exists()), None)
        if src is None:
            sys.exit(f'{unit} is in none of the folders')
        new = patch(unit, src.read_text(encoding='utf-8'), part, functions, header)
        with open(a.out / unit, 'w', encoding='utf-8', newline='\n') as f:
            f.write(new)
        print(f'{unit} from {src.parent}: {sum(len(p) for p in functions.values())} line added in {", ".join(functions)}')


if __name__ == '__main__':
    main()
