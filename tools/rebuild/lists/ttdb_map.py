"""Map every texture level of the .ttpf databases to its stored streams.
Inputs (from tools/classdump, one game run): classes.bin (class table), classes.bin.tex (texinfos and the
title's tex_mip_file_offset_q per level entry), classes.bin.rec (the file objects' record arrays).
RDS5 record (u64): stored offset / 256 (bits 0-25), codec flags (26-29: 8 BCPack, 1 deflate, 0 plain),
decoded position in 4 KB pages (30-51), trailing padding bytes (52-63); one record = one stream.
usage: python -I ttdb_map.py DUMPDIR GAMEDIR OUT.jsonl"""
import bisect, collections, glob, json, os, struct, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from classes import load


def read_dump(dd):
    C = load(os.path.join(dd, 'classes.bin'))
    d = open(os.path.join(dd, 'classes.bin.tex'), 'rb').read(); i = 0; tex = {}; cur = None
    while i < len(d):
        if d[i:i + 4] == b'FILE':
            fi, = struct.unpack_from('<I', d, i + 4); cur = tex[fi] = []; i += 136; continue
        k, = struct.unpack_from('<I', d, i); ti = d[i + 4:i + 12]; n, = struct.unpack_from('<I', d, i + 12)
        cur.append((k, ti, struct.unpack_from(f'<{n}Q', d, i + 16))); i += 16 + 8 * n
    d = open(os.path.join(dd, 'classes.bin.rec'), 'rb').read(); i = 0; recs = {}
    while i < len(d):
        fi, = struct.unpack_from('<I', d, i + 4); cnt, = struct.unpack_from('<I', d, i + 136)
        recs[fi] = struct.unpack_from(f'<{cnt}Q', d, i + 140); i += 140 + 8 * cnt
    return C, tex, recs


def disk_files(game):
    out = {}
    for p in glob.glob(os.path.join(game, '**', '*.ttpf'), recursive=True):
        with open(p, 'rb') as f:
            magic, count, _, _ = struct.unpack('<4sIII', f.read(16))
            if magic == b'RDS5':
                out[f.read(8 * min(count, 64))] = (p, count)
    return out


def main():
    dd, game, outp = sys.argv[1:4]
    C, tex, recs = read_dump(dd)
    disk = disk_files(game)
    pol = collections.Counter(); tot = collections.Counter(); unmatched = 0
    with open(outp, 'w') as out:
        for fi, R in sorted(recs.items()):
            key = struct.pack(f'<{min(len(R), 64)}Q', *R[:64])
            if key not in disk or not tex.get(fi):
                unmatched += 1; continue
            path, count = disk[key]
            pos = [(r >> 30) & 0x3FFFFF for r in R]
            for r in R[:-1]:
                tot['stored'] += ((R[R.index(r) + 1] & 0x3FFFFFF) * 256 - (r & 0x3FFFFFF) * 256) if False else 0
            nxt_off = [(R[j + 1] & 0x3FFFFFF) * 256 if j + 1 < len(R) else None for j in range(len(R))]
            for k, ti, offs in tex[fi]:
                c = C.get(struct.unpack_from('<I', ti)[0] & 0xFFF)
                if not c: continue
                levels = []
                for e, o in enumerate(offs):
                    page = o >> 12; n = c['pages'][e] if e < 4 else 0
                    a = bisect.bisect_left(pos, page); b = bisect.bisect_left(pos, page + n)
                    streams = [j for j in range(a, b) if nxt_off[j] is not None]
                    stored = sum(nxt_off[j] - (R[j] & 0x3FFFFFF) * 256 for j in streams)
                    levels.append(dict(e=e, page=page, pages=n, streams=[streams[0], streams[-1] + 1] if streams else [], stored=stored))
                rec = dict(file=os.path.relpath(path, game), tex=k, w=c['w'], h=c['h'], depth=c['depth'], mips=c['mips'], fmt=c['fmt'],
                           dim=c['dim'], layout=c['layout'], entries=len(offs), levels=levels)
                out.write(json.dumps(rec) + '\n')
                top = max(c['w'], c['h'])
                tot['textures'] += 1
                if len(offs) > 1 and levels[0]['stored']:
                    for t in (4096, 2048, 1024, 512):
                        if top >= t:
                            pol[f'drop top level of textures >= {t}'] += levels[0]['stored']
                            if len(offs) > 2 and t >= 2048 and top >= 2 * t:
                                pass
                    for t in (4096, 2048):
                        if top >= t and len(offs) > 2:
                            pol[f'drop two levels when >= {t}'] += levels[0]['stored'] + levels[1]['stored']
    print('unmatched file objects', unmatched, '| textures', tot['textures'])
    for k, v in sorted(pol.items()): print(f'  {k}: {v / 1e9:.2f} GB stored')


if __name__ == '__main__':
    main()
