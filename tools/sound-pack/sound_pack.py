"""Puts re-encoded sound files (awc_reencode.py batch) into a finished phone pack, and packs every sound piece again as zstd
where that is smaller. Everything else is taken over byte for byte: no stream is packed again.

  python -B sound_pack.py IN.gpk ORIGINAL OUT.gpk --awc DIR [--jobs 4] [--seconds N]

IN is only read. OUT.part and OUT.journal let a stopped run go on: give the same command. OUT and OUT.done (the marker the
app and swap.py want) appear when all of it is there; exit status 3: not finished, `--seconds` ran out.
OUT.new.cmd is a list for tools/gpk-check: every new sound file with the CRC-32 of what the reader must answer.

A re-encoded file replaces its original range: a CHUNKED row, flags LOSSY and REPLACED, whose content is the new file and
then zeros. It must lie wholly in rows that hold the original's bytes as they are (RAW, or CHUNKED without flags); what is
left of such a row before and after it is packed again from the original. Chunks keep their size (256 KB): a read unpacks
what it unpacked before.
"""
import argparse, json, lzma, multiprocessing as mp, os, struct, sys, time, zlib
import numpy as np
import zstandard

ROW = np.dtype([('orig', '<u8'), ('osz', '<u4'), ('dsz', '<u4'), ('at', '<u8'), ('len', '<u4'), ('codec', 'u1'), ('flags', 'u1'), ('shift', 'u1'), ('x', 'u1')])
BLOCKS = np.dtype([('at', '<u8'), ('len', '<u4'), ('dsz', '<u4')])
RAW, XZ, DROPPED, BLOCK, CHUNKED, MOVIE, ABSENT, ZSTD = range(8)
LOSSY, REPLACED = 1, 8
SHIFT, PIECE = 18, 64 << 20
STORED, DEFLATE, XZ_CHUNK, ZSTD_CHUNK = range(4)
KEPT = ('n film', 'around films', 'n never shown')         # what swap.py and the app read in a marker


def read_pack(path):
    with open(path, 'rb') as f:
        magic, version, size, n, nb, et, bt, tt = struct.unpack('<4sIQIIQQQ', f.read(48))
        if magic != b'GPK2' or version not in (2, 3) or tt:
            raise SystemExit(f'{path}: not a pack this tool can take (a GPK2 without a texture table)')
        f.seek(et); rows = np.frombuffer(f.read(32 * n), ROW)
        f.seek(bt); blocks = np.frombuffer(f.read(16 * nb), BLOCKS)
    return version, size, rows, blocks


def smallest(data, method=None, packed=None):
    """(method, bytes) of one chunk: zstd, or what it was packed as, or as it is."""
    z = zstandard.ZstdCompressor(level=19).compress(data)
    best = (STORED, data) if packed is None else (method, packed)
    if packed is None:
        d = zlib.compress(data, 9, -15)
        if len(d) <= 0.97 * len(data):
            best = DEFLATE, d
    return (ZSTD_CHUNK, z) if len(z) < 0.985 * len(best[1]) else best


def join(chunks):
    return struct.pack(f'<{len(chunks)}I', *(len(b) | m << 30 for m, b in chunks)) + b''.join(b for _, b in chunks)


def unpack(method, b):
    if method == STORED: return b
    if method == DEFLATE: return zlib.decompress(b, -15)
    if method == XZ_CHUNK: return lzma.decompress(b)
    return zstandard.ZstdDecompressor().decompress(b, max_output_size=1 << 24)


def read_at(path, at, n):
    with open(path, 'rb') as f:
        f.seek(at); b = f.read(n)
    if len(b) != n:
        raise IOError(f'{path}: short read at {at}')
    return b


def work(job):
    """The stored form of one payload: (bytes, codec, shift, CRC-32 of the content or None)"""
    kind, path, at, n, *more = job
    b = read_at(path, at, n)
    if kind == 'copy':
        return b, None, None, None
    if kind == 'chunks':                                    # a CHUNKED payload of the pack: each chunk again
        dsz, shift = more
        size, out = 1 << shift, []
        words = struct.unpack_from(f'<{(dsz + size - 1) // size}I', b); at = 4 * len(words)
        for k, w in enumerate(words):
            q = b[at:at + (w & 0x3FFFFFFF)]; at += len(q); data = unpack(w >> 30, q)
            if len(data) != min(size, dsz - k * size):
                raise IOError(f'{path}: a chunk of another size')
            out.append(smallest(data, w >> 30, q))
        return join(out), CHUNKED, shift, None
    out = [smallest(b[o:o + (1 << SHIFT)]) for o in range(0, n, 1 << SHIFT)]
    if kind == 'plain' and all(m == STORED for m, _ in out):
        return b, RAW, 0, None
    return join(out), CHUNKED, SHIFT, zlib.crc32(b) if kind == 'awc' else None


