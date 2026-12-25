#!/usr/bin/env python3
"""crt_patch.h's memcpy and memset: the arm64 machine code against this PC's memmove and memset (crt_check.c).

    python tools/lift-win/check/crt_check.py <libvcruntime140.dylib with the patch> <work folder>

Also checks where the barriers are. Exit code 0: every call left the same bytes, rax, rsp and other registers."""
import os
import re
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
BIN = Path(os.environ.get('LIFT_LLVM') or os.environ.get('BAREMETAL_IOS_LLVM', r'C:\Program Files\LLVM\bin'))


def main():
    lib, w = Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve()
    w.mkdir(parents=True, exist_ok=True)
    for f in ('crt.c', 'crt.exe'):
        (w / f).unlink(missing_ok=True)
    subprocess.run([sys.executable, HERE / 'a64_to_c.py', lib, w / 'crt.c'], check=True)
    c = (w / 'crt.c').read_text(encoding='utf-8')
    other = sorted(set(re.findall(r'\b(x_\w+)\(', c)))
    (w / 'other.c').write_text('#include "a64.h"\n#include <stdio.h>\n#include <stdlib.h>\n' + ''.join(
        f'void {n}(A64 *s) {{ (void)s; printf("STOP call of {n}\\n"); exit(3); }}\n' for n in other))
    subprocess.run([BIN / 'clang.exe', '--target=x86_64-pc-windows-msvc', '-O1', '-fno-strict-aliasing', '-w', '-D_CRT_SECURE_NO_WARNINGS',
                    '-I', HERE, HERE / 'crt_check.c', w / 'crt.c', w / 'other.c', '-o', w / 'crt.exe'], check=True)
    rc = subprocess.run([w / 'crt.exe']).returncode
    # The barriers, by the machine code: a plain store never without a dmb ishst (or ish) in front on its path from the
    # entry, and a dmb ishld (or ish) between the plain loads and the return.
    asm = subprocess.run([BIN / 'llvm-objdump.exe', '-d', '--no-show-raw-insn', lib], capture_output=True, text=True, check=True).stdout
    for name, loads in (('_f_12f0', True), ('_f_19a0', False)):
        body = re.search(rf'^[0-9a-f]+ <{name}>:\n(.*?)\n\n', asm, re.M | re.S)[1]
        st, ld = len(re.findall(r'dmb\s+ish(?:st)?\b(?!ld)', body)), len(re.findall(r'dmb\s+ishld', body))
        calls = re.findall(r'\bbl\s+\S+ <\S+', body)
        print(f'{name}: {body.count(chr(10)) + 1} instructions, dmb ishst {st}, dmb ishld {ld}, calls {len(calls)}')
        rc |= st < 1 or (loads and ld < 1) or bool(calls)
    print('ok' if not rc else 'FAILED')
    return int(bool(rc))


if __name__ == '__main__':
    sys.exit(main())
