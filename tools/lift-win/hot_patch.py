#!/usr/bin/env python3
"""Cheaper forms for the hot units of a finished lift: fewer barriers around 128-bit accesses, jumps through one table,
and a queue whose waiting threads give their core away.

    python tools/lift-win/hot_patch.py <out folder> --units <folder> [--units <folder> ...] [--only tu_00213.c,...]
        [--skip vector,stack,jump,wait]
    python tools/lift-win/hot_patch.py --self-test

--units   folders of units, later ones stand in for earlier ones (as rebuild.py takes them). The input is what tighten.py,
          stream_patch.py and sound_patch.py wrote; the output is one more, last, layer for rebuild.py.

  vector  128-bit accesses of shared memory, in all functions. x86 keeps every load behind the loads before it and every
          store behind the stores before it, so each 128-bit load has a `dmb ishld` behind it and each store a `dmb ishst`
          in front. Here the accesses are plain and one barrier serves a whole run: `dmb ishld` in front of the first
          thing that must not overtake the run's loads (a whole-number load, a call, a return, a locked instruction, a
          helper with accesses of its own), `dmb ishst` in front of the first 128-bit store after such a store or call.
          What is given up: 128-bit accesses and float loads can pass EACH OTHER. They cannot pass a flag, a counter, a
          pointer or a lock: whole-number accesses keep their acquire and release forms and their place on both sides.
          The states are followed over every jump of the function (a may-analysis for the loads, a must-analysis for
          the stores), and a function starts and ends with nothing owed.
  stack   128-bit and float accesses at rsp: plain, owed nothing. A thread that hands its stack to another one does it by a
          whole-number store or a locked instruction, and learns of the answer by a whole-number load, and those keep
          their order against all accesses before them (release) and behind them (acquire).
  jump    `switch` over guest addresses with many cases, which clang can only make a tree of compares (nine levels for the
          487 cases of the script interpreter f_3de2550): the distance from the lowest case goes through a small table to a
          dense number, and the switch over that is one jump.
  wait    a compare-exchange loop that waits for one fixed value (f_2425d0: a producer waits until the producers before it
          have published) gives the core away after 64 tries (hp_wait). BAREMETAL_QUEUE_YIELD=0 gives the title's own loop.

A unit is written only if undoing the replacements gives the input back byte for byte.
"""
import argparse
import re
import sys
from collections import Counter
from multiprocessing import Pool
from pathlib import Path

RULES = ('vector', 'stack', 'jump', 'wait')
FUNC = re.compile(r'^(?:__attribute__\(\(noinline\)\) )?(?:static )?void (f\w*_[0-9a-f]+)\(Cpu \*c[^;\n]*\{', re.M)
SP = r'\(\(u8\*\)(?:r4\b|\(r4 \+|\(\(u8\*\)\(r4 \+)'
# The names of the accesses at rsp the lifter and tighten.py write, for 128 bits and for a float in a vector register.
STACK_LOAD = re.compile(r'\b(yt_ld128|ld128|t_ldx32|t_ldx64|ldx32|ldx64)(?=' + SP + ')')
STACK_STORE = re.compile(r'\b(yt_st128|st128)(?=' + SP + ')')
SHARED_LOAD = re.compile(r'\bsld128\(')
SHARED_STORE = re.compile(r'\bsst128\(')
# Whole-number loads of shared memory: nothing owed may be left when one runs. sldx32 and sldx64 are float loads.
INT_LOAD = re.compile(r'\b(?:s|a_)(?:ld(?:8|16|32|64)|ldx(?:8|16))\(')
# A store that a 128-bit store must stay behind: every store but those of 128 bits, of a vector register and of saved ones.
ANY_STORE = re.compile(r'\b(?:s|a_|t_)?st(?:8|16|32|64)\(')
FLOAT_STORE = re.compile(r'\b(?:s|a_|t_)?st(?:32|64)\([^;]*, x\d+\.[dqfg]\[\d\]\);')
# Calls, returns, locked instructions, block moves, helpers that touch memory, traps, and whatever else is not known.
HARD = re.compile(r'\bf\w*_[0-9a-f]+\(c|\brt_\w+\(|\breturn\b|__atomic|\b__asm|\bmemcpy\(|\bmemset\(|\bmemmove\(|\bfor \(|\bwhile \((?!0\))|'
                  r'RT_(?!KEPT|XHR|MARK)\w*|\bh_mask|\bs[bn]_\w+\(|\bSB_|\bSF_|\bSN_|\bsf_|\blongjmp|setjmp|\byield')
