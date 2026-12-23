#!/usr/bin/env python3
"""Writes a copy of a finished lift's C units with cheaper, equally ordered memory accesses.

The lifter writes every memory access in its general form: an alignment test, an ordered load or store, a barrier for
each 128-bit half. Much is known about many of them from the text alone. This tool replaces those with the access forms
of rt.h (`k_ld*`, `a_ld*`, `t_ld*`, `p_ld64`, `y_ld128`: the block "Access forms" there says what each one gives up and
why x86's order still holds). No instruction is lifted again and nothing else in a unit changes.

  rodata    a load from the image's read-only data: a plain load
  image     a load or store at an image address that is a multiple of its size: no alignment test
  stack     a load or store at rsp + a multiple of its size, or at the TEB + one: no alignment test. Only in functions
            where every change of rsp is seen to keep it a multiple of 8 (`sp_known`)
  push      the slots of push, pop and return addresses: plain
  pair      the two halves of a 256-bit load or store: one barrier
  run       128-bit loads, or 128-bit stores, of one block (the same base register, touching offsets, nothing but other
            128-bit accesses of their direction between them): one barrier, behind the last load or in front of the first
            store. This is the one rule that is weaker than x86's order: it lets the pieces of an unrolled copy, fill or
            vector loop pass each other, as x86 itself allows for `rep movs` and `rep stos`
  fp        the two halves of a 256-bit add, sub, mul, div or fused multiply-add: one NaN check
  bt        `bt [mem]` loads with a plain memcpy: an ordered load, as every other shared load (this one gets dearer)
  saved     a register the function saves on the stack at its entry and restores from the same slot before a return: the
            slot's accesses are plain (no other thread knows the slot), and the return does not store the register,
            whose place in the Cpu still holds the entry value. Only where all of that is seen in the text (`Saved`)
  xh        at a return, the upper halves of ymm6-15, which the Windows ABI leaves undefined: not stored. Not in
            functions that some call site reads every register back from

  tighten.py <lift folder> <image.exe> <out folder> [--replace <folder>] [--jobs 8] [--only ...] [--skip xh,...]
  tighten.py --self-test

Each replacement can be undone from the new text alone. The tool undoes them all in memory and compares with the input
byte for byte before it writes a unit, so a unit it writes differs from its source only by the replacements above.

Two more need a list of functions, because the text of a unit does not show what they rely on (docs/recompiler.md, "Lists
of functions whose accesses need no order"):

  --private  accesses at rsp: plain, also under -DRT_TSO_ALL. For functions whose stack no other thread reads or writes
  --data     every access: plain. For functions that only compute on data (pictures, tables), and neither read nor write a
             word by which threads tell each other something; the ordered instruction that does stands in their callers
"""

import argparse
import re
import struct
import sys
from collections import Counter
from multiprocessing import Pool
from pathlib import Path

RULES = ('saved', 'rodata', 'image', 'stack', 'push', 'pair', 'run', 'fp', 'bt', 'xh')

SP = r'\(u8\*\)r4|\(u8\*\)\(r4 \+ \(u64\)\(s64\)-?\d+ll\)'
GS = r'\(u8\*\)\(c->gs_base \+ \(u64\)\(s64\)-?\d+ll\)'
IM = r'H\(0x[0-9a-f]+ull\)'
ACC = re.compile(r'\b(s?)(ldx|ld|st)(8|16|32|64|128)\((' + SP + '|' + GS + '|' + IM + r')(?=[),])')
HIGH = re.compile(r'\bsld128\(\(u8\*\)\(H\(0x([0-9a-f]+)ull\)\) \+ 16\)')
FUNC = re.compile(r'^(?:__attribute__\(\(noinline\)\) )?(?:static )?void (\w+)\(Cpu \*c[^;\n]*\{', re.M)
PUSH = 'r4 -= 8; st64((u8*)r4, '
POP = 'u64 v = ld64((u8*)r4); r4 += 8; '
STORE2 = re.compile(r'^(s?)st128\((.*), x(\d+)\);\n\1st128\(\(u8\*\)\(\2\) \+ 16, xh\3\);$', re.M)
FP = re.compile(r'\{ X128 vl_ = h_(vaddps|vsubps|vmulps|vdivps|vaddpd|vsubpd|vmulpd|vdivpd|fma_ps|fma_pd)\((.*)\); '
                r'X128 vh_ = h_\1\((.*)\); x(\d+) = vl_; xh\4 = vh_; \}')
BT = re.compile(r'(\{ u64 bit = [^;]*; u(32|64) \*p = \(u\2\*\)\(.*\); u\2 v; )memcpy\(&v, p, (4|8)\);')
RET = re.compile(r'^(.*?r4 \+= 8; do \{ )(.*)( \} while \(0\); return;.*)$', re.M)
XH = re.compile(r'c->xh\[(6|7|8|9|1[0-5])\]=xh\1; ?')
R4SET = re.compile(r'\br4 (?:=|\+=|-=|&=|\|=|\^=)(?!=)')
R4STEP = re.compile(r'\br4 (?:-|\+)= 8;')
R4IMM = re.compile(r'\{ u64 a = r4, b = (0x[0-9a-f]+)ull; u64 cin = 0; \(void\)cin; u64 r = \(a [-+&] b\) & ~0ull; r4 = r; ')
R4REG = re.compile(r'^r4 = (?:(r\d+)|\(u64\)\(\(u8\*\)\((r\d+) \+ \(u64\)\(s64\)(-?\d+)ll\)\));$')
R4RAX = '{ u64 a = r4, b = r0; u64 cin = 0; (void)cin; u64 r = (a - b) & ~0ull; r4 = r; '
RAXIMM = re.compile(r'^r0 = (?:\(u32\)\((0x[0-9a-f]+)ull\)|(0x[0-9a-f]+)ull);$')


