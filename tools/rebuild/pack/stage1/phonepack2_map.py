"""Phone pack builder v2: repacks the title's archives into GPK2 containers (docs/STORAGE.md).

  python -I phonepack2.py rpf  IN.rpf  OUT.gpk [--jobs N] [--limit-mb N]
  python -I phonepack2.py ttpf IN.ttpf OUT.gpk --map derive/ttdb_map.jsonl [--lambda L] [--floor DB]
                             [--drop-top PX] [--jobs N]

Every byte range of the original file is one entry, in file order:
  codec 0  RAW      stored as is (headers, tables, gaps, streams libdeflate 12 does not re-create)
  codec 1  XZ       a zlib stream stored as one xz stream of its decoded bytes (large streams)
  codec 2  DROPPED  a zlib stream not stored (texture top mips: the phone synthesises it)
  codec 3  BLOCK    a zlib stream whose decoded bytes sit in a solid xz block with its neighbours
Entry flag bit 1 (PRDX): the stored decoded bytes are a PRD0 resource reordered per field (tools/prdx.py, same
size, exactly reversible); the reader applies prdx.inverse. Entry flag bit 0 (LOSSY): the stored decoded bytes are the stream's BC blocks after entropy reduction
(tools/bcert, ERT): same size and layout, near-identical texels (PSNR >= --floor against the original
decode); a DirectStorage request gets them, a plain read of the original zlib bytes cannot be answered.
ttpf records (RDS5, docs/STORAGE.md) are one stream each; the texture map (tools/ttdb_map2.py) gives each
stream's texture format and level: top levels of textures >= --drop-top px that have lower levels are DROPPED.
Single-level textures >= --half-top px are DROPPED too and stored as a half-resolution copy
(tools/ttsynth/halfpack), which the phone magnifies back (ttsynth::expand_half).
A zlib stream's original bytes are libdeflate level 12 of its decoded bytes (checked when building), so
plain reads of codec 1/3 entries are answered exactly; DirectStorage zlib requests get the decoded bytes.

File: header 48 bytes: 'GPK2', u32 2, u64 original size, u32 entries, u32 blocks, u64 entry table,
u64 block table, u64 texture table (ttpf with dropped levels, see ttpf_records; else 0). Entry 32 bytes: u64 original offset, u32 original size, u32 decoded size,
u64 where (stored offset; codec 3: block index), u32 len (stored size; codec 3: offset in the block),
u8 codec, u8 flags, u8[2] 0. Block 16 bytes: u64 stored offset, u32 stored size, u32 decoded size.
xz streams: LZMA2 preset 9, lc=0 lp=3 pb=3, 64 MiB dictionary, no check (iOS Compression decodes them).
The output is game-derived: it stays on the player's machines, never in a repository.
"""
import argparse, ctypes, json, lzma, multiprocessing as mp, os, struct, subprocess, tempfile, time, zlib
import sys as _sys; _sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import deflate, prdx

BC_OF = {71: 1, 72: 1, 77: 3, 78: 3, 80: 4, 81: 4, 83: 5, 84: 5, 98: 7, 99: 7}
_bcert = None
WINDOW = 64             # ERT look-back in blocks: 64 keeps ~97 % of 256's gain at 2.5x the speed


def ert(bc, data, lam, floor):
    """Entropy-reduce BC blocks: lambda `lam`, halved while the PSNR is below `floor`; None if no setting holds."""
    global _bcert
    if _bcert is None:
        _bcert = ctypes.CDLL(os.path.join(os.path.dirname(os.path.abspath(__file__)), 'bcert', 'bcert.dll'))
        _bcert.bcert_run.argtypes = [ctypes.c_int, ctypes.c_float, ctypes.c_char_p, ctypes.c_size_t, ctypes.c_uint32,
                                     ctypes.POINTER(ctypes.c_double)]
    while lam >= 0.5:
        buf = ctypes.create_string_buffer(bytes(data), len(data))
        psnr = ctypes.c_double()
        m = _bcert.bcert_run(bc, lam, buf, len(data), WINDOW, ctypes.byref(psnr))
        if m < 0:
            return None
        if m == 0:
            return None
        if psnr.value >= floor:
            return buf.raw[:len(data)], psnr.value
        lam /= 2
    return None