LABEL = re.compile(r'\b(L_[0-9a-f]+|JT|L\w+):;')
GOTO = re.compile(r'\bgoto (\w+);')
LABELS = re.compile(r'(?:\w+:;? ?)*')
ENDS = re.compile(r'(?:\w+:;? ?)*(?:goto \w+;$|(?!.*\bif \().*\breturn;$)')       # no way on to the next line
OWE = 'HP_LD(); '
PAY = ' HP_LD_();'
PUT = 'HP_ST(); '
HEAD = r'''/* hot_patch.py: forms of the hot units. HP_LD, HP_ST: the one barrier of a run of plain 128-bit accesses. */
#define HP_LD() RT_ORD_LD()
#define HP_LD_() RT_ORD_LD()
#define HP_ST() RT_ORD_ST()
RT_INL X128 hp_ld128(const u8 *p) { return k_ld128(p); }
RT_INL void hp_st128(u8 *p, X128 v) { p_st128(p, v); }
RT_INL X128 hp_yt_ld128(const u8 *p) { return k_ld128(p); }
RT_INL void hp_yt_st128(u8 *p, X128 v) { p_st128(p, v); }
RT_INL X128 hp_t_ldx32(const u8 *p) { return k_ldx32(p); }
RT_INL X128 hp_t_ldx64(const u8 *p) { return k_ldx64(p); }
RT_INL X128 hp_ldx32(const u8 *p) { return k_ldx32(p); }
RT_INL X128 hp_ldx64(const u8 *p) { return k_ldx64(p); }
RT_INL X128 hp_sld128(const u8 *p) { return k_ld128(p); }
RT_INL void hp_sst128(u8 *p, X128 v) { p_st128(p, v); }
'''
WAIT = r'''extern char *getenv(const char *);
extern int sched_yield(void);
/* One more try of a loop that waits for another thread's store: 64 quick ones, then the core goes to who is ready. Not a
 * sleep: the threads publish in order, and with sleeps each waits for the one before it to wake (check/queue_check.py). */
static __attribute__((noinline)) void hp_wait(u32 n) {
  static int on = -1;
  int k = __atomic_load_n(&on, __ATOMIC_RELAXED);
  if (k < 0) { const char *s = getenv("BAREMETAL_QUEUE_YIELD"); k = !(s && s[0] == '0' && !s[1]); __atomic_store_n(&on, k, __ATOMIC_RELAXED); }
  if (k && n >= 64) { sched_yield(); return; }
#if defined(__aarch64__)
  __asm__ volatile("yield");
#endif
}
'''


def lead(line, what):
    """`what` in front of a line's first statement: behind its labels, or a jump to them would pass it by."""
    m = LABELS.match(line)
    return line[:m.end()] + what + line[m.end():]