def balanced(s, i):
    """The index just past the ')' that closes the '(' at s[i]."""
    d = 0
    for j in range(i, len(s)):
        if s[j] == '(':
            d += 1
        elif s[j] == ')':
            d -= 1
            if d == 0:
                return j + 1
    raise ValueError(s[i:i + 80])


def split_args(s):
    """The top-level arguments of a call's inside."""
    out, d, a = [], 0, 0
    for i, ch in enumerate(s):
        if ch in '({[':
            d += 1
        elif ch in ')}]':
            d -= 1
        elif ch == ',' and d == 0:
            out.append(s[a:i])
            a = i + 1
    out.append(s[a:])
    return [x.strip() for x in out]


def sp_known(body):
    """True when every assignment to rsp in the function keeps it a multiple of 8, given that it is one at entry.

    Pushes, pops and constant steps are checked by their constant. `sub rsp, rax` counts only behind `mov eax, <const>`
    and the stack probe. rsp set from another register counts when each assignment to that register (pops apart) is rsp
    plus a multiple of 8. A callee returns with the rsp it was given: the ABI's rule, and the one the lift relies on for
    every register a call preserves."""
    lines = body.split('\n')
    for n, line in enumerate(lines):
        if 'r4' not in line:
            continue
        rest = R4STEP.sub('', line)
        if not R4SET.search(rest):
            continue
        m = R4IMM.search(rest)
        if m:
            if int(m[1], 16) % 8:
                return False
            continue
        if R4RAX in rest:
            k = n - 1                                   # the probe's call, then the constant in front of it
            if k < 1 or '(c); RELOAD' not in lines[k]:
                return False
            m = RAXIMM.match(lines[k - 1])
            if not m or int(m[1] or m[2], 16) % 8:
                return False
            continue
        m = R4REG.match(rest.strip())
        if not m:
            return False
        reg, off = m[1] or m[2], int(m[3] or 0)
        if off % 8:
            return False
        seen = 0
        for x in re.finditer(r'\b' + reg + r' = ([^;]*);', body):
            if x[1] == 'v':                             # pop
                continue
            seen += 1
            s = re.fullmatch(r'r4|\(u64\)\(\(u8\*\)\(r4 \+ \(u64\)\(s64\)(-?\d+)ll\)\)', x[1])
            if not s or int(s[1] or 0) % 8:
                return False
        if not seen or re.search(r'\b' + reg + r' (?:\+=|-=|&=|\|=|\^=)', body):
            return False
    return True


AT = r'\(u8\*\)\((r\d+) \+ \(u64\)\(s64\)(-?\d+)ll\)'
S_PUSH = re.compile(r'\{ u64 v = (r\d+); r4 -= 8; st64\(\(u8\*\)r4, v\); \}')
S_POP = re.compile(r'\{ u64 v = ld64\(\(u8\*\)r4\); r4 \+= 8; (r\d+) = v; \}')
S_STEP = re.compile(r'\{ u64 a = r4, b = (0x[0-9a-f]+)ull; u64 cin = 0; \(void\)cin; u64 r = \(a ([-+]) b\) & ~0ull; r4 = r; F\.k = [^;{}]*;'
                    r'(?: F\.\w+ = \w+;)* \}')
S_LEA = re.compile(r'(r\d+) = (?:(r\d+)|\(u64\)\(\(u8\*\)\((r\d+) \+ \(u64\)\(s64\)(-?\d+)ll\)\));')
S_ST = re.compile(r's?st(64|128)\(' + AT + r', (r\d+|x\d+)\);')
S_LD = re.compile(r'(r\d+|x\d+) = s?ld(64|128)\(' + AT + r'\);(?: xh\d+ = xz\(\);)?')
S_SET = re.compile(r'\b((?:r|x|xh)\d+) (?:=|\+=|-=|&=|\|=|\^=)(?!=)')
S_CALL = re.compile(r'\bf_[0-9a-f]+\(c\)|\brt_\w+\(')
S_RET = re.compile(r'r4 \+= 8; do \{ (.*) \} while \(0\); return;')
S_TAIL = re.compile(r'\{ (?:u64 t = .*; )?do \{ (.*) \} while \(0\); (?:f_[0-9a-f]+\(c\)|rt_dispatch\(c, t\)); return; \}(?: \})?')
S_LIST = re.compile(r'c->(r|x)\[(\d+)\]=\1\2;')
KEPT = {f'r{n}' for n in (3, 5, 6, 7, 12, 13, 14, 15)} | {f'x{n}' for n in range(6, 16)}


