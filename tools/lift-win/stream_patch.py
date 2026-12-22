#!/usr/bin/env python3
"""Puts our changes to the title's streaming thread (stream_patch.h) into the lifted units that hold it.

    python tools/lift-win/stream_patch.py <units folder> <image.exe> <out folder>

Writes the three changed units into the out folder and nothing else; rebuild.py takes them with a further --units
<out folder>. The units may be the lifter's or tighten.py's. What the changes do is in stream_patch.h, how they were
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
        'f_1b2cd0': [('L_1401b2d76:;', 'SB_SCAN(L_1401b2dad);')]}),
}
# The title's functions the changes were derived from: (rva, bytes).
READ = [(0x14c640, 0x23a), (0x1b2b30, 0x4f), (0x1b2cd0, 0x138), (0x1b2e60, 0x31a), (0xf7bd0, 0x44), (0x2219570, 0x20),
        (0x2590e60, 0x54b), (0x2591de0, 0xf), (0x2592c50, 0x7fe), (0x2593450, 0x10b), (0x2593560, 0xf8a), (0x2594620, 0x9),
        (0x3e43ea0, 0x3c), (0x4dab690, 0xc7), (0x4f8ea40, 0x116), (0x4f8eb60, 0x3a), (0x5014330, 0x40), (0x5014370, 0x77),
        (0x50141e0, 0x14d), (0x50143f0, 0x26), (0x507af40, 0x515)]
DIGEST = '5628974095a24e7ad7d28c1f976044289aea795afb927775bf492c53a92f5ec3'
START = re.compile(r'^__attribute__\(\(noinline\)\) void (f_[0-9a-f]+)\(Cpu \*c\) \{ FUNC_PROLOGUE(?:_Y)?\(\);$')


def digest(exe: Path):
    """SHA-256 over the code in READ, from the file (no load-time patch touches these functions)."""
    d = exe.read_bytes()
    pe = struct.unpack_from('<I', d, 0x3c)[0]
    n, opt = struct.unpack_from('<H', d, pe + 6)[0], struct.unpack_from('<H', d, pe + 20)[0]
    sections = [struct.unpack_from('<IIII', d, pe + 24 + opt + 40 * i + 8) for i in range(n)]
    h = hashlib.sha256()
    for rva, size in READ:
        at = next(raw + rva - va for vsize, va, rawsize, raw in sections if va <= rva and rva + size <= va + rawsize)
        h.update(d[at:at + size])
    return h.hexdigest()


def patch(text: str, part: str, functions: dict, header: str):
    """The unit's text with the header behind its #include "rt.h" and the lines at their anchors."""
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
    a = ap.parse_args()
    if a.out == ROOT or ROOT in a.out.parents or a.out == a.units:
        sys.exit(f'{a.out} must be outside the repository and not the input folder.')
    got = digest(a.exe)
    if got != DIGEST:
        sys.exit(f'{a.exe}: the streaming functions are not the ones these changes were made for (digest {got})')
    header = (HERE / 'stream_patch.h').read_text(encoding='utf-8')
    a.out.mkdir(parents=True, exist_ok=True)
    for unit, (part, functions) in UNITS.items():
        text = (a.units / unit).read_text(encoding='utf-8')
        new = patch(text, part, functions, header)
        with open(a.out / unit, 'w', encoding='utf-8', newline='\n') as f:
            f.write(new)
        print(f'{unit}: {sum(len(p) for p in functions.values())} lines added in {", ".join(functions)}')


if __name__ == '__main__':
    main()
