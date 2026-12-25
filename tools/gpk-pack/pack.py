#!/usr/bin/env python3
"""Makes the packs the iPhone app reads (GPK2) from your own copy of the game, without losing a byte of it.

  pack.py GAME OUT [--jobs N] [--only PART-OF-A-NAME ...] [--zero-bvh] [--dry]

Every .rpf and .ttpf under GAME becomes OUT/<same path>.gpk with a marker <same path>.gpk.done beside it; GAME is only read.
Finished packs are kept, a stopped run goes on after its last finished 256 MB. The whole game takes hours on many cores.
`repack.py` makes a set from these that costs the phone less to read; `gpk-check` proves both against the original.

What is stored: the zlib streams of the original, unpacked and packed again with xz, which is smaller. The original's own
bytes come back exactly, because they are what libdeflate at level 12 makes of the unpacked data; a stream for which that
does not hold is stored as it is. (Large streams are not tried here but marked, and `repack.py` tries them.) With --zero-bvh
the ready-made ray tracing structures in the `_bvh4` archives are stored as zeros: the app makes its own and never
reads them. That is the one thing that is left out, and only when you ask for it.

Every byte range of the original is one entry, in file order:
  codec 0  RAW      stored as is (headers, tables, gaps, streams libdeflate 12 does not make again)
  codec 1  XZ       a zlib stream as one xz stream of its unpacked bytes (large streams)
  codec 3  BLOCK    a zlib stream whose unpacked bytes sit in a solid xz block with its neighbours
Flags: 1 the bytes are not the original's (--zero-bvh), 2 a resource reordered by prdx.py, 4 not tried with libdeflate.

File: header 48 bytes: 'GPK2', u32 2, u64 original size, u32 entries, u32 blocks, u64 entry table, u64 block table, u64 0.
Entry 32 bytes: u64 original offset, u32 original size, u32 unpacked size, u64 where (stored offset; codec 3: block index),
u32 length (stored size; codec 3: offset in the block), u8 codec, u8 flags, u8[2] 0. Block 16 bytes: u64 stored offset,
u32 stored size, u32 unpacked size. xz streams: LZMA2, lc=0 lp=3 pb=3, no check (iOS unpacks them itself).

Needs numpy and a libdeflate DLL (LIBDEFLATE). The packs are the game's data: they stay with you, never in a repository.
"""
import argparse
import hashlib
import json
import lzma
import multiprocessing as mp
import os
import pickle
import struct
import sys
import time
import zlib

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import prdx

FILTERS = [{'id': lzma.FILTER_LZMA2, 'preset': 9, 'lc': 0, 'lp': 3, 'pb': 3, 'dict_size': 64 << 20}]
RAW_MAX = 256 << 20        # bytes per RAW entry (its sizes are u32)
VERIFY_MAX = 1 << 20       # unpacked streams this big are marked "not tried" (flag 4) instead of tried with libdeflate: the
                           # try costs half of the time, and repack.py makes it for every stream it finds marked
SMALL = 256 << 10          # decoded size below which a stream goes into a solid block
BLOCK = 2 << 20            # decoded bytes per solid block
REGION = 256 << 20         # one job's part of an archive


PRDX_LZMA = {'lc': 3, 'lp': 0, 'pb': 2}   # resources reordered by prdx.py are columns of bytes, not records of 8


def xz(data, props=None):
    # The dictionary is sized to the input: liblzma zeroes a hash table sized from dict_size on every call, so a
    # 64 MiB dictionary for a 20 KB entry cost 9x the time for identical output (and the decoder needs less memory).
    d = 4096
    while d < len(data) and d < FILTERS[0]['dict_size']:
        d <<= 1
    return lzma.compress(data, format=lzma.FORMAT_XZ, check=lzma.CHECK_NONE, filters=[dict(FILTERS[0], dict_size=d, **(props or {}))])


def deflate(x):
    import repack       # its binding of libdeflate at level 12 (needs zstandard too)
    return repack.deflate(x)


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
        unverified = not lossy and len(dec) >= VERIFY_MAX
        if not lossy and not unverified and deflate(dec) != raw:
            self.entries.append((off, n, 0, 0, raw, None, 0, 0))
            return
        fl = int(lossy) | (4 if unverified else 0)
        if prd:  # PRD0 resources: stored reordered when the transform applies (exactly reversible)
            x = prdx.forward(dec)
            if x is not None and prdx.inverse(x) == dec:  # round trip checked: a resource whose reordered form
                dec, fl = x, fl | 2                        # does not parse back the same way stays as it is
        if len(dec) >= SMALL:
            self.entries.append((off, n, len(dec), 1, xz(dec, PRDX_LZMA if fl & 2 else None), None, 0, fl))
        else:
            if self.cur_n + len(dec) > BLOCK:
                self.flush()
            self.entries.append((off, n, len(dec), 3, None, len(self.blocks), self.cur_n, fl))
            self.cur.append(dec); self.cur_n += len(dec)


