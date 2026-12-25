#!/usr/bin/env python3
"""Puts our changes to the title's streaming thread (stream_patch.h) into the lifted units that hold it.

    python tools/lift-win/stream_patch.py <units folder> <image.exe> <out folder> [--only tu_00167.c,...]

Writes the four changed units into the out folder and nothing else; rebuild.py takes them with a further --units
<out folder>. The units may be the lifter's, tighten.py's or hot_patch.py's. --only takes some of the units, for a lift
whose others stay as they are. A unit that has an earlier form of the changes gets this one in its place. What the changes do is in stream_patch.h, how they were
checked in check/stream_check.py.

The changes rest on what the title's functions do, so the tool compares the code of every function that was read for
them with a digest and stops when the image is another version. Each anchor must be there exactly once.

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
# unit: (the parts of stream_patch.h it needs, {function: [(anchor, the line to add behind it)]}). The anchor '' is the
# function's first line.
UNITS = {
    'tu_00099.c': ('SB_PASS_UNIT', {
        'f_2592c50': [('L_142592ce3:;', 'SB_TOP();'), ('L_142592d0f:;', 'SB_POOLS();'), ('L_1425933b3:;', 'SB_IDLE();')],
        'f_2591de0': [('', 'SB_STATE();')],
        'f_2594620': [('__atomic_exchange_n(', 'SB_READ();')]}),
    'tu_00219.c': ('SB_REQUEST_UNIT', {
        'f_50141e0': [('', 'SB_REQUEST();'), ('L_14501431e:;', 'SB_FAILED();')]}),
    'tu_00003.c': ('SB_GROUPS_UNIT', {
        'f_1b2e60': [('L_1401b2e81:;', 'SB_WALK(L_1401b2f51);')],
        'f_1b2cd0': [('H(0x1498cc2a6ull)', 'SB_FULL(L_1401b2d05);'), ('L_1401b2d76:;', 'SB_SCAN(L_1401b2dad);')]}),
    'tu_00167.c': ('SB_FIT_UNIT', {
        'f_3e44840': [('', 'SB_HOLD();'), ('H(0x143e448adull)', 'SB_ROOM();')]}),
}
# The title's functions the changes were derived from: (rva, bytes).
READ = [(0x14c640, 0x23a), (0x1b2b30, 0x4f), (0x1b2cd0, 0x138), (0x1b2e60, 0x31a), (0xf7bd0, 0x44), (0x2219570, 0x20),
        (0x2590e60, 0x54b), (0x2591de0, 0xf), (0x2592c50, 0x7fe), (0x2593450, 0x10b), (0x2593560, 0xf8a), (0x2594620, 0x9),
        (0x3e43ea0, 0x3c), (0x4dab690, 0xc7), (0x4f8ea40, 0x116), (0x4f8eb60, 0x3a), (0x5014330, 0x40), (0x5014370, 0x77),
        (0x50141e0, 0x14d), (0x50143f0, 0x26), (0x507af40, 0x515),
        # the fit of the levels, the jobs that wait and their lock, the use, the pressure byte
        (0x1b2b80, 0xc), (0x1b2b90, 0xc), (0x67e510, 0x8), (0x67e520, 0x8), (0x221c0c0, 0x63), (0x221c130, 0x43),
        (0x122ce0, 0x430), (0x4fd22d0, 0x348), (0x43c50a0, 0x399), (0x3e42b70, 0x102), (0x3e446e0, 0x154), (0x3e44840, 0x176),
        (0x3e449c0, 0x3c), (0x3e44a00, 0x48), (0x3e44a50, 0x2c4), (0x3e44d50, 0x2af), (0x3e45000, 0xda), (0x2279a30, 0x37d)]
DIGEST = '09484ab32d1c28a440ff4f3a49be0e541b6cbd727cd7c223343106f087ba678a'
START = re.compile(r'^__attribute__\(\(noinline\)\) void (f_[0-9a-f]+)\(Cpu \*c\) \{ FUNC_PROLOGUE(?:_Y)?\(\);$')


def digest(exe: Path, read=READ):
    """SHA-256 over the code in `read`, from the file (no load-time patch touches these functions)."""
    d = exe.read_bytes()
    pe = struct.unpack_from('<I', d, 0x3c)[0]
    n, opt = struct.unpack_from('<H', d, pe + 6)[0], struct.unpack_from('<H', d, pe + 20)[0]
    sections = [struct.unpack_from('<IIII', d, pe + 24 + opt + 40 * i + 8) for i in range(n)]
    h = hashlib.sha256()
    for rva, size in read:
        at = next(raw + rva - va for vsize, va, rawsize, raw in sections if va <= rva and rva + size <= va + rawsize)
        h.update(d[at:at + size])
    return h.hexdigest()


def without(text: str):
    """A unit that has the changes already (hot_patch.py keeps them), without them: as it was before."""
    lines = text.split('\n')
    first = [i for i, l in enumerate(lines) if re.fullmatch(r'#define SB_[A-Z]+_UNIT 1', l)]
    code = next(i for i, l in enumerate(lines) if START.match(l))
    if len(first) != 1 or not lines[first[0] + 1].startswith("/* Our changes to the title's streaming thread."):
        sys.exit('the unit has changes this tool did not make')
    depth, last = 0, None
    for i in range(first[0] + 1, code):
        depth += lines[i].startswith('#if') - lines[i].startswith('#endif')
        if lines[i].startswith('#endif') and not depth:
            last = i
        elif re.match(r'void f_[0-9a-f]+\(', lines[i]):
            break
    if last is None:
        sys.exit('the end of the earlier changes was not found')
    kept = lines[:first[0]] + [l for l in lines[last + 1:] if not re.fullmatch(r'SB_[A-Z]+\(.*\);', l)]
    if any('SB_' in l for l in kept):
        sys.exit('a part of the earlier changes would stay')
    return '\n'.join(kept)


def patch(text: str, part: str, functions: dict, header: str):
    """The unit's text with the header behind its #include "rt.h" and the lines at their anchors."""
    if '\n#define SB_' in text:
        text = without(text)
    lines = text.split('\n')
    at = {m[1]: i for i, l in enumerate(lines) if (m := START.match(l))}
    order = sorted(at.values()) + [len(lines)]
    add = {}
    for name, places in functions.items():
        if name not in at:
            sys.exit(f'{name} is not in the unit')
        lo = at[name]
        hi = order[order.index(lo) + 1]
        for anchor, line in places:
            found = [lo] if not anchor else [i for i in range(lo, hi) if (anchor in lines[i] if '(' in anchor else lines[i] == anchor)]
            if len(found) != 1:
                sys.exit(f'{name}: anchor {anchor} found {len(found)} times')
            if found[0] in add:
                sys.exit(f'{name}: two lines at one place')
            add[found[0]] = line
    inc = [i for i, l in enumerate(lines[:20]) if l == '#include "rt.h"']
    if len(inc) != 1:
        sys.exit('no #include "rt.h" at the top')
    add[inc[0]] = f'#define {part} 1\n{header.rstrip()}'
    out = []
    for i, l in enumerate(lines):
        out.append(l)
        if i in add:
            out.append(add[i])
    return '\n'.join(out)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument('units', type=lambda p: Path(p).resolve())
    ap.add_argument('exe', type=Path)
    ap.add_argument('out', type=lambda p: Path(p).resolve())
    ap.add_argument('--only', type=lambda s: s.split(','), default=list(UNITS))
    a = ap.parse_args()
    if set(a.only) - set(UNITS):
        sys.exit(f'--only: not one of {", ".join(UNITS)}')
    if a.out == ROOT or ROOT in a.out.parents or a.out == a.units:
        sys.exit(f'{a.out} must be outside the repository and not the input folder.')
    got = digest(a.exe)
    if got != DIGEST:
        sys.exit(f'{a.exe}: the streaming functions are not the ones these changes were made for (digest {got})')
    header = (HERE / 'stream_patch.h').read_text(encoding='utf-8')
    a.out.mkdir(parents=True, exist_ok=True)
    for unit, (part, functions) in UNITS.items():
        if unit not in a.only:
            continue
        text = (a.units / unit).read_text(encoding='utf-8')
        new = patch(text, part, functions, header)
        with open(a.out / unit, 'w', encoding='utf-8', newline='\n') as f:
            f.write(new)
        print(f'{unit}: {sum(len(p) for p in functions.values())} lines added in {", ".join(functions)}')


if __name__ == '__main__':
    main()
