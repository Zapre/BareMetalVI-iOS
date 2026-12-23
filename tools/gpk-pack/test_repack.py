"""python -B -m unittest test_repack    (from this folder): invented files, no game data."""
import os, struct, sys, unittest
import numpy as np

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import repack


def table(textures):
    """A TEX2 table of (level 1 places, top level places) for each texture: a head of 40 bytes, then 20 and 12 a place."""
    out = b'TEX2' + struct.pack('<I', len(textures))
    for low, top in textures:
        out += bytes(32) + struct.pack('<2I', len(low), len(top)) + (bytes(16) if not low else b'')
        out += b''.join(struct.pack('<Q', at) + bytes(12) for at in low) + b''.join(struct.pack('<Q', at) + bytes(4) for at in top)
    return out


class Pack:
    def __init__(self, rows): self.rows = rows


class File:
    """An original whose byte at each place is known."""
    @staticmethod
    def at(at, n): return bytes((at + k) % 251 for k in range(n))
    def seek(self, at): self.place = at
    def read(self, n): return self.at(self.place, n)


class OwnTopLevels(unittest.TestCase):
    TEX = table([([1000, 1100], [2000, 2100]), ([], [3000]), ([4000], [5000])])

    def test_only_the_tops_over_a_plain_level_1_are_named(self):
        self.assertEqual(repack.beside_plain(self.TEX, {1100}), {2000, 2100})
        self.assertEqual(repack.beside_plain(self.TEX, {4000, 3000}), {5000})
        self.assertEqual(repack.beside_plain(self.TEX, set()), frozenset())
        self.assertEqual(repack.beside_plain(b'', {1100}), frozenset())

    def test_such_a_left_out_top_level_gets_the_originals_bytes(self):
        row = lambda at: dict(orig=at, osz=64, dsz=128, at=0, len=0, codec=repack.DROPPED, flags=0, shift=0)
        repack.STATE = Pack([row(2000), row(5000)]), File(), frozenset(), {1100}, frozenset(), [], repack.beside_plain(self.TEX, {1100})
        rows, _, data, *_ = repack.work((0, 2))
        own, left_out = np.frombuffer(rows, repack.ROWS_IN)
        self.assertEqual((own['codec'], own['len']), (repack.RAW, 64))
        self.assertEqual(data, File.at(2000, 64))
        self.assertEqual((left_out['codec'], left_out['len']), (repack.DROPPED, 0))


if __name__ == '__main__':
    unittest.main()
