#!/usr/bin/env python3
"""Puts cheaper forms of the title's sound mixer loops (sound_patch.h) into the lifted units that hold them.

    python tools/lift-win/sound_patch.py --units <folder> [--units <folder> ...] <image.exe> <out folder>
        [--only fast|own|program]

--units   folders with the lift's tu_*.c. A file in a later folder stands in for the one of the same name in an earlier
          one, as in rebuild.py: give the folder of another patch after the lift's own.
--only    fast: only the plain forms in the listed functions; own: only the loops written by hand; program: only the
          plain forms in the interpreter of the title's synthesizer programs (a layer of its own: one more unit, for an
          image that has the others already). Without --only the interpreter is left as it is: its plain forms have
          not been compared with the unchanged function (check/sound_check.py has no program to run it with) and
          nobody has heard them, so they go into a library only when asked for by name.

Writes the changed units into the out folder and nothing else; rebuild.py takes them with a last --units <out folder>.
The units may be the lifter's or tighten.py's. What changes is in sound_patch.h, how it was checked in
check/sound_check.py.

The tool compares the code of every function it changes with a digest and stops when the image is another version. Each
anchor must be there exactly once, and with the replacements undone each unit must be its source again. It also stops
if the places where two threads hand each other the mixer's data are not ordered (HANDOVER; sound_patch.h says why
that matters). check/sound_patch_test.py tests that part.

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
# Functions that get the plain forms, by unit. All of them read and write blocks of samples, filter states and
# parameters that belong to the block being mixed, on whichever of two threads mixes it (sound_patch.h).
FAST = {
    'tu_00213.c': ['4dcd260', '4dcd580', '4dcdff0'],         # voices: delay places, a ring's samples, adding to the buses
    'tu_00219.c': ['4fc7ac0'],                               # voices: resampling
    'tu_00228.c': ['5336eb0', '5337000', '5337180'],         # the reverb with four channels
    'tu_00234.c': ['5594c50'],                               # the reverbs with one channel
    'tu_00235.c': ['55d6820', '55d6280', '55d7930', '55d71c0', '55d7120'],  # steps of the title's effect programs
}
# A layer of its own (--only program): the interpreter that runs a voice's or a bus's synthesizer program for one block. It
# is the mixer's hottest function (4.3 of the 47 points of a core the mixer's thread took in the boat scene), and every one
# of its 978 loads and stores of four samples has a barrier of its own. It is only called from the two functions that the
# mixing of a block reaches (f_4e38b40 for a voice, f_4e59c00 for a bus), it holds no lock and no flag another thread waits
# for, and the steps it calls (tu_00235 above) have had the plain forms since the first version: they work on the same
# buffers under the same hand-over. It is not part of the patch without --only: see there.
PROGRAM = {
    'tu_00000.c': ['40ec0'],
}
# Loops written by hand: unit: (part of the header, {function: [(anchor, line to add behind it)]}); '' is the function's
# first line.
OWN = {
    'tu_00213.c': ('SF_FILTER_UNIT', {
        'f_4d9f6c0': [('', 'SN_CLEAR();')],
        'f_4dccdd0': [('', 'SN_TWO_FILTERS();')],
        'f_4dcd7d0': [('', 'SN_FILTER4();')]}),
    'tu_00214.c': ('SF_METER_UNIT', {
        'f_4e5eb50': [('L_144e5ec20:;', 'SN_METER_BLOCK();'), ('if (fl_cf(&F)) goto L_144e5ec20;', 'SN_METER_NEXT();'),
                      ('L_144e5ec7e:;', 'SN_METER_SUM();')]}),
}
# The changed functions and the ones their hand-written forms stand for: (rva, bytes).
READ = [(0x4d9f6c0, 0xfe), (0x4dccdd0, 0xf4), (0x4dcd260, 0x2d1), (0x4dcd540, 0x35), (0x4dcd580, 0x1fe), (0x4dcd7d0, 0x7ef),
        (0x4dcdfc0, 0x26), (0x4dcdff0, 0xaef), (0x4e5eb50, 0xa8e), (0x4e5f5e0, 0x58), (0x4e5f640, 0x83), (0x4fc7ac0, 0x142),
        (0x5336eb0, 0x150), (0x5337000, 0x17b), (0x5337180, 0xbf9), (0x5594c50, 0xcce), (0x55d6280, 0x1f4), (0x55d6820, 0x23f),
        (0x55d7120, 0x49), (0x55d71c0, 0xbd), (0x55d7930, 0x10b)]
DIGEST = '2e76eaba84254601163946f1d77949a0500d5e03e5a033a4b9fb81fbae300318'
READ_PROGRAM = [(0x40ec0, 0x5052)]
DIGEST_PROGRAM = '82f3ece1f7f241b2f87a5dd4b403e2733f72b5cb61852805a297f9a66eb90d41'
# Where a block's data goes from one thread to the other: unit, function, what must be there in this order.
SEQ = r'__ATOMIC_SEQ_CST\)'
TAKE = SEQ[:-2] + ', ' + SEQ
HANDOVER = [
    ('tu_00229.c', 'f_537f810', [                        # the audio worker
        ('the taking', r'\(r6 \+ \(u64\)\(s64\)120ll\)\).*__atomic_compare_exchange_n\(p, .*' + TAKE),
        ('the mixing', r'\bf_6d8da0\(c\)'),
        ('the end of the job', r'^(?:sst8|a_st8)\(\(u8\*\)\(r6 \+ \(u64\)\(s64\)124ll\), 0x0ull\);'),
        ('the count', r'\(r6 \+ \(u64\)\(s64\)128ll\)\).*__atomic_fetch_add\(p, .*' + SEQ)]),
    ('tu_00182.c', 'f_43ae230', [                        # the sound output thread
        ('the look for an old job', r'\b(?:sld8|a_ld8)\(H\(0x149ae9a04ull\)\)'),
        ('the offer', r'^(?:sst8|a_st8)\(H\(0x149ae9a04ull\), 0x1ull\);'),
        ('the count', r'H\(0x149ae9a08ull\).*__atomic_fetch_add\(p, .*' + SEQ),
        ('the taking back', r'H\(0x149ae9a00ull\).*__atomic_compare_exchange_n\(p, .*' + TAKE),
        ('the wait for the worker', r'\b(?:sld32|a_ld32)\(H\(0x149ae9a08ull\)\)'),
        ('the mixing', r'\bf_6d8da0\(c\)')])]
START = re.compile(r'^__attribute__\(\(noinline\)\) void (f_[0-9a-f]+)\(Cpu \*c\) \{ FUNC_PROLOGUE(?:_Y)?\(\);$')
MEMORY = re.compile(r'\b(?:sf_|s|[katpy]_|ps_|yt_)?(ldx|ld|st)(8|16|32|64|128)\(')
FLOAT = re.compile(r'\b(?:sf_)?((?:[hy]_v(?:add|sub|mul)ps|h_v(?:add|sub|mul)ss|[hy]_fma_ps|h_fma_ss|h_vhaddps)\()')
CALL = re.compile(r'\b(?=(?:f_[0-9a-f]+\(c\)|rt_dispatch\(c, ))')
PLACE = 'f_4dcd540(c)'
# Nothing of these may be in a function that gets the plain forms: a lock, a fence, another thread's data by gs.
FORBIDDEN = re.compile(r'__atomic|gs_base|RT_LOCK|casal|yield')


def digest(exe: Path, read=None):
    """SHA-256 over the code in READ (or `read`), from the file (no load-time patch touches these functions)."""
    d = exe.read_bytes()
    pe = struct.unpack_from('<I', d, 0x3c)[0]
    n, opt = struct.unpack_from('<H', d, pe + 6)[0], struct.unpack_from('<H', d, pe + 20)[0]
    sections = [struct.unpack_from('<IIII', d, pe + 24 + opt + 40 * i + 8) for i in range(n)]
    h = hashlib.sha256()
    for rva, size in READ if read is None else read:
        at = next(raw + rva - va for vsize, va, rawsize, raw in sections if va <= rva and rva + size <= va + rawsize)
        h.update(d[at:at + size])
    return h.hexdigest()


def plain(line: str):
    """A line of a listed function with the plain forms."""
    line = MEMORY.sub(r'sf_\1\2(', line)
    line = FLOAT.sub(r'sf_\1', line)
    line = CALL.sub('SF_OUT(); ', line).replace('SF_OUT(); ' + PLACE, 'sn_ring_place(c)')
    return re.sub(r'\breturn;', 'SF_OUT(); return;', line)


def undone(line: str):
    """What a line is with every name of an access or a float helper in one form and without our calls."""
    line = line.replace('SF_OUT(); ', '').replace('sn_ring_place(c)', PLACE)
    return FLOAT.sub(r'\1', MEMORY.sub(r'\1\2(', line))


def handover(name: str, text: str, places):
    """What is wrong with the hand-over in function `name` of a unit's text, or None."""
    lines = text.split('\n')
    at = [i for i, l in enumerate(lines) if (m := START.match(l)) and m[1] == name]
    if len(at) != 1:
        return f'{name} is there {len(at)} times'
    end = next((i for i in range(at[0] + 1, len(lines)) if START.match(lines[i])), len(lines))
    i = at[0] + 1
    for what, form in places:
        i = next((j for j in range(i, end) if re.search(form, lines[j])), None)
        if i is None:
            return f'{name}: {what} is not there in its ordered form, or not in its place'
        i += 1
    return None


