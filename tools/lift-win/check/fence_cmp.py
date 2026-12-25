r"""What did -DRT_LOCK_FENCE change in an object, and does every locked instruction now reach a full barrier?

    python tools/lift-win/check/fence_cmp.py <base.o> <new.o> [<base.o> <new.o> ...]

Both objects are disassembled with their relocations (llvm-objdump -d -r) and compared function by function
(addresses dropped, a branch's target counted in instructions from the function's start). The compiler sees a
barrier as a statement that may touch any memory, so a function with a locked instruction comes out with other
registers and frame sizes, not only with the barrier added; a function without one must not change at all.

One line per pair:
  functions      in the object (the two objects must have the same names)
  no-site        functions without an atomic in either object, and how many of them are the same instruction for
                 instruction, relocation for relocation (must be all)
  site           functions with an atomic (cas, swp, ldadd, ldclr, ldset, ldeor, casp with acquire and release)
  atomics        their number in the base and in the new object (block duplication can change it by a few)
  dmb_ish        full barriers in each
  exclusive      exclusive loads and stores in each (expected 0: no load-linked loop)
  covered        atomics of the new object (and, as the control, of the base) from which every path reaches
                 `dmb ish` before any load, store, call, return or indirect branch (the compiler's own spills
                 and reloads in the native stack frame and loads of GOT entries may come first: not guest memory)
  kinds          the new object's atomics by mnemonic
Exit code 1 when a function without a site differs, the names differ, or an atomic of the new object is not covered.
"""
import os, re, subprocess, sys
from pathlib import Path

OBJDUMP = Path(os.environ.get('LIFT_LLVM') or os.environ.get('BAREMETAL_IOS_LLVM', r'C:\Program Files\LLVM\bin')) / 'llvm-objdump.exe'
HEAD = re.compile(r'^[0-9a-f]+ <(.+)>:\s*$')
INSN = re.compile(r'^\s*([0-9a-f]+):\s+(\S+)\s*(.*)$')
RELOC = re.compile(r'^\s*[0-9a-f]+:\s+(ARM64_RELOC_\S+)\s+(.*)$')
TARGET = re.compile(r'0x([0-9a-f]+) <([^>+]*)[^>]*>')
ATOMIC = re.compile(r'^(cas|swp|ldadd|ldclr|ldset|ldeor|casp)al[bh]?$')
EXCL = re.compile(r'^(ldxr|ldaxr|stxr|stlxr|ldxp|ldaxp|stxp|stlxp)[bh]?$')
MEM = re.compile(r'\[(x\d|sp)')          # a memory operand; `v1[0]` is a vector lane
COND = re.compile(r'^(b\.\w+|cbz|cbnz|tbz|tbnz)$')
LEAVES = {'bl', 'blr', 'br', 'ret', 'svc', 'braa', 'blraa', 'retaa'}
ENDS = {'brk', 'udf'}


def functions(path):
    """{name: [(address, mnemonic, operands, [relocations])]} of an object's code."""
    p = subprocess.Popen([str(OBJDUMP), '-d', '-r', '--no-show-raw-insn', str(path)], stdout=subprocess.PIPE, text=True)
    out, cur = {}, None
    for line in p.stdout:
        m = HEAD.match(line)
        if m:
            cur = out.setdefault(m.group(1), [])
            continue
        m = RELOC.match(line)
        if m:
            if cur:
                cur[-1][3].append(m.group(1) + ' ' + m.group(2).strip())
            continue
        m = INSN.match(line)
        if m and cur is not None:
            cur.append((int(m.group(1), 16), m.group(2), ' '.join(m.group(3).split()), []))
    if p.wait() != 0:
        sys.exit(f'llvm-objdump failed on {path}')
    return out


def fence(i):
    return i[1] == 'dmb' and i[2] == 'ish'


def normal(ins):
    index = {i[0]: n for n, i in enumerate(ins)}
    out = []
    for a, mn, ops, rel in ins:
        def tgt(m):
            t = int(m.group(1), 16)
            return 'self' if t == a else (f'#{index[t]}' if t in index else f'<{m.group(2)}>')
        if mn == 'adrp' and rel:       # not relocated yet: the operand shown is the page of the instruction itself
            ops = ops.split(',')[0]
        out.append((mn, TARGET.sub(tgt, ops), tuple(rel)))
    return out


