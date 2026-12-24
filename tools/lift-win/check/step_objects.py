#!/usr/bin/env python3
"""What did step_patch.py change in the object of its unit?

    python tools/lift-win/check/step_objects.py <base.o> <new.o>

Both objects are disassembled with their relocations and compared function by function, addresses dropped
(fence_cmp.py's reading). The names must be the same, every function but the changed ones must be the base's
instruction for instruction and relocation for relocation, each changed function must differ, and the new object alone
must define rt_step_most_ms. Prints the counts and what the change added to each changed function, without the places
its branches go to. Exit code 1 if not.

The objects hold code made from the game: outside the repository.
"""
import difflib
import re
import subprocess
import sys
from pathlib import Path

sys.path[:0] = [str(Path(__file__).resolve().parent), str(Path(__file__).resolve().parent.parent)]
import fence_cmp as F  # noqa: E402
import step_patch as S  # noqa: E402

CHANGED = {'_' + name for _, functions in S.UNITS.values() for name in functions}
WORD = '_rt_step_most_ms'


def words(path):
    """The names an object defines for others."""
    nm = F.OBJDUMP.with_name('llvm-nm.exe')
    out = subprocess.run([str(nm), '-g', '--defined-only', '--just-symbol-name', str(path)], capture_output=True, text=True).stdout
    return {l.strip() for l in out.splitlines() if l.strip()}


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    base, new = (F.functions(p) for p in sys.argv[1:])
    wrong = []
    if set(base) != set(new):
        wrong.append(f'the functions differ: {sorted(set(base) ^ set(new))[:8]}')
    differ = sorted(n for n in set(base) & set(new) if F.normal(base[n]) != F.normal(new[n]))
    if set(differ) != CHANGED:
        wrong.append(f'the functions that differ are {differ[:8]}, not {sorted(CHANGED)}')
    said = (WORD in words(sys.argv[1]), WORD in words(sys.argv[2]))
    if said != (False, True):
        wrong.append(f'{WORD} is defined in base and new: {said}')
    print(f'{len(new)} functions; {len(set(base) & set(new)) - len(differ)} the same instruction for instruction; changed: {" ".join(differ) or "none"}')
    for n in differ:
        # Shown without the places branches go to: they move with what was added.
        a, b = ([re.sub(r'#\d+', '#', '  '.join([mn, ops, *rel])) for mn, ops, rel in F.normal(side[n])] for side in (base, new))
        print(f'{n}: {len(a)} instructions, now {len(b)}')
        for line in difflib.unified_diff(a, b, 'base', 'new', lineterm='', n=3):
            print('   ' + line)
    print('\n'.join(wrong) or f'only {" ".join(sorted(CHANGED))} changed, and the new object says {WORD}')
    sys.exit(bool(wrong))


if __name__ == '__main__':
    main()