def follow(lines):
    """For each line: is a 128-bit load owed a barrier when it starts, and does the last `dmb ishst` still serve?

    Where ways meet of which only some owe, those from above that do pay before they get there (pay_before: in front of the
    jump, pay_after: behind the line above): a loop of whole-number loads behind one vector load pays once, not once a round.
    A way back up does not: a loop of vector loads pays behind the loop. That is about cost only; what must hold is that
    nothing passes a load that is owed a barrier, whichever way the function goes."""
    n = len(lines)
    at = {m[1]: i for i, l in enumerate(lines) for m in LABEL.finditer(l)}
    into = [[] for _ in range(n)]
    kinds, falls = [], []
    for i, l in enumerate(lines):
        for m in GOTO.finditer(l):
            if m[1] not in at:
                return None
            into[at[m[1]]].append(i)
        kinds.append((bool(HARD.search(l)), bool(SHARED_LOAD.search(l)), bool(INT_LOAD.search(l)), bool(SHARED_STORE.search(l)),
                      bool(ANY_STORE.search(FLOAT_STORE.sub('', l)))))
        falls.append(not ENDS.match(l))
    pay_before, pay_after = set(), set()
    while True:
        owed, served = [False] * n, [True] * n          # at the start of a line; grow from the hopeful start to a fixpoint
        jump_o, fall_o, out_s = [False] * n, [False] * n, [True] * n
        again = True
        while again:
            again = False
            for i, (hard, vload, iload, vstore, store) in enumerate(kinds):
                above = i > 0 and falls[i - 1]
                o = any(jump_o[j] for j in into[i]) or (above and fall_o[i - 1])
                s = i > 0 and (not above or out_s[i - 1]) and all(out_s[j] for j in into[i])
                owed[i], served[i] = o, s
                left = False if hard else vload or (o and not iload and i not in pay_before)
                new = left, left and i not in pay_after, False if hard else vstore or (s and not store)
                if new != (jump_o[i], fall_o[i], out_s[i]):
                    jump_o[i], fall_o[i], out_s[i] = new
                    again = True
        before = len(pay_before) + len(pay_after)
        for i in range(n):
            ways = [(j, jump_o[j]) for j in into[i]]
            above = i > 0 and falls[i - 1]
            if len({w for _, w in ways} | ({fall_o[i - 1]} if above else set())) < 2:
                continue
            pay_before |= {j for j, w in ways if w and j < i and not kinds[j][1]}
            if above and fall_o[i - 1]:
                pay_after.add(i - 1)
        if len(pay_before) + len(pay_after) == before:
            return kinds, owed, served, pay_before, pay_after


def vectors(body, n):
    if 'sld128(' not in body and 'sst128(' not in body:
        return body
    lines = body.split('\n')
    f = follow(lines)
    if f is None:
        n['vector: function left alone, a jump out of it'] += 1
        return body
    kinds, owed, served, pay_before, pay_after = f
    for i, (hard, vload, iload, vstore, store) in enumerate(kinds):
        if hard and (vload or vstore):
            # The line has a helper with accesses of its own: leave its forms and pay what is owed.
            n['vector: access left as it was'] += 1
            vload = vstore = False
        l = lines[i]
        if vload:
            l, k = SHARED_LOAD.subn('hp_sld128(', l)
            n['vector: loads'] += k
        if vstore:
            l, k = SHARED_STORE.subn('hp_sst128(', l)
            n['vector: stores'] += k
            if not served[i]:
                l = lead(l, PUT)
                n['vector: barriers for stores'] += 1
        if owed[i] and (hard or iload or i in pay_before):
            l = lead(l, OWE)
            n['vector: barriers for loads'] += 1
        if i in pay_after and not hard and (kinds[i][1] or (owed[i] and not iload and i not in pay_before)):
            l += PAY
            n['vector: barriers for loads'] += 1
        lines[i] = l
    return '\n'.join(lines)


def stack(body, n):
    body, a = STACK_LOAD.subn(r'hp_\1', body)
    body, b = STACK_STORE.subn(r'hp_\1', body)
    n['stack: loads'] += a
    n['stack: stores'] += b
    return body