def new_files(folders):
    """{original offset: (original size, path, new size)} from the encoder's manifests"""
    out = {}
    for d in folders:
        for line in open(os.path.join(d, 'manifest.jsonl')):
            r = json.loads(line)
            if 'error' in r:
                raise SystemExit(f'{d}: the encoder failed at {r["offset"]}: {r["error"]}')
            if r.get('file'):
                p = os.path.join(d, r['file'])
                if os.path.getsize(p) != r['new_size'] or r['new_size'] > r['size']:
                    raise SystemExit(f'{p}: not the size its manifest says')
                out[r['offset']] = (r['size'], p, r['new_size'])
    return out


def plan(rows, repl, src, orig):
    """(rows to be, payloads to make): a row is [orig, osz, dsz, codec, flags, shift, payload]; codec None: the payload's maker says."""
    out, jobs, seen = [], [], {}

    def payload(key, job):
        if key not in seen:
            seen[key] = len(jobs); jobs.append(job)
        return seen[key]

    def plain(a, b):
        while a < b:
            n = min(PIECE, b - a)
            out.append([a, n, n, None, 0, None, payload(('orig', a), ('plain', orig, a, n))]); a += n

    want, k, pos = sorted(repl), 0, 0                       # pos: up to here the original is accounted for
    for r in rows:
        lo, osz, dsz, at, ln, codec, flags, shift = (int(r[f]) for f in ('orig', 'osz', 'dsz', 'at', 'len', 'codec', 'flags', 'shift'))
        hi = lo + osz
        if not osz:
            continue
        free = codec in (RAW, CHUNKED) and not flags
        if pos > lo and not free or k < len(want) and want[k] < hi and not free:
            raise SystemExit(f'a new sound file reaches into a row at {lo} that is not plain')
        if pos >= hi:                                       # wholly inside a new file
            continue
        if pos <= lo and not (k < len(want) and want[k] < hi):
            if codec == BLOCK: out.append([lo, osz, dsz, BLOCK, flags, shift, (at, ln)])
            elif codec in (DROPPED, ABSENT): out.append([lo, osz, dsz, codec, flags, shift, (at, ln)])
            elif codec == CHUNKED: out.append([lo, osz, dsz, None, flags, None, payload(('pack', at, ln), ('chunks', src, at, ln, dsz, shift))])
            else: out.append([lo, osz, dsz, codec, flags, shift, payload(('pack', at, ln), ('copy', src, at, ln))])
            pos = hi
            continue
        pos = max(pos, lo)
        while k < len(want) and want[k] < hi:
            a = want[k]; n, path, new = repl[a]; k += 1
            if a < pos:
                raise SystemExit(f'two new sound files overlap at {a}')
            plain(pos, a)
            out.append([a, n, new, None, LOSSY | REPLACED, None, payload(('new', a), ('awc', path, 0, new))])
            pos = a + n
        if pos < hi:
            plain(pos, hi); pos = hi
    if k < len(want):
        raise SystemExit('a new sound file lies behind the end of the archive')
    at = 0
    for r in out:
        if r[0] != at:
            raise SystemExit(f'the rows leave a hole at {at}')
        at += r[1]
    return out, jobs


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('src'); ap.add_argument('orig'); ap.add_argument('out')
    ap.add_argument('--awc', action='append', default=[]); ap.add_argument('--jobs', type=int, default=4); ap.add_argument('--seconds', type=float, default=0)
    a = ap.parse_args(); t0 = time.time()
    if os.path.exists(a.out):
        raise SystemExit(f'{a.out} is there already')
    version, size, rows, blocks = read_pack(a.src)
    if os.path.getsize(a.orig) != size:
        raise SystemExit('the pack is of another original')
    repl = new_files(a.awc); out, jobs = plan(rows, repl, a.src, a.orig)
    if out[-1][0] + out[-1][1] != size:
        raise SystemExit('the rows do not reach the end of the original')
    jobs += [('copy', a.src, int(b['at']), int(b['len'])) for b in blocks]
    # what a run that was stopped had made: only for the same input, and only what its journal says is on the disk
    st = os.stat(a.src); key = json.dumps([st.st_size, st.st_mtime_ns, len(jobs), zlib.crc32(json.dumps(sorted((k, v[0], v[2], os.stat(v[1]).st_mtime_ns) for k, v in repl.items())).encode())])
    part, journal, done, at = a.out + '.part', a.out + '.journal', [], 48
    if os.path.exists(journal) and os.path.exists(part):
        lines = open(journal).read().split('\n')[:-1]
        if lines and lines[0] == key:
            for l in lines[1:]:
                j = json.loads(l)
                if j[0] + j[1] > os.path.getsize(part): break
                done.append(j); at = j[0] + j[1]
        else:
            raise SystemExit(f'{journal} is of another run: move it away')
    os.makedirs(os.path.dirname(os.path.abspath(a.out)), exist_ok=True)
    had = len(done)
    with open(part, 'r+b' if done else 'wb') as f, open(journal, 'w') as g, mp.Pool(a.jobs) as pool:
        g.write(key + '\n' + ''.join(json.dumps(j) + '\n' for j in done)); g.flush()
        if not done: f.write(bytes(48))
        f.truncate(at); f.seek(at); waiting = []; left = iter(jobs[had:]); shown = time.time(); more = True
        while True:
            while more and len(waiting) < 8 * a.jobs and not (a.seconds and time.time() - t0 > a.seconds):
                group, n = [], 0
                for j in left:
                    group.append(j); n += j[3]
                    if n > 4 << 20 or len(group) >= 2000: break
                if not group: more = False; break
                waiting.append(pool.apply_async(many, (group,)))
            if not waiting: break
            fresh = []
            for b, codec, shift, crc in waiting.pop(0).get():
                f.write(b); fresh.append([at, len(b), codec, shift, crc]); at += len(b)
            f.flush(); os.fsync(f.fileno()); g.write(''.join(json.dumps(j) + '\n' for j in fresh)); g.flush(); done += fresh
            if time.time() - shown > 60: shown = time.time(); print(f'{len(done)} of {len(jobs)} payloads, {at / 1e9:.2f} GB, {shown - t0:.0f} s', flush=True)
    if len(done) < len(jobs):
        print(f'NOT FINISHED: {len(done)} of {len(jobs)} payloads; the same command goes on'); sys.exit(3)
    table = np.zeros(len(out), ROW)
    for i, (lo, osz, dsz, codec, flags, shift, p) in enumerate(out):
        w, n = p if isinstance(p, tuple) else done[p][:2]
        if codec is None: codec, shift = done[p][2:4]
        table[i] = (lo, osz, 0 if codec == RAW else dsz, w, n, codec, flags, shift, 0)
    new_blocks = blocks.copy(); new_blocks['at'] = [j[0] for j in done[len(jobs) - len(blocks):]]
    with open(part, 'r+b') as f:
        f.seek(at); f.write(table.tobytes()); f.write(new_blocks.tobytes()); f.truncate()
        f.seek(0); f.write(struct.pack('<4sIQIIQQQ', b'GPK2', version, size, len(table), len(new_blocks), at, at + 32 * len(table), 0)); f.flush(); os.fsync(f.fileno())
    with open(a.out + '.new.cmd', 'w', newline='\n') as f:
        for lo, osz, dsz, codec, flags, shift, p in out:
            if flags & REPLACED and lo in repl:
                c, q = done[p][4], osz - dsz
                while q: n = min(q, 1 << 20); c = zlib.crc32(bytes(n), c); q -= n
                f.write(f'crc {lo} {osz} {c}\n')
    old = json.load(open(a.src + '.done')) if os.path.exists(a.src + '.done') else {}
    n = os.path.getsize(part); os.replace(part, a.out); os.remove(journal)
    marker = {k: old[k] for k in KEPT if k in old} | {'original': size, 'pack': n, 'entries': len(table), 'n sound again': len(repl), 'before': st.st_size,
                                                         'n CPU ms': old.get('n CPU ms', 0)}  # (with this swap.py asks for an app that reads zstd)
    with open(a.out + '.done.tmp', 'w') as f: json.dump(marker, f)
    os.replace(a.out + '.done.tmp', a.out + '.done')
    print(f'{a.out}: {st.st_size / 1e9:.3f} -> {n / 1e9:.3f} GB, {len(repl)} new sound files, {len(table)} rows (before {len(rows)}), {time.time() - t0:.0f} s')


def many(group):
    return [work(j) for j in group]


if __name__ == '__main__':
    main()
