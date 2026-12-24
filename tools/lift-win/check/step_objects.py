#!/usr/bin/env python3
"""What did step_patch.py change in the objects of its units?

    python tools/lift-win/check/step_objects.py <base.o> <new.o> [<base.o> <new.o> ...]

One pair for each changed unit, named after it (tu_00037.o). Both objects are disassembled with their relocations and
compared function by function, addresses dropped (fence_cmp.py's reading). The names must be the same, every function
but the unit's changed one must be the base's instruction for instruction and relocation for relocation, the changed one
must differ, and of all the objects only the new one of the smoothing's unit may define rt_step_most_ms. Prints the
counts and what the change added to each changed function, without the places its branches go to. Exit code 1 if not.

The new object must come from the base's header and flags (rebuild.py --as-reused), or every function that uses a
helper the header has changed since differs. The objects hold code made from the game: outside the repository.
"""
import difflib
import re
import subprocess
import sys
from pathlib import Path

sys.path[:0] = [str(Path(__file__).resolve().parent), str(Path(__file__).resolve().parent.parent)]
import fence_cmp as F  # noqa: E402
import step_patch as S  # noqa: E402

WORD = '_rt_step_most_ms'
SAYS = 'SP_SMOOTH_UNIT'                         # the part of step_patch.h that defines the word


def words(path):
    """The names an object defines for others."""
    nm = F.OBJDUMP.with_name('llvm-nm.exe')
    out = subprocess.run([str(nm), '-g', '--defined-only', '--just-symbol-name', str(path)], capture_output=True, text=True).stdout
    return {l.strip() for l in out.splitlines() if l.strip()}


def pair(base_at, new_at):
    """What is wrong with one unit's two objects; prints what changed."""
    unit = Path(new_at).stem + '.c'
    if unit not in S.UNITS:
        return [f'{new_at}: step_patch.py changes no unit of that name']
    part, functions = S.UNITS[unit]
    changed = {'_' + name for name in functions}
    base, new = F.functions(base_at), F.functions(new_at)
    wrong = []
    if set(base) != set(new):
        wrong.append(f'{unit}: the functions differ: {sorted(set(base) ^ set(new))[:8]}')
    differ = sorted(n for n in set(base) & set(new) if F.normal(base[n]) != F.normal(new[n]))
    if set(differ) != changed:
        wrong.append(f'{unit}: the functions that differ are {differ[:8]}, not {sorted(changed)}')
    said = (WORD in words(base_at), WORD in words(new_at))
    if said != (False, part == SAYS):
        wrong.append(f'{unit}: {WORD} is defined in base and new: {said}')
    print(f'{unit}: {len(new)} functions; {len(set(base) & set(new)) - len(differ)} the same instruction for instruction; changed: '
          f'{" ".join(differ) or "none"}' + (f'; the new object says {WORD}' if said[1] else ''))
    for n in differ:
        # Shown without the places branches go to: they move with what was added.
        a, b = ([re.sub(r'#\d+', '#', '  '.join([mn, ops, *rel])) for mn, ops, rel in F.normal(side[n])] for side in (base, new))
        print(f'{n}: {len(a)} instructions, now {len(b)}')
        for line in difflib.unified_diff(a, b, 'base', 'new', lineterm='', n=3):
            print('   ' + line)
    return wrong


def main():
    if len(sys.argv) < 3 or len(sys.argv) % 2 != 1:
        sys.exit(__doc__)
    wrong = [w for i in range(1, len(sys.argv), 2) for w in pair(sys.argv[i], sys.argv[i + 1])]
    units = {Path(p).stem + '.c' for p in sys.argv[2::2]}
    if units != set(S.UNITS):
        wrong.append(f'not every changed unit was given: {sorted(set(S.UNITS) - units)}')
    print('\n'.join(wrong) or 'only the changed functions differ')
    sys.exit(bool(wrong))


if __name__ == '__main__':
    main()
