#!/usr/bin/env python3
"""Turns the arm64 machine code of one lifted dylib into C, so that a PC can run it.

    python tools/lift-win/check/a64_to_c.py <lib.dylib> <out.c> [--base 0x6100000000]

The lifted C can be built for x86-64 and compared there, but then the arm64 half of rt.h and rt_vec.h (NEON forms,
access forms) and what clang makes of them are not looked at. This reads the finished dylib with llvm-objdump and writes
one C statement for each instruction: registers in a struct, memory is the process's own, and a call to a function of
another dylib goes to a C function `x_<name>(A64 *)`. dll_run.c is the driver that uses it.

The output counts what it executes, by function: instructions, barriers (dmb ish, ishld, ishst), ordered loads and
stores. Barriers do nothing here: this checks values, not ordering. An instruction this file does not know stops the
program that meets it (`a64_unknown`), and the translator prints how many there are.

Floating point is the PC's: the same IEEE results; the sign of a NaN made by an invalid operation differs.
Work and output hold code made from the game: outside the repository.
"""
import argparse
import os
import re
import struct
import subprocess
import sys
from collections import Counter
from pathlib import Path

BIN = Path(os.environ.get('LIFT_LLVM') or os.environ.get('BAREMETAL_IOS_LLVM', r'C:\Program Files\LLVM\bin'))
CC = {'eq': 'Z', 'ne': '!Z', 'hs': 'CF', 'lo': '!CF', 'mi': 'N', 'pl': '!N', 'vs': 'VF', 'vc': '!VF', 'hi': '(CF&&!Z)', 'ls': '(!CF||Z)',
      'ge': '(N==VF)', 'lt': '(N!=VF)', 'gt': '(!Z&&N==VF)', 'le': '(Z||N!=VF)', 'al': '1'}
INV = {'eq': 'ne', 'ne': 'eq', 'hs': 'lo', 'lo': 'hs', 'mi': 'pl', 'pl': 'mi', 'vs': 'vc', 'vc': 'vs', 'hi': 'ls', 'ls': 'hi', 'ge': 'lt',
       'lt': 'ge', 'gt': 'le', 'le': 'gt'}
BITS = {'b': 8, 'h': 16, 's': 32, 'd': 64}
NARROW = {'h': 'b', 's': 'h', 'd': 's'}
FL = {'s': 'f', 'd': 'g'}


def split(s):
    out, d, a = [], 0, 0
    for i, ch in enumerate(s):
        if ch in '[{':
            d += 1
        elif ch in ']}':
            d -= 1
        elif ch == ',' and not d:
            out.append(s[a:i].strip())
            a = i + 1
    if s[a:].strip():
        out.append(s[a:].strip())
    return out


class Unknown(Exception):
    pass


def imm(t):
    t = t.lstrip('#')
    return float(t) if '.' in t and not t.startswith('0x') else int(t, 0)


def rd(r):
    if r in ('xzr', 'wzr'):
        return '0ull' if r[0] == 'x' else '0u'
    if r == 'sp':
        return 's->sp'
    if r == 'wsp':
        return '(u32)s->sp'
    if m := re.fullmatch(r'x(\d+)', r):
        return f's->x[{m[1]}]'
    if m := re.fullmatch(r'w(\d+)', r):
        return f'(u32)s->x[{m[1]}]'
    raise Unknown(r)


def wr(r, e):
    if r in ('xzr', 'wzr'):
        return f'(void)({e});'
    if r == 'sp':
        return f's->sp = (u64)({e});'
    if m := re.fullmatch(r'([xw])(\d+)', r):
        return f's->x[{m[2]}] = ' + (f'(u64)({e});' if m[1] == 'x' else f'(u32)({e});')
    raise Unknown(r)


FP = re.compile(r'([qdshb])(\d+)')
VR = re.compile(r'v(\d+)(?:\[(\d+)\])?')


def fpw(r, e):
    """Write a scalar FP register: the rest of the vector becomes zero."""
    k, n = FP.fullmatch(r).groups()
    f = {'d': 'g', 's': 'f', 'h': 'h', 'b': 'b'}[k]
    return f'{{ V t = {{0}}; t.{f}[0] = {e}; s->v[{n}] = t; }}'


def fpr(r):
    k, n = FP.fullmatch(r).groups()
    return f's->v[{n}].' + {'d': 'g', 's': 'f', 'h': 'h', 'b': 'b'}[k] + '[0]'


def shifted(e, sh, w):
    """An operand with `lsl #n`, `uxtw #n` and so on."""
    if not sh:
        return e
    m = re.fullmatch(r'(\w+)(?: #(\w+))?', sh)
    k, n = m[1], int(m[2] or '0', 0)
    T = f'u{w}'
    if k == 'lsl':
        return f'(({T})({e}) << {n})'
    if k == 'lsr':
        return f'(({T})({e}) >> {n})'
    if k == 'asr':
        return f'({T})((s{w})({e}) >> {n})'
    if k == 'ror':
        return f'ror{w}({e}, {n})'
    if m := re.fullmatch(r'([us])xt([bhwx])', k):
        t = {'b': 8, 'h': 16, 'w': 32, 'x': 64}[m[2]]
        return f'(({T})({m[1]}{t})({e}) << {n})'
    raise Unknown(sh)


def shimm(v, sh, w):
    if sh:
        m = re.fullmatch(r'lsl #(\d+)', sh)
        if not m:
            raise Unknown(sh)
        v <<= int(m[1])
    return f'0x{v & ((1 << w) - 1):x}ull' if w == 64 else f'0x{v & 0xffffffff:x}u'