class Saved:
    """The registers a function saves and restores, followed from the text.

    Both walks know rsp and its copies by their distance from rsp at the entry. The entry walk goes forward to the first
    label, branch or call (a stack probe apart) and notes the slot each preserved register is stored to while it still
    holds its entry value. The walk at a return goes backward to the nearest label, branch or call, from the distance the
    return address has, and notes the slot each register was last loaded from. Equal slots: the register holds its entry
    value at that return. `Cpu` holds it too unless the function stored the register there for a call; then the return
    keeps its store. Anything the walks do not know ends them, and what they have not seen is left alone."""

    def __init__(self, lines):
        self.lines, self.save, self.plain, self.drop = lines, {}, {}, {}
        self.enter()
        if not self.save:
            return
        spilled = set()                                 # stored for a call: Cpu no longer holds the entry value
        ends = []
        for n, line in enumerate(lines):
            if 'c->' not in line:
                continue
            end = line.lstrip().startswith('r4 += 8; do {') or 'return; }' in line
            if end:
                ends.append(n)
            else:
                spilled |= {k + i for k, i in S_LIST.findall(line)}
        for n in ends:
            self.leave(n, spilled)

    def enter(self):
        base, written = {'r4': 0}, set()
        for n, line in enumerate(self.lines[1:], 1):
            s = line.strip()
            if m := S_PUSH.fullmatch(s):
                base['r4'] -= 8
                if m[1] in KEPT and m[1] not in written:
                    self.save.setdefault(m[1], (base['r4'], n))
                continue
            if m := S_STEP.fullmatch(s):
                step = int(m[1], 16)
                step -= (step >> 63) << 64
                base['r4'] += step if m[2] == '+' else -step
                continue
            if m := S_ST.fullmatch(s):
                if m[2] in base and m[4] in KEPT and m[4] not in written and (m[1] == '128') == (m[4][0] == 'x'):
                    self.save.setdefault(m[4], (base[m[2]] + int(m[3]), n))
                continue
            if m := S_LEA.fullmatch(s):
                src = m[2] or m[3]
                if m[1] == 'r4':
                    return
                written.add(m[1])
                if src in base:
                    base[m[1]] = base[src] + int(m[4] or 0)
                else:
                    base.pop(m[1], None)
                continue
            probe = RAXIMM.match(self.lines[n - 1].strip()) if S_CALL.search(s) else None
            if probe and n + 1 < len(self.lines) and R4RAX in self.lines[n + 1]:
                continue                                # the stack probe: preserves everything
            if R4RAX in s:
                probe = RAXIMM.match(self.lines[n - 2].strip())
                if not probe:
                    return
                base['r4'] -= int(probe[1] or probe[2], 16)
                continue
            if s.startswith(('L_', 'if ', 'goto ', 'JT:', 'r4 += 8; do')) or 'goto ' in s or 'return;' in s or S_CALL.search(s):
                return
            regs = set(S_SET.findall(s))
            if 'r4' in regs:
                return
            written |= regs
            for r in regs:
                base.pop(r, None)

    def leave(self, n, spilled):
        s = self.lines[n].strip()
        m = S_RET.fullmatch(s) or S_TAIL.fullmatch(s)
        if not m:
            return
        base, seen, back = {'r4': 0}, set(), {}
        for k in range(n - 1, 0, -1):
            s = self.lines[k].strip()
            if q := S_POP.fullmatch(s):
                if 'r4' not in base:
                    return
                base['r4'] -= 8
                if q[1] not in seen:
                    seen.add(q[1])
                    back[q[1]] = (base['r4'], k)
                base.pop(q[1], None)                    # before the pop it held something else
                continue
            if q := S_STEP.fullmatch(s):
                step = int(q[1], 16)
                step -= (step >> 63) << 64
                if 'r4' in base:
                    base['r4'] -= step if q[2] == '+' else -step
                continue
            if q := S_LEA.fullmatch(s):
                src, off = q[2] or q[3], int(q[4] or 0)
                at = base.pop(q[1], None)
                seen.add(q[1])
                if at is not None:
                    base[src] = at - off
                continue
            if q := S_LD.fullmatch(s):
                if q[1] not in seen and q[3] in base and (q[2] == '128') == (q[1][0] == 'x'):
                    back[q[1]] = (base[q[3]] + int(q[4]), k)
                seen.add(q[1])
                base.pop(q[1], None)
                continue
            if s.startswith(('L_', 'if ', 'goto ', 'JT:')) or 'goto ' in s or 'return;' in s or S_CALL.search(s):
                break
            regs = set(S_SET.findall(s))
            seen |= regs
            for r in regs:
                base.pop(r, None)
        for r, (slot, k) in back.items():
            if r in self.save and self.save[r][0] == slot:
                self.plain[k] = self.plain[self.save[r][1]] = True
                if r not in spilled and r != 'r5':      # rbp goes into the Cpu at every call
                    self.drop.setdefault(n, set()).add(r)


VEC = re.compile(r'(?<![\w])(s?)(ld|st)128\(')
VAT = re.compile(r'\(u8\*\)(r\d+)$|\(u8\*\)\(((?:r\d+)(?: \+ r\d+\*\d+)?) \+ \(u64\)\(s64\)(-?\d+)ll\)$|(H)\(0x([0-9a-f]+)ull\)$')
SCALAR = re.compile(r'\b(?:s|a_|t_|)(ld|st)x?(?:8|16|32|64)\(')
SYNC = re.compile(r'memcpy\(|__atomic|h_mask|rt_|\bf_[0-9a-f]+\(|while \(')


def vec_at(a):
    """(base, offset) of a 128-bit access's address argument, or None."""
    a, off = a.strip(), 0
    while a.startswith('(u8*)(') and a.endswith(') + 16'):
        a, off = a[len('(u8*)('):-len(') + 16')], off + 16
    m = VAT.match(a)
    if not m:
        return None
    if m[1]:
        return m[1], off
    if m[4]:
        return 'H', off + int(m[5], 16)
    return m[2], off + int(m[3])