def patch(unit: str, text: str, header: str, only=None):
    lines = text.split('\n')
    at = {m[1]: i for i, l in enumerate(lines) if (m := START.match(l))}
    order = sorted(at.values()) + [len(lines)]
    fast = (FAST.get(unit, []) if only in (None, 'fast') else []) + (PROGRAM.get(unit, []) if only == 'program' else [])
    part, own = OWN.get(unit, ('', {})) if only in (None, 'own') else ('', {})
    new, add = list(lines), {}

    def span(name):
        if name not in at:
            sys.exit(f'{unit}: {name} is not there')
        lo = at[name]
        return lo, order[order.index(lo) + 1]
    for name in fast:
        lo, hi = span('f_' + name)
        for i in range(lo + 1, hi):
            if FORBIDDEN.search(lines[i]):
                sys.exit(f'{name}: not for the plain forms: {lines[i][:120]}')
            new[i] = plain(lines[i])
            if re.search(r'(?:\)|else) (?:SF_OUT|return)', new[i]):
                sys.exit(f'{name}: a return behind a bare if: {lines[i][:120]}')
    for name, places in own.items():
        lo, hi = span(name)
        for anchor, line in places:
            found = [lo] if not anchor else [i for i in range(lo, hi) if lines[i] == anchor]
            if len(found) != 1:
                sys.exit(f'{name}: anchor {anchor} found {len(found)} times')
            if found[0] in add:
                sys.exit(f'{name}: two lines at one place')
            add[found[0]] = line
    inc = [i for i, l in enumerate(lines[:20]) if l == '#include "rt.h"']
    if len(inc) != 1:
        sys.exit(f'{unit}: no #include "rt.h" at the top')
    defines = (['SF_FORMS'] if fast else []) + ([part] if part else [])
    if '4dcd260' in fast and 'SF_FILTER_UNIT' not in defines:
        defines.append('SF_FILTER_UNIT')
    add[inc[0]] = ''.join(f'#define {d} 1\n' for d in defines) + header.rstrip()
    if [undone(l) for l in new] != [undone(l) for l in lines]:
        sys.exit(f'{unit}: more than the listed forms changed')
    out = []
    for i, l in enumerate(new):
        out.append(l)
        if i in add:
            out.append(add[i])
    return '\n'.join(out), fast, own


