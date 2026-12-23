"""python -B -m unittest test_unshown    (from this folder): invented files, no game data."""
import contextlib, io, struct, tempfile, unittest, zlib
from pathlib import Path
import unshown


def pack(rows):
    """A pack without data: (stored size, decoded size, codec, flags) of each row, one after the other."""
    table, at = b'', 0
    for stored, decoded, codec, flags in rows:
        table += struct.pack('<QIIQIBBH', at, stored, decoded, 0, 0, codec, flags, 0)
        at += stored
    return struct.pack('<4sIQIIQQQ', b'GPK2', 3, at, len(rows), 0, 48, 48 + len(table), 0) + table


class List(unittest.TestCase):
    def test_only_levels_that_are_never_shown_are_in_it(self):
        with tempfile.TemporaryDirectory() as d:
            d = Path(d)
            (d / 'data/ttdb').mkdir(parents=True)
            # kept; never shown; dropped but made again from the level below, so shown; kept with loss; never shown
            rows = [(256, 900, 0, 0), (512, 16, 2, 1), (768, 4096, 2, 0), (256, 900, 1, 1), (1024, 16, 2, 1)]
            (d / 'data/ttdb/a.ttpf.gpk').write_bytes(pack(rows))
            (d / 'b.rpf.gpk').write_bytes(pack(rows[:1]))
            (d / 'data/ttdb/a.ttpf.gpk.done').write_bytes(b'{}')
            with contextlib.redirect_stdout(io.StringIO()) as said:
                unshown.main(str(d), str(d / 'list.bin'))
            self.assertIn('1 archives, 2 streams', said.getvalue())
            name = b'data/ttdb/a.ttpf'
            body = struct.pack('<4sIIH', b'GPKU', 1, 1, len(name)) + name + struct.pack('<QIIIII', 2816, 2, 1, 512, 7, 1024)
            self.assertEqual((d / 'list.bin').read_bytes(), body + struct.pack('<I', zlib.crc32(body)))

    def test_what_the_file_cannot_say_stops_it(self):
        for streams in ([(255, 9)], [(1 << 40, 9)]):
            self.assertRaises(SystemExit, unshown.build, {'a': (9, streams)})
        with tempfile.TemporaryDirectory() as d:
            for data in (b'x' * 60, pack([(256, 16, 2, 1)])[:-1]):
                (Path(d) / 'a.gpk').write_bytes(data)
                self.assertRaises(SystemExit, unshown.dropped, str(Path(d) / 'a.gpk'))


if __name__ == '__main__':
    unittest.main()