def runs(lines):
    """(line, column, name) of the barriers a neighbour of the same block makes unnecessary."""
    drop, loads, stores = [], [], []                    # (base, offset, line, column, name)

    def touch(a, b):
        return a[0] == b[0] and abs(a[1] - b[1]) == 16
    for n, line in enumerate(lines):
        s = line.lstrip()
        if s.startswith('L_') or s.startswith('JT:') or SYNC.search(line):
            loads, stores = [], []
            continue
        if s.startswith(('if ', 'goto ')) or 'goto ' in line or 'return;' in line:
            loads = []                                  # the other way out has no later load
        for m in SCALAR.finditer(line):
            if m[1] == 'ld':
                loads = []
            else:
                stores = []
        now = []
        for m in re.finditer(r'\b(?:y_|yt_|ps_|p_|k_|s|)(ld|st)128\(', line):
            e = balanced(line, m.end() - 1)
            inside = line[m.end():e - 1]
            at = vec_at(inside if m[1] == 'ld' else split_args(inside)[0])
            if at:
                now.append((m[1], (at[0], at[1], n, m.start(), m[0][:-1])))
        for kind, a in now:
            if a[4][:2] in ('k_', 'p_', 'ps'):
                continue
            if kind == 'ld':
                for q in loads:
                    if touch(q, a):
                        drop.append(q[2:])
                loads = [q for q in loads if not touch(q, a)] + [a]
            else:
                if any(touch(q, a) for q in stores):
                    drop.append(a[2:])
                stores.append(a)
        for r in set(S_SET.findall(line)):
            loads = [q for q in loads if r not in re.findall(r'r\d+', q[0])]
            stores = [q for q in stores if r not in re.findall(r'r\d+', q[0])]
    return [d for d in drop if VEC.match(lines[d[0]], d[1])]


class Unit:
    def __init__(self, rodata, full, rules, private=(), data=()):
        self.rodata, self.full, self.rules, self.n = rodata, full, set(rules), Counter()
        self.private, self.data = set(private) | set(data), set(data)

    def in_rodata(self, va, size):
        return any(lo <= va and va + size <= hi for lo, hi in self.rodata)

    def access(self, m, known):
        shared, kind, bits, at = m[1], m[2], int(m[3]), m[4]
        size, name = bits // 8, m[2] + m[3]
        if at[0] == 'H':
            if not shared:
                return m[0]
            va = int(at[4:-4], 16)
            if kind != 'st' and self.in_rodata(va, size):
                if 'rodata' in self.rules:
                    self.n['rodata'] += 1
                    return f'k_{name}({at}'
                return m[0]
            if 'image' in self.rules and bits in (16, 32, 64) and va % size == 0:
                self.n['image'] += 1
                return f'a_{name}({at}'
            return m[0]
        if shared or 'stack' not in self.rules or bits not in (16, 32, 64):
            return m[0]
        k = re.search(r'\(s64\)(-?\d+)ll', at)
        if (known or 'gs_base' in at) and (int(k[1]) if k else 0) % size == 0:
            self.n['stack'] += 1
            return f't_{name}({at}'
        return m[0]

    def pair_load(self, line):
        """The first half's load of a 256-bit load, alone or as an operand."""
        i = line.find('; X128 vh_ = ')
        if i < 0 or 'vl_ = ' not in line[:i]:
            return line
        for m in re.finditer(r'\b(s?)ld128\(', line[:i]):
            e = balanced(line, m.end() - 1)
            at = line[m.end():e - 1]
            if e <= i and f'{m[1]}ld128((u8*)({at}) + 16)' in line[i:]:
                self.n['pair load'] += 1
                return line[:m.start()] + ('y_ld128(' if m[1] else 'yt_ld128(') + line[m.end():]
        return line

    def pair_fp(self, m):
        op, lo, hi, d = m[1], split_args(m[2]), split_args(m[3]), m[4]
        want = 5 if op.startswith('fma') else 2
        if len(lo) != want or len(hi) != want or ', '.join(lo) != m[2] or ', '.join(hi) != m[3]:
            return m[0]
        self.n['fp'] += 1
        return f'{{ Y vy_ = y_{op}({m[2]}, {m[3]}); x{d} = vy_.l; xh{d} = vy_.h; }}'

    def saved(self, body):
        lines = body.split('\n')
        s = Saved(lines)
        for n in s.plain:
            x = lines[n]
            y = re.sub(r'\bst(64|128)\(', r'p_st\1(', re.sub(r'\bld(64|128)\(', r'p_ld\1(', x), count=1)
            y = re.sub(r'\bsst(64|128)\(', r'ps_st\1(', re.sub(r'\bsld(64|128)\(', r'ps_ld\1(', y), count=1)
            self.n['saved: plain slots'] += 1
            lines[n] = y
        for n, regs in s.drop.items():
            def keep(m):
                if m[1] + m[2] not in regs:
                    return m[0]
                self.n['saved: stores dropped at a return'] += 1
                return f'RT_KEPT({m[1]}, {m[2]});'
            lines[n] = S_LIST.sub(keep, lines[n])
        return '\n'.join(lines)

    def function(self, name, body):
        R = self.rules
        if 'saved' in R and not name.startswith(('fb_', 'pad_')) and 'RtFrame' not in body and 'SPILL()' not in body:
            body = self.saved(body)
        known = 'stack' in R and sp_known(body)
        if 'stack' in R:
            self.n['functions, rsp ' + ('known' if known else 'not known')] += 1
        if 'push' in R:
            self.n['push'] += body.count(PUSH) + body.count(POP)
            body = body.replace(PUSH, 'r4 -= 8; p_st64((u8*)r4, ').replace(POP, 'u64 v = p_ld64((u8*)r4); r4 += 8; ')
        body = ACC.sub(lambda m: self.access(m, known), body)
        if 'rodata' in R:
            def high(m):
                if not self.in_rodata(int(m[1], 16) + 16, 16):
                    return m[0]
                self.n['rodata'] += 1
                return 'k_' + m[0][1:]
            body = HIGH.sub(high, body)
        if 'pair' in R:
            body = '\n'.join(self.pair_load(x) if 'ld128(' in x else x for x in body.split('\n'))

            def store(m):
                self.n['pair store'] += 1
                s, at, x = m[1], m[2], m[3]
                y = 'y_st128' if s else 'yt_st128'
                return f'{s}st128({at}, x{x});\n{y}((u8*)({at}) + 16, xh{x});'
            body = STORE2.sub(store, body)
        if 'run' in R and '128(' in body:
            lines = body.split('\n')
            for n, col, old in sorted(set(runs(lines)), reverse=True):
                new = 'y_' + old[1:] if old[:2] in ('sl', 'ss') else 'yt_' + old
                self.n['run: barriers dropped'] += 1
                lines[n] = lines[n][:col] + new + lines[n][col + len(old):]
            body = '\n'.join(lines)
        if 'fp' in R:
            body = FP.sub(self.pair_fp, body)
        if 'bt' in R:
            def bt(m):
                if int(m[2]) != 8 * int(m[3]):
                    return m[0]
                self.n['bt'] += 1
                return f'{m[1]}v = sld{m[2]}((u8*)p);'
            body = BT.sub(bt, body)
        if 'xh' in R and name not in self.full:
            def ret(m):
                s, k = XH.subn(lambda x: f'RT_XHR({x[1]}); ' if x[0].endswith(' ') else f'RT_XHR({x[1]});', m[2])
                self.n['xh'] += k
                return m[1] + s + m[3]
            body = RET.sub(ret, body)
        if name in self.private:                        # last: the rules above look for the lifter's own names
            body, a = re.subn(r'\bt_(ldx?|st)(\d+)\(', r'nt_\1\2(', body)
            body, b = re.subn(r'\b(ldx?|st)(\d+)\(', r'n_\1\2(', body)
            self.n['private: accesses of the stack'] += a + b
        if name in self.data:
            body, a = re.subn(r'\bs(ldx?|st)(\d+)\(', r'ns_\1\2(', body)
            body, b = re.subn(r'\ba_(ldx?|st)(\d+)\(', r'na_\1\2(', body)
            self.n['data: other accesses'] += a + b
        return body

    def text(self, src):
        at = [m.start() for m in FUNC.finditer(src)]
        if not at:
            return src
        out = [src[:at[0]]]
        for m, end in zip(FUNC.finditer(src), at[1:] + [len(src)]):
            out.append(self.function(m[1], src[m.start():end]))
        return ''.join(out)


