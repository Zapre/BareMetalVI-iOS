#!/usr/bin/env python3
"""Native memcpy and memset for the lifted C runtime DLL (crt_patch.h says what is kept).

    python tools/lift-win/crt_patch.py <vcruntime140 lift folder> <out folder>

The lift folder holds tu_00000.c, table.c and rt_unit.c of vcruntime140; the out folder gets a tu_00000.c for
rebuild.py --stem vcruntime140 --units <lift folder> --units <out folder>. The two functions are found by address and
taken only when their lifted text has the hash below: another version of the DLL stops this. Check: check/crt_check.py.
"""
import hashlib
import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
FUNCS = {'CRT_COPY': ('f_12f0', 'ba1cef6e914e6f5e'), 'CRT_FILL': ('f_19a0', '3fe91b3c228dfb9e')}
START = re.compile(r'^__attribute__\(\(noinline\)\) void (f_[0-9a-f]+)\(Cpu \*c\) \{', re.M)


def patch(text):
    ms = list(START.finditer(text))
    at = {m[1]: (m.start(), ms[i + 1].start() if i + 1 < len(ms) else len(text)) for i, m in enumerate(ms)}
    cut = []
    for macro, (name, want) in FUNCS.items():
        a, b = at[name]
        got = hashlib.sha256(text[a:b].encode('latin1')).hexdigest()[:16]
        if got != want:
            sys.exit(f'{name}: its text has the hash {got}, not {want}: not the C runtime this was written for')
        cut.append((a, b))
    for a, b in sorted(cut, reverse=True):
        text = text[:a] + text[b:]
    names = ''.join(f'#define {m} {f}\n' for m, (f, _) in FUNCS.items())
    first = START.search(text).start()
    return text[:first] + names + (HERE / 'crt_patch.h').read_text(encoding='utf-8') + text[first:]


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    src, out = Path(sys.argv[1]), Path(sys.argv[2])
    out.mkdir(parents=True, exist_ok=True)
    text = (src / 'tu_00000.c').read_bytes().decode('latin1')
    (out / 'tu_00000.c').write_bytes(patch(text).encode('latin1'))
    print(f'memcpy and memset replaced in {out / "tu_00000.c"}')


if __name__ == '__main__':
    main()
