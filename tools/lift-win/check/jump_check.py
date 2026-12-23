"""Do the tables hot_patch.py makes of sparse switches jump where the switches did?

usage: python jump_check.py <patched units> <layer> [<layer> ...]      the later layer wins, as in rebuild.py
       python jump_check.py --self-test

Reads both texts by itself (nothing of hot_patch.py is used) and evaluates them: every value from 64 below the lowest
case to 64 above the highest, and some far ones, must reach the same label, or the default, in both."""
import re
import sys
from pathlib import Path

OLD = re.compile(r'switch \((\w+ - \(u64\)IMG \+ IMAGE_BASE)\) \{ ((?:case 0x[0-9a-f]+ull: goto L_[0-9a-f]+; ){16,})default: ')
NEW = re.compile(r'static const (u8|u16) (\w+)\[(\d+)\] = \{ ([^}]*) \}; u64 (\w+) = \((\w+ - \(u64\)IMG \+ IMAGE_BASE)\) - (0x[0-9a-f]+)ull; '
                 r'switch \((\w+) < (\d+)ull \? (\w+)\[(\w+)\] : 0\) \{ ((?:case \d+: goto L_[0-9a-f]+; )+)default: ')
M64 = (1 << 64) - 1


def old_map(m):
    return m[1], {int(a, 16): l for a, l in re.findall(r'case (0x[0-9a-f]+)ull: goto (L_[0-9a-f]+);', m[2])}


def new_fn(m):
    size, items = int(m[3]), re.findall(r'\[(\d+)\] = (\d+)', m[4])
    if not (m[2] == m[10] and m[5] == m[8] == m[11]):
        return m[6], None
    t = [0] * size
    for i, v in items:
        if t[int(i)] or int(v) >= 1 << (8 if m[1] == 'u8' else 16):
            return m[6], None
        t[int(i)] = int(v)
    arms = {int(a): l for a, l in re.findall(r'case (\d+): goto (L_[0-9a-f]+);', m[12])}
    lo, limit = int(m[7], 16), int(m[9])
    if limit > size or len(arms) != m[12].count('case '):
        return m[6], None
    return m[6], lambda v: arms.get(t[(v - lo) & M64] if (v - lo) & M64 < limit else 0)


def compare(old, new):
    """(switches made tables, values tried, faults)"""
    fresh = [new_fn(m) for m in NEW.finditer(new)]
    # the switches left as they were come out of both sides
    kept = {m[0] for m in OLD.finditer(new)}
    was = [old_map(m) for m in OLD.finditer(old) if m[0] not in kept]
    bad, tried = int(len(was) != len(fresh)), 0
    for (x, a), (y, f) in zip(was, fresh):
        if x != y or f is None:
            bad += 1
            continue
        lo, hi = min(a), max(a)
        for v in [*range(max(0, lo - 64), hi + 65), 0, 1, M64, lo + (1 << 32), lo + (1 << 16), lo + (1 << 8), hi + (1 << 32)]:
            tried += 1
            bad += a.get(v) != f(v)
    return len(fresh), tried, bad


def self_test():
    at = [0x140001000 + 7 * i * i for i in range(20)]
    old = 'switch (jt - (u64)IMG + IMAGE_BASE) { ' + ''.join(f'case {a:#x}ull: goto L_{a:x}; ' for a in at) + 'default: x'
    def made(lo=at[0], shift=0, limit=at[-1] - at[0] + 1, swap=False):
        t = ', '.join(f'[{a - at[0] + shift * (k == 9)}] = {k + 1}' for k, a in enumerate(at))
        l = at[:3] + [at[4], at[3]] + at[5:] if swap else at
        n = at[-1] - at[0] + 1
        return (f'static const u8 hp_t1[{n}] = {{ {t} }}; u64 hp_o = (jt - (u64)IMG + IMAGE_BASE) - {lo:#x}ull; switch (hp_o < {limit}ull ? hp_t1[hp_o] : 0) {{ '
                + ''.join(f'case {k + 1}: goto L_{a:x}; ' for k, a in enumerate(l)) + 'default: x')
    ok = compare(old, made())[2] == 0
    for what, f in (('offset', made(lo=at[0] + 1)), ('entry', made(shift=1)), ('limit', made(limit=at[-1] - at[0])), ('labels', made(swap=True)),
                    ('left out', 'x')):
        if not compare(old, f)[2]:
            ok = False
            print('not found:', what)
    print('self-test:', 'ok' if ok else 'FAILED')
    return not ok


if __name__ == '__main__':
    if sys.argv[1:] == ['--self-test']:
        sys.exit(self_test())
    units, layers = Path(sys.argv[1]), [Path(p) for p in sys.argv[2:]]
    total = [0, 0, 0]
    for p in sorted(units.glob('tu_*.c')):
        old = next(l / p.name for l in reversed(layers) if (l / p.name).exists())
        r = compare(old.read_text('latin1'), p.read_text('latin1'))
        total = [a + b for a, b in zip(total, r)]
        if r[2]:
            print(p.name, 'faults', r[2])
    print(f'tables {total[0]}, values tried {total[1]}, faults {total[2]}')
    sys.exit(total[2] > 0 or not total[0])