def undo_fp(m):
    a = split_args(m[2])
    k = len(a) // 2
    return (f'{{ X128 vl_ = h_{m[1]}({", ".join(a[:k])}); X128 vh_ = h_{m[1]}({", ".join(a[k:])}); '
            f'x{m[3]} = vl_; xh{m[3]} = vh_; }}')


def undo(s):
    """The text the replacements were made in."""
    s = re.sub(r'\bn([ta])_(ldx?|st)(\d+)\(', r'\1_\2\3(', s)
    s = re.sub(r'\bn(s?)_(ldx?|st)(\d+)\(', r'\1\2\3(', s)
    s = re.sub(r'\{ Y vy_ = y_(\w+)\((.*)\); x(\d+) = vy_\.l; xh\3 = vy_\.h; \}', undo_fp, s)
    s = re.sub(r'\bRT_XHR\((\d+)\);', r'c->xh[\1]=xh\1;', s)
    s = re.sub(r'\bRT_KEPT\((r|x), (\d+)\);', r'c->\1[\2]=\1\2;', s)
    s = re.sub(r'\bv = sld(32|64)\(\(u8\*\)p\);', lambda m: f'memcpy(&v, p, {int(m[1]) // 8});', s)
    s = re.sub(r'\b(?:k|a)_(ldx?|st)(\d+)\(', r's\1\2(', s)
    s = re.sub(r'\bt_(ldx?|st)(\d+)\(', r'\1\2(', s)
    s = re.sub(r'\bp_(ld|st)(64|128)\(', r'\1\2(', s)
    s = re.sub(r'\bps_(ld|st)(64|128)\(', r's\1\2(', s)
    s = re.sub(r'\by_(ld|st)128\(', r's\g<1>128(', s)
    return re.sub(r'\byt_(ld|st)128\(', r'\g<1>128(', s)


def rodata_ranges(exe):
    """[start, end) addresses, as the lifted C names them (the image's preferred base), of the sections that are data,
    readable, and neither writable nor code: `.rdata`."""
    d = exe.read_bytes()[:0x1000]
    pe = struct.unpack_from('<I', d, 0x3c)[0]
    n, opt = struct.unpack_from('<H', d, pe + 6)[0], struct.unpack_from('<H', d, pe + 20)[0]
    base = struct.unpack_from('<Q', d, pe + 24 + 24)[0]
    out = []
    for i in range(n):
        o = pe + 24 + opt + 40 * i
        size, rva, _, _, _, _, _, _, flags = struct.unpack_from('<IIIIIIHHI', d, o + 8)
        if d[o:o + 8].rstrip(b'\0') == b'.rdata' and flags & 0x40000000 and not flags & 0xA0000000:
            out.append((base + rva, base + rva + size))
    return out


