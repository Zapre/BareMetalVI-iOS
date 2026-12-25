"""Map every texture of every .ttpf from the files' own index, so textures whose class the dumped game run never
created are mapped too (ttdb_map.py only maps what the dump holds).

Stream 0 of a .ttpf is plain: 'ETPF', u32 version, u32 texture count, u32 size, then 16 bytes per texture:
u32 key (width-1 bits 0-13, height-1 14-27, mip nibble 28-31), u32 d1 (level entries bits 0-2, DXGI format
3-10, ...), first decoded 4 KB page (22 bits: u16 at +8, low 6 bits of the byte at +10), 5 bytes more. A texture's class (level layout) depends on key + d1 only,
so a class seen in the dump (tools/classdump) maps every texture with that key + d1: each level entry's decoded
offset = first page * 4096 + the class's offset of that entry (learned from dumped textures, checked consistent).

usage: python -I ttdb_map2.py DUMPDIR GAMEDIR OUT.jsonl   (same jsonl schema as ttdb_map.py)"""
import bisect, collections, glob, json, os, struct, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from ttdb_map import read_dump, disk_files

M26 = (1 << 26) - 1


def records(path):
    with open(path, 'rb') as f:
        magic, cnt, _, _ = struct.unpack('<4sIII', f.read(16))
        assert magic == b'RDS5', path
        return struct.unpack(f'<{cnt + 1}Q', f.read(8 * (cnt + 1)))


def index(path, R):
    """[(key, d1, first_page, raw16)] from stream 0."""
    r0 = R[0]
    assert (r0 >> 26) & 15 == 0, 'stream 0 not plain'
    off = (r0 & M26) * 256
    size = (R[1] & M26) * 256 - off - (r0 >> 52)
    with open(path, 'rb') as f:
        f.seek(off); d = f.read(size)
    assert d[:4] == b'ETPF', path
    n, = struct.unpack_from('<I', d, 8)
    out = []
    for i in range(n):
        key, d1, page, hi = struct.unpack_from('<IIHB', d, 16 + 16 * i)
        page |= (hi & 0x3F) << 16  # 22-bit page: u16 at +8, low 6 bits of the byte at +10
        out.append((key, d1, page, d[16 + 16 * i:32 + 16 * i]))
    return out


def main():
    dd, game, outp = sys.argv[1:4]
    C, tex, recs = read_dump(dd)
    disk = disk_files(game)
    learned = {}   # (key, d1) -> (class, rel offsets)
    clash = collections.Counter(); checked = collections.Counter()
    for fi, R in recs.items():
        k64 = struct.pack(f'<{min(len(R), 64)}Q', *R[:64])
        if k64 not in disk or not tex.get(fi):
            continue
        path, _ = disk[k64]
        idx = index(path, records(path))
        for k, ti, offs in tex[fi]:
            c = C.get(struct.unpack_from('<I', ti)[0] & 0xFFF)
            if not c or k >= len(idx):
                checked['no class / index'] += 1; continue
            key, d1, page, _ = idx[k]
            if (key, d1) != (c['key'], c['d1']):
                checked['index entry != class key/d1'] += 1; continue
            rel = tuple(o - page * 4096 for o in offs)
            got = learned.setdefault((key, d1), (c, rel))
            checked['ok' if got[1] == rel else 'rel differs'] += 1
            if got[1] != rel:
                clash[(key, d1)] += 1
    print('learned classes', len(learned), dict(checked), 'clashing classes', len(clash))
    tot = collections.Counter()
    with open(outp, 'w') as out:
        for p in sorted(glob.glob(os.path.join(game, '**', '*.ttpf'), recursive=True)):
            R = records(p)
            pos = [(r >> 30) & 0x3FFFFF for r in R]
            end = os.path.getsize(p)  # the closing record is zero: the last stream ends at the file's end
            nxt = [((R[j + 1] & M26) * 256 or end) if j + 1 < len(R) else None for j in range(len(R))]
            for k, (key, d1, page, _) in enumerate(index(p, R)):
                tot['textures'] += 1
                if (key, d1) not in learned or (key, d1) in clash:
                    tot['unmapped'] += 1; continue
                c, rel = learned[(key, d1)]
                levels = []
                for e, ro in enumerate(rel):
                    pg = page + (ro >> 12); n = c['pages'][e] if e < 4 else 0
                    a = bisect.bisect_left(pos, pg); b = bisect.bisect_left(pos, pg + n)
                    st = [j for j in range(a, b) if nxt[j] is not None]
                    stored = sum(nxt[j] - (R[j] & M26) * 256 - (R[j] >> 52) for j in st)
                    levels.append(dict(e=e, page=pg, pages=n, streams=[st[0], st[-1] + 1] if st else [], stored=stored))
                out.write(json.dumps(dict(file=os.path.relpath(p, game), tex=k, w=c['w'], h=c['h'], depth=c['depth'],
                                          mips=c['mips'], fmt=c['fmt'], dim=c['dim'], layout=c['layout'],
                                          entries=len(rel), levels=levels)) + '\n')
                tot['mapped'] += 1
    print(dict(tot))


if __name__ == '__main__':
    main()
