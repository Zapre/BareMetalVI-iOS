#!/usr/bin/env python3
"""Makes a complete GPK2 pack that is cheap to read on the phone from a finished one that is small but slow.

  repack.py PACK ORIGINAL OUT [--hot LIST] [--plain LIST] [--never LIST] [--films LIST] [--exact all|tops|LIST ...] [--fast all|exact]
            [--ready DUMP.exe [--slow]] [--solid KiB] [--jobs N] [--from BYTE] [--mb N]

PACK holds the whole archive (no ABSENT row) and was checked against ORIGINAL; neither is written. What changes:

- **2 MiB solid blocks go.** One small request unpacked the whole block. Streams of up to half of `--solid` KiB (256)
  share blocks of that size, larger ones are payloads of their own (xz, as in PACK).
- **Streams in LIST --hot** (what recorded runs asked for) become zstd: about a tenth of xz's work to unpack.
  Small ones have a dictionary their neighbours share, where that pays.
- **Streams in LIST --plain** (what recorded runs read without unpacking) keep the original's bytes (RAW).
- **Streams in LIST --never** (texture levels the host never shows) are answered with 16 zero bytes.
- **Films in LIST --films** (`<archive> <offset> <length>`) keep their first 64 KB and are zeros after it: only for films
  the app plays from another file.
- Every stream the builder had not checked (flag 4) is: libdeflate 12 must give the original's bytes back, or the
  original's bytes are what is stored.
- **Texture streams of --exact** (`all`; `tops`: the levels PACK would rebuild; a LIST; `shut`: a LIST's textures as a
  whole, see `whole_textures`) are the original's again wherever PACK holds them reduced or not at all: zstd, or the original's own
  bytes where that is not smaller, was packed otherwise than by zlib, or would not come back.
- `--ready DUMP.exe`: a level PACK would rebuild at every read, and --exact does not bring back, is stored as it comes out (zstd, LOSSY):
  the same picture, without the rebuilding (5 to 200 ms each). Only zlib streams: the app takes BCPack ones only as they were.
  With `--slow` only the BC7 ones.
- `--fast all` stores everything small as zstd, not only LIST --hot; `--fast exact` what --exact brought back.
  `--solid 0`: no blocks; every stream lies alone.
- A payload the pack has already is stored once; its rows point at the same bytes.
- All other payloads are taken over as they are, byte for byte.

A LIST is a text file: `<archive> <offset>` per line, the archive's path in the game folder in lower case.
Slices go to worker processes; OUT.part and OUT.journal let a stopped run go on where it was. OUT and OUT.done
(the reader needs it) appear last. Needs numpy, zstandard and a libdeflate DLL (LIBDEFLATE).
`--from`/`--mb` pack a part of the archive as a sparse pack (the rest ABSENT): for samples."""
import argparse, bisect, collections, ctypes, hashlib, json, lzma, multiprocessing as mp, os, struct, subprocess, sys, time, zlib
import numpy as np
import zstandard as zs
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import prdx

HEAD, ROW, BLK = struct.Struct('<4sIQIIQQQ'), struct.Struct('<QIIQIBBBx'), struct.Struct('<QII')
RAW, XZ, DROPPED, BLOCK, CHUNKED, MOVIE, ABSENT = range(7)
LOSSY, PRDX, UNVERIFIED, REPLACED = 1, 2, 4, 8
SMALL, GROUP, DICT = 256 << 10, 4 << 20, 64 << 10
FAST, READY, SLOW = '', None, None
SOLID = 256 << 10
SLICE, TOUCH, FILM_HEAD = 32 << 20, 16, 64 << 10
ROWS = np.dtype([('orig', '<u8'), ('osz', '<u4'), ('dsz', '<u4'), ('at', '<u8'), ('len', '<u4'), ('codec', 'u1'), ('flags', 'u1'), ('shift', 'u1'), ('x', 'u1')])
BLOCKS = np.dtype([('at', '<u8'), ('len', '<u4'), ('dsz', '<u4')])