SWITCH = re.compile(r'switch \((\w+ - \(u64\)IMG \+ IMAGE_BASE)\) \{ ((?:case 0x[0-9a-f]+ull: goto L_[0-9a-f]+; )+)default: ')
CASE = re.compile(r'case (0x[0-9a-f]+)ull: goto (L_[0-9a-f]+);')
JUMP = re.compile(r'static const u(?:8|16) (hp_t\w+)\[\d+\] = \{ [^}]*\}; u64 hp_o\w* = \((\w+ - \(u64\)IMG \+ IMAGE_BASE)\) - (0x[0-9a-f]+)ull; '
                  r'switch \(hp_o\w* < \d+ull \? \1\[hp_o\w*\] : 0\) \{ ((?:case \d+: goto L_[0-9a-f]+; )+)default: ')
LEAST = 16               # below that the tree of compares is as short as a table and a jump


def jumps(body, n):
    made = 0

    def one(m):
        nonlocal made
        cases = [(int(a, 16), l) for a, l in CASE.findall(m[2])]
        va = [a for a, _ in cases]
        lo, span = min(va), max(va) - min(va) + 1
        if len(cases) < LEAST or span > 1 << 16 or va != sorted(set(va)) or any(l != f'L_{a:x}' for a, l in cases):
            return m[0]
        n['jump: switches'] += 1
        n['jump: cases'] += len(cases)
        t = ', '.join(f'[{a - lo}] = {k + 1}' for k, a in enumerate(va))
        o = f'hp_o_{made}' if made else 'hp_o'                      # a function may have several
        name = f'hp_t{lo:x}' + (f'_{made}' if made else '')
        made += 1
        kind = 'u8' if len(cases) < 256 else 'u16'
        return (f'static const {kind} {name}[{span}] = {{ {t} }}; u64 {o} = ({m[1]}) - {lo:#x}ull; '
                f'switch ({o} < {span}ull ? {name}[{o}] : 0) {{ ' + ''.join(f'case {k + 1}: goto {l}; ' for k, (_, l) in enumerate(cases)) + 'default: ')
    return SWITCH.sub(one, body)


# label; the fixed value into rax; the compare-exchange; back to the label
LOOP = re.compile(r'^(L_[0-9a-f]+):;\n(r0 = \(u32\)\(\(u64\)\(u32\)r\d+\);\n\{ u(?:16|32) \*p = [^\n]*__atomic_compare_exchange_n[^\n]*\n)'
                  r'if \(!fl_zf\(&F\)\) goto \1;$', re.M)


def waits(body, n):
    def one(m):
        n['wait: loops'] += 1
        return f'{m[1]}:;\n{m[2]}if (!fl_zf(&F)) {{ hp_wait(hp_n++); goto {m[1]}; }}'
    new = LOOP.sub(one, body)
    return new if new == body else 'u32 hp_n = 0;' + new


def undo(s):
    s = s.replace(OWE, '').replace(PUT, '').replace(PAY, '')
    s = re.sub(r'\bhp_((?:yt_|t_|s)?(?:ld|st|ldx)(?:32|64|128))\(', r'\1(', s)
    s = re.sub(r'\bif \(!fl_zf\(&F\)\) \{ hp_wait\(hp_n\+\+\); goto (L_[0-9a-f]+); \}', r'if (!fl_zf(&F)) goto \1;', s)
    s = s.replace('u32 hp_n = 0;', '')

    def back(m):
        labels = re.findall(r'goto (L_[0-9a-f]+);', m[4])
        return f'switch ({m[2]}) {{ ' + ''.join(f'case 0x{l[2:]}ull: goto {l}; ' for l in labels) + 'default: '
    return JUMP.sub(back, s)


def unit(text, rules, n):
    ms = list(FUNC.finditer(text))
    out = [text[:ms[0].start()] if ms else text]
    for i, m in enumerate(ms):
        end = ms[i + 1].start() if i + 1 < len(ms) else len(text)
        head, body = text[m.start():m.end()], text[m.end():end]
        if 'vector' in rules:
            body = vectors(body, n)
        if 'stack' in rules:
            body = stack(body, n)
        if 'jump' in rules:
            body = jumps(body, n)
        if 'wait' in rules:
            body = waits(body, n)
        out.append(head + body)
    new = ''.join(out)
    if undo(new) != text:
        a, b = undo(new), text
        k = next((i for i in range(min(len(a), len(b))) if a[i] != b[i]), min(len(a), len(b)))
        raise SystemExit(f'undoing the replacements does not give the input back: {a[k - 80:k + 80]!r} for {b[k - 80:k + 80]!r}')
    if new == text:
        return None
    inc = '#include "rt.h"\n'
    if text.count(inc) != 1:
        raise SystemExit('no #include "rt.h"')
    return new.replace(inc, inc + HEAD + (WAIT if 'hp_wait(' in new else ''))