FULL = re.compile(r'\b(f_[0-9a-f]+)\(c\); RELOADY?\(\);')


def scan(path):
    return set(FULL.findall(path.read_text(encoding='latin1')))


def one(job):
    src, dst, rodata, full, rules, private, data = job
    with open(src, encoding='latin1', newline='') as f:
        old = f.read()
    u = Unit(rodata, full, rules, private, data)
    new = u.text(old)
    if undo(new) != old:
        raise SystemExit(f'{src.name}: undoing the replacements does not give the input back; nothing written')
    with open(dst, 'w', encoding='latin1', newline='') as f:
        f.write(new)
    return src.name, u.n


def self_test():
    H = 'H(0x140002000ull)'
    P = '(u8*)(r8 + r0*1 + (u64)(s64)128ll)'
    head = '__attribute__((noinline)) void f_10(Cpu *c) { FUNC_PROLOGUE_Y();\n'
    sub = '{ u64 a = r4, b = 0x28ull; u64 cin = 0; (void)cin; u64 r = (a - b) & ~0ull; r4 = r; F.k = FK_SUB; }\n'
    lines = {
        f'r0 = sld64({H});': f'r0 = k_ld64({H});',
        'r0 = sld64(H(0x140005008ull));': 'r0 = a_ld64(H(0x140005008ull));',
        'r0 = sld64(H(0x14000500cull));': None,
        'sst32(H(0x14000500cull), r1);': 'a_st32(H(0x14000500cull), r1);',
        'sst32(H(0x140002000ull), r1);': 'a_st32(H(0x140002000ull), r1);',
        'x0 = sldx32(H(0x140002004ull)); xh0 = xz();': 'x0 = k_ldx32(H(0x140002004ull)); xh0 = xz();',
        'r0 = ld64((u8*)(r4 + (u64)(s64)40ll));': 'r0 = t_ld64((u8*)(r4 + (u64)(s64)40ll));',
        'r0 = ld64((u8*)(r4 + (u64)(s64)44ll));': None,
        'st32((u8*)(r4 + (u64)(s64)44ll), r1);': 't_st32((u8*)(r4 + (u64)(s64)44ll), r1);',
        'st8((u8*)(r4 + (u64)(s64)44ll), r1);': None,
        'r0 = ld64((u8*)(r4 + r1*8 + (u64)(s64)40ll));': None,
        'r1 = ld64((u8*)(c->gs_base + (u64)(s64)88ll));': 'r1 = t_ld64((u8*)(c->gs_base + (u64)(s64)88ll));',
        '{ u64 v = r12; r4 -= 8; st64((u8*)r4, v); }': '{ u64 v = r12; r4 -= 8; p_st64((u8*)r4, v); }',
        '{ u64 v = ld64((u8*)r4); r4 += 8; r3 = v; }': '{ u64 v = p_ld64((u8*)r4); r4 += 8; r3 = v; }',
        f'{{ X128 vl_ = sld128({P}); X128 vh_ = sld128((u8*)({P}) + 16); x0 = vl_; xh0 = vh_; }}':
            f'{{ X128 vl_ = y_ld128({P}); X128 vh_ = sld128((u8*)({P}) + 16); x0 = vl_; xh0 = vh_; }}',
        f'{{ X128 vl_ = sld128({P}); X128 vh_ = sld128((u8*)(r8) + 16); x0 = vl_; xh0 = vh_; }}': None,
        f'{{ X128 vl_ = h_fma_ps(x5, x1, sld128({P}), 0, 1); X128 vh_ = h_fma_ps(xh5, xh1, sld128((u8*)({P}) + 16), 0, 1); '
        'x3 = vl_; xh3 = vh_; }':
            f'{{ Y vy_ = y_fma_ps(x5, x1, y_ld128({P}), 0, 1, xh5, xh1, sld128((u8*)({P}) + 16), 0, 1); '
            'x3 = vy_.l; xh3 = vy_.h; }',
        f'{{ X128 vl_ = h_vmulps(x5, sld128({H})); X128 vh_ = h_vmulps(xh5, sld128((u8*)({H}) + 16)); x3 = vl_; xh3 = vh_; }}':
            f'{{ Y vy_ = y_vmulps(x5, k_ld128({H}), xh5, k_ld128((u8*)({H}) + 16)); x3 = vy_.l; xh3 = vy_.h; }}',
        '{ X128 vl_ = h_vpxor(x3, x2); X128 vh_ = h_vpxor(xh3, xh2); x3 = vl_; xh3 = vh_; }': None,
        f'sst128({P}, x1);\nsst128((u8*)({P}) + 16, xh1);': f'sst128({P}, x1);\ny_st128((u8*)({P}) + 16, xh1);',
        f'sst128({P}, x1);\nsst128((u8*)({P}) + 16, xh2);': f'sst128({P}, x1);\ny_st128((u8*)({P}) + 16, xh2);',
        'st128((u8*)(r4 + (u64)(s64)32ll), x7);\nst128((u8*)((u8*)(r4 + (u64)(s64)32ll)) + 16, xh7);':
            'st128((u8*)(r4 + (u64)(s64)32ll), x7);\nyt_st128((u8*)((u8*)(r4 + (u64)(s64)32ll)) + 16, xh7);',
        '{ u64 bit = 3ull & 31; u32 *p = (u32*)((u8*)(r1 + (u64)(s64)36ll)); u32 v; memcpy(&v, p, 4); u64 old = v; fl_set_cf(&F, (old >> bit) & 1); }':
            '{ u64 bit = 3ull & 31; u32 *p = (u32*)((u8*)(r1 + (u64)(s64)36ll)); u32 v; v = sld32((u8*)p); u64 old = v; fl_set_cf(&F, (old >> bit) & 1); }',
    }
    ret = 'r4 += 8; do { c->r[0]=r0; c->xh[0]=xh0; c->xh[6]=xh6; c->xh[15]=xh15; } while (0); return;\n}\n'
    ret_new = 'r4 += 8; do { c->r[0]=r0; c->xh[0]=xh0; RT_XHR(6); RT_XHR(15); } while (0); return;\n}\n'
    bad = 0

    def expect(what, got, want):
        nonlocal bad
        if got != want:
            bad += 1
            print(f'{what}\n  got  {got}\n  want {want}')
    ranges = [(0x140002000, 0x140003000)]
    for old, new in lines.items():
        src = head + sub + old + '\n' + ret
        out = Unit(ranges, set(), RULES).text(src)
        expect('rule', out, head + sub + (new or old) + '\n' + ret_new)
        expect('undo', undo(out), src)
        expect('no rules', Unit(ranges, set(), ()).text(src), src)
    src = head + sub + f'sst128({P}, x1);\nsst128((u8*)({P}) + 16, xh1);\n' + ret
    expect('a full reload keeps ymm6-15', Unit(ranges, {'f_10'}, RULES).text(src).split('\n')[-3], ret.split('\n')[0])
    st = 'r0 = ld64((u8*)(r4 + (u64)(s64)40ll));\n'
    def at(k, base='r8'):
        return f'(u8*)({base} + (u64)(s64){k}ll)'

    def seq(*items):
        return '\n'.join(f'x1 = {i[0]}({at(*i[1:])});' if 'ld' in i[0] else f'{i[0]}({at(*i[1:])}, x2);' if i[0] != '=' else i[1]
                         for i in items) + '\n'
    for old, new in (
            # a block copy: one barrier behind the loads, one in front of the stores
            ((('sld128', 0), ('sld128', 16), ('sld128', 32), ('sst128', 32, 'r9'), ('sst128', 16, 'r9'), ('sst128', 0, 'r9')),
             (('y_ld128', 0), ('y_ld128', 16), ('sld128', 32), ('sst128', 32, 'r9'), ('y_st128', 16, 'r9'), ('y_st128', 0, 'r9'))),
            # a scalar store ends a run of stores, a scalar load a run of loads
            ((('sst128', 0), ('=', 'sst32((u8*)(r9 + (u64)(s64)4ll), r1);'), ('sst128', 16)), None),
            ((('sld128', 0), ('=', 'r1 = sld32((u8*)(r9 + (u64)(s64)4ll));'), ('sld128', 16)), None),
            # not touching, another base, a base that changes, a label, a branch between two loads
            ((('sst128', 0), ('sst128', 32)), None), ((('sst128', 0), ('sst128', 16, 'r9')), None),
            ((('sst128', 0), ('=', 'r8 = r9;'), ('sst128', 16)), None), ((('sst128', 0), ('=', 'L_140001000:;'), ('sst128', 16)), None),
            ((('sld128', 0), ('=', 'if (fl_zf(&F)) goto L_140001000;'), ('sld128', 16)), None),
            ((('sst128', 0), ('=', 'if (fl_zf(&F)) goto L_140001000;'), ('sst128', 16)),
             (('sst128', 0), ('=', 'if (fl_zf(&F)) goto L_140001000;'), ('y_st128', 16)))):
        src = head + seq(*old) + '}\n'
        out = Unit(ranges, set(), ('run',)).text(src)
        expect('run', out, head + seq(*(new or old)) + '}\n')
        expect('undo', undo(out), src)
    save = ('{ u64 v = r3; r4 -= 8; st64((u8*)r4, v); }\n' + sub + 'st128((u8*)(r4 + (u64)(s64)16ll), x6);\n'
            'r3 = r1;\nx6 = x0;\n')
    back = ('x6 = ld128((u8*)(r4 + (u64)(s64)16ll)); xh6 = xz();\n' + sub.replace('(a - b)', '(a + b)') +
            '{ u64 v = ld64((u8*)r4); r4 += 8; r3 = v; }\n')
    end = 'r4 += 8; do { c->r[0]=r0; c->r[3]=r3; c->x[6]=x6; } while (0); return;\n}\n'
    kept = 'r4 += 8; do { c->r[0]=r0; RT_KEPT(r, 3); RT_KEPT(x, 6); } while (0); return;\n}\n'
    plain = [(a, a.replace(' st', ' p_st').replace('\nst', '\np_st').replace('= ld', '= p_ld')) for a in (save, back)]
    call = '{ r4 -= 8; st64((u8*)r4, (u64)H(0x140001234ull)); do { c->r[3]=r3; } while (0); f_20(c); RELOAD(); }\n'
    for src, want in (
            (save + back + end, plain[0][1] + plain[1][1] + kept),
            # the epilogue in a block of its own; the register changed between the restore and the return
            (save + 'L_140001000:;\n' + back + end, plain[0][1] + 'L_140001000:;\n' + plain[1][1] + kept),
            (save + back + 'r3 = r1;\nx6 = x0;\n' + end, None),
            # the register went into the Cpu for a call: the return has to put the entry value back
            (save + call + back + end, plain[0][1] + call + plain[1][1] + kept.replace('RT_KEPT(r, 3)', 'c->r[3]=r3')),
            # x6 comes back from another slot; the restores are not on every path to the return
            (save + back.replace('16ll', '0ll') + end,
             save.replace(' st64', ' p_st64') + back.replace('16ll', '0ll').replace('= ld64', '= p_ld64') +
             kept.replace('RT_KEPT(x, 6)', 'c->x[6]=x6')),
            (save + back + 'L_140001000:;\n' + end, None)):
        src = head + src
        out = Unit(ranges, set(), ('saved',)).text(src)
        expect('saved', out, head + want if want else src)
        expect('undo', undo(out), src)
    src = head + sub + 'r0 = ld64((u8*)(r4 + (u64)(s64)40ll));\nst8((u8*)(r4 + (u64)(s64)4ll), r1);\nx0 = sldx32((u8*)(r1 + (u64)(s64)4ll)); xh0 = xz();\n' + ret
    mine = src.replace(' ld64', ' nt_ld64').replace('st8(', 'n_st8(').replace(ret, ret_new)
    for lists, want in ((({'f_10'}, ()), mine), (((), {'f_10'}), mine.replace('sldx32', 'ns_ldx32')), (({'f_1'}, {'f_100'}), mine.replace('nt_', 't_').replace('n_st8', 'st8'))):
        out = Unit(ranges, set(), RULES, *lists).text(src)
        expect('lists', out, want)
        expect('undo', undo(out), src)
    for step, known in (
            ('r4 = (u64)((u8*)(r5 + (u64)(s64)56ll));\n', False),
            ('r5 = (u64)((u8*)(r4 + (u64)(s64)-56ll));\nr4 = (u64)((u8*)(r5 + (u64)(s64)56ll));\n{ u64 v = ld64((u8*)r4); r4 += 8; r5 = v; }\n', True),
            ('r5 = (u64)((u8*)(r4 + (u64)(s64)-52ll));\nr4 = r5;\n', False),
            ('r11 = r4;\nr4 = r11;\n', True), ('r11 = r4;\nr11 += 4;\nr4 = r11;\n', False),
            (sub.replace('0x28', '0x201'), False),
            ('r0 = (u32)(0x1048ull);\n{ r4 -= 8; f_20(c); RELOAD_CALL(); }\n' + sub.replace('b = 0x28ull', 'b = r0'), True),
            ('r0 = r1;\n{ r4 -= 8; f_20(c); RELOAD_CALL(); }\n' + sub.replace('b = 0x28ull', 'b = r0'), False)):
        out = Unit(ranges, set(), ('stack',)).text(head + step + st + '}\n')
        expect(step, 't_ld64' in out, known)
    print('self-test:', 'ok' if not bad else f'{bad} failures')
    return bad