class Base:
    def __init__(self, path):
        self.f = open(path, 'rb')
        magic, version, self.size, n, nb, et, bt, tt = HEAD.unpack(self.f.read(48))
        if magic != b'GPK2' or version != 2:
            raise SystemExit(f'{path}: not a GPK2 pack')
        self.rows = np.frombuffer(self.at(et, 32 * n), ROWS)
        self.blocks = np.frombuffer(self.at(bt, 16 * nb), BLOCKS)
        self.tex = b''
        if tt:
            self.f.seek(tt)
            self.tex = self.f.read()

    def at(self, off, n):
        self.f.seek(off)
        b = self.f.read(n)
        if len(b) != n:
            raise IOError('short read')
        return b


def xz(x):
    d = 4096
    while d < len(x):
        d <<= 1
    return lzma.compress(x, lzma.FORMAT_XZ, lzma.CHECK_NONE, filters=[dict(id=lzma.FILTER_LZMA2, preset=9, lc=0, lp=3, pb=3, dict_size=d)])


def zstd(x, d=None):
    if d is not None:
        return zs.ZstdCompressor(level=19, dict_data=d, write_content_size=False, write_checksum=False, write_dict_id=False).compress(x)
    p = zs.ZstdCompressionParameters.from_level(19, source_size=max(len(x), 1), write_content_size=0, write_checksum=0, write_dict_id=0)
    return zs.ZstdCompressor(compression_params=p).compress(x)


def dictionary(xs):
    """64 KB that the streams `xs` have in common, or None."""
    if len(xs) < 8 or sum(map(len, xs)) < 6 * DICT:
        return None
    parts = [x[i:i + 16384] for x in xs for i in range(0, len(x), 16384)]
    try:
        return zs.train_dictionary(DICT, parts, level=19, k=512, d=8, f=20, accel=2, split_point=1.0, steps=1, threads=0)
    except zs.ZstdError:
        return None


_deflate = None