FILTERS = [{'id': lzma.FILTER_LZMA2, 'preset': 9, 'lc': 0, 'lp': 3, 'pb': 3, 'dict_size': 64 << 20}]
SMALL = 256 << 10          # decoded size below which a stream goes into a solid block
BLOCK = 2 << 20            # decoded bytes per solid block
REGION = 256 << 20


def xz(data):
    # The dictionary is sized to the input: liblzma zeroes a hash table sized from dict_size on every call, so a
    # 64 MiB dictionary for a 20 KB entry cost 9x the time for identical output (and the decoder needs less memory).
    d = 4096
    while d < len(data) and d < FILTERS[0]['dict_size']:
        d <<= 1
    return lzma.compress(data, format=lzma.FORMAT_XZ, check=lzma.CHECK_NONE, filters=[dict(FILTERS[0], dict_size=d)])


class Region:
    """Collects a region's entries; small streams are grouped into solid blocks (region-local indices)."""

    def __init__(self):
        self.entries = []   # (off, n, dsz, codec, blob_or_None, block_local, in_block_off, flags)
        self.blocks = []    # (blob, decoded size)
        self.cur, self.cur_n = [], 0

    def flush(self):
        if self.cur:
            self.blocks.append((xz(b''.join(self.cur)), self.cur_n))
            self.cur, self.cur_n = [], 0

    def stream(self, off, n, dec, raw, lossy=False, prd=False):
        if not lossy and deflate.zlib_compress(dec, 12) != raw:
            self.entries.append((off, n, 0, 0, raw, None, 0, 0))
            return
        fl = int(lossy)
        if prd:  # PRD0 resources: stored reordered when the transform applies (exactly reversible)
            x = prdx.forward(dec)
            if x is not None:
                dec, fl = x, fl | 2
        if len(dec) >= SMALL:
            self.entries.append((off, n, len(dec), 1, xz(dec), None, 0, fl))
        else:
            if self.cur_n + len(dec) > BLOCK:
                self.flush()
            self.entries.append((off, n, len(dec), 3, None, len(self.blocks), self.cur_n, fl))
            self.cur.append(dec); self.cur_n += len(dec)


def bvh_blob_zeroed(dec):
    """A prebuilt ray-tracing structure resource (core_bvh4): u64 end at +0x20, u64 blob size at +0x28, the
    console builder's dehydrated blob at [0x100, end). The phone (and Larp) builds its own structures from the
    geometry descriptions and never reads the blob (larp-gpu rt.rs), so it is stored as zeros; None if the
    resource is not of that shape."""
    if len(dec) < 0x100:
        return None
    end, size = int.from_bytes(dec[0x20:0x28], 'little'), int.from_bytes(dec[0x28:0x30], 'little')
    if end - size != 0x100 or end > len(dec) or size == 0:
        return None
    return dec[:0x100] + bytes(size) + dec[end:]


def inflate_at(mv, i, limit):
    """The zlib stream at mv[i:] (at most limit bytes): (decoded, bytes used), or (None, 0). Fed in growing
    chunks of a memoryview: slicing 64 MiB (and its unused tail) per candidate start was most of the run time."""
    z = zlib.decompressobj()
    out, pos, end, step = [], i, min(len(mv), i + limit), 1 << 16
    try:
        while pos < end and not z.eof:
            nxt = min(end, pos + step)
            out.append(z.decompress(mv[pos:nxt]))
            pos, step = nxt, min(step * 2, 4 << 20)
    except zlib.error:
        return None, 0
    if not z.eof:
        return None, 0
    return b''.join(out), pos - i - len(z.unused_data)


