"""Reads the raw recordings of trace.py (its records keep the core number, which the device library drops). Needs numpy.

    python trace_read.py <recording>/samples.kdbuf      what is in it: events by kind and by core
    python trace_read.py --power <recording>            the phone's own power limit for the chip, and what it drew
"""
import json, struct, sys
from pathlib import Path
import numpy as np
ROW = np.dtype([('t', '<u8'), ('a', '<u8'), ('b', '<u8'), ('c', '<u8'), ('d', '<u8'), ('tid', '<u8'), ('dbg', '<u4'), ('cpu', '<u4'), ('u', '<u8')])
V2 = b'\x00\x02\xaa\x55'


def chunks(path):
    data = memoryview(Path(path).read_bytes()); at = 0
    while at + 4 <= len(data):
        n = int.from_bytes(data[at:at + 4], 'little'); at += 4
        yield data[at:at + n]; at += n


def rows(path):
    """All records of a trace in time order, as one array."""
    parts = []; first = True
    for c in chunks(path):
        start = 0
        if first and bytes(c[:4]) == V2:   # the header holds the thread map; the stackshots name threads better
            n = struct.unpack_from('<I', c, 4)[0]
            start = 4 + 4 + 8 + 4 + 4 + 8 + 0x100 + 32 * n; start += -start % 0x1000
        first = False
        parts.append(np.frombuffer(c[start:start + (len(c) - start) // 64 * 64], ROW))
    r = np.concatenate(parts) if parts else np.empty(0, ROW)
    return r[np.argsort(r['t'], kind='stable')]


def pick(r, *codes):
    """The records whose event is one of `codes` (start/end bits ignored)."""
    return r[np.isin(r['dbg'] & 0xfffffffc, np.array(codes, dtype=np.uint32))]


def samples(r):
    """[time, core, tid, pid, kernel frames, user frames], frames innermost first.
    One tick logs the kernel side at once (0xd) and the thread's own stack when it returns to its code (0x9), so
    several ticks spent in one system call share the stack that follows them. The last user word is the link register."""
    out = []; open_ = {}; wait = {}
    p = r[(r['dbg'] >> 24) == 0x25]
    for t, a, b, c, d, tid, dbg, cpu in zip(*(p[n].tolist() for n in ('t', 'a', 'b', 'c', 'd', 'tid', 'dbg', 'cpu'))):
        e = dbg & 0xfffffffc
        if e == 0x25000000:
            if dbg & 3 == 1: open_[cpu] = [t, a, None, None, 0, 0, [], []]
            elif dbg & 3 == 2:
                g = open_.pop(cpu, None)
                if not g or g[2] is None: continue
                if g[1] & 4:
                    s = [g[0], cpu, g[2], g[3], g[6][:g[4]], []]; out.append(s); wait.setdefault(g[2], []).append(s)
                elif g[1] & 8:
                    u = [x for x in g[7][:g[5]][:-1] if x]
                    for s in wait.pop(g[2], ()): s[5] = u
            continue
        g = open_.get(cpu)
        if g is None: continue
        if e == 0x25010004: g[2], g[3] = b, a
        elif e == 0x25020014: g[4] = b
        elif e == 0x25020018: g[5] = b
        elif e == 0x2502000c: g[6] += (a, b, c, d)
        elif e == 0x25020010: g[7] += (a, b, c, d)
    return out


def tick_of(path):
    m = json.loads(Path(path).with_suffix('.json').read_text()); return m['numer'] / m['denom'] / 1e9


def chip_power(path):
    """The performance controller's own numbers in watts: the chip's limit and use, and the processor cores' part."""
    r = rows(path); watt = lambda v: float(np.mean(np.frombuffer(np.asarray(v, dtype=np.uint64).astype(np.uint32).tobytes(), dtype=np.float32)))
    limit, use = pick(r, 0x32850040), pick(r, 0x32850048)
    if not len(limit) or not len(use): return None
    return {'limit': watt(limit['a']), 'used': watt(use['a']), 'cores': watt(use['b'])}


def show(path):
    codes = path.parent / 'codes.json'; codes = {int(k, 16): v for k, v in json.loads(codes.read_text()).items()} if codes.exists() else {}
    r = rows(path); e, n = np.unique(r['dbg'] & 0xfffffffc, return_counts=True); ev = dict(zip(e.tolist(), n.tolist()))
    print('gaps the phone reported', ev.get(0x7020008, 0))
    print('records', len(r), 'span %.3f s' % (float(r['t'][-1] - r['t'][0]) * tick_of(path)), 'by core', dict(zip(*[x.tolist() for x in np.unique(r['cpu'], return_counts=True)])))
    for k, v in sorted(ev.items(), key=lambda x: -x[1])[:45]: print('  %8d  %#x %s' % (v, k, codes.get(k)))


if __name__ == '__main__':
    if len(sys.argv) == 3 and sys.argv[1] == '--power':
        for f in sorted(Path(sys.argv[2]).glob('*.kdbuf')):
            if p := chip_power(f): print(f'{f.name:<16} chip limit {p["limit"]:5.2f} W, used {p["used"]:5.2f} W, of it the cores {p["cores"]:5.2f} W')
    elif len(sys.argv) == 2: show(Path(sys.argv[1]))
    else: sys.exit(__doc__)
