"""Second pass over a GPK2 phone pack (docs/STORAGE.md): rewrites its RAW entries, leaving every other entry's
stored bytes as they are (no LZMA is redone).

  python -I gpk_post.py IN.gpk ORIGINAL OUT.gpk [--jobs N] [--awc DIR] [--movies DONE_DIR --movies-out DIR --archive NAME]
  python -I gpk_post.py --from-raw   ORIGINAL OUT.gpk ...      no input pack: the whole file is one RAW stretch

What a RAW stretch (consecutive RAW entries) becomes:
  codec 4 CHUNKED   original bytes in independent 256 KB chunks, each raw deflate (RFC 1951, zlib level 9;
                    iOS COMPRESSION_ZLIB) or stored when deflate saves < 3 %. Stored form: u32 per chunk
                    (bits 0-29 stored size, bits 30-31 method: 0 stored, 1 deflate, 2 xz), then the chunks.
                    Entry: decoded size = content size, row byte 30 = log2(chunk size). A piece no chunk of which
                    shrinks stays RAW. Pieces are at most 64 MB.
  --awc DIR         re-encoded AWC files (tools/awc_reencode.py batch: DIR/manifest.jsonl) replace their original
                    range: CHUNKED with flags LOSSY | REPLACED (bit 3): the range reads as the new file's bytes
                    (decoded size, smaller than the range) followed by zeros. The title finds everything inside
                    an AWC through that file's own header, which the re-encoder rewrote.
  --movies ...      Bink clips (tools/movies/transcode.py: DONE_DIR/NAME.json + its .mkv) become codec 5 MOVIE,
                    flags LOSSY: stored = 'MOV1' record (56 bytes: u32 head size, u32 container (1 Matroska:
                    AV1 [+ alpha AV1 track] + Opus tracks), u32 flags (bit 0 alpha), u32 width, height (what the
                    title is told), u32 coded width, height, u32 frames, u32 fps numerator, denominator,
                    u32 audio tracks, u64 media size), the clip's first `head` bytes (Bink header, track tables
                    and frame index: what a reader of the range sees; bytes after it read as zeros), the media file.
                    Entry: decoded size = head size. The phone's Bink layer opens the clip by (archive, offset),
                    decodes the media with VideoToolbox and scales to the title's size.
Everything else is copied: XZ and BLOCK payloads, DROPPED rows, the texture table (half copies moved, their
offsets rewritten). The result verifies with tools/verify_gpk2.py. Output is game-derived: never in a repository.
"""
import argparse, bisect, glob, json, multiprocessing as mp, os, struct, sys, time, zlib

ROW = struct.Struct('<QIIQIBBBx')
MOV = struct.Struct('<4sIIIIIIIIIIIQ')
SHIFT = 18
CHUNK = 1 << SHIFT
PIECE_MAX = 64 << 20       # original bytes per CHUNKED entry
RAW_MAX = 256 << 20
BATCH = 16 << 20           # bytes per worker task
KEEP = 0.97                # a chunk is stored deflated only if that is at most this share of its size
F_LOSSY, F_REPLACED = 1, 8


def chunked(data, force=False):
    """The CHUNKED stored form of data, or None when no chunk shrinks (and not `force`)."""
    table, parts, any_small = [], [], False
    for i in range(0, len(data), CHUNK):
        c = data[i:i + CHUNK]
        z = zlib.compressobj(9, zlib.DEFLATED, -15)
        d = z.compress(c) + z.flush()
        if len(d) <= KEEP * len(c):
            table.append(len(d) | 1 << 30); parts.append(d); any_small = True
        else:
            table.append(len(c)); parts.append(c)
    if not any_small and not force:
        return None
    out = struct.pack(f'<{len(table)}I', *table) + b''.join(parts)
    return out if force or len(out) < len(data) else None


def work(batch):
    """[(path, offset, size, replaced)] -> [stored form, or None: the piece stays RAW (the writer copies it)]"""
    out = []
    files = {}
    for path, off, n, replaced in batch:
        f = files.get(path) or files.setdefault(path, open(path, 'rb'))
        f.seek(off)
        data = f.read(n)
        if len(data) != n:
            raise IOError(f'{path}: short read at {off}')
        st = chunked(data, force=replaced)
        out.append(st)
    for f in files.values():
        f.close()
    return out