def rpf_work(args):
    """Every zlib stream starting in [lo, hi) (16-byte steps between streams)."""
    path, lo, hi = args[:3]
    bvh = len(args) > 3 and args[3].get('bvh_blob')
    with open(path, 'rb') as f:
        f.seek(lo)
        d = f.read(hi - lo + (64 << 20))
    r = Region()
    mv = memoryview(d)
    i, n = 0, hi - lo
    while i < n:
        if d[i] == 0x78 and i + 1 < len(d) and ((d[i] << 8) | d[i + 1]) % 31 == 0:
            dec, used = inflate_at(mv, i, 64 << 20)
            if dec:
                z0 = bvh_blob_zeroed(dec) if bvh else None
                if z0 is not None:
                    r.stream(lo + i, used, z0, None, lossy=True)
                else:
                    r.stream(lo + i, used, dec, bytes(d[i:i + used]), prd=True)
                i = (i + used + 15) & ~15
                continue
        i += 16
    r.flush()
    return r.entries, r.blocks


def ttpf_work(args):
    """Records (one stream each): zlib streams entropy-reduced (BC formats) or dropped (top levels) per the map."""
    path, items, opt = args
    r = Region()
    stats = {'lossy': 0, 'dropped': 0, 'kept': 0, 'psnr_min': 99.0}
    with open(path, 'rb') as f:
        for off, n, csize, codec, dsize, info in items:
            f.seek(off)
            raw = f.read(n)
            if 1 <= codec <= 7 and csize <= n and info and info[2]:
                # a BCPack stream of a dropped level: not stored (decoded size from its pages)
                r.entries.append((off, csize, dsize, 2, b'', None, 0, 0))
                stats['dropped'] += dsize
                if csize < n:
                    r.entries.append((off + csize, n - csize, 0, 0, raw[csize:], None, 0, 0))
                continue
            if codec != 8 or csize > n:
                r.entries.append((off, n, 0, 0, raw, None, 0, 0))
                continue
            z = zlib.decompressobj()
            try:
                dec = z.decompress(raw[:csize])
                ok = z.eof and not z.unused_data
            except zlib.error:
                ok = False
            if not ok:
                r.entries.append((off, n, 0, 0, raw, None, 0, 0))
                continue
            bc, entry, drop = info if info else (0, 0, False)
            if drop:
                r.entries.append((off, csize, len(dec), 2, b'', None, 0, 0))
                stats['dropped'] += len(dec)
            else:
                res = ert(bc, dec, opt['lambda'], opt['floor']) if bc and opt['lambda'] > 0 else None
                if res:
                    r.stream(off, csize, res[0], raw[:csize], lossy=True)
                    stats['lossy'] += 1; stats['psnr_min'] = min(stats['psnr_min'], res[1])
                else:
                    r.stream(off, csize, dec, raw[:csize])
                    stats['kept'] += 1
            if csize < n:
                r.entries.append((off + csize, n - csize, 0, 0, raw[csize:], None, 0, 0))
    r.flush()
    return r.entries, r.blocks, stats


HALFPACK = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'ttsynth', 'halfpack', 'target', 'release', 'halfpack.exe')


def half_copies(path, cases):
    """{tex: half-resolution linear BC blocks} from halfpack for `cases` (its CASES lines, keyed by tex id)."""
    if not cases:
        return {}
    with tempfile.TemporaryDirectory() as d:
        cf, of = os.path.join(d, 'cases.txt'), os.path.join(d, 'half.bin')
        open(cf, 'w').write('\n'.join(cases) + '\n')
        r = subprocess.run([HALFPACK, path, cf, 'pack', of], capture_output=True, text=True)
        if r.returncode:
            raise RuntimeError(f'halfpack: {r.stderr[-500:]}')
        b = open(of, 'rb').read()
    out, i = {}, 0
    while i < len(b):
        k, n = struct.unpack_from('<II', b, i); out[k] = b[i + 8:i + 8 + n]; i += 8 + n
    return out