def covered(ins):
    """(atomics, those from which every path reaches a full barrier before memory is touched or the function left)."""
    index = {i[0]: n for n, i in enumerate(ins)}

    def walk(k, steps, depth):
        while True:
            if k >= len(ins) or steps > 96:
                return False
            a, mn, ops, rel = ins[k]
            if fence(ins[k]):
                return True
            if mn in ENDS:
                return True                         # a trap: nothing follows
            stack = mn in ('ldr', 'ldp', 'ldur', 'str', 'stp', 'stur', 'strh', 'strb', 'ldrh', 'ldrb') and re.search(r'\[(sp|x29)[,\]]', ops)
            private = stack or (mn in ('adrp', 'ldr') and rel and all('GOT_LOAD' in r for r in rel))
            if private:                             # the compiler's own: the native stack frame, a GOT entry
                k, steps = k + 1, steps + 1
                continue
            if mn in LEAVES or MEM.search(ops) or rel:
                return False                        # a memory access, a call, a return, or a reference out of the function
            m = TARGET.search(ops)
            if mn == 'b':
                if not m or int(m.group(1), 16) not in index:
                    return False
                k, steps = index[int(m.group(1), 16)], steps + 1
                continue
            if COND.match(mn):
                if not m or int(m.group(1), 16) not in index or depth > 8:
                    return False
                if not walk(index[int(m.group(1), 16)], steps + 1, depth + 1):
                    return False
            k, steps = k + 1, steps + 1

    at = [n for n, i in enumerate(ins) if ATOMIC.match(i[1])]
    return len(at), sum(1 for n in at if walk(n + 1, 0, 0))


def main():
    args = sys.argv[1:]
    if not args or len(args) % 2:
        sys.exit(__doc__)
    bad = 0
    for base, new in zip(args[::2], args[1::2]):
        x, y = functions(base), functions(new)
        name = f'{Path(new).parent.name}/{Path(new).name}'
        if set(x) != set(y):
            bad += 1
            print(f'{name}: the two objects do not have the same functions', flush=True)
            continue
        plain = same = site = 0
        t = dict(ab=0, an=0, fb=0, fn=0, eb=0, en=0, cb=0, cn=0)
        kinds, first = {}, None
        for f in x:
            fx, fy = x[f], y[f]
            t['fb'] += sum(1 for i in fx if fence(i)); t['fn'] += sum(1 for i in fy if fence(i))
            t['eb'] += sum(1 for i in fx if EXCL.match(i[1])); t['en'] += sum(1 for i in fy if EXCL.match(i[1]))
            nb, nn = sum(1 for i in fx if ATOMIC.match(i[1])), sum(1 for i in fy if ATOMIC.match(i[1]))
            for i in fy:
                if ATOMIC.match(i[1]):
                    kinds[i[1]] = kinds.get(i[1], 0) + 1
            if nb or nn:
                site += 1
            else:
                plain += 1
                if normal(fx) == normal(fy):
                    same += 1
                elif first is None:
                    first = f
        # Paths are followed over the whole object: a label inside a function starts a new block in the listing.
        flat = lambda fs: sorted((i for ins in fs.values() for i in ins), key=lambda i: i[0])
        (t['ab'], t['cb']), (t['an'], t['cn']) = covered(flat(x)), covered(flat(y))
        ok = same == plain and t['cn'] == t['an']
        bad += not ok
        print(f'{name}: functions {len(x)}  no-site {plain} same {same}  site {site}  atomics {t["ab"]} {t["an"]}  '
              f'dmb_ish {t["fb"]} {t["fn"]}  exclusive {t["eb"]} {t["en"]}  covered {t["cn"]} of {t["an"]} (base {t["cb"]} of {t["ab"]})  '
              f'kinds {",".join(f"{k}:{v}" for k, v in sorted(kinds.items())) or "-"}  '
              + ('ok' if ok else f'NOT OK{" (first function without a site that differs: " + first + ")" if first else ""}'), flush=True)
    sys.exit(1 if bad else 0)


if __name__ == '__main__':
    main()