def bvh_blob_zeroed(dec):
    """A ready-made ray tracing structure with its body as zeros, or None if `dec` is not of that shape: u64 end at
    +0x20, u64 size of the body at +0x28, the body at [0x100, end). The app makes its own structures."""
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
    path, lo, hi, bvh = args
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
    """The records of [items] of a .ttpf, one stream each."""
    path, items = args
    r = Region()
    with open(path, 'rb') as f:
        for off, n, csize, codec in items:
            f.seek(off)
            raw = f.read(n)
            dec = None
            if codec == 8 and csize <= n:
                z = zlib.decompressobj()
                try:
                    dec = z.decompress(raw[:csize])
                    dec = dec if z.eof and not z.unused_data else None
                except zlib.error:
                    dec = None
            if dec is None:
                r.entries.append((off, n, 0, 0, raw, None, 0, 0))
                continue
            r.stream(off, csize, dec, raw[:csize])
            if csize < n:
                r.entries.append((off + csize, n - csize, 0, 0, raw[csize:], None, 0, 0))
    r.flush()
    return r.entries, r.blocks


def ttpf_records(path):
    """(offset, bytes to the next record, compressed size, codec) of each record of a .ttpf, in file order."""
    size = os.path.getsize(path)
    with open(path, 'rb') as f:
        magic, count, _, _ = struct.unpack('<4sIII', f.read(16))
        if magic != b'RDS5':
            raise SystemExit(f'{path}: not a .ttpf this tool knows')
        recs = struct.unpack(f'<{count + 1}Q', f.read(8 * (count + 1)))
    offs = [(r & 0x3FFFFFF) * 256 for r in recs]
    out = []
    for j in range(count):
        off, nxt = offs[j], offs[j + 1] if j + 1 < count else size
        if off < nxt and off < size:
            out.append((off, min(nxt, size) - off, nxt - off - (recs[j] >> 52), recs[j] >> 26 & 15))
    return sorted(out)


class Writer:
    """The output file. `key` is what the output depends on. It keeps a journal beside the unfinished file
    (DST.part.journal): after each region, the file length, the position reached in the original and the rows
    and blocks added. A run that finds a journal with its own key continues after the last complete region
    (`self.resume` regions are done) and writes the same bytes an uninterrupted run would."""

    def __init__(self, dst, size, key):
        self.dst, self.size, self.key = dst, size, key
        self.rows, self.blocks, self.pos = [], [], 0
        self.resume = 0
        self.jpath = dst + '.part.journal'
        self.jrows = self.jblocks = 0
        state = self.load()
        if state:
            self.o = open(dst + '.part', 'r+b')
            self.o.truncate(state[1]); self.o.seek(state[1])
            self.resume, _, self.pos = state
            self.jrows, self.jblocks = len(self.rows), len(self.blocks)
            self.j = open(self.jpath, 'ab')
        else:
            self.o = open(dst + '.part', 'wb')
            self.o.write(bytes(48))
            self.j = open(self.jpath, 'wb')
            self.record(('key', key))

    def record(self, obj):
        b = pickle.dumps(obj, 4)
        self.j.write(struct.pack('<II', len(b), zlib.crc32(b)) + b)
        self.j.flush(); os.fsync(self.j.fileno())

    def load(self):
        """(regions done, file length, original position) from a journal of the same key, filling rows
        and blocks; None when there is nothing to continue. A torn last record is ignored and cut off."""
        if not (os.path.exists(self.jpath) and os.path.exists(self.dst + '.part')):
            return None
        state, good = None, 0
        with open(self.jpath, 'rb') as j:
            first = True
            while True:
                h = j.read(8)
                if len(h) < 8:
                    break
                n, crc = struct.unpack('<II', h)
                b = j.read(n)
                if len(b) < n or zlib.crc32(b) != crc:
                    break
                rec = pickle.loads(b)
                if first:
                    if rec != ('key', self.key):
                        return None
                    first = False
                else:
                    done, tell, pos, rows, blocks = rec
                    self.rows += rows; self.blocks += blocks
                    state = (done, tell, pos)
                good = j.tell()
        if state is None or os.path.getsize(self.dst + '.part') < state[1]:
            self.rows, self.blocks = [], []
            return None
        with open(self.jpath, 'r+b') as j:
            j.truncate(good)
        return state

    def checkpoint(self, done):
        """Region `done - 1` is in the file: make it durable and note it."""
        self.o.flush(); os.fsync(self.o.fileno())
        self.record((done, self.o.tell(), self.pos, self.rows[self.jrows:], self.blocks[self.jblocks:]))
        self.jrows, self.jblocks = len(self.rows), len(self.blocks)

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
                self.raw_from(src, self.pos, off - self.pos)
            if codec == 3:
                self.rows.append(struct.pack('<QIIQIBB2x', off, n, dsz, base + blk, boff, 3, fl))
            else:
                self.rows.append(struct.pack('<QIIQIBB2x', off, n, dsz, self.o.tell(), len(blob), codec, fl))
                self.o.write(blob)
            self.pos = off + n

    def raw_from(self, src, off, n):
        """Original bytes [off, off+n) copied as RAW entries of at most RAW_MAX each: an entry's sizes are u32
        (a stretch of films is several GB) and a whole gap no longer has to fit in memory."""
        src.seek(off)
        while n > 0:
            k = min(n, RAW_MAX)
            self.raw(off, k, src.read(k))
            off += k; n -= k

    def raw(self, off, n, blob):
        self.rows.append(struct.pack('<QIIQIBB2x', off, n, 0, self.o.tell(), n, 0, 0))
        self.o.write(blob)
        self.pos = off + n

    def close(self, src):
        """Writes the tables and the header and gives the file its name. Returns (entries, blocks, size)."""
        if self.pos < self.size:
            self.raw_from(src, self.pos, self.size - self.pos)
        et = self.o.tell()
        self.o.write(b''.join(self.rows))
        bt = self.o.tell()
        self.o.write(b''.join(self.blocks))
        n = self.o.tell()
        self.o.seek(0)
        self.o.write(struct.pack('<4sIQIIQQQ', b'GPK2', 2, self.size, len(self.rows), len(self.blocks), et, bt, 0))
        self.o.flush()
        os.fsync(self.o.fileno())
        self.o.close()
        os.replace(self.dst + '.part', self.dst)
        self.j.close()
        os.remove(self.jpath)
        return len(self.rows), len(self.blocks), n


