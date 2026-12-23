"""python -B -m unittest test_make_set    (from this folder): invented files, no game data."""
import contextlib, io, os, sys, tempfile, unittest
from pathlib import Path
from unittest import mock
import make_set


class Room(unittest.TestCase):
    def test_nothing_is_written_when_the_set_has_no_room(self):
        with tempfile.TemporaryDirectory() as d:
            d = Path(d)
            for n in ('game', 'packs', 'out'):
                (d / n).mkdir()
            (d / 'game/a.rpf').write_bytes(b'a' * 50)
            (d / 'packs/a.rpf.gpk').write_bytes(b'a' * 1000)
            args = ['make_set.py', '--game', str(d / 'game'), '--packs', str(d / 'packs'), '--out', str(d / 'out'), '--check', 'none']
            for free, enough in ((61e9, True), (59e9, False)):
                said = io.StringIO()
                with mock.patch.object(sys, 'argv', args + ['--keep-free', '60']), mock.patch.object(make_set.shutil, 'disk_usage', lambda p: mock.Mock(free=free)), mock.patch.object(make_set.subprocess, 'run', side_effect=InterruptedError) as run, contextlib.redirect_stdout(said):
                    if enough:
                        self.assertRaises(InterruptedError, make_set.main)
                    else:
                        self.assertEqual(make_set.main(), 1)
                        self.assertIn('TOO LITTLE', said.getvalue())
                self.assertEqual(run.called, enough)

    def test_what_is_there_already_needs_no_room(self):
        with tempfile.TemporaryDirectory() as d:
            for n, size in (('a', 1000), ('b', 1000), ('b.out', 5), ('c', 1000), ('c.out.part', 400)):
                Path(d, n).write_bytes(b'x' * size)
            want = make_set.room(['a', 'b', 'c'], lambda n: os.path.join(d, n), lambda n: os.path.join(d, n + '.out'), lambda p: 'D:')
            self.assertEqual({k: round(v) for k, v in want.items()}, {'D:': 1030 + 630})


if __name__ == '__main__':
    unittest.main()
