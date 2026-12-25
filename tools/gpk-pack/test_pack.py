"""python -B -m unittest test_pack    (from this folder): invented archives, no game data. LIBDEFLATE names the DLL."""
import json
import lzma
import os
import random
import struct
import sys
import tempfile
import unittest
import zlib

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import pack

try:
    pack.deflate(b'')
    HAVE = True
except (ImportError, OSError):
    HAVE = False


def noise(rng, n):
    return bytes(rng.choice(b'abcdefgh') for _ in range(n))


def read(path):
    """[(original offset, original size, codec, flags, the bytes the original has there)] of a pack, and its size field."""
    with open(path, 'rb') as f:
        d = f.read()
    magic, version, size, n, nb, et, bt, tt = struct.unpack_from('<4sIQIIQQQ', d)
    assert (magic, version, tt) == (b'GPK2', 2, 0)
    out = []
    for k in range(n):
        at, osz, dsz, where, length, codec, flags = struct.unpack_from('<QIIQIBB2x', d, et + 32 * k)
        if codec == 3:
            bat, bsz, bdec = struct.unpack_from('<QII', d, bt + 16 * where)
            block = lzma.decompress(d[bat:bat + bsz])
            assert len(block) == bdec
            plain = block[length:length + dsz]
        else:
            plain = d[where:where + length]
            plain = lzma.decompress(plain) if codec == 1 else plain
        if codec:
            assert len(plain) == dsz
            plain = pack.prdx.inverse(plain) if flags & 2 else plain
        out.append((at, osz, codec, flags, plain))
    return size, out