class Fn:
    def __init__(self, t, name, lines):
        self.t, self.name, self.lines = t, name, lines
        self.at = {a for a, _, _ in lines}

    def w(self, r):
        return 64 if r[0] == 'x' or r == 'sp' else 32

    def src(self, ops, w):
        """The last operand of an ALU instruction, with its shift."""
        o, sh = ops[0], ops[1] if len(ops) > 1 else ''
        if o.startswith('#'):
            return shimm(imm(o), sh, w)
        e = rd(o)
        return f'(u{w})' + shifted(e, sh, w)

    def mem(self, ops):
        """[address, statement to run after] of a memory operand."""
        m = re.fullmatch(r'\[(\w+)(?:, ([^\]]+))?\](!?)', ops[0])
        if not m:
            m = re.fullmatch(r'(0x[0-9a-f]+)', ops[0])
            if not m:
                raise Unknown(ops[0])
            return f'(BASE + {m[1]}ull)', ''
        b = rd(m[1])
        if not m[2]:
            if len(ops) > 1:
                n = str(imm(ops[1])) + 'll' if ops[1].startswith('#') else rd(ops[1])
                return b, f' {b} += {n};'
            return b, ''
        p = split(m[2])
        if p[0].startswith('#'):
            n = imm(p[0])
            if m[3]:
                return f'({b} + {n}ll)', f' {b} += {n}ll;'
            return f'({b} + {n}ll)', ''
        return f'({b} + {shifted(rd(p[0]), p[1] if len(p) > 1 else "", 64)})', ''

    def label(self, a):
        return f'L{a:x}'

    def jump(self, a, ops):
        t = int(ops.split()[0], 16)
        if t in self.at:
            return f'goto {self.label(t)};'
        return f'{self.t.call(t)} return;'

    def ld(self, r, T, a, w=None):
        """Load of type T at a into register r."""
        if r[0] in 'xw':
            return wr(r, f'*({T} *){a}')
        k, n = FP.fullmatch(r).groups()
        if k == 'q':
            return f's->v[{n}] = *(V *){a};'
        f, ty = {'d': ('d', 'u64'), 's': ('s', 'u32'), 'h': ('h', 'u16'), 'b': ('b', 'u8')}[k]
        return f'{{ V t = {{0}}; t.{f}[0] = *({ty} *){a}; s->v[{n}] = t; }}'

    def st(self, r, T, a):
        if r[0] in 'xw':
            return f'*({T} *){a} = ({T}){rd(r)};'
        k, n = FP.fullmatch(r).groups()
        if k == 'q':
            return f'*(V *){a} = s->v[{n}];'
        f, ty = {'d': ('d', 'u64'), 's': ('s', 'u32'), 'h': ('h', 'u16'), 'b': ('b', 'u8')}[k]
        return f'*({ty} *){a} = s->v[{n}].{f}[0];'

    def one(self, at, mn, ops_s):
        o = split(re.sub(r'\s*<[^>]*>', '', ops_s))
        base, _, arr = mn.partition('.')
        # ---- control
        if base == 'b':
            if arr:
                return f'if ({CC[arr]}) {{ {self.jump(at, ops_s)} }}'
            return self.jump(at, ops_s)
        if mn in ('cbz', 'cbnz'):
            return f'if ({rd(o[0])} {"==" if mn == "cbz" else "!="} 0) {{ {self.jump(at, o[1])} }}'
        if mn in ('tbz', 'tbnz'):
            return f'if (({rd(o[0])} >> {imm(o[1])} & 1) {"==" if mn == "tbz" else "!="} 0) {{ {self.jump(at, o[2])} }}'
        if mn == 'bl':
            return self.t.call(int(o[0], 16))
        if mn == 'ret':
            return 'return;'
        if mn in ('br', 'blr'):
            if mn == 'blr':
                raise Unknown(mn)
            return f'jt = {rd(o[0])}; goto jump;'
        if mn in ('nop', 'yield'):
            return ';'
        if mn == 'dmb':
            return f'cnt[FN].{ops_s.strip()}++;'
        if mn == 'brk':
            return 'a64_brk(s);'
        # ---- addresses
        if mn in ('adr', 'adrp'):
            return wr(o[0], f'BASE + {o[1]}ull')
        # ---- loads and stores
        L = {'ldr': None, 'ldur': None, 'ldapr': None, 'ldapur': None, 'ldar': None}
        S = {'str': None, 'stur': None, 'stlr': None, 'stlur': None}
        m = re.fullmatch(r'(ldr|ldur|ldapr|ldapur|ldar|str|stur|stlr|stlur)(s?)([bhw]?)', mn)
        if not m and (q := re.fullmatch(r'(ld|st)([a]?pu?r|u?r|lu?r|ar)(s?)([bhw]?)', mn)):
            m = re.fullmatch(r'(ld\w*?r|st\w*?r)(s?)([bhw]?)', mn)
        if m:
            a, after = self.mem(o[1:])
            r = o[0]
            size = {'b': 8, 'h': 16, 'w': 32, '': self.w(r) if r[0] in 'xw' else 0}[m[3]]
            c = 'cnt[FN].acq++; ' if 'a' in m[1] else 'cnt[FN].rel++; ' if 'l' in m[1][2:] else ''
            if m[1].startswith('ld'):
                T = f'{"s" if m[2] else "u"}{size}'
                if m[2] and r[0] == 'w':
                    return c + f'{{ u64 a_ = {a};{after} {wr(r, f"(s32)*({T} *)a_")} }}'
                if m[2]:
                    return c + f'{{ u64 a_ = {a};{after} {wr(r, f"(s64)*({T} *)a_")} }}'
                return c + f'{{ u64 a_ = {a};{after} {self.ld(r, T, "a_")} }}'
            return c + f'{{ u64 a_ = {a}; {self.st(r, f"u{size}", "a_")}{after} }}'
        if mn in ('ldp', 'stp', 'ldpsw', 'ldnp', 'stnp'):
            a, after = self.mem(o[2:])
            n = 4 if mn == 'ldpsw' else {'x': 8, 'w': 4, 'q': 16, 'd': 8, 's': 4}[o[0][0]]
            T = f'u{n * 8}'
            if mn == 'ldpsw':
                return f'{{ u64 a_ = {a};{after} {wr(o[0], "(s64)*(s32 *)a_")} {wr(o[1], "(s64)*(s32 *)(a_ + 4)")} }}'
            if mn[0] == 'l':
                return f'{{ u64 a_ = {a};{after} {self.ld(o[0], T, "a_")} {self.ld(o[1], T, f"(a_ + {n})")} }}'
            return f'{{ u64 a_ = {a}; {self.st(o[0], T, "a_")} {self.st(o[1], T, f"(a_ + {n})")}{after} }}'
        if re.fullmatch(r'(casal|swpal|ldaddal|ldclral|ldsetal|ldeoral|casa?l?|swpa?l?|ldadda?l?)([bh]?)', mn):
            w = self.w(o[0])
            if mn[-1] in 'bh':
                raise Unknown(mn)
            p = f'(u{w} *){self.mem(o[2:])[0]}'
            if mn.startswith('cas'):
                return f'{{ u{w} e_ = {rd(o[0])}; __atomic_compare_exchange_n({p}, &e_, (u{w}){rd(o[1])}, 0, 5, 5); {wr(o[0], "e_")} }}'
            f = {'swp': '__atomic_exchange_n', 'lda': '__atomic_fetch_add', 'lds': '__atomic_fetch_or', 'lde': '__atomic_fetch_xor'}.get(mn[:3])
            if not f:
                raise Unknown(mn)
            return f'{{ u{w} e_ = {f}({p}, (u{w}){rd(o[0])}, 5); {wr(o[1], "e_")} }}'
        if base == 'ld1r':
            n, k = int(arr[:-1]), arr[-1]
            regs = [VR.fullmatch(x.strip())[1] for x in re.match(r'\{([^}]*)\}', o[0])[1].split(',')]
            a, after = self.mem(o[1:])
            return (f'{{ u{BITS[k]} e_ = *(u{BITS[k]} *){a}; V t = {{0}}; for (int k = 0; k < {n}; k++) t.{k}[k] = e_; '
                    f's->v[{regs[0]}] = t;{after} }}')
        if base in ('ld1', 'st1', 'st2'):
            regs = [VR.fullmatch(x.strip())[1] for x in re.match(r'\{([^}]*)\}', o[0])[1].split(',')]
            lane = re.search(r'\}\[(\d+)\]', o[0])
            a, after = self.mem(o[1:])
            if base == 'st2':
                n = int(arr[:-1])
                T, k = f'u{BITS[arr[-1]]}', arr[-1]
                return (f'{{ {T} *p_ = ({T} *){a}; V a_ = s->v[{regs[0]}], b_ = s->v[{regs[1]}]; for (int k = 0; k < {n}; k++) '
                        f'{{ p_[2 * k] = a_.{k}[k]; p_[2 * k + 1] = b_.{k}[k]; }}{after} }}')
            if not lane or len(regs) != 1:
                raise Unknown(mn)
            T, x = f'u{BITS[arr]}', f's->v[{regs[0]}].{arr}[{lane[1]}]'
            return f'{{ {T} *p_ = ({T} *){a}; ' + (f'{x} = *p_;' if base == 'ld1' else f'*p_ = {x};') + f'{after} }}'
        # ---- integer
        if not arr and o and o[0][0] in 'xwsn' and not FP.fullmatch(o[0]) or mn in ('fmov', 'fcvtzs', 'fcvtzu') and o[0][0] in 'xw':
            r = self.integer(mn, o)
            if r:
                return r
        if mn in ('mov.d', 'mov.s', 'mov.h', 'mov.b', 'umov.h', 'umov.b', 'umov.s', 'smov.h', 'smov.b', 'smov.s') and o[0][0] in 'xw':
            n, i = VR.fullmatch(o[1]).groups()
            e = f's->v[{n}].{arr}[{i}]'
            if base == 'smov':
                return wr(o[0], f'(s{self.w(o[0])})(s{BITS[arr]}){e}')
            return wr(o[0], e)
        if arr:
            return self.vector(base, arr, o)
        return self.fp(mn, o)

    def integer(self, mn, o):
        d, w = o[0], self.w(o[0])
        T, S = f'u{w}', f's{w}'
        if mn == 'mov':
            return wr(d, f'({T}){imm(o[1])}ll' if o[1][0] == '#' else rd(o[1]))
        if mn == 'movk':
            n = int(re.fullmatch(r'lsl #(\d+)', o[2])[1]) if len(o) > 2 else 0
            return wr(d, f'({rd(d)} & ~(({T})0xffff << {n})) | ({T}){imm(o[1])} << {n}')
        if mn == 'mvn':
            return wr(d, f'~{self.src(o[1:], w)}')
        if mn == 'neg':
            return wr(d, f'({T})0 - {self.src(o[1:], w)}')
        if mn in ('add', 'sub', 'and', 'orr', 'eor', 'bic', 'orn', 'eon'):
            c = {'add': '+', 'sub': '-', 'and': '&', 'orr': '|', 'eor': '^', 'bic': '& ~', 'orn': '| ~', 'eon': '^ ~'}[mn]
            return wr(d, f'({T})(({T}){rd(o[1])} {c}{self.src(o[2:], w)})')
        if mn in ('adds', 'subs'):
            return f'{{ {T} r_ = {mn}{w}(s, {rd(o[1])}, {self.src(o[2:], w)}); {wr(d, "r_")} }}'
        if mn in ('cmp', 'cmn'):
            return f'{"subs" if mn == "cmp" else "adds"}{w}(s, {rd(o[0])}, {self.src(o[1:], w)});'
        if mn == 'negs':
            return f'{{ {T} r_ = subs{w}(s, 0, {self.src(o[1:], w)}); {wr(d, "r_")} }}'
        if mn in ('ands', 'bics', 'tst'):
            e = f'({T}){rd(o[0])} & {self.src(o[1:], w)}' if mn == 'tst' else f'({T}){rd(o[1])} &{" ~" if mn == "bics" else " "}{self.src(o[2:], w)}'
            return f'{{ {T} r_ = {e}; N = r_ >> {w - 1}; Z = r_ == 0; CF = VF = 0; ' + ('' if mn == 'tst' else wr(d, 'r_')) + ' }'
        if mn in ('ccmp', 'ccmn'):
            e = f'({T}){imm(o[1])}' if o[1][0] == '#' else rd(o[1])
            v = imm(o[2])
            return (f'if ({CC[o[3]]}) {"subs" if mn == "ccmp" else "adds"}{w}(s, {rd(o[0])}, {e}); else '
                    f'{{ N = {v >> 3 & 1}; Z = {v >> 2 & 1}; CF = {v >> 1 & 1}; VF = {v & 1}; }}')
        if mn in ('csel', 'csinc', 'csinv', 'csneg'):
            b = {'csel': '{}', 'csinc': '{} + 1', 'csinv': '~{}', 'csneg': '0 - {}'}[mn].format(f'({T}){rd(o[2])}')
            return wr(d, f'{CC[o[3]]} ? ({T}){rd(o[1])} : ({T})({b})')
        if mn in ('cset', 'csetm'):
            return wr(d, f'{CC[o[1]]} ? ({T}){"1" if mn == "cset" else "-1"} : 0')
        if mn in ('cinc', 'cneg', 'cinv'):
            b = {'cinc': '{} + 1', 'cinv': '~{}', 'cneg': '0 - {}'}[mn].format(f'({T}){rd(o[1])}')
            return wr(d, f'{CC[o[2]]} ? ({T})({b}) : ({T}){rd(o[1])}')
        if mn in ('lsl', 'lsr', 'asr', 'ror'):
            n = str(imm(o[2])) if o[2][0] == '#' else f'({rd(o[2])} & {w - 1})'
            a = rd(o[1])
            return wr(d, {'lsl': f'({T}){a} << {n}', 'lsr': f'({T}){a} >> {n}', 'asr': f'({T})(({S}){a} >> {n})', 'ror': f'ror{w}({a}, {n})'}[mn])
        if mn == 'extr':
            n = imm(o[3])
            return wr(d, f'({T}){rd(o[2])}' if n == 0 else f'({T}){rd(o[2])} >> {n} | ({T}){rd(o[1])} << {w - n}')
        if m := re.fullmatch(r'([us])(bfx|bfiz)', mn):
            l, n = imm(o[2]), imm(o[3])
            K = T if m[1] == 'u' else S
            e = f'({T}){rd(o[1])}' + (f' >> {l}' if m[2] == 'bfx' else '')
            e = f'({K})(({T})({e}) << {w - n}) >> {w - n}'
            return wr(d, f'({T})({e})' + (f' << {l}' if m[2] == 'bfiz' else ''))
        if mn in ('bfi', 'bfxil'):
            l, n = imm(o[2]), imm(o[3])
            mask = f'(({T})-1 >> {w - n})'
            if mn == 'bfi':
                return wr(d, f'({rd(d)} & ~({mask} << {l})) | (({T}){rd(o[1])} & {mask}) << {l}')
            return wr(d, f'({rd(d)} & ~{mask}) | (({T}){rd(o[1])} >> {l} & {mask})')
        if m := re.fullmatch(r'([us])xt([bhw])', mn):
            t = {'b': 8, 'h': 16, 'w': 32}[m[2]]
            return wr(d, f'({T})({"s" if m[1] == "s" else "u"}{w})({m[1]}{t}){rd(o[1])}')
        if mn in ('mul', 'mneg'):
            return wr(d, f'({T})({"0 - " if mn == "mneg" else ""}({T}){rd(o[1])} * ({T}){rd(o[2])})')
        if mn in ('madd', 'msub'):
            return wr(d, f'({T})(({T}){rd(o[3])} {"+" if mn == "madd" else "-"} ({T}){rd(o[1])} * ({T}){rd(o[2])})')
        if m := re.fullmatch(r'([us])m(ul|add|sub|neg)l', mn):
            k = f'({m[1]}64)({m[1]}32)'
            p = f'(u64)({k}{rd(o[1])} * {k}{rd(o[2])})'
            return wr(d, {'ul': p, 'add': f'{rd(o[3])} + {p}' if len(o) > 3 else '', 'sub': f'{rd(o[3])} - {p}' if len(o) > 3 else '', 'neg': f'0 - {p}'}[m[2]])
        if mn in ('smulh', 'umulh'):
            k = 'unsigned __int128' if mn[0] == 'u' else '__int128'
            return wr(d, f'(u64)(({k})({mn[0]}64){rd(o[1])} * ({mn[0]}64){rd(o[2])} >> 64)')
        if mn == 'udiv':
            return wr(d, f'({T}){rd(o[2])} ? ({T}){rd(o[1])} / ({T}){rd(o[2])} : 0')
        if mn == 'sdiv':
            return wr(d, f'sdiv{w}({rd(o[1])}, {rd(o[2])})')
        if mn == 'clz':
            return wr(d, f'({T}){rd(o[1])} ? __builtin_clz{"ll" if w == 64 else ""}({rd(o[1])}) : {w}')
        if mn == 'rbit':
            return wr(d, f'__builtin_bitreverse{w}({rd(o[1])})')
        if mn in ('rev', 'rev32') and (mn == 'rev' or w == 32):
            return wr(d, f'__builtin_bswap{w}({rd(o[1])})')
        if mn == 'fmov':
            n = FP.fullmatch(o[1]) if o[1][0] != 'v' else None
            if n:
                return wr(d, f's->v[{n[2]}].' + {'d': 'd', 's': 's', 'h': 'h'}[n[1]] + '[0]')
        if mn == 'fcvtzs':
            return wr(d, f'({T})tos{w}((double){fpr(o[1])})')
        return None

    def fp(self, mn, o):
        d = o[0]
        if mn == 'fmov':
            if o[1][0] == '#':
                return fpw(d, repr(imm(o[1])) + ('f' if d[0] == 's' else ''))
            if o[1][0] in 'xw':
                k, n = FP.fullmatch(d).groups()
                f = {'d': 'd', 's': 's', 'h': 'h'}[k]
                return f'{{ V t = {{0}}; t.{f}[0] = {rd(o[1])}; s->v[{n}] = t; }}'
            k, n = FP.fullmatch(d).groups()
            f = {'d': 'd', 's': 's', 'h': 'h'}[k]
            return f'{{ V t = {{0}}; t.{f}[0] = s->v[{FP.fullmatch(o[1])[2]}].{f}[0]; s->v[{n}] = t; }}'
        z = 'f' if d[0] == 's' else ''
        if mn == 'mov' and (v := VR.fullmatch(o[1])) and v[2]:
            k, n = FP.fullmatch(d).groups()
            return f'{{ V t = {{0}}; t.{k}[0] = s->v[{v[1]}].{k}[{v[2]}]; s->v[{n}] = t; }}'
        if mn == 'movi':
            return f'{{ V t = {{0}}; t.d[0] = {imm(o[1])}ull; s->v[{FP.fullmatch(d)[2]}] = t; }}'
        if mn in ('fadd', 'fsub', 'fmul', 'fdiv', 'fnmul'):
            c = {'fadd': '+', 'fsub': '-', 'fmul': '*', 'fdiv': '/', 'fnmul': '*'}[mn]
            e = f'{fpr(o[1])} {c} {fpr(o[2])}'
            return fpw(d, f'-({e})' if mn == 'fnmul' else e)
        if m := re.fullmatch(r'f(n?)m(add|sub)', mn):
            a, b, c = map(fpr, o[1:])
            sa = '-' if (m[2] == 'sub') != bool(m[1]) else ''
            sc = '-' if m[1] else ''
            return fpw(d, f'__builtin_fma{z}({sa}{a}, {b}, {sc}{c})')
        if mn in ('fneg', 'fabs', 'fsqrt', 'frintn', 'frintm', 'frintp', 'frintz'):
            f = {'fneg': '-', 'fabs': f'__builtin_fabs{z}', 'fsqrt': f'sqrt{z}', 'frintn': f'__builtin_roundeven{z}', 'frintm': f'floor{z}',
                 'frintp': f'ceil{z}', 'frintz': f'trunc{z}'}[mn]
            return fpw(d, f'{f}({fpr(o[1])})')
        if mn == 'fcvt':
            if 'h' in (o[0][0], o[1][0]):
                raise Unknown(mn)
            return fpw(d, fpr(o[1]))
        if mn in ('fcmp', 'fcmpe'):
            return f'fcmp(s, {fpr(o[0])}, {"0.0" if o[1][0] == "#" else fpr(o[1])});'
        if mn in ('fccmp', 'fccmpe'):
            v = imm(o[2])
            return (f'if ({CC[o[3]]}) fcmp(s, {fpr(o[0])}, {fpr(o[1])}); else {{ N = {v >> 3 & 1}; Z = {v >> 2 & 1}; '
                    f'CF = {v >> 1 & 1}; VF = {v & 1}; }}')
        if mn == 'fcsel':
            return fpw(d, f'{CC[o[3]]} ? {fpr(o[1])} : {fpr(o[2])}').replace('t.g', 't.d').replace('t.f', 't.s') \
                .replace('].g[', '].d[').replace('].f[', '].s[')
        if mn in ('scvtf', 'ucvtf'):
            c, ty = mn[0], 'float' if z else 'double'
            if o[1][0] in 'xw':
                e = f'({ty})({c}{self.w(o[1])}){rd(o[1])}'
            else:
                k, n = FP.fullmatch(o[1]).groups()
                e = f'({ty})({c}{BITS[k]})s->v[{n}].{k}[0]'
            if len(o) > 2:
                e += f' / {float(1 << imm(o[2]))}'
            return fpw(d, e)
        if mn in ('fmaxnm', 'fminnm', 'fmax', 'fmin') and False:
            pass
        raise Unknown(mn)

    def vector(self, op, arr, o):
        if not re.fullmatch(r'\d+[bhsd]|[bhsd]', arr):
            raise Unknown(op + '.' + arr)
        k = arr[-1]
        n = int(arr[:-1]) if len(arr) > 1 else 1
        w, U, S = BITS[k], f'u{BITS[k]}', f's{BITS[k]}'

        def reg(x, count=n, kk=k):
            m = VR.fullmatch(x)
            if not m:
                raise Unknown(f'{op}.{arr} {x}')
            return f's->v[{m[1]}]', m[2]

        def loop(e, count=n, dst=o[0], kk=k, keep=False):
            v, _ = reg(dst)
            init = f'V t = {v}' if keep else 'V t = {0}'
            srcs = ''
            for i, x in enumerate(o[1:]):
                if VR.fullmatch(x):
                    srcs += f' V {"abc"[i]} = {reg(x)[0]};'
            return f'{{ {init};{srcs} V d = {v}; (void)d; for (int k = 0; k < {count}; k++) t.{kk}[k] = {e}; {v} = t; }}'

        def lane(i, L=None, half=False):
            """Operand i as C: an element of `o`, or a lane broadcast."""
            L = L or k
            _, ix = reg(o[i])
            return f'{"abc"[i - 1]}.{L}[{ix if ix is not None else "k + H" if half else "k"}]'
        A = lambda T=U: f'({T})a.{k}[k]'
        B = lambda T=U: f'({T}){lane(2)}'
        if op in ('mov', 'ins'):
            if arr == '16b' or arr == '8b':
                return loop('a.b[k]')
            _, i = reg(o[0])
            if o[1][0] in 'xw':
                return f'{reg(o[0])[0]}.{k}[{i}] = ({U}){rd(o[1])};'
            v = VR.fullmatch(o[1])
            if v:
                if i is None:
                    raise Unknown(op)
                return f'{reg(o[0])[0]}.{k}[{i}] = s->v[{v[1]}].{k}[{v[2]}];'
            raise Unknown(op)
        if op == 'dup':
            if o[1][0] in 'xw':
                return f'{{ V t = {{0}}; {U} e = ({U}){rd(o[1])}; for (int k = 0; k < {n}; k++) t.{k}[k] = e; {reg(o[0])[0]} = t; }}'
            return loop(lane(1))
        if op in ('movi', 'mvni'):
            v = imm(o[1])
            if len(o) > 2:
                m = re.fullmatch(r'(lsl|msl) #(\d+)', o[2])
                v = v << int(m[2]) | ((1 << int(m[2])) - 1 if m[1] == 'msl' else 0)
            v = ~v if op == 'mvni' else v
            return f'{{ V t = {{0}}; for (int k = 0; k < {n}; k++) t.{k}[k] = ({U})0x{v & ((1 << w) - 1):x}ull; {reg(o[0])[0]} = t; }}'
        if op in ('bic', 'orr') and o[1][0] == '#':
            v = imm(o[1]) << (int(re.fullmatch(r'lsl #(\d+)', o[2])[1]) if len(o) > 2 else 0)
            c = '& ~' if op == 'bic' else '| '
            return f'{{ V t = {{0}}; V d = {reg(o[0])[0]}; for (int k = 0; k < {n}; k++) t.{k}[k] = d.{k}[k] {c}({U}){v}ull; {reg(o[0])[0]} = t; }}'
        if op == 'fmov':
            return f'{{ V t = {{0}}; for (int k = 0; k < {n}; k++) t.{FL[k]}[k] = {imm(o[1])!r}{"f" if k == "s" else ""}; {reg(o[0])[0]} = t; }}'
        two = {'add': '+', 'sub': '-', 'mul': '*', 'and': '&', 'orr': '|', 'eor': '^', 'bic': '& ~', 'orn': '| ~'}
        if op in two:
            return loop(f'({U})({A()} {two[op]}{B()})')
        if op in ('mla', 'mls'):
            return loop(f'({U})(d.{k}[k] {"+" if op == "mla" else "-"} {A()} * {B()})')
        if op == 'mvn' or op == 'not':
            return loop(f'({U})~{A()}')
        if op == 'neg':
            return loop(f'({U})(0 - {A()})')
        if op == 'abs':
            return loop(f'({U})({A(S)} < 0 ? 0 - {A()} : {A()})')
        if op == 'bsl':
            return loop(f'(d.{k}[k] & {A()}) | (~d.{k}[k] & {B()})')
        if op == 'bit':
            return loop(f'(d.{k}[k] & ~{B()}) | ({A()} & {B()})')
        if op == 'bif':
            return loop(f'(d.{k}[k] & {B()}) | ({A()} & ~{B()})')
        if m := re.fullmatch(r'([us])(min|max)', op):
            T = f'{m[1]}{w}'
            return loop(f'{A(T)} {"<" if m[2] == "min" else ">"} {B(T)} ? {A()} : {B()}')
        if m := re.fullmatch(r'cm(eq|gt|ge|lt|le|hi|hs|tst)', op):
            T = U if m[1] in ('hi', 'hs', 'eq') else S
            b = f'({T})0' if o[2][0] == '#' else B(T)
            c = {'eq': '==', 'gt': '>', 'ge': '>=', 'lt': '<', 'le': '<=', 'hi': '>', 'hs': '>=', 'tst': '&'}[m[1]]
            return loop(f'(({A(T)} {c} {b}) != 0) ? ({U})-1 : 0')
        if m := re.fullmatch(r'([us])q(add|sub)', op):
            return loop(f'({U})sat_{m[1]}{w}((s64)({m[1]}{w}){A()} {"+" if m[2] == "add" else "-"} (s64)({m[1]}{w}){B()})')
        if m := re.fullmatch(r'([us])(r?)h(add|sub)', op):
            T = f'({m[1]}64)({m[1]}{w})'
            return loop(f'({U})(({T}{A()} {"+" if m[3] == "add" else "-"} {T}{B()} + {1 if m[2] else 0}) >> 1)')
        if op == 'shl':
            return loop(f'({U})({A()} << {imm(o[2])})')
        if m := re.fullmatch(r'([us])(r?)(shr|sra)', op):
            c = imm(o[2])
            T = f'{m[1]}64' if w < 64 else f'{m[1]}64'
            e = f'(({T}){A(f"{m[1]}{w}")} >> {c})' if c < 64 else (f'({T})({A(S)} < 0 ? -1 : 0)' if m[1] == 's' else '0')
            if m[2]:
                e = f'((({T}){A(f"{m[1]}{w}")} >> {c - 1}) + 1 >> 1)'
            return loop(f'({U})' + (f'(d.{k}[k] + {e})' if m[3] == 'sra' else e))
        if op in ('sli', 'sri'):
            c = imm(o[2])
            if op == 'sli':
                return loop(f'({U})((d.{k}[k] & (((u64)1 << {c}) - 1)) | (u64){A()} << {c})')
            keep = f'({U})~(({U})-1 >> {c})' if c < w else f'({U})-1'
            return loop(f'({U})((d.{k}[k] & {keep}) | ' + (f'{A()} >> {c})' if c < w else '0)'))
        if op in ('ushl', 'sshl'):
            return loop(f'({U}){op}(({op[0]}64)({op[0]}{w}){A()}, (s8){B()}, {w})')
        if m := re.fullmatch(r'([us])(shl|ex?t?)ll?(2?)', op) if op[1:].startswith(('shll', 'xtl')) else None:
            nk = NARROW[k]
            c = imm(o[2]) if len(o) > 2 else 0
            H = n if m[3] else 0
            return loop(f'({U})(({U})({m[1]}{w})({m[1]}{w // 2})a.{nk}[k + {H}] << {c})')
        if m := re.fullmatch(r'shll(2?)', op):
            nk = NARROW[k]
            return loop(f'({U})(({U})a.{nk}[k + {n if m[1] else 0}] << {imm(o[2])})')
        if m := re.fullmatch(r'([us])(mull|mlal|mlsl|addl|subl|addw|subw|abdl)(2?)', op):
            nk = NARROW[k]
            H = n if m[3] else 0
            T = f'({m[1]}64)({m[1]}{w // 2})'
            _, ix = reg(o[2])
            b = f'{T}b.{nk}[{ix if ix is not None else f"k + {H}"}]'
            a = f'({m[1]}64)({m[1]}{w})a.{k}[k]' if m[2].endswith('w') else f'{T}a.{nk}[k + {H}]'
            e = {'mull': f'{a} * {b}', 'mlal': f'd.{k}[k] + {a} * {b}', 'mlsl': f'd.{k}[k] - {a} * {b}', 'addl': f'{a} + {b}', 'subl': f'{a} - {b}',
                 'addw': f'{a} + {b}', 'subw': f'{a} - {b}'}.get(m[2])
            if not e:
                raise Unknown(op)
            return loop(f'({U})({e})')
        if m := re.fullmatch(r'(xtn|sqxtn|uqxtn|sqxtun|shrn|rshrn|addhn|subhn|raddhn|sqshrun|sqshrn|sqrshrun)(2?)', op):
            wk = {'b': 'h', 'h': 's', 's': 'd'}[k]
            W = w * 2
            cnt = n // 2 if m[2] else n
            a = f'a.{wk}[k]'
            e = {'xtn': a, 'sqxtn': f'sat_s{w}((s64)(s{W}){a})', 'uqxtn': f'sat_uu{w}({a})', 'sqxtun': f'sat_u{w}((s64)(s{W}){a})',
                 'shrn': f'{a} >> {imm(o[2]) if m[1] == "shrn" else 0}', 'rshrn': f'({a} + ((u64)1 << {imm(o[2]) - 1 if m[1] == "rshrn" else 0})) >> {imm(o[2]) if m[1] == "rshrn" else 0}',
                 'addhn': f'(u{W})({a} + b.{wk}[k]) >> {w}', 'subhn': f'(u{W})({a} - b.{wk}[k]) >> {w}'}.get(m[1])
            if not e:
                raise Unknown(op)
            v = reg(o[0])[0]
            srcs = f'V a = {reg(o[1])[0]};' + (f' V b = {reg(o[2])[0]};' if len(o) > 2 and o[2][0] == 'v' else '')
            return (f'{{ V t = {v if m[2] else "{0}"}; {srcs} for (int k = 0; k < {cnt}; k++) t.{k}[k + {cnt if m[2] else 0}] = ({U})({e}); '
                    f'{v} = t; }}')
        if op in ('zip1', 'zip2'):
            H = n // 2 if op == 'zip2' else 0
            return loop(f'(k & 1) ? b.{k}[k / 2 + {H}] : a.{k}[k / 2 + {H}]')
        if op in ('uzp1', 'uzp2'):
            p = op[-1] == '2'
            return loop(f'k < {n // 2} ? a.{k}[2 * k + {int(p)}] : b.{k}[2 * (k - {n // 2}) + {int(p)}]')
        if op in ('trn1', 'trn2'):
            p = int(op[-1] == '2')
            return loop(f'(k & 1) ? b.{k}[k - 1 + {p}] : a.{k}[k + {p}]')
        if op in ('rev64', 'rev32', 'rev16'):
            g = int(op[3:]) // w - 1
            return loop(f'a.{k}[k ^ {g}]')
        if op == 'ext':
            c = imm(o[3])
            return loop(f'k + {c} < {n} ? a.b[k + {c}] : b.b[k + {c} - {n}]')
        if op == 'tbl':
            r = [VR.fullmatch(x.strip())[1] for x in o[1].strip('{ }').split(',')]
            v = reg(o[0])[0]
            pre = ' '.join(f'T[{i}] = s->v[{x}];' for i, x in enumerate(r))
            return (f'{{ V T[4], t = {{0}}, x = {reg(o[2])[0]}; {pre} for (int k = 0; k < {n}; k++) t.b[k] = x.b[k] < {16 * len(r)} ? '
                    f'((u8 *)T)[x.b[k]] : 0; {v} = t; }}')
        if op == 'cnt':
            return loop(f'(u8)__builtin_popcount({A()})')
        if op in ('addp',) and len(o) == 3:
            return loop(f'({U})(k < {n // 2} ? a.{k}[2 * k] + a.{k}[2 * k + 1] : b.{k}[2 * (k - {n // 2})] + b.{k}[2 * (k - {n // 2}) + 1])')
        if op in ('uaddlv', 'umaxv', 'uminv', 'addv', 'smaxv', 'sminv'):
            dk, dn = FP.fullmatch(o[0]).groups()
            T = f'{op[0]}{w}' if op != 'addv' else U
            ac = 'r += e' if 'add' in op else f'r = e {">" if "max" in op else "<"} r ? e : r'
            return (f'{{ V t = {{0}}, a = {reg(o[1])[0]}; s64 r = {"0" if "add" in op else f"({T})a.{k}[0]"}; for (int k = 0; k < {n}; k++) '
                    f'{{ s64 e = ({T})a.{k}[k]; {ac}; }} t.{dk}[0] = r; s->v[{dn}] = t; }}')
        if k in FL:
            f, z = FL[k], 'f' if k == 's' else ''

            def fl(i):
                _, ix = reg(o[i])
                return f'{"abc"[i - 1]}.{f}[{ix if ix is not None else "k"}]'
            two = {'fadd': '+', 'fsub': '-', 'fmul': '*', 'fdiv': '/'}
            if op in two and FP.fullmatch(o[0]):                                   # by a lane: fmul.s s0, s1, v2[1]
                v = VR.fullmatch(o[2])
                return fpw(o[0], f'{fpr(o[1])} {two[op]} s->v[{v[1]}].{f}[{v[2]}]')
            if op in two:
                return loop(f'{fl(1)} {two[op]} {fl(2)}', kk=f)
            if op in ('fmla', 'fmls'):
                return loop(f'__builtin_fma{z}({"-" if op == "fmls" else ""}{fl(1)}, {fl(2)}, d.{f}[k])', kk=f)
            if op in ('fneg', 'fabs', 'fsqrt', 'frintn', 'frintm', 'frintp', 'frintz'):
                g = {'fneg': '-', 'fabs': f'__builtin_fabs{z}', 'fsqrt': f'sqrt{z}', 'frintn': f'__builtin_roundeven{z}', 'frintm': f'floor{z}',
                     'frintp': f'ceil{z}', 'frintz': f'trunc{z}'}[op]
                return loop(f'{g}({fl(1)})', kk=f)
            if op in ('fmax', 'fmin'):
                return loop(f'nan_{op}({fl(1)}, {fl(2)})', kk=f)
            if op in ('fmaxv', 'fminv'):
                dk, dn = FP.fullmatch(o[0]).groups()
                return (f'{{ V t = {{0}}, a = {reg(o[1])[0]}; t.{f}[0] = a.{f}[0]; for (int k = 1; k < {n}; k++) '
                        f't.{f}[0] = nan_{op[:4]}(t.{f}[0], a.{f}[k]); s->v[{dn}] = t; }}')
            if m := re.fullmatch(r'fcm(eq|gt|ge|lt|le)', op):
                c = {'eq': '==', 'gt': '>', 'ge': '>=', 'lt': '<', 'le': '<='}[m[1]]
                return loop(f'{fl(1)} {c} {"0" if o[2][0] == "#" else fl(2)} ? ({U})-1 : 0')
            if op in ('scvtf', 'ucvtf'):
                by = f' / {float(1 << imm(o[2]))}{z}' if len(o) > 2 else ''
                return loop(f'({"float" if z else "double"})({op[0]}{w})a.{k}[k]{by}', kk=f)
            if op == 'fcvtzs' and len(o) == 2:
                return loop(f'({U})tos{w}((double){fl(1)})')
            if op == 'faddp' and len(o) == 3:
                return loop(f'k < {n // 2} ? a.{f}[2 * k] + a.{f}[2 * k + 1] : b.{f}[2 * (k - {n // 2})] + b.{f}[2 * (k - {n // 2}) + 1]', kk=f)
            if op == 'fcvtl' and arr == '2d':
                return loop('(double)a.f[k]', kk='g')
            if op == 'fcvtn' and arr == '2s':
                return loop('(float)a.g[k]', kk='f')
        raise Unknown(f'{op}.{arr}')

    def c(self):
        t = self.t
        targets, ind = set(), False
        for a, mn, ops in self.lines:
            if mn == 'br':
                ind = True
            for x in re.findall(r'(?<![#\w])0x([0-9a-f]+)', ops) if mn[0] in 'bct' else ():
                targets.add(int(x, 16))
        first = self.lines[0][0]
        labels = {a for a in targets if a in self.at}
        if ind:
            labels = set(self.at)
        out = [f'static void F_{first:x}(A64 *s) {{ enum {{ FN = {t.index[self.name]} }}; u64 jt; (void)jt;']
        block, pend, count = [], 0, 0

        def flush():
            nonlocal block, count
            if block:
                out.append(f'  cnt[FN].n += {count};')
                out.extend(block)
            block, count = [], 0
        for a, mn, ops in self.lines:
            if a in labels:
                flush()
                out.append(f'{self.label(a)}:;')
            try:
                line = self.one(a, mn, ops)
            except (Unknown, TypeError, KeyError, AttributeError, IndexError, ValueError) as e:
                t.unknown[mn] += 1
                line = f'a64_unknown(s, 0x{a:x}, "{mn} {ops}");'.replace('\t', ' ')
                if t.verbose:
                    print(f'{a:x} {mn} {ops}: {type(e).__name__} {e}')
            count += 1
            block.append('  ' + line)
            if mn in ('bl', 'ret', 'br', 'blr', 'cbz', 'cbnz', 'tbz', 'tbnz') or mn == 'b' or mn.startswith('b.'):
                flush()
        flush()
        if ind:
            out.append('  return; jump: switch (jt - BASE) {')
            out.extend(f'  case 0x{a:x}: goto {self.label(a)};' for a in sorted(self.at))
            out.append('  }')
        elif any('goto jump' in x for x in out):
            raise SystemExit('jump')
        out.append('  a64_brk(s); }')
        return '\n'.join(out)