def work(job):
    src, dst, rules = job
    n = Counter()
    with open(src, encoding='latin1', newline='') as f:
        text = f.read()
    try:
        new = unit(text, rules, n)
    except SystemExit as e:
        raise SystemExit(f'{src}: {e}')
    if new is not None:
        with open(dst, 'w', encoding='latin1', newline='') as f:
            f.write(new)
    return src.name, n, new is not None


def walks(programs=4000, each=12):
    """Random functions, walked at random: no whole-number load, call, locked instruction or return with a plain 128-bit load
    behind it that has no barrier since, and no plain 128-bit store without one since the last other store or call."""
    import random
    rnd, bad, more = random.Random(5), 0, 0
    at = '(u8*)(r8 + (u64)(s64)0ll)'
    line = {'vl': f'x1 = sld128({at}); xh1 = xz();', 'vs': f'sst128({at}, x1);', 'il': f'r1 = sld64({at});', 'is': f'sst64({at}, r1);',
            'fl': f'x2 = sldx32({at}); xh2 = xz();', 'fs': f'sst32({at}, x1.d[0]);', 'op': 'r1 = r2;', 'call': 'f_20(c); RELOAD_CALL();',
            'lock': '{ u32 old = __atomic_fetch_add(p, 1, __ATOMIC_SEQ_CST); }', 'both': f'sst128({at}, h_vaddps(x1, sld128({at})));',
            'ret': 'do { c->r[0]=r0; } while (0); return;'}
    for _ in range(programs):
        n = rnd.randrange(3, 14)
        kind = [rnd.choice(('vl', 'vl', 'vs', 'vs', 'il', 'is', 'fl', 'fs', 'op', 'call', 'lock', 'both', 'ret')) for _ in range(n)] + ['ret']
        jump = {i: rnd.randrange(n) for i in range(n) if rnd.random() < 0.3}
        own = [rnd.random() < 0.5 for _ in kind]                                 # the label on the operation's line, or above it
        text = '\n'.join(('' if own[i] else f'L_{i:x}:;') + (f'if (fl_zf(&F)) goto L_{jump[i]:x};' if i in jump and not own[i] else '') + '\n'
                         + (f'L_{i:x}:; ' if own[i] else '') + line[k] for i, k in enumerate(kind))
        jump = {i: j for i, j in jump.items() if not own[i]}
        out = vectors(text, Counter()).split('\n')
        for _ in range(each):
            i, owed, served, paid, loads, loops, came, jumped = 0, False, False, 0, 0, 0, -1, False
            for _ in range(60):
                k, above, l = kind[i], out[2 * i], out[2 * i + 1]
                if own[i] and jumped:
                    above = ''                                                 # the label is below that line
                jumped = False
                loops += any(i <= j for j in jump if jump[j] == i) and came < i
                came = i
                if own[i] and l.startswith((OWE, PUT)):
                    bad += 1                                                   # in front of the label
                paid += (OWE in above) + (OWE in l)
                owed = owed and OWE not in above
                if i in jump and rnd.random() < 0.5:
                    paid -= OWE in l
                    i, jumped = jump[i], True
                    continue
                paid += (PAY in above) + (PAY in l)
                owed = owed and PAY not in above
                loads += k in ('vl', 'both')
                if OWE in l:
                    owed = False
                if PUT in l:
                    served = True
                if (k in ('il', 'call', 'lock', 'ret') and owed) or (k in ('vs', 'both') and not served) or 'sld128' in l.replace('hp_sld128', ''):
                    bad += 1
                    break
                owed = (k in ('vl', 'both') or (owed and k not in ('call', 'lock'))) and PAY not in l
                served = served and k not in ('is', 'call', 'lock')
                if k == 'ret':
                    break
                i += 1
            more += paid > loads + loops
    return bad, more