def ttpf_records(path, mapfile, drop_top=0, scores=None, drop_psnr=0.0, half_top=0):
    """(offset, bytes to the next record, compressed size, codec flags, decoded size, map info) per record, the
    count of mapped records and the texture table of the dropped top levels (TEX1, read by the phone runtime:
    u32 count; per texture u32 width, height, depth, mips, DXGI format, layout, base page, run pages, n1, n0,
    then n1 x (u64 original offset, u32 decoded page, u32 decoded size, u32 record codec: 8 zlib, 1-7 BCPack) of its
    level 1 streams (TEX2; TEX1 had 12-byte entries without size and codec) and n0 of
    its dropped level 0 streams, each (u64 original offset, u32 decoded page). n1 = 0: a single-level texture whose
    level is rebuilt from a half-resolution copy, then u64 stored offset, u32 stored size, u32 decoded size of
    that copy (xz) come before the n0 streams.) The table is returned as (rows, {row index: copy})."""
    size = os.path.getsize(path)
    with open(path, 'rb') as f:
        magic, count, _, _ = struct.unpack('<4sIII', f.read(16))
        if magic != b'RDS5':
            raise SystemExit(f'{path}: not RDS5')
        recs = struct.unpack(f'<{count + 1}Q', f.read(8 * (count + 1)))
    pos = [(r >> 30) & 0x3FFFFF for r in recs]
    codec = [(r >> 26) & 15 for r in recs]
    offs = [(r & 0x3FFFFFF) * 256 for r in recs]
    info, table, ntex, half_blobs = {}, [], 0, {}
    good = None  # with scores (tools/drop_scores.py): textures whose rebuilt top level reaches drop_psnr
    if scores:
        want_s = os.path.normcase(os.path.normpath(path))
        good = set()
        for line in open(scores):
            sc = json.loads(line)
            if want_s.endswith(os.path.normcase(os.path.normpath(sc['file']))) and sc['psnr'] >= drop_psnr:
                good.add(sc['tex'])
    halves = {}
    if mapfile and half_top:
        want = os.path.normcase(os.path.normpath(path))
        cases = []
        for line in open(mapfile):
            t = json.loads(line)
            if not want.endswith(os.path.normcase(os.path.normpath(t['file']))):
                continue
            lv = t['levels']
            if (t['entries'] == 1 and t['fmt'] in BC_OF and t['dim'] == 3 and t['depth'] <= 1
                    and max(t['w'], t['h']) >= half_top and lv[0]['streams']
                    and all(1 <= codec[j] <= 8 for j in range(*lv[0]['streams']))):
                cases.append(f"{t['tex']} {t['w']} {t['h']} 1 {t['mips']} {t['fmt']} {t['layout']} {lv[0]['page']} {lv[0]['pages']}")
        halves = half_copies(path, cases)
    if mapfile:
        want = os.path.normcase(os.path.normpath(path))
        for line in open(mapfile):
            t = json.loads(line)
            if not want.endswith(os.path.normcase(os.path.normpath(t['file']))):
                continue
            lv = t['levels']
            drop = False
            if (drop_top and t['fmt'] in BC_OF and t['dim'] == 3 and t['depth'] <= 1 and t['entries'] > 1
                    and max(t['w'], t['h']) >= drop_top and lv[0]['streams'] and lv[1]['streams']
                    and (good is None or t['tex'] in good)):
                s0, s1 = range(*lv[0]['streams']), range(*lv[1]['streams'])
                inside = all(lv[0]['page'] <= pos[j] and pos[j + 1] <= lv[0]['page'] + lv[0]['pages'] for j in s0)
                apart = lv[0]['page'] >= lv[1]['page'] + lv[1]['pages']
                drop = inside and apart and all(1 <= codec[j] <= 8 for j in list(s0) + list(s1))
                if drop:
                    base = min(x['page'] for x in lv)
                    run = max(x['page'] + x['pages'] for x in lv) - base
                    row = struct.pack('<10I', t['w'], t['h'], max(t['depth'], 1), t['mips'], t['fmt'], t['layout'],
                                      base, run, len(s1), len(s0))
                    lv1_end = lv[1]['page'] + lv[1]['pages']
                    row += b''.join(struct.pack('<QIII', offs[j], pos[j],
                                                ((pos[j + 1] if j + 1 < count and pos[j + 1] > pos[j] else lv1_end) - pos[j]) * 4096,
                                                codec[j]) for j in s1)
                    row += b''.join(struct.pack('<QI', offs[j], pos[j]) for j in s0)
                    table.append(row); ntex += 1
            elif t['tex'] in halves and t['entries'] == 1:
                s0 = range(*lv[0]['streams'])
                if all(lv[0]['page'] <= pos[j] and pos[j + 1] <= lv[0]['page'] + lv[0]['pages'] for j in s0):
                    drop = True
                    row = struct.pack('<10I', t['w'], t['h'], 1, t['mips'], t['fmt'], t['layout'],
                                      lv[0]['page'], lv[0]['pages'], 0, len(s0))
                    row += bytes(16)  # the copy's stored offset and sizes, filled in by Writer.close
                    row += b''.join(struct.pack('<QI', offs[j], pos[j]) for j in s0)
                    half_blobs[len(table)] = halves[t['tex']]
                    table.append(row); ntex += 1
            for x in lv:
                if x['streams']:
                    for j in range(*x['streams']):
                        info[j] = (BC_OF.get(t['fmt'], 0), x['e'], drop and x['e'] == 0)
    out = []
    for j in range(count):
        r = recs[j]
        off = offs[j]
        nxt = offs[j + 1] if j + 1 < count else size
        if nxt <= off or off >= size:
            continue
        dsize = (pos[j + 1] - pos[j]) * 4096 if j + 1 < count else 0
        out.append((off, min(nxt, size) - off, nxt - off - (r >> 52), codec[j], dsize, info.get(j)))
    out.sort()
    return out, size, len(info), (table, half_blobs)