HEAD = '''/* Written by a64_to_c.py. */
#include "a64.h"
#define BASE %#xull
#define N s->nf
#define Z s->zf
#define CF s->cf
#define VF s->vf
Count cnt[%d];
'''


class Lib:
    def __init__(self, path, base, verbose):
        self.path, self.base, self.verbose, self.unknown = path, base, verbose, Counter()
        run = lambda *a: subprocess.run([str(x) for x in a], capture_output=True, text=True, check=True).stdout
        self.stubs = {}
        for l in run(BIN / 'llvm-objdump.exe', '--macho', '--indirect-symbols', path).splitlines():
            if m := re.match(r'0x([0-9a-f]+)\s+\d+\s+(\S+)', l):
                self.stubs[int(m[1], 16)] = m[2]
        self.fns, cur = [], None
        for l in run(BIN / 'llvm-objdump.exe', '-d', '--no-show-raw-insn', '--section=__text', path).splitlines():
            if m := re.match(r'([0-9a-f]+) <(.*)>:', l):
                cur = (m[2], [])
                self.fns.append(cur)
            elif m := re.match(r'\s*([0-9a-f]+):\s+(\S+)\s*(.*)', l):
                cur[1].append((int(m[1], 16), m[2], re.sub(r'\s*;.*', '', m[3])))
        self.start = {l[0][0]: n for n, l in self.fns if l}
        self.index = {n: i for i, (n, _) in enumerate(self.fns)}
        self.syms = [l.split() for l in run(BIN / 'llvm-nm.exe', '--defined-only', path).splitlines() if len(l.split()) == 3]
        self.externs = set()

    def call(self, t):
        if t in self.start:
            return f'F_{t:x}(s);'
        n = self.stubs.get(t)
        if not n:
            raise Unknown(f'call {t:x}')
        self.externs.add(n)
        return f'x_{n.lstrip("_")}(s);'

    def segments(self):
        d = self.path.read_bytes()
        at, out = 32, []
        for _ in range(struct.unpack_from('<I', d, 16)[0]):
            cmd, size = struct.unpack_from('<II', d, at)
            if cmd == 0x19:
                name = d[at + 8:at + 24].rstrip(b'\0').decode()
                va, vs, fo, fs = struct.unpack_from('<QQQQ', d, at + 24)
                if name != '__LINKEDIT':
                    out.append((name, va, vs, fo, fs))
            at += size
        return out

    def write(self, out):
        body = [Fn(self, n, l).c() for n, l in self.fns if l]
        with open(out, 'w', newline='\n') as f:
            f.write(HEAD % (self.base, len(self.fns)))
            f.write('\n'.join(f'void x_{n.lstrip("_")}(A64 *s);' for n in sorted(self.externs)) + '\n')
            f.write('\n'.join(f'static void F_{a:x}(A64 *s);' for a in self.start) + '\n')
            f.write('\n'.join(body) + '\n')
            f.write('const A64Fn a64_fns[] = {\n' + '\n'.join(f'  {{ "{n}", 0x{l[0][0]:x}, F_{l[0][0]:x} }},' for n, l in self.fns if l) + '\n};\n')
            f.write('const unsigned a64_nfns = sizeof a64_fns / sizeof *a64_fns;\nconst u64 a64_base = BASE;\n')
            f.write('const A64Seg a64_segs[] = {\n' + '\n'.join(f'  {{ 0x{va:x}, 0x{vs:x}, 0x{fo:x}, 0x{fs:x} }},' for _, va, vs, fo, fs in self.segments()) + '\n  {0}\n};\n')
            img = next((int(a, 16) for a, _, n in self.syms if n == '_IMG'), 0)       # a test library has none
            f.write(f'const u64 a64_img = 0x{img:x};\n')
            f.write('const u64 a64_guard[] = { ' + ''.join(f'0x{a:x}, ' for a, n in self.stubs.items() if n == '___stack_chk_guard') + '0 };\n')
        print(f'{len(body)} functions, {sum(len(l) for _, l in self.fns)} instructions; not known: {dict(self.unknown) or "none"}')


def main():
    ap = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    ap.add_argument('lib', type=Path)
    ap.add_argument('out', type=Path)
    ap.add_argument('--base', type=lambda s: int(s, 0), default=0x6100000000)
    ap.add_argument('-v', action='store_true')
    a = ap.parse_args()
    Lib(a.lib, a.base, a.v).write(a.out)


if __name__ == '__main__':
    main()