def read_pack(gpk):
    with open(gpk, 'rb') as g:
        magic, ver, size, n, nb, et, bt, tt = struct.unpack('<4sIQIIQQQ', g.read(48))
        if magic != b'GPK2':
            raise SystemExit(f'{gpk}: not GPK2')
        g.seek(et); rows = list(ROW.iter_unpack(g.read(32 * n)))
        g.seek(bt); blocks = list(struct.iter_unpack('<QII', g.read(16 * nb)))
        tex = b''
        if tt:
            g.seek(tt); tex = g.read()
    return size, rows, blocks, tex


def bink_head(o, off, size):
    """(head length, frames, width, height, tracks) of the Bink 2 file at off, or None."""
    o.seek(off)
    h = o.read(0x30)
    if len(h) < 0x30 or h[:3] != b'KB2':
        return None
    fsize, frames, _, _, w, hgt, rate, div, flags, nt = struct.unpack_from('<10I', h, 4)
    if fsize + 8 != size:
        return None
    head = min(size, (0x30 + 12 * nt + 4 * (frames + 1) + 15) & ~15)
    return head, frames, w, hgt, nt


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('src', help='input pack (or the original file with --from-raw)')
    ap.add_argument('orig', nargs='?')
    ap.add_argument('dst')
    ap.add_argument('--from-raw', action='store_true')
    ap.add_argument('--jobs', type=int, default=4)
    ap.add_argument('--awc', help='folder of re-encoded AWC files with manifest.jsonl')
    ap.add_argument('--movies', help='folder of the transcoder\'s per-clip records (derive/movies_work/done)')
    ap.add_argument('--movies-out', help='folder of the transcoded clips (derive/movies_out)')
    ap.add_argument('--archive', help='movies: the records\' archive name (movies, story000)')
    ap.add_argument('--no-chunk', action='store_true', help='leave plain RAW stretches as they are')
    a = ap.parse_args()
    t0 = time.time()
    if a.from_raw:
        if a.orig is not None:
            raise SystemExit('--from-raw takes ORIGINAL OUT.gpk')
        orig, dst = a.src, a.dst
        size = os.path.getsize(orig)
        rows, blocks, tex, src = [(lo, min(RAW_MAX, size - lo), 0, 0, 0, 0, 0, 0) for lo in range(0, size, RAW_MAX)], [], b'', None
    else:
        src, orig, dst = a.src, a.orig, a.dst
        size, rows, blocks, tex = read_pack(src)

    # replacements: offset -> (size, kind, spec)
    repl = {}
    if a.awc:
        for line in open(os.path.join(a.awc, 'manifest.jsonl')):
            r = json.loads(line)
            if r.get('file') and r['new_size'] < r['size']:
                p = os.path.join(a.awc, r['file'])
                if os.path.getsize(p) != r['new_size']:
                    raise SystemExit(f'{p}: size differs from the manifest')
                repl[r['offset']] = (r['size'], 'awc', p)
    if a.movies:
        for p in glob.glob(os.path.join(a.movies, '*.json')):
            r = json.load(open(p))
            if r.get('archive') != a.archive:
                continue
            m = os.path.join(a.movies_out, r['file'])
            if os.path.exists(m) and os.path.getsize(m) < r['original_size']:
                repl[r['offset']] = (r['original_size'], 'movie', (m, r))
    starts = sorted(repl)

    # the plan: ('copy', row) | ('raw', off, n) | ('awc', off, n, path) | ('movie', off, n, spec), in file order
    # A pack with a texture table (ttpf) keeps its RAW entries one by one: the table names level-1 streams by their
    # entry offset, and the BCPack ones must stay RAW entries (the reader unpacks them from the stored bytes).
    keep_raw = set()
    if tex:
        v2, at = tex[:4] == b'TEX2', 8
        for _ in range(struct.unpack_from('<I', tex, 4)[0]):
            n1, n0 = struct.unpack_from('<II', tex, at + 32); at += 40 + (16 if n1 == 0 else 0)
            for _ in range(n1):
                keep_raw.add(struct.unpack_from('<Q', tex, at)[0]); at += 20 if v2 else 12
            at += n0 * 12
        if repl:
            raise SystemExit('replacements in a pack with a texture table are not supported')
    # plain = original bytes as they are: RAW, or CHUNKED by an earlier pass (redone, so clips or AWC files
    # transcoded since then can still replace their range)
    plain = lambda r: (r[5] == 0 or (r[5] == 4 and not r[6] & F_REPLACED)) and r[0] not in keep_raw
    plan, skipped, i = [], 0, 0
    while i < len(rows):
        if not plain(rows[i]):
            plan.append(('copy', rows[i])); i += 1
            continue
        lo = rows[i][0]
        while i < len(rows) and plain(rows[i]):
            hi = rows[i][0] + rows[i][1]; i += 1
            if tex:
                break
        pos = lo
        k = bisect.bisect_left(starts, lo)
        while k < len(starts) and starts[k] < hi:
            off = starts[k]; n, kind, spec = repl[off]; k += 1
            if off < pos or off + n > hi:
                skipped += 1  # not wholly inside a RAW stretch (never seen; counted so it shows)
                continue
            if off > pos:
                plan.append(('raw', pos, off - pos))
            plan.append((kind, off, n, spec)); pos = off + n
        if hi > pos:
            plan.append(('raw', pos, hi - pos))
    inside = sum(1 for p in plan if p[0] in ('awc', 'movie'))
    outside = len(repl) - inside - skipped  # replacements whose offset is not in any RAW stretch
    # worker batches, in plan order
    pieces = []     # (path, off, n, replaced)
    for p in plan:
        if p[0] == 'raw' and not a.no_chunk:
            for o in range(p[1], p[1] + p[2], PIECE_MAX):
                pieces.append((orig, o, min(PIECE_MAX, p[1] + p[2] - o), False))
        elif p[0] == 'awc':
            pieces.append((p[3], 0, os.path.getsize(p[3]), True))
    batches, cur, acc = [], [], 0
    for pc in pieces:
        cur.append(pc); acc += pc[2]
        if acc >= BATCH:
            batches.append(cur); cur, acc = [], 0
    if cur:
        batches.append(cur)

    out_rows, new_blocks = [], [None] * len(blocks)
    st = dict(raw_in=0, raw_out=0, chunked=0, awc=0, awc_in=0, awc_out=0, movies=0, mov_in=0, mov_out=0, copied=0)
    o = open(dst + '.part', 'wb')
    o.write(bytes(48))
    g = open(src, 'rb') if src else None
    f = open(orig, 'rb')

    def copy(fh, off, n):
        fh.seek(off)
        while n:
            b = fh.read(min(n, 16 << 20))
            if not b:
                raise IOError('short copy')
            o.write(b); n -= len(b)

    with mp.Pool(a.jobs) as pool:
        results = pool.imap(work, batches, chunksize=1)
        pending = []

        def next_piece():
            while not pending:
                pending.extend(next(results))
            return pending.pop(0)

        for p in plan:
            if p[0] == 'copy':
                off, osz, dsz, where, ln, codec, fl, sh = p[1]
                if codec == 3:
                    if new_blocks[where] is None:
                        boff, bln, bdsz = blocks[where]
                        new_blocks[where] = (o.tell(), bln, bdsz)
                        copy(g, boff, bln)
                    out_rows.append(ROW.pack(off, osz, dsz, where, ln, 3, fl, sh))
                elif codec == 2:
                    out_rows.append(ROW.pack(off, osz, dsz, where, ln, 2, fl, sh))
                else:
                    out_rows.append(ROW.pack(off, osz, dsz, o.tell(), ln, codec, fl, sh))
                    copy(g, where, ln)
                st['copied'] += 1
            elif p[0] == 'raw':
                _, off, n = p
                st['raw_in'] += n
                if a.no_chunk:
                    for q in range(off, off + n, RAW_MAX):
                        k = min(RAW_MAX, off + n - q)
                        out_rows.append(ROW.pack(q, k, 0, o.tell(), k, 0, 0, 0)); copy(f, q, k); st['raw_out'] += k
                    continue
                for q in range(off, off + n, PIECE_MAX):
                    k = min(PIECE_MAX, off + n - q)
                    stored = next_piece()
                    if stored is None:
                        out_rows.append(ROW.pack(q, k, 0, o.tell(), k, 0, 0, 0)); copy(f, q, k); st['raw_out'] += k
                    else:
                        out_rows.append(ROW.pack(q, k, k, o.tell(), len(stored), 4, 0, SHIFT)); o.write(stored)
                        st['raw_out'] += len(stored); st['chunked'] += 1
            elif p[0] == 'awc':
                _, off, n, path = p
                stored = next_piece()
                out_rows.append(ROW.pack(off, n, os.path.getsize(path), o.tell(), len(stored), 4, F_LOSSY | F_REPLACED, SHIFT))
                o.write(stored)
                st['awc'] += 1; st['awc_in'] += n; st['awc_out'] += len(stored)
            else:
                _, off, n, (media, r) = p
                bh = bink_head(f, off, n)
                if bh is None or bh[1] != r['frames'] or (bh[2], bh[3]) != (r['width'], r['height']):
                    raise SystemExit(f'{r["name"]}: the archive has no matching Bink file at {off:#x}')
                head, msize = bh[0], os.path.getsize(media)
                rec = MOV.pack(b'MOV1', head, 1, int(bool(r.get('alpha'))), r['width'], r['height'], r['out_width'], r['out_height'],
                               r['frames'], r['fps_num'], r['fps_den'], r['audio']['count'], msize)
                out_rows.append(ROW.pack(off, n, head, o.tell(), len(rec) + head + msize, 5, F_LOSSY, 0))
                o.write(rec); copy(f, off, head)
                with open(media, 'rb') as m:
                    copy(m, 0, msize)
                st['movies'] += 1; st['mov_in'] += n; st['mov_out'] += len(rec) + head + msize
    # blocks no entry names (none expected) keep their place in the table
    for k, b in enumerate(new_blocks):
        if b is None:
            boff, bln, bdsz = blocks[k]
            new_blocks[k] = (o.tell(), bln, bdsz); copy(g, boff, bln)
    # texture table: half copies move with it
    if tex:
        t = bytearray(tex)
        v2 = tex[:4] == b'TEX2'
        at = 8
        for _ in range(struct.unpack_from('<I', tex, 4)[0]):
            n1, n0 = struct.unpack_from('<II', tex, at + 32); at += 40
            if n1 == 0:
                hoff, hln, hd = struct.unpack_from('<QII', tex, at)
                struct.pack_into('<Q', t, at, o.tell()); copy(g, hoff, hln); at += 16
            at += n1 * (20 if v2 else 12) + n0 * 12
        tex = bytes(t)
    et = o.tell(); o.write(b''.join(out_rows))
    bt = o.tell(); o.write(b''.join(struct.pack('<QII', *b) for b in new_blocks))
    tt = o.tell() if tex else 0
    o.write(tex)
    o.seek(0)
    o.write(struct.pack('<4sIQIIQQQ', b'GPK2', 2, size, len(out_rows), len(new_blocks), et, bt, tt))
    o.close(); f.close()
    if g:
        g.close()
    os.replace(dst + '.part', dst)
    before = os.path.getsize(src) if src else size
    after = os.path.getsize(dst)
    print(f'{os.path.basename(dst)}: {before / 1e9:.3f} GB -> {after / 1e9:.3f} GB (original {size / 1e9:.3f}); '
          f'plain RAW {st["raw_in"] / 1e9:.3f} -> {st["raw_out"] / 1e9:.3f} GB ({st["chunked"]} chunked entries); '
          f'AWC {st["awc"]} files {st["awc_in"] / 1e9:.3f} -> {st["awc_out"] / 1e9:.3f} GB; '
          f'movies {st["movies"]} clips {st["mov_in"] / 1e9:.3f} -> {st["mov_out"] / 1e9:.3f} GB; '
          f'{st["copied"]} entries copied, {len(out_rows)} entries; replacements not applied: {skipped} straddling, {outside} outside RAW; '
          f'{time.time() - t0:.0f} s', flush=True)


if __name__ == '__main__':
    main()