class Writer:
    def __init__(self, dst, size):
        self.o = open(dst + '.part', 'wb')
        self.dst, self.size = dst, size
        self.rows, self.blocks, self.pos = [], [], 0
        self.o.write(bytes(48))

    def region(self, entries, blocks, src):
        base = len(self.blocks)
        for blob, dsz in blocks:
            self.blocks.append(struct.pack('<QII', self.o.tell(), len(blob), dsz))
            self.o.write(blob)
        for off, n, dsz, codec, blob, blk, boff, fl in sorted(entries, key=lambda e: e[0]):
            if off < self.pos:
                continue  # inside a stream the previous region ran past
            if off > self.pos:
                src.seek(self.pos)
                self.raw(self.pos, off - self.pos, src.read(off - self.pos))
            if codec == 3:
                self.rows.append(struct.pack('<QIIQIBB2x', off, n, dsz, base + blk, boff, 3, fl))
            else:
                self.rows.append(struct.pack('<QIIQIBB2x', off, n, dsz, self.o.tell(), len(blob), codec, fl))
                self.o.write(blob)
            self.pos = off + n

    def raw(self, off, n, blob):
        self.rows.append(struct.pack('<QIIQIBB2x', off, n, 0, self.o.tell(), n, 0, 0))
        self.o.write(blob)
        self.pos = off + n

    def close(self, src, tex=None):
        if self.pos < self.size:
            src.seek(self.pos)
            self.raw(self.pos, self.size - self.pos, src.read(self.size - self.pos))
        if tex and tex[0]:
            rows, halves = tex
            rows = list(rows)
            for k, blob in sorted(halves.items()):  # half-resolution copies, then their place in the row
                x = xz(blob)
                rows[k] = rows[k][:40] + struct.pack('<QII', self.o.tell(), len(x), len(blob)) + rows[k][56:]
                self.o.write(x)
            tex = b'TEX2' + struct.pack('<I', len(rows)) + b''.join(rows)
        else:
            tex = b''
        et = self.o.tell(); self.o.write(b''.join(self.rows))
        bt = self.o.tell(); self.o.write(b''.join(self.blocks))
        tt = self.o.tell() if tex else 0
        self.o.write(tex)
        self.o.seek(0)
        self.o.write(struct.pack('<4sIQIIQQQ', b'GPK2', 2, self.size, len(self.rows), len(self.blocks), et, bt, tt))
        self.o.close()
        os.replace(self.dst + '.part', self.dst)