def units(only=None):
    """The units a run writes: the mixer's by default or by their layer, the interpreter's only when it is named."""
    return sorted({**(FAST if only in (None, 'fast') else {}), **(OWN if only in (None, 'own') else {}),
                   **(PROGRAM if only == 'program' else {})})


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument('--units', action='append', required=True, type=lambda p: Path(p).resolve())
    ap.add_argument('exe', type=Path)
    ap.add_argument('out', type=lambda p: Path(p).resolve())
    ap.add_argument('--only', choices=['fast', 'own', 'program'])
    a = ap.parse_args()
    if a.out == ROOT or ROOT in a.out.parents or a.out in a.units:
        sys.exit(f'{a.out} must be outside the repository and not an input folder.')
    got = digest(a.exe)
    if a.only != 'program' and got != DIGEST:
        sys.exit(f'{a.exe}: the mixer functions are not the ones these changes were made for (digest {got})')
    got = digest(a.exe, READ_PROGRAM)
    if a.only == 'program' and got != DIGEST_PROGRAM:
        sys.exit(f'{a.exe}: the interpreter of the synthesizer programs is not the one this change was made for (digest {got})')
    find = lambda unit: next((d / unit for d in reversed(a.units) if (d / unit).exists()), None)
    for unit, name, places in HANDOVER:
        src = find(unit)
        wrong = f'{unit} is in none of the folders' if src is None else handover(name, src.read_text(encoding='utf-8'), places)
        if wrong:
            sys.exit(f'the order between the two mixing threads is not certain: {wrong}')
    header = (HERE / 'sound_patch.h').read_text(encoding='utf-8')
    a.out.mkdir(parents=True, exist_ok=True)
    for unit in units(a.only):
        src = find(unit)
        if src is None:
            sys.exit(f'{unit} is in none of the folders')
        new, fast, own = patch(unit, src.read_text(encoding='utf-8'), header, a.only)
        with open(a.out / unit, 'w', encoding='utf-8', newline='\n') as f:
            f.write(new)
        print(f'{unit} from {src.parent}: plain forms in {len(fast)} functions, own loops in {", ".join(own) or "none"}')


if __name__ == '__main__':
    main()
