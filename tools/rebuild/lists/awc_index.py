"""Index every AWC in an archive: one JSON line per file with its archive offset, size, kind and per-category
byte/second totals (category = kind/codec/rate/channels).  Runs at below-normal priority.
usage: python -I awc_index.py ARCHIVE OUT.jsonl"""
import collections, ctypes, json, os, struct, sys
sys.path[:0] = [os.path.dirname(os.path.abspath(__file__)), os.path.join(os.path.dirname(os.path.abspath(__file__)), '..', 'stage1')]
from awc_carve import awc_size
from awc_format import Awc, T_DATA, CODEC_NAMES


def below_normal():
    if os.name == 'nt':
        ctypes.windll.kernel32.SetPriorityClass(ctypes.windll.kernel32.GetCurrentProcess(), 0x4000)


def categories(a):
    cats = collections.defaultdict(lambda: [0, 0.0, 0])
    if a.is_music:
        bc, bsize, sh = a.music_header()
        data = a.find(0, T_DATA).size
        tot_ch = sum(max(1, s['channels']) for s in sh) or 1
        for s in sh:
            ch = max(1, s['channels'])
            key = f"music/{CODEC_NAMES.get(s['codec'], hex(s['codec']))}/{s['rate']}/{ch}ch"
            secs = s['samples'] / ch / max(1, s['rate'])
            c = cats[key]; c[0] += data * ch / tot_ch; c[1] += secs; c[2] += 1
    else:
        for si in range(a.entries):
            h = a.sfx_header(si)
            d = a.find(si, T_DATA)
            if h is None or d is None:
                continue
            key = f"sfx/{CODEC_NAMES.get(h['codec'], hex(h['codec']))}/{h['rate']}/{h['channels']}ch"
            c = cats[key]; c[0] += d.size; c[1] += h['samples'] / max(1, h['rate']); c[2] += 1
    return {k: [int(v[0]), round(v[1], 3), v[2]] for k, v in cats.items()}


def main():
    below_normal()
    path, outp = sys.argv[1], sys.argv[2]
    size = os.path.getsize(path)
    W = 256 << 20
    n = 0
    with open(path, 'rb') as f, open(outp, 'w') as out:
        pos = 0
        while pos < size:
            f.seek(pos)
            d = f.read(W + (96 << 20))
            i = d.find(b'ADAT')
            nxt = pos + W
            while 0 <= i < W:
                try:
                    sz = awc_size(d, i)
                except struct.error:
                    sz = None
                if not sz or i + sz > len(d):
                    i = d.find(b'ADAT', i + 4)
                    continue
                rec = dict(off=pos + i, size=sz)
                try:
                    a = Awc(d[i:i + sz])
                    rec.update(flags=a.flags, entries=a.entries, music=a.is_music, cats=categories(a))
                except Exception as e:  # keep going, note it
                    rec['error'] = repr(e)
                out.write(json.dumps(rec) + '\n')
                n += 1
                nxt = max(nxt, pos + i + sz)
                i = d.find(b'ADAT', i + sz)
            pos = max(pos + W, nxt)
            print(f'  {min(pos, size) / size:.0%} scanned, {n} AWC', file=sys.stderr, flush=True)
    print(n, 'AWC indexed')


if __name__ == '__main__':
    main()