def self_test():
    bad, more = walks()
    if bad:
        print(f'{bad} random walks without a barrier they need')
    if more > 100:                                                              # of 48,000; a matter of cost, not of order
        bad += 1
        print(f'{more} random walks with more barriers than 128-bit loads and loops entered')
    ret = 'r4 += 8; do { c->r[0]=r0; } while (0); return;'

    def at(k, b='r8'):
        return f'(u8*)({b} + (u64)(s64){k}ll)'

    def case(what, lines, want, rules=('vector',)):
        nonlocal bad
        head = '#include "rt.h"\n__attribute__((noinline)) void f_10(Cpu *c) { FUNC_PROLOGUE();\n'
        got = unit(head + '\n'.join(lines) + '\n}\n', rules, Counter())
        got = lines if got is None else got.split('FUNC_PROLOGUE();\n')[1].split('\n')[:-2]
        if got != want:
            bad += 1
            print(what, *('  got  ' + g for g in got), *('  want ' + w for w in want), sep='\n')
    ld, st = f'x1 = sld128({at(0)}); xh1 = xz();', f'sst128({at(0)}, x1);'
    pl, ps = ld.replace('sld', 'hp_sld'), st.replace('sst', 'hp_sst')
    i32, f32 = f'r1 = (u32)((u64)sld32({at(4)}));', f'x2 = sldx32({at(4)}); xh2 = xz();'
    s32, sf = f'sst32({at(4)}, (u64)(u32)r1);', f'sst32({at(4)}, x1.d[0]);'
    call = '{ r4 -= 8; p_st64((u8*)r4, (u64)H(0x140001234ull)); do { c->r[1]=r1; } while (0); f_20(c); RELOAD_CALL(); }'
    lock = '{ u32 *p = (u32*)(H(0x140001230ull)); u32 old = __atomic_fetch_add(p, 1, __ATOMIC_SEQ_CST); }'
    ro = 'x3 = k_ld128(H(0x140002000ull)); xh3 = xz();'
    case('a run of loads, paid at the return', [ld, f32, ro, ld, ret], [pl, f32, ro, pl, OWE + ret])
    case('a flag read behind vector data', [ld, ld, i32, i32, ret], [pl, pl, OWE + i32, i32, ret])
    case('a flag read before vector data', [i32, ld, ret], [i32, pl, OWE + ret])
    case('a call and a locked instruction', [ld, call, ld, lock, ret], [pl, OWE + call, pl, OWE + lock, ret])
    case('a run of stores', [st, sf, st, s32, st, st, ret], [PUT + ps, sf, ps, s32, PUT + ps, ps, ret])
    case('stores around a call', [st, call, st, ret], [PUT + ps, call, PUT + ps, ret])
    jz, lab = 'if (fl_zf(&F)) goto L_1400010aa;', 'L_1400010aa:;'
    case('one way owes', [jz, ld, lab, i32, ret], [jz, pl + PAY, lab, i32, ret])
    case('one way has no barrier', [st, jz, s32, lab, st, ret], [PUT + ps, jz, s32, lab, PUT + ps, ret])
    case('a loop', [lab, i32, ld, jz, ret], [lab, OWE + i32, pl, jz, OWE + ret])
    case('a loop of flags behind vector data', [ld, lab, i32, jz, ret], [pl + PAY, lab, i32, jz, ret])
    case('a label on the line', [ld, 'JT:; ' + call, ret], [pl, 'JT:; ' + OWE + call, ret])
    case('a loop of loads', [lab, ld, jz, ret], [lab, pl, jz, OWE + ret])
    case('a loop of stores', [st, lab, st, jz, ret], [PUT + ps, lab, ps, jz, ret])
    case('a helper with accesses of its own', [f'h_maskst_d({at(0)}, x1, sld128({at(0)}));', ret], [f'h_maskst_d({at(0)}, x1, sld128({at(0)}));', ret])
    s = [f'x1 = ld128({at(16, "r4")}); xh1 = xz();', f'st128({at(16, "r4")}, x1);', f'r1 = t_ld64({at(16, "r4")});', f't_st32({at(16, "r4")}, r1);',
         f'x1 = t_ldx32({at(16, "r4")}); xh1 = xz();', f'yt_st128((u8*)({at(784, "r4")}) + 16, xh1);', 'x1 = ld128((u8*)(r4 + r1*8 + (u64)(s64)4ll)); xh1 = xz();']
    case('the stack', s, [s[0].replace('ld128', 'hp_ld128'), s[1].replace('st128', 'hp_st128'), s[2], s[3], s[4].replace('t_ldx32', 'hp_t_ldx32'),
                          s[5].replace('yt_st128', 'hp_yt_st128'), s[6].replace('ld128', 'hp_ld128')], ('stack',))
    loop = [lab, 'r0 = (u32)((u64)(u32)r7);', '{ u16 *p = (u16*)(1); int ok = __atomic_compare_exchange_n(p, 1); }', 'if (!fl_zf(&F)) goto L_1400010aa;']
    case('a wait', loop, loop[:3] + ['if (!fl_zf(&F)) { hp_wait(hp_n++); goto L_1400010aa; }'], ('wait',))
    va = [0x140001000 + k * k * 3 for k in range(17)]
    sw = 'JT:; switch (jt - (u64)IMG + IMAGE_BASE) { ' + ''.join(f'case {a:#x}ull: goto L_{a:x}; ' for a in va) + 'default: { return; } }'
    n = Counter()
    new = jumps(sw, n)
    if undo(new) != sw or n['jump: cases'] != 17 or '[768] = 17' not in new or 'case 17: goto L_140001300;' not in new:
        bad += 1
        print('jump', new)
    two = jumps(sw + sw, Counter())
    if undo(two) != sw + sw or 'u64 hp_o_1 = ' not in two or 'hp_t140001000_1[hp_o_1]' not in two:
        bad += 1
        print('two jumps', two)
    print('self-test:', 'ok' if not bad else f'{bad} failures')
    return bad


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument('out', nargs='?', type=Path)
    ap.add_argument('--units', action='append', type=Path, default=[])
    ap.add_argument('--only', default='')
    ap.add_argument('--skip', default='')
    ap.add_argument('--jobs', type=int, default=3)
    ap.add_argument('--self-test', action='store_true')
    a = ap.parse_args()
    if a.self_test:
        sys.exit(1 if self_test() else 0)
    if not a.out or not a.units:
        ap.error('an output folder and at least one --units')
    rules = tuple(r for r in RULES if r not in a.skip.split(','))
    src = {}
    for d in a.units:
        src.update({p.name: p for p in d.glob('tu_*.c')})
    want = [x for x in a.only.split(',') if x] or sorted(src)
    if set(want) - set(src):
        ap.error(f'not there: {set(want) - set(src)}')
    a.out.mkdir(parents=True, exist_ok=True)
    if any(a.out.glob('tu_*.c')):
        ap.error(f'{a.out} already holds units')
    total, wrote = Counter(), 0
    with Pool(a.jobs) as pool:
        for _, n, new in pool.imap_unordered(work, [(src[u], a.out / u, rules) for u in want]):
            total += n
            wrote += new
    print(f'{wrote} of {len(want)} units written, rules: {", ".join(rules)}')
    for k, v in sorted(total.items()):
        print(f'{v:10} {k}')


if __name__ == '__main__':
    main()
