#!/usr/bin/env python3
"""Shows the title's garbage collector the pointers that a lift made with BAREMETAL_LIFT_ABI_SPILL keeps on the host's side.

    python tools/lift-win/gc_patch.py <units folder> [<units folder> ...] <image.exe> <out folder>

Writes the two changed units into the out folder and nothing else; rebuild.py takes them with a further --units
<out folder>. With several units folders a unit is taken from the last one that has it, as rebuild.py does. What the
change does and why is in gc_patch.h, how it was checked in check/gc_check.py.

The change rests on what the title's functions do, so the tool compares their code with a digest and stops when the image
is another version. Each anchor must be there exactly once.

Input and output hold code made from the game: outside the repository.
"""
import argparse
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import stream_patch as S  # noqa: E402

UNITS = {
    'tu_00166.c': ('GC_KEEP_UNIT', {'f_3e1b0d0': [('H(0x143e1b1abull)', 'GC_KEEP();')]}),
    'tu_00018.c': ('GC_SCAN_UNIT', {'f_845e20': [
        ('H(0x140846076ull)', 'GC_SCAN(f_4f50610, 0x140846076ull, r7, 64ll);'),
        ('H(0x1408460acull)', 'GC_SCAN(f_4f50610, 0x1408460acull, r7, 64ll);'),
        ('H(0x1408460c8ull)', 'GC_SCAN(f_3e1e060, 0x1408460c8ull, r12, 56ll);')]}),
}
# The title's functions the change was derived from: (rva, bytes).
READ = [(0x3e1b0d0, 0xf6), (0x3e1b1d0, 0x1a), (0x845e20, 0x30d), (0x4f50610, 0xa9), (0x4f506c0, 0x40), (0x3e1e060, 0x336),
        (0x2219560, 0x10), (0x845c40, 0x9d), (0x3e1b1f0, 0x500), (0x68f130, 0x142b), (0x3de2250, 0x135), (0x138bfe0, 0x50b)]
DIGEST = 'd03847ae79b7dd7c789f71a654b3b87f19fda2ad850d15e508e9a9b381dc831c'


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument('units', type=lambda p: Path(p).resolve(), nargs='+')
    ap.add_argument('exe', type=Path)
    ap.add_argument('out', type=lambda p: Path(p).resolve())
    a = ap.parse_args()
    if a.out == S.ROOT or S.ROOT in a.out.parents or a.out in a.units:
        sys.exit(f'{a.out} must be outside the repository and not an input folder.')
    got = S.digest(a.exe, READ)
    if got != DIGEST:
        sys.exit(f"{a.exe}: the collector's functions are not the ones this change was made for (digest {got})")
    header = (HERE / 'gc_patch.h').read_text(encoding='utf-8')
    a.out.mkdir(parents=True, exist_ok=True)
    for unit, (part, functions) in UNITS.items():
        src = next((d / unit for d in reversed(a.units) if (d / unit).exists()), None)
        if src is None:
            sys.exit(f'{unit} is in none of the folders')
        text = src.read_text(encoding='utf-8')
        if '\n#define GC_' in text:
            sys.exit(f'{src} has the change already')
        with open(a.out / unit, 'w', encoding='utf-8', newline='\n') as f:
            f.write(S.patch(text, part, functions, header))
        print(f'{unit} from {src.parent.name}: {sum(len(p) for p in functions.values())} lines added in {", ".join(functions)}')


if __name__ == '__main__':
    main()