@unittest.skipUnless(HAVE, 'needs numpy, zstandard and a libdeflate DLL (LIBDEFLATE)')
class Packs(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.game, self.out = os.path.join(self.dir.name, 'game'), os.path.join(self.dir.name, 'out')
        os.makedirs(os.path.join(self.game, 'data'))
        self.rng = random.Random(1)

    def whole(self, rel, original, unlike=()):
        """The pack covers the original without a gap and gives every byte back."""
        size, rows = read(os.path.join(self.out, rel + '.gpk'))
        self.assertEqual(size, len(original))
        at = 0
        for off, n, codec, flags, plain in rows:
            self.assertEqual(off, at)
            at += n
            if off not in unlike:
                self.assertEqual(plain if codec == 0 else pack.deflate(plain), original[off:off + n], (off, codec, flags))
        self.assertEqual(at, len(original))
        with open(os.path.join(self.out, rel + '.gpk.done')) as f:
            self.assertEqual(json.load(f)['original'], len(original))
        return rows

    def archive(self):
        """Streams at steps of 16 bytes with a head and gaps between: small, large, of another packer, and no stream at all."""
        d, streams = bytearray(b'head' * 300), {}
        for n, other in ((5000, 0), (70000, 0), (300000, 0), (9000, 1), (400, 0), (1200000, 0)):
            d += bytes(-len(d) % 16)
            streams[n] = len(d)
            x = noise(self.rng, n)
            d += zlib.compress(x, 1) if other else pack.deflate(x)
            d += noise(self.rng, self.rng.randrange(40))
        d += bytes(-len(d) % 16) + b'\x78\x9c' + noise(self.rng, 77)
        return bytes(d), streams

    def test_an_rpf_comes_back_whole(self):
        d, streams = self.archive()
        with open(os.path.join(self.game, 'data', 'a.rpf'), 'wb') as f:
            f.write(d)
        pack.main([self.game, self.out, '--jobs', '1'])
        rows = {r[0]: r for r in self.whole(os.path.join('data', 'a.rpf'), d)}
        codec = {n: rows[at][2:4] for n, at in streams.items() if at in rows}
        self.assertEqual(codec, {5000: (3, 0), 70000: (3, 0), 300000: (1, 0), 9000: (0, 0), 400: (3, 0), 1200000: (1, 4)})

    def test_a_stopped_run_goes_on_and_gives_the_same_pack(self):
        d, _ = self.archive()
        src, whole, torn = (os.path.join(self.dir.name, n) for n in ('b.rpf', 'whole', 'torn'))
        with open(src, 'wb') as f:
            f.write(d)
        region, pack.REGION = pack.REGION, 100000
        self.addCleanup(setattr, pack, 'REGION', region)
        # In this process: worker processes would take the size of a part from the file again.
        class Here:
            def __init__(self, _): pass
            def __enter__(self): return self
            def __exit__(self, *_): return False
            def imap(self, f, tasks, chunksize): return map(f, tasks)
        pool, pack.mp.Pool = pack.mp.Pool, Here
        self.addCleanup(setattr, pack.mp, 'Pool', pool)
        pack.build(src, whole, 1)
        stop, note = [2], pack.Writer.checkpoint
        def checkpoint(w, done):
            note(w, done)
            if done == stop[0]:
                w.o.close(); w.j.close()
                raise KeyboardInterrupt
        pack.Writer.checkpoint = checkpoint
        self.addCleanup(setattr, pack.Writer, 'checkpoint', note)
        self.assertRaises(KeyboardInterrupt, pack.build, src, torn, 1)
        self.assertFalse(os.path.exists(torn) or os.path.exists(torn + '.done'))
        with open(torn + '.part', 'ab') as f:           # what was written after the last note counts for nothing
            f.write(b'torn')
        stop[0] = 0
        pack.build(src, torn, 1)
        with open(whole, 'rb') as a, open(torn, 'rb') as b:
            self.assertEqual(a.read(), b.read())
        self.assertFalse(os.path.exists(torn + '.part.journal'))

    def test_a_ttpf_comes_back_whole(self):
        parts = [(8, pack.deflate(noise(self.rng, 4096 * 3)), 3), (5, noise(self.rng, 700), 1), (8, noise(self.rng, 300), 1)]
        body, recs, page = bytearray(), [], 0
        base = 512
        for codec, raw, pages in parts:
            at = base + len(body)
            pad = -len(raw) % 256
            recs.append(pad << 52 | page << 30 | codec << 26 | at // 256)
            body += raw + bytes(pad)
            page += pages
        recs.append(page << 30 | (base + len(body)) // 256)
        head = struct.pack('<4sIII', b'RDS5', len(parts), 0, 0) + struct.pack(f'<{len(recs)}Q', *recs)
        d = head + bytes(base - len(head)) + bytes(body)
        with open(os.path.join(self.game, 'data', 'c.ttpf'), 'wb') as f:
            f.write(d)
        pack.main([self.game, self.out, '--jobs', '1'])
        rows = self.whole(os.path.join('data', 'c.ttpf'), d)
        self.assertEqual([r[2] for r in rows if r[0] >= base and r[2]], [3])

    def test_ray_tracing_bodies_are_left_out_only_when_asked(self):
        body = noise(self.rng, 4000)
        x = bytearray(bytes(0x100) + body + b'tail' * 50)
        struct.pack_into('<QQ', x, 0x20, 0x100 + len(body), len(body))
        d = pack.deflate(bytes(x))
        for name in ('a_bvh4.rpf', 'a.rpf'):
            with open(os.path.join(self.game, name), 'wb') as f:
                f.write(d)
        pack.main([self.game, self.out, '--jobs', '1', '--zero-bvh'])
        self.whole('a.rpf', d)
        (row,) = self.whole('a_bvh4.rpf', d, unlike={0})
        self.assertEqual((row[3], row[4]), (1, bytes(x[:0x100]) + bytes(4000) + b'tail' * 50))

    def test_the_game_folder_is_never_written(self):
        with self.assertRaises(SystemExit):
            pack.main([self.game, os.path.join(self.game, 'packs')])


if __name__ == '__main__':
    unittest.main()