def build(path, dst, jobs, bvh=False):
    """One pack and its marker, which is written last: the app uses no pack without one."""
    t0, size = time.time(), os.path.getsize(path)
    first = None
    if path.lower().endswith('.ttpf'):
        recs = ttpf_records(path)
        tasks, cur, acc = [], [], 0
        for c in recs:
            cur.append(c)
            acc += c[1]
            if acc >= REGION // 8:
                tasks.append((path, cur))
                cur, acc = [], 0
        if cur:
            tasks.append((path, cur))
        work, first = ttpf_work, recs[0][0] if recs else 0
    else:
        tasks = [(path, lo, min(lo + REGION, size), bvh) for lo in range(0, size, REGION)]
        work = rpf_work
    key = hashlib.sha256(json.dumps([size, os.stat(path).st_mtime_ns, bvh, REGION, RAW_MAX, len(tasks)]).encode())
    for f in (os.path.abspath(__file__), prdx.__file__):
        with open(f, 'rb') as tool:
            key.update(tool.read())
    w = Writer(dst, size, key.hexdigest())
    done = w.resume
    with mp.Pool(jobs) as pool, open(path, 'rb') as src:
        if first and not done:                      # the header and the tables before the first stream
            w.raw(0, first, src.read(first))
        for k, (entries, blocks) in enumerate(pool.imap(work, tasks[done:], chunksize=1), start=done):
            w.region(entries, blocks, src)
            w.checkpoint(k + 1)
        n, _, stored = w.close(src)
    with open(dst + '.done.part', 'w') as f:
        json.dump({'original': size, 'pack': stored, 'entries': n}, f)
    os.replace(dst + '.done.part', dst + '.done')
    print(f'{os.path.basename(path)}: {size / 1e9:.3f} -> {stored / 1e9:.3f} GB ({stored / max(1, size):.1%}), {n} entries, '
          f'{time.time() - t0:.0f} s' + (f', went on after part {done} of {len(tasks)}' if done else ''), flush=True)


def archives(game, only=()):
    """[(size, path, path in the game folder)] of the archives to pack, largest first."""
    out = []
    for folder, _, files in os.walk(game):
        for f in files:
            path = os.path.join(folder, f)
            rel = os.path.relpath(path, game)
            if f.lower().endswith(('.rpf', '.ttpf')) and (not only or any(o.lower() in rel.lower() for o in only)):
                out.append((os.path.getsize(path), path, rel))
    return sorted(out, reverse=True)


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('game')
    p.add_argument('out')
    p.add_argument('--jobs', type=int, default=max(1, (os.cpu_count() or 2) // 2))
    p.add_argument('--only', nargs='*', default=[])
    p.add_argument('--zero-bvh', action='store_true')
    p.add_argument('--dry', action='store_true', help='only list the archives')
    a = p.parse_args(argv)
    game, out = os.path.abspath(a.game), os.path.abspath(a.out)
    if (os.path.normcase(out) + os.sep).startswith(os.path.normcase(game).rstrip(os.sep) + os.sep):
        raise SystemExit('OUT lies in the game folder, which is only read')
    todo = archives(game, a.only)
    if not todo:
        raise SystemExit(f'{game}: no .rpf or .ttpf')
    for size, path, rel in todo:
        dst = os.path.join(out, rel + '.gpk')
        if os.path.exists(dst + '.done') and os.path.exists(dst):
            print(f'{rel}: there already')
        elif a.dry:
            print(f'{rel}: {size / 1e9:.3f} GB')
        else:
            os.makedirs(os.path.dirname(dst), exist_ok=True)
            build(path, dst, a.jobs, a.zero_bvh and '_bvh4' in rel.lower())


if __name__ == '__main__':
    main()