def deflate(x):
    global _deflate
    if _deflate is None:
        lib = ctypes.CDLL(os.environ.get('LIBDEFLATE', __import__('os').path.join(__import__('os').path.dirname(__import__('os').path.abspath(__file__)), '..', 'bin', 'libdeflate.dll')))
        lib.libdeflate_alloc_compressor.restype = ctypes.c_void_p
        lib.libdeflate_zlib_compress.restype = ctypes.c_size_t
        lib.libdeflate_zlib_compress.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_size_t, ctypes.c_void_p, ctypes.c_size_t]
        _deflate = lib, lib.libdeflate_alloc_compressor(12)
    lib, c = _deflate
    out = ctypes.create_string_buffer(len(x) + len(x) // 1000 + 1024)
    n = lib.libdeflate_zlib_compress(c, x, len(x), out, len(out))
    return out.raw[:n]


class Out:
    """One slice's result: rows and blocks with places relative to the slice, and the bytes."""

    def __init__(self):
        self.rows, self.blocks, self.data, self.n, self.named, self.st = [], [], [], 0, [], collections.Counter()
        self.marks = []

    def put(self, b):
        at = self.n
        self.data.append(b)
        self.n += len(b)
        return at

    def row(self, r, dsz, at, ln, codec, flags=0, shift=0):
        self.rows.append((int(r['orig']), int(r['osz']), dsz, at, ln, codec, flags, shift))

    def payload(self, r, size, stored, flags, kind):
        at = self.put(stored)
        if len(stored) >= 4096 and stored[:4] != b'GPKD':  # (which names a block by a number that changes)
            self.marks.append((at, len(stored), hashlib.sha256(stored).hexdigest()))
        self.row(r, size, at, len(stored), XZ, flags)
        self.st['n ' + kind] += 1
        self.st[kind] += len(stored)


def cold(o, group):
    """Streams [(row, decoded, flags)] that lie together: xz, the smaller ones in blocks of at most SOLID bytes."""
    run, n = [], 0

    def close():
        nonlocal run, n
        if len(run) == 1:
            r, x, flags = run[0]
            o.payload(r, len(x), xz(x), flags, 'xz')
        elif run:
            k, at, s = len(o.blocks), 0, xz(b''.join(x for _, x, _ in run))
            o.blocks.append((o.put(s), len(s), n))
            o.st['n solid'] += len(run)
            o.st['solid'] += len(s)
            for r, x, flags in run:
                o.row(r, len(x), k, at, BLOCK, flags)
                at += len(x)
        run, n = [], 0
    for g in group:
        if run and n + len(g[1]) > SOLID:
            close()
        run.append(g)
        n += len(g[1])
    close()


def hot(o, group):
    """The same for streams every run asks for: zstd, with a dictionary where that pays."""
    alone, d = [zstd(x) for _, x, _ in group], dictionary([x for _, x, _ in group])
    if d:
        dx, named = (zstd if FAST else xz)(d.as_bytes()), [zstd(x, d) for _, x, _ in group]  # (xz: 3 ms before the first of them)
        if sum(min(len(a), len(n) + 8) for a, n in zip(alone, named)) + len(dx) < sum(map(len, alone)):
            k = len(o.blocks)
            o.blocks.append((o.put(dx), len(dx), len(d.as_bytes())))
            o.st['dictionary'] += len(dx)
        else:
            d = None
    for i, (r, x, flags) in enumerate(group):
        if d and len(named[i]) + 8 < len(alone[i]):
            o.named.append(o.n + 4)
            o.payload(r, len(x), b'GPKD' + struct.pack('<I', k) + named[i], flags, 'zstd+dict')
        else:
            o.payload(r, len(x), alone[i], flags, 'zstd')


def chunked(x):
    """`x` as the payload of a CHUNKED row, and its shift: 1 MiB chunks, each xz or as it is."""
    parts = []
    for i in range(0, len(x), 1 << 20):
        c = x[i:i + (1 << 20)]
        z = xz(c)
        parts.append((2 << 30 | len(z), z) if len(z) < 0.98 * len(c) else (len(c), c))
    return b''.join(struct.pack('<I', w) for w, _ in parts) + b''.join(z for _, z in parts), 20


def without_films(o, r, films, f):
    """Row `r` in pieces: what lies in a film of the list keeps the film's first 64 KB, the rest is packed again."""
    at, end = int(r['orig']), int(r['orig']) + int(r['osz'])
    for lo, hi in films:
        if lo >= end or hi <= at:
            continue
        for a, b, have in ((at, max(lo, at), None), (max(lo, at), min(hi, end), lo + FILM_HEAD)):
            if a == b:
                continue
            f.seek(a)
            x = f.read(b - a if have is None else max(0, min(have, b) - a))
            z, shift = chunked(x)
            o.rows.append((a, b - a, len(x), o.put(z), len(z), CHUNKED, 0 if have is None else REPLACED | LOSSY, shift))
            o.st['n film' if have else 'around films'] += 1 if have else len(z)
        at = min(hi, end)
    if at < end:
        f.seek(at)
        z, shift = chunked(f.read(end - at))
        o.rows.append((at, end - at, end - at, o.put(z), len(z), CHUNKED, 0, shift))
        o.st['around films'] += len(z)


def work(job):
    lo, hi = job
    b, f, asked, plain, never, films, own, exact, zlibbed = STATE
    o, group, begun = Out(), [], time.process_time()
    kept = [None, None]

    def flush():
        if group:
            for form, want in ((hot, True), (cold, False)):
                part = [g[:3] for g in group if g[3] == want]
                if part:
                    form(o, part)
            group.clear()

    made = {}
    if READY:
        want = [int(q['orig']) for q in b.rows[lo:hi] if q['codec'] == DROPPED and int(q['orig']) not in never and int(q['orig']) not in own
                and int(q['orig']) not in exact and not exact & {'all', 'tops'} and zlibbed(int(q['orig'])) and (SLOW is None or int(q['orig']) in SLOW)]
        made = rebuilt(b.f.name, want)
    for i in range(lo, hi):
        r = b.rows[i]
        off, osz, dsz, codec, flags = int(r['orig']), int(r['osz']), int(r['dsz']), int(r['codec']), int(r['flags'])
        if off in never:
            o.row(r, TOUCH, 0, 0, DROPPED, LOSSY)
            o.st['n never shown'] += 1
            continue
        if (off in exact or 'all' in exact or codec == DROPPED and 'tops' in exact) and (codec == DROPPED or flags & LOSSY):
            f.seek(off)
            original = f.read(osz)
            x = inflated(original) if zlibbed(off) else None
            if x is None or off in plain or codec != DROPPED and len(x) != dsz or deflate(x) != original:
                o.row(r, 0, o.put(original), osz, RAW)
                o.st['n exact as it was'] += 1
                o.st['exact as it was'] += osz
                continue
            o.st['n exact'] += 1
            quick = off in asked or FAST in ('all', 'exact')
            if len(x) <= (SMALL if quick else SOLID // 2):
                if group and (sum(len(g[1]) for g in group) + len(x) > GROUP):
                    flush()
                group.append((r, x, 0, quick))
            else:
                z = zstd(x) if quick else xz(x)
                if len(z) < osz:
                    o.payload(r, len(x), z, 0, 'zstd' if quick else 'xz')
                else:
                    o.row(r, 0, o.put(original), osz, RAW)
            continue
        if off in made:
            y = made.pop(off)
            if len(y) != dsz:
                raise ValueError(f'{off:#x}: rebuilt size')
            o.payload(r, dsz, zstd(y), LOSSY, 'ready')
            continue
        if codec not in (XZ, BLOCK):
            if films and codec in (RAW, CHUNKED, MOVIE):
                k = bisect.bisect_right(films, (off, 1 << 63))
                near = [x for x in films[max(k - 1, 0):] if x[0] < off + osz and x[1] > off]
                if near:
                    without_films(o, r, near, f)
                    continue
            if codec == DROPPED and off in own:
                f.seek(off)
                o.row(r, 0, o.put(f.read(osz)), osz, RAW)
                o.st['n own top level'] += 1
            elif codec == DROPPED:
                o.row(r, dsz, 0, 0, DROPPED, flags)
            else:
                s = b.at(int(r['at']), int(r['len'])) if codec != ABSENT else b''
                o.row(r, dsz, o.put(s), len(s), codec, flags, int(r['shift']))
                o.st['other'] += len(s)
            continue
        original = None
        if off in plain:
            f.seek(off)
            s = f.read(osz)
            o.row(r, 0, o.put(s), osz, RAW)
            o.st['plain'] += osz
            continue
        quick = off in asked or FAST == 'all'
        if codec == XZ and not quick and not flags & UNVERIFIED and dsz > SOLID // 2:
            s = b.at(int(r['at']), int(r['len']))
            o.payload(r, dsz, s, flags, 'taken over')
            continue
        if codec == XZ:
            s = b.at(int(r['at']), int(r['len']))
            x = lzma.decompress(s)
        else:
            if kept[0] != int(r['at']):
                q = b.blocks[int(r['at'])]
                kept[:] = int(r['at']), lzma.decompress(b.at(int(q['at']), int(q['len'])))
            x, s = kept[1][int(r['len']):int(r['len']) + dsz], None
        if len(x) != dsz:
            raise ValueError(f'{off:#x}: decoded size')
        if flags & UNVERIFIED and not flags & LOSSY:
            y = prdx.inverse(x) if flags & PRDX else x
            f.seek(off)
            original = f.read(osz)
            if deflate(y) != original:
                o.row(r, 0, o.put(original), osz, RAW)
                o.st['n not rebuilt'] += 1
                o.st['not rebuilt'] += osz
                continue
            flags &= ~UNVERIFIED
        if dsz <= (SMALL if quick else SOLID // 2):
            if flags & PRDX:
                x, flags = prdx.inverse(x), flags & ~PRDX
            if group and (sum(len(g[1]) for g in group) + dsz > GROUP):
                flush()
            group.append((r, x, flags, quick))
        elif quick:
            if flags & PRDX:
                x, flags = prdx.inverse(x), flags & ~PRDX
            z = zstd(x)
            if s is None or len(z) * 0.6 < len(s):
                o.payload(r, dsz, z, flags, 'zstd')
            else:
                o.payload(r, dsz, s, int(r['flags']) & ~UNVERIFIED, 'xz')
        else:
            s = s or xz(x)
            o.payload(r, dsz, s, flags, 'taken over')
    flush()
    o.rows.sort()
    o.st['n CPU ms'] = int(1000 * (time.process_time() - begun))
    return np.array(o.rows, ROWS_IN).tobytes(), o.blocks, b''.join(o.data), o.named, dict(o.st), o.marks


ROWS_IN = np.dtype([('orig', '<u8'), ('osz', '<u4'), ('dsz', '<u4'), ('at', '<u8'), ('len', '<u4'), ('codec', 'u1'), ('flags', 'u1'), ('shift', 'u1')])


def once(data, marks, end, held):
    """A slice's bytes without the payloads the pack has already (`held`: their digest -> place), the function from a
    place in the slice to one in the pack, and the new payloads. A shared payload is unpacked by each of its rows."""
    parts, cuts, at, gone, new = [], [(0, 0)], 0, 0, []
    twice = {}
    for lo, n, digest in marks:
        if digest in held:
            twice[lo] = held[digest]
            parts.append(data[at:lo])
            at, gone = lo + n, gone + n
            cuts.append((at, gone))
        else:
            held[digest] = end + lo - gone
            new.append((digest, held[digest]))
    parts.append(data[at:])
    starts = [c[0] for c in cuts]
    return b''.join(parts), lambda x: twice[x] if x in twice else end + x - cuts[bisect.bisect_right(starts, x) - 1][1], new, gone


def tops_of(tex, formats):
    """The levels to be rebuilt of the textures with these DXGI formats."""
    found, at = set(), 8
    for _ in range(struct.unpack_from('<I', tex, 4)[0] if tex else 0):
        head = struct.unpack_from('<10I', tex, at)
        at += 40 + (16 if head[8] == 0 else 0) + head[8] * (20 if tex[:4] == b'TEX2' else 12)
        if head[4] in formats:
            found.update(struct.unpack_from('<Q', tex, at + 12 * k)[0] for k in range(head[9]))
        at += 12 * head[9]
    return frozenset(found)


def rebuilt(pack, want):
    """What the app's own reader makes of the levels `want` of PACK: {offset: bytes}."""
    if not want:
        return {}
    got = subprocess.run([READY, pack], input='\n'.join(map(str, want)).encode(), stdout=subprocess.PIPE, check=True)
    out, at = {}, 0
    for x in want:
        n, = struct.unpack_from('<I', got.stdout, at)
        out[x] = got.stdout[at + 4:at + 4 + n]
        at += 4 + n
    if at != len(got.stdout):
        raise ValueError('the rebuilt levels do not add up')
    return out


def inflated(s):
    try:
        z = zlib.decompressobj()
        x = z.decompress(s)
        return x if z.eof and not z.unused_data else None
    except zlib.error:
        return None


def zlib_streams(f):
    """Which streams of the original .ttpf (RDS5) are zlib: a function of the offset. The others are BCPack or plain, and the
    app only takes those as the original has them."""
    f.seek(0)
    magic, n = struct.unpack('<4sI', f.read(8))
    if magic != b'RDS5':
        raise SystemExit('--exact is for texture archives')
    f.seek(16)
    v = np.frombuffer(f.read(8 * n), '<u8')
    at = ((v & 0x3FFFFFF) * 256)[((v >> 26) & 15) == 8]
    return frozenset(at.tolist()).__contains__


def start(pack, original, hot, plain, never, films, solid, exact, fast, ready, slow):
    global STATE, SOLID, FAST, READY, SLOW
    SOLID, FAST, READY = solid, fast, ready
    if os.name == 'nt':
        ctypes.windll.kernel32.SetPriorityClass(ctypes.c_void_p(-1), 0x4000)  # below normal
    b = Base(pack)
    SLOW = tops_of(b.tex, (97, 98, 99)) if slow else None
    f = open(original, 'rb')
    STATE = b, f, hot, plain, never, films, beside_plain(b.tex, plain), exact, zlib_streams(f) if exact or ready else None


def offsets(path, name):
    if not path:
        return frozenset()
    with open(path, encoding='utf-8') as f:
        return frozenset(int(l.rsplit(' ', 1)[1]) for l in f if l.rsplit(' ', 1)[0] == name)


def beside_plain(tex, plain):
    """Top levels the app would build from a level 1 that is kept as the original has it (`plain`), while the source pack
    holds that level 1 altered: they would come out unlike the source pack's. There are few: the original's own go in."""
    found, at = set(), 8
    for _ in range(struct.unpack_from('<I', tex, 4)[0] if tex and plain else 0):
        n1, n0 = struct.unpack_from('<2I', tex, at + 32)
        at += 40 + (16 if n1 == 0 else 0)
        step = 20 if tex[:4] == b'TEX2' else 12
        near = any(struct.unpack_from('<Q', tex, at + step * k)[0] in plain for k in range(n1))
        at += n1 * step
        if near:
            found.update(struct.unpack_from('<Q', tex, at + 12 * k)[0] for k in range(n0))
        at += 12 * n0
    return frozenset(found)


def whole_textures(tex, chosen, never):
    """`chosen` streams and what hangs on them: a top level PACK rebuilds from a level 1 that comes back exact comes back
    itself (else it would be neither the original's nor PACK's), and a chosen top brings its level 1."""
    chosen, at = set(chosen), 8
    for _ in range(struct.unpack_from('<I', tex, 4)[0] if tex else 0):
        n1, n0 = struct.unpack_from('<2I', tex, at + 32)
        at += 40 + (16 if n1 == 0 else 0)
        step = 20 if tex[:4] == b'TEX2' else 12
        one = [struct.unpack_from('<Q', tex, at + step * k)[0] for k in range(n1)]
        at += n1 * step
        top = [struct.unpack_from('<Q', tex, at + 12 * k)[0] for k in range(n0)]
        at += 12 * n0
        if any(x in chosen for x in one + top) and not all(x in never for x in top):
            chosen.update(one + top)
    return frozenset(chosen - never)


def textures(tex, never, copy, there=frozenset()):
    """The texture table without the levels never shown (one 4x4 stand-in answers for them all), its half copies moved."""
    if not tex and not never:
        return b''
    rows, gone = [], sorted(never)
    if tex:
        v2, at = tex[:4] == b'TEX2', 8
        for _ in range(struct.unpack_from('<I', tex, 4)[0]):
            head = struct.unpack_from('<10I', tex, at)
            n1, n0 = head[8], head[9]
            at += 40
            half = b''
            if n1 == 0:
                half = tex[at:at + 16]
                at += 16
            level1 = tex[at:at + 20 * n1] if v2 else b''.join(tex[at + 12 * k:at + 12 * k + 12] + struct.pack('<II', 0, 8) for k in range(n1))
            at += n1 * (20 if v2 else 12)
            left = [s for s in struct.iter_unpack('<QI', tex[at:at + 12 * n0]) if s[0] not in never and s[0] not in there]
            at += 12 * n0
            if left:
                if half:
                    h, ln, d = struct.unpack('<QII', half)
                    half = struct.pack('<QII', copy(h, ln), ln, d)
                rows.append(struct.pack('<10I', *head[:9], len(left)) + half + level1 + b''.join(struct.pack('<QI', *s) for s in left))
    if gone:
        s = lzma.compress(bytes(8), format=lzma.FORMAT_XZ, check=lzma.CHECK_NONE, filters=[dict(id=lzma.FILTER_LZMA2, preset=6, dict_size=4096)])
        rows.append(struct.pack('<10IQII', 4, 4, 1, 1, 71, 1, 0, 1, 0, len(gone), copy(None, s), len(s), 8) + b''.join(struct.pack('<QI', g, 0) for g in gone))
    return b'TEX2' + struct.pack('<I', len(rows)) + b''.join(rows)


def main():
    a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    a.add_argument('pack'); a.add_argument('original'); a.add_argument('out')
    a.add_argument('--name', help="the archive's name in the lists (else its path below the game folder)")
    a.add_argument('--hot'); a.add_argument('--plain'); a.add_argument('--never'); a.add_argument('--films')
    a.add_argument('--exact', nargs='*', default=[]); a.add_argument('--fast', default='', choices=('', 'all', 'exact')); a.add_argument('--ready'); a.add_argument('--slow', action='store_true', help='--ready for BC7 textures only: these take 26 to 500 ms, the others 1 to 24')
    a.add_argument('--solid', type=int, default=256, help='KiB of small streams packed as one block (they unpack together)')
    a.add_argument('--jobs', type=int, default=2)
    a.add_argument('--from', dest='first', type=int, default=0); a.add_argument('--mb', type=float)
    a = a.parse_args()
    t0 = time.time()
    if os.path.exists(a.out):
        raise SystemExit(f'{a.out} exists')
    os.makedirs(os.path.dirname(os.path.abspath(a.out)), exist_ok=True)
    name = (a.name or os.path.abspath(a.original).replace('\\', '/').split('/GTA-VI/')[-1]).lower()
    asked, plain, never = (offsets(p, name) for p in (a.hot, a.plain, a.never))
    films = []
    if a.films:
        with open(a.films, encoding='utf-8') as g:
            films = sorted((int(l[1]), int(l[1]) + int(l[2])) for l in (l.rsplit(' ', 2) for l in g) if l[0] == name)
    b = Base(a.pack)
    if b.size != os.path.getsize(a.original):
        raise SystemExit('the pack is of another original')
    if (b.rows['codec'] == ABSENT).any():
        raise SystemExit('the pack does not hold the whole archive')
    orig = b.rows['orig'].astype('i8')
    never &= frozenset(orig.tolist())
    if b.tex:
        # a BCPack level 1 stream and every stream the table names stays an entry of its own: they are, already
        plain = plain - never
    exact = set()
    for x in a.exact:
        exact |= {x} if x in ('all', 'tops') else whole_textures(b.tex, offsets(x, name), never)
    exact = frozenset(exact)
    lo, hi = 0, len(b.rows)
    if a.mb:
        lo = int(np.searchsorted(orig, a.first))
        hi = min(len(orig), int(np.searchsorted(orig, orig[lo] + int(a.mb * 1e6))))
    cuts, base = [lo], orig[lo]
    for i in range(lo + 1, hi):
        if orig[i] - base >= SLICE:
            cuts.append(i)
            base = orig[i]
    jobs = list(zip(cuts, cuts[1:] + [hi]))
    part, journal = a.out + '.part', a.out + '.journal'
    key = json.dumps([a.pack, os.path.getsize(a.pack), len(jobs), lo, hi, a.solid, len(asked), len(plain), len(never), len(films), len(exact), sorted(a.exact), a.fast, bool(a.ready), a.slow])
    st, blocks, done, end, held = collections.Counter(), [], 0, 48, {}
    if os.path.exists(journal) and os.path.exists(part) and os.path.exists(a.out + '.rows'):
        lines = open(journal, encoding='utf-8').read().split('\n')
        if lines[0] != key:
            raise SystemExit(f'{journal} is of another run')
        good = [json.loads(l) for l in lines[1:-1]]
        if good:
            done, end, rows_end = good[-1][:3]
            for g in good:
                blocks += [tuple(x) for x in g[3]]
                st.update(g[4])
                held.update(g[5])
        else:
            rows_end = 0
        with open(journal, 'r+b') as j:  # (a torn last line goes)
            j.truncate(len('\n'.join(lines[:1 + len(good)]).encode()) + 1)
        print(f'going on at slice {done} of {len(jobs)}', flush=True)
    else:
        rows_end = 0
        open(part, 'wb').write(bytes(48))
        open(a.out + '.rows', 'wb').close()
        open(journal, 'w', encoding='utf-8', newline='\n').write(key + '\n')
    with open(part, 'r+b') as o, open(a.out + '.rows', 'r+b') as rf, open(journal, 'a', encoding='utf-8', newline='\n') as j, \
            mp.Pool(max(1, min(a.jobs, len(jobs) - done)), start, (a.pack, a.original, asked, plain, never, films, a.solid << 10, exact, a.fast, a.ready, a.slow)) as pool:
        o.seek(end); o.truncate(); rf.seek(rows_end); rf.truncate()
        for k, (rows, bl, data, named, s, marks) in enumerate(pool.imap(work, jobs[done:]), done):
            data = bytearray(data)
            for q in named:
                struct.pack_into('<I', data, q, struct.unpack_from('<I', data, q)[0] + len(blocks))
            r = np.frombuffer(rows, ROWS_IN)
            w = np.zeros(len(r), ROWS)
            for c in ROWS_IN.names:
                w[c] = r[c]
            stored = np.isin(w['codec'], (RAW, XZ, CHUNKED, MOVIE))
            data, place, new, gone = once(data, marks, end, held)
            s['twice'] = gone
            w['at'][stored] = [place(int(x)) for x in w['at'][stored]]
            w['at'][w['codec'] == BLOCK] += len(blocks)
            bl = [(place(x), y, z) for x, y, z in bl]
            o.write(data); rf.write(w.tobytes()); o.flush(); rf.flush()
            end += len(data); rows_end += 32 * len(w); blocks += bl; st.update(s)
            j.write(json.dumps([k + 1, end, rows_end, bl, s, new]) + '\n'); j.flush()
            if k % 16 == 15 or k + 1 == len(jobs):
                print(f'{k + 1}/{len(jobs)} slices, {end / 1e9:.3f} GB, {time.time() - t0:.0f} s', flush=True)
        rf.seek(0)
        rows = rf.read()

        def copy(at, n):
            nonlocal end
            s = n if at is None else b.at(at, n)
            o.write(s)
            end += len(s)
            return end - len(s)
        w = np.frombuffer(rows, ROWS)
        there = frozenset(w['orig'][w['codec'] != DROPPED].tolist())  # (levels stored after all need no rebuilding)
        tex = textures(b.tex, never, copy, there)
        rows_n = len(rows) // 32
        if a.mb:
            ends = lambda x, y: ROW.pack(x, y, 0, 0, 0, ABSENT, 0, 0)
            split = lambda x, y: [(p, min(y, p + (1 << 30)) - p) for p in range(x, y, 1 << 30)]
            stop = int(orig[hi]) if hi < len(orig) else b.size
            before, after = split(0, int(orig[lo])), split(stop, b.size)
            rows = b''.join(ends(*x) for x in before) + rows + b''.join(ends(*x) for x in after)
            rows_n += len(before) + len(after)
        et = end; o.write(rows)
        bt = et + len(rows); o.write(b''.join(BLK.pack(*x) for x in blocks))
        tt = bt + 16 * len(blocks) if tex else 0; o.write(tex)
        size = o.tell()
        o.seek(0); o.write(HEAD.pack(b'GPK2', 2, b.size, rows_n, len(blocks), et, bt, tt))
        o.flush(); os.fsync(o.fileno())
    os.rename(part, a.out)
    was = int(b.size if not a.mb else orig[hi] - orig[lo] if hi < len(orig) else b.size - orig[lo])
    with open(a.out + '.done', 'w') as d:
        json.dump(dict(original=b.size, pack=size, entries=rows_n, of=was, **{k: int(v) for k, v in st.items()}), d)
    print(f'{name}: {was / 1e6:.1f} MB of the original -> {size / 1e6:.1f} MB, {time.time() - t0:.0f} s; '
          + ', '.join(f'{k} {v if k[:2] == "n " else round(v / 1e6, 1)}' for k, v in sorted(st.items())), flush=True)


if __name__ == '__main__':
    main()
