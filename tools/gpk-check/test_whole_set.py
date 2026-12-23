"""python -B -m unittest test_whole_set    (from this folder): invented files, no game data."""
import contextlib, hashlib, io, json, os, tempfile, unittest
from pathlib import Path
import whole_set


class Set(unittest.TestCase):
    def test_the_film_file_belongs_to_the_set(self):
        with tempfile.TemporaryDirectory() as d, contextlib.redirect_stdout(io.StringIO()) as said:
            d = Path(d)
            files = {n: d / n for n in ('a.rpf', 'a.rpf.gpk', 'a.rpf.gpk.done', 'films-7.bin')}
            for n, p in files.items():
                p.write_bytes(n.encode())
            key = lambda p: f'{p} Some(({p.stat().st_size}, {p.stat().st_mtime_ns}))'
            (d / 'a.rpf.journal').write_text(' | '.join(['whole_check 6', 'a.rpf', *map(key, files.values()), 'compressor None', 'sound None']) + '\n')
            line = 'complete a.rpf: zlib 1 the original\'s; plain 1 the original\'s, 1 film-file;'
            (d / 'verdict.txt').write_text(line + '\nCOMPLETE: the game: 1 of 1 archives whole\n')
            whole_set.seal(str(d), str(d / 'set.json'))
            sealed = json.loads((d / 'set.json').read_text())
            self.assertEqual(set(sealed['files']), {whole_set.ROOT + n for n in ('a.rpf.gpk', 'a.rpf.gpk.done', 'films/films.bin')})
            digest = lambda n: hashlib.sha256(files[n].read_bytes()).hexdigest()
            packs = ('a.rpf.gpk', 'a.rpf.gpk.done')
            receipt = dict(active={whole_set.ROOT + n: [files[n].stat().st_size, 0] for n in packs}, digests={whole_set.ROOT + n: digest(n) for n in packs})
            film = dict(file=[files['films-7.bin'].stat().st_size, 0], sha256=digest('films-7.bin'))
            self.assertEqual(whole_set.check(receipt, sealed), 'NOT THE PROVEN SET')
            self.assertEqual(whole_set.check({**receipt, 'films': film}, sealed), 'NOT PROVEN YET')
            self.assertEqual(whole_set.check({**receipt, 'films': {**film, 'played': True}}, sealed), 'PROVEN SET')
            self.assertEqual(whole_set.check({**receipt, 'films': {**film, 'sha256': 'other', 'played': True}}, sealed), 'NOT THE PROVEN SET')
            self.assertIn('films.alone', said.getvalue())


if __name__ == '__main__':
    unittest.main()