def main():
    ap = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    ap.add_argument('lift', nargs='?', type=Path)
    ap.add_argument('exe', nargs='?', type=Path)
    ap.add_argument('out', nargs='?', type=Path)
    ap.add_argument('--replace', type=Path, help='a folder whose units stand in for those of the same name (variant.py)')
    ap.add_argument('--jobs', type=int, default=8)
    ap.add_argument('--only', default=','.join(RULES))
    ap.add_argument('--skip', default='')
    ap.add_argument('--private', type=Path, help='a file of function names (f_<rva>): their stack accesses are plain')
    ap.add_argument('--data', type=Path, help='the same for functions that only work on data: all their accesses are plain')
    ap.add_argument('--self-test', action='store_true')
    a = ap.parse_args()
    if a.self_test:
        sys.exit(1 if self_test() else 0)
    if not (a.lift and a.exe and a.out):
        ap.error('a lift folder, the image it was lifted from and an output folder')
    rules = [r for r in a.only.split(',') if r and r not in a.skip.split(',')]
    if set(rules) - set(RULES) or set(filter(None, a.skip.split(','))) - set(RULES):
        ap.error('rules: ' + ', '.join(RULES))
    units = sorted(a.lift.glob('tu_*.c'))
    if not units:
        ap.error(f'{a.lift}: no tu_*.c')
    if a.replace:
        other = {p.name: p for p in a.replace.glob('tu_*.c')}
        if not other or set(other) - {u.name for u in units}:
            ap.error(f'{a.replace}: no units, or some the lift does not have')
        units = [other.get(u.name, u) for u in units]
        print('from', a.replace, ':', ', '.join(sorted(other)))
    private, data = (frozenset(p.read_text().split()) if p else frozenset() for p in (a.private, a.data))
    a.out.mkdir(parents=True, exist_ok=True)
    if any(a.out.glob('tu_*.c')):
        ap.error(f'{a.out} already holds units')
    rodata = rodata_ranges(a.exe)
    print('read-only data:', ', '.join(f'{lo:#x}..{hi:#x}' for lo, hi in rodata), ' rules:', ', '.join(rules))
    total = Counter()
    with Pool(a.jobs) as pool:
        full = set().union(*pool.imap_unordered(scan, units))
        print(len(units), 'units;', len(full), 'functions some call site reads every register back from')
        for _, n in pool.imap_unordered(one, [(u, a.out / u.name, rodata, full, rules, private, data) for u in units]):
            total += n
    for k, v in sorted(total.items()):
        print(f'{v:10} {k}')


if __name__ == '__main__':
    main()
