"""The title's texture classes (dumped by tools/classdump: u32 index, 56-byte class, 56-byte D3D12
resource description per class) and their link to the .ttpf records.
usage: python -I classes.py CLASSES.BIN [GAME_DIR]   (with GAME_DIR: test record bits 52-63 = class)"""
import collections, glob, os, struct, sys, zlib

FMT = {71: 'BC1', 72: 'BC1s', 74: 'BC2', 77: 'BC3', 78: 'BC3s', 80: 'BC4', 81: 'BC4s', 83: 'BC5', 84: 'BC5s',
       95: 'BC6Hu', 96: 'BC6Hs', 98: 'BC7', 99: 'BC7s', 28: 'RGBA8', 29: 'RGBA8s', 87: 'BGRA8', 10: 'RGBA16F',
       24: 'RGB10A2', 61: 'R8', 49: 'RG8', 54: 'R16F', 41: 'R32F', 2: 'RGBA32F', 26: 'R11G11B10F', 65: 'A8'}


def load(path):
    d = open(path, 'rb').read()
    out = {}
    for k in range(0, len(d), 116):
        i = struct.unpack_from('<I', d, k)[0]
        cls, desc = d[k + 4:k + 60], d[k + 60:k + 116]
        key, d1 = struct.unpack_from('<II', cls, 0)
        entries = (d1 & 7) + (1 if key >= 0x10000000 else 0)
        offs = struct.unpack_from('<4H', cls, 24)
        pages = struct.unpack_from('<4H', cls, 32)
        slices, stride = struct.unpack_from('<HH', cls, 40)
        size = struct.unpack_from('<I', cls, 44)[0]
        dim, _, align, w, h, depth, mips, fmt = struct.unpack_from('<IIQQIHHI', desc, 0)
        out[i] = dict(key=key, d1=d1, entries=entries, offs=offs, pages=pages, slices=slices, stride=stride, size=size,
                      dim=dim, w=w, h=h, depth=depth, mips=mips, fmt=fmt, fname=FMT.get(fmt, str(fmt)), layout=struct.unpack_from('<I', desc, 44)[0])
    return out


if __name__ == '__main__':
    C = load(sys.argv[1])
    print(len(C), 'classes')
    by = collections.Counter((c['fname'], c['dim']) for c in C.values())
    print('formats (format, dimension):', by.most_common(14))
    big = sorted(C.items(), key=lambda kv: -kv[1]['size'])[:5]
    for i, c in big:
        print(f'  class {i}: {c["w"]}x{c["h"]}x{c["depth"]} mips {c["mips"]} {c["fname"]} size {c["size"]} entries {c["entries"]} pages {c["pages"]} offs {c["offs"]}')
    if len(sys.argv) > 2:
        hit = miss = 0
        sizes_ok = sizes_bad = 0
        fmt_bytes = collections.Counter()
        for p in sorted(glob.glob(os.path.join(sys.argv[2], 'data', 'ttdb', '**', '*.ttpf'), recursive=True)):
            fsize = os.path.getsize(p)
            with open(p, 'rb') as f:
                magic, count, dec, _ = struct.unpack('<4sIII', f.read(16))
                recs = struct.unpack(f'<{count + 1}Q', f.read(8 * (count + 1)))
            offs = sorted(set((r & 0x3FFFFFF) * 256 for r in recs)) + [fsize]
            nxt = {offs[i]: offs[i + 1] for i in range(len(offs) - 1)}
            for r in recs:
                cls = r >> 52
                o = (r & 0x3FFFFFF) * 256
                if cls in C:
                    hit += 1
                    fmt_bytes[C[cls]['fname']] += nxt.get(o, o) - o
                else:
                    miss += 1
        tot = sum(fmt_bytes.values())
        print(f'records whose top 12 bits name a dumped class: {hit} of {hit + miss}')
        print('ttdb bytes by the class format:', [(k, f'{v / 1e9:.2f} GB') for k, v in fmt_bytes.most_common()], f'total {tot / 1e9:.2f} GB')