def build(kind, path, dst, jobs, limit=0, opt=None):
    t0 = time.time()
    size = os.path.getsize(path)
    note = ''
    if kind == 'rpf':
        end = min(size, limit) if limit else size
        tasks = [(path, lo, min(lo + REGION, end), opt or {}) for lo in range(0, end, REGION)]
        fn = rpf_work
    else:
        recs, end, mapped, tex = ttpf_records(path, opt['map'], opt['drop_top'], opt.get('scores'), opt.get('drop_psnr', 0.0),
                                              opt.get('half_top', 0))
        groups, cur, acc = [], [], 0
        for c in recs:
            cur.append(c); acc += c[1]
            if acc >= REGION // 8:
                groups.append(cur); cur, acc = [], 0
        if cur:
            groups.append(cur)
        tasks = [(path, g, opt) for g in groups]
        fn = ttpf_work
    w = Writer(dst, end)
    tot = {'lossy': 0, 'dropped': 0, 'kept': 0, 'psnr_min': 99.0}
    with mp.Pool(jobs) as pool, open(path, 'rb') as src:
        if kind == 'ttpf':  # the header, record table and texture infos before the first stream
            w.raw(0, recs[0][0], src.read(recs[0][0]))
        for res in pool.imap(fn, tasks, chunksize=1):
            w.region(res[0], res[1], src)
            if len(res) > 2:
                for k, v in res[2].items():
                    tot[k] = min(tot[k], v) if k == 'psnr_min' else tot[k] + v
        w.close(src, tex if kind == 'ttpf' else None)
    if kind == 'ttpf':
        note = (f', {mapped} records mapped, {tot["lossy"]} entropy-reduced (min PSNR {tot["psnr_min"]:.1f}), '
                f'{tot["kept"]} lossless, {tot["dropped"] / 1e6:.0f} MB decoded dropped')
    stored = os.path.getsize(dst)
    print(f'{os.path.basename(path)}{" (first %d MB)" % (end >> 20) if limit else ""}: {end / 1e9:.3f} GB -> '
          f'{stored / 1e9:.3f} GB ({stored / end:.1%}), {len(w.rows)} entries, {len(w.blocks)} blocks, '
          f'{time.time() - t0:.0f} s{note}', flush=True)


if __name__ == '__main__':
    ap = argparse.ArgumentParser()
    ap.add_argument('kind', choices=['rpf', 'ttpf'])
    ap.add_argument('src'); ap.add_argument('dst')
    ap.add_argument('--jobs', type=int, default=max(1, os.cpu_count() - 4))
    ap.add_argument('--limit-mb', type=int, default=0)
    ap.add_argument('--map', help='ttpf: texture map (tools/ttdb_map.py)')
    ap.add_argument('--lambda', dest='lam', type=float, default=2.0, help='ttpf: ERT lambda (0: lossless)')
    ap.add_argument('--floor', type=float, default=38.0, help='ttpf: minimum PSNR (dB) of a stream after ERT')
    ap.add_argument('--drop-top', type=int, default=2048, help='ttpf: drop the top level of textures this wide or more (0: none)')
    ap.add_argument('--drop-scores', help='ttpf: tools/drop_scores.py output; drop only textures scoring >= --drop-psnr')
    ap.add_argument('--drop-psnr', type=float, default=32.0)
    ap.add_argument('--bvh-blob', action='store_true', help='rpf: store prebuilt ray-tracing blobs as zeros (lossy, see bvh_blob_zeroed)')
    ap.add_argument('--half-top', type=int, default=0, help='ttpf: single-level textures this wide or more become half-resolution copies (0: none)')
    a = ap.parse_args()
    build(a.kind, a.src, a.dst, a.jobs, a.limit_mb << 20,
          {'map': a.map, 'lambda': a.lam, 'floor': a.floor, 'drop_top': a.drop_top, 'scores': a.drop_scores,
           'drop_psnr': a.drop_psnr, 'half_top': a.half_top, 'bvh_blob': a.bvh_blob})
