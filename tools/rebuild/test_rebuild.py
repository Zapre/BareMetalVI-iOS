#!/usr/bin/env python3
"""python -B test_rebuild.py: the parts of rebuild.py and gather.py that need no game, and a look at the folder itself if it is there
(REBUILD_FOLDER names another one; "none" leaves it out)."""
import hashlib
import io
import json
import os
import struct
import subprocess
import sys
import tempfile
import time
import unittest
import zipfile
from contextlib import redirect_stdout
from unittest import mock

sys.dont_write_bytecode = True
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path[:0] = [HERE, os.path.join(HERE, '..', 'ios')]
import gather
import rebuild


def archive(name, original=100, small=50, size=40, **more):
    return dict(dict(name=name, words='Things', original=original, small=small, bytes=size, sha256='', first='rpf', second='archive', work=1.0, peak=2 * small), **more)


def held(path):
    with open(path, 'rb') as f:
        return f.read()


class Bench(unittest.TestCase):
    def setUp(self):
        self.folder = tempfile.TemporaryDirectory()
        self.addCleanup(self.folder.cleanup)
        self.at = self.folder.name

    def put(self, path, data):
        path = os.path.join(self.at, path)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, 'wb') as f:
            f.write(data)
        return path

    def work(self, archives, programs=(), finished=()):
        for f in (rebuild.SET, rebuild.WORK):
            os.makedirs(os.path.join(self.at, 'out', f), exist_ok=True)
        for a in archives:
            if not os.path.exists(os.path.join(self.at, 'game', a['name'])):
                self.put('game/' + a['name'], b'original')
        waits = mock.patch.object(rebuild.time, 'sleep')
        waits.start(), self.addCleanup(waits.stop)
        screen = rebuild.Screen(os.path.join(self.at, 'log.txt'), False)
        self.addCleanup(screen.log.close)
        return rebuild.Rebuild(dict(version='1.0', archives=list(archives), programs=list(programs), finished=list(finished)), os.path.join(self.at, 'game'), os.path.join(self.at, 'out'), 1, screen)

    def test_the_way_of_each_archive(self):
        for name, way in {'levels.rpf': ('map', 'archive'), 'script.rpf': ('rpf', 'archive'), 'pack/core_bvh4/core_bvh4.rpf': ('bvh', 'archive'), 'audio.rpf': ('audio', 'archive'),
                          'pack/story000/story000.rpf': ('story', 'archive'), 'pack/story000/story000_script.rpf': ('rpf', 'archive'),
                          'data/ttdb/terrain/ttdb_terrain_image_based_1_1.ttpf': ('ttpf', 'ground'), 'data/ttdb/terrain/ttdb_terrain_3_7.ttpf': ('ttpf', 'held'),
                          'data/ttdb/maps/ttdb_maps_0_7.ttpf': ('ttpf', 'walls'), 'data/ttdb/interiors/ttdb_interiors_0_3.ttpf': ('ttpf', 'rooms'),
                          'pack/story000/data/ttdb/maps/ttdb_maps.ttpf': ('ttpf', 'rooms'), 'pack/shared_minigame000/data/ttdb/maps/ttdb_maps.ttpf': ('ttpf', 'sharp'),
                          'data/ttdb/ui/ttdb_ui.ttpf': ('ttpf-whole', 'sharp')}.items():
            self.assertEqual(gather.ways(name), way, name)

    def test_room_is_the_most_at_one_time(self):
        a = [archive('a', peak=100, size=40), archive('b', peak=30, size=20), archive('c', peak=10, size=10)]
        self.assertEqual(rebuild.room(a, lambda x: False), 100)
        self.assertEqual(rebuild.room(a, lambda x: x['name'] == 'a'), 30)
        self.assertEqual(rebuild.room([archive('a', peak=10, size=40), archive('b', peak=45, size=5)], lambda x: False), 85)

    def test_an_archive_goes_through_and_is_not_made_twice(self):
        finished, a = b'finished pack', archive('x/y.rpf')
        a['sha256'] = hashlib.sha256(finished).hexdigest()
        w, runs = self.work([a]), []

        def tool(args, libs, *_, **__):
            runs.append(os.path.basename(args[1]))
            target = args[args.index('--name') - 1] if 'repack.py' in args[1] else next(x for x in reversed(args) if x.endswith('.gpk'))
            for end, data in (('', finished if 'repack.py' in args[1] else b'small'), ('.done', b'{}')):
                with open(target + end, 'wb') as f:
                    f.write(data)
        with mock.patch.object(w, 'tool', tool), redirect_stdout(io.StringIO()) as said:
            w.run(False)
        self.assertEqual(runs, ['phonepack2.py', 'gpk_post.py', 'repack.py'])
        self.assertIn('exactly the file', said.getvalue())
        self.assertEqual(sorted(os.listdir(w.set)), ['x+y.rpf.gpk', 'x+y.rpf.gpk.done'])
        self.assertEqual(sorted(os.listdir(w.work)), ['state.jsonl'])
        again = self.work([a])
        with mock.patch.object(again, 'tool', side_effect=AssertionError('made twice')):
            again.run(False)
        # A file that was changed since does not count as finished.
        self.put('out/' + rebuild.SET + '/x+y.rpf.gpk', b'other')
        self.assertIsNone(self.work([a]).finished('x+y.rpf.gpk'))

    def test_another_file_is_read_by_the_app_s_own_reader(self):
        w = self.work([archive('y.rpf', sha256='0' * 64)])

        def tool(args, *_, **__):
            target = args[args.index('--name') - 1] if 'repack.py' in args[1] else next(x for x in reversed(args) if x.endswith('.gpk'))
            for end in ('', '.done'):
                with open(target + end, 'wb') as f:
                    f.write(b'{}')
        for answer, right in (('ok like-source commands=1', True), ('BAD at 5', False)):
            with mock.patch.object(w, 'tool', tool), mock.patch.object(subprocess, 'run', return_value=subprocess.CompletedProcess([], 0, answer, '')), redirect_stdout(io.StringIO()):
                if right:
                    w.run(False)
                    self.assertEqual(w.different, ['y.rpf'])
                    os.remove(os.path.join(w.set, 'y.rpf.gpk'))
                else:
                    self.assertRaises(rebuild.Failed, w.run, False)
                    self.assertFalse(os.path.exists(os.path.join(w.set, 'y.rpf.gpk')))

    def test_a_damaged_original_is_named_before_any_work(self):
        a = archive('x/y.rpf', original_sha256=hashlib.sha256(b'original').hexdigest())
        self.put('game/x/y.rpf', b'0riginal')
        w = self.work([a, archive('z.rpf')])
        with mock.patch.object(w, 'tool', side_effect=AssertionError('nothing may be made')), redirect_stdout(io.StringIO()):
            self.assertRaisesRegex(rebuild.Problem, r'This file of your game is damaged:\n.*x.y\.rpf\n', w.run, False)
            self.put('game/x/y.rpf', b'original')
            w.archives = []
            w.run(False)
            w.archives = [a]
            w.originals()
        self.assertIn('original x/y.rpf', self.work([a]).state)  # read once, not at each start

    def test_a_tool_that_fails_goes_on_once_and_then_begins_anew(self):
        w, there, a = self.work([archive('y.rpf')]), [], archive('y.rpf')
        left = os.path.join(w.work, 'y.rpf', 'first.gpk')

        def make(*_):
            there.append(os.path.exists(left))
            if len(there) < 3:
                raise rebuild.Failed('no')
        self.put(left, b'rubbish')
        with mock.patch.object(w, 'make', make), redirect_stdout(io.StringIO()):
            w.archive(a, 1, 1)
            self.assertEqual(there, [True, True, False])
            with mock.patch.object(rebuild.shutil, 'disk_usage', return_value=mock.Mock(free=1e6)):
                there.clear()
                self.assertRaisesRegex(rebuild.Problem, 'drive is full', w.archive, a, 1, 1)

    def test_what_an_older_recipe_made_is_not_finished(self):
        a = archive('y.rpf', sha256='1' * 64)
        w = self.work([a])
        self.put(f'out/{rebuild.SET}/y.rpf.gpk', b'pack'), self.put(f'out/{rebuild.SET}/y.rpf.gpk.done', b'{}')
        w.finish('y.rpf.gpk', '1' * 64, True)
        self.assertTrue(self.work([a]).finished('y.rpf.gpk'))
        self.assertIsNone(self.work([dict(a, sha256='2' * 64)]).finished('y.rpf.gpk'))
        with_other = self.work([archive('z.rpf')])
        with_other.older()
        self.assertEqual(os.listdir(with_other.set), [])
        self.assertEqual(sorted(os.listdir(os.path.join(with_other.work, 'older'))), ['y.rpf.gpk', 'y.rpf.gpk.done'])

    def test_where_the_result_may_not_go(self):
        game = os.path.join(self.at, 'game')
        for name in ('game.exe', rebuild.MAP):
            self.put(f'game/{name}', b'MZ')
            self.put(f'second/copy/{name}', b'MZ')
        self.put('backup/BareMetal VI game set/set.json', b'{}'), self.put('lost/BareMetal VI game set/a.gpk', b'')
        self.put('mine/BareMetal VI game set/set.json', b'{}'), self.put('mine/rebuild work/state.jsonl', b''), self.put('file', b'')
        why = rebuild.place_for(game)
        for place, words in (('game/x', 'folder of the game'), ('second', 'folder with the game'), ('second/copy/x/y', 'folder with the game'), ('backup', 'perhaps your backup'),
                             ('backup/BareMetal VI game set', 'perhaps your backup'), ('lost', 'not made here'), ('file', 'is a file'), ('l' * 200, 'too long')):
            self.assertIn(words, why(os.path.join(self.at, *place.split('/'))) or 'allowed', place)
        self.assertIn('needs them', why(os.path.join(rebuild.HOME, 'tools', 'x')))
        for place in ('mine', 'new/one', 'game two'):
            self.assertIsNone(why(os.path.join(self.at, *place.split('/'))), place)

    def test_every_tool_is_compared(self):
        self.put('tools/lists/a.txt', b'abc')
        gather.files(os.path.join(self.at, 'tools'))
        with mock.patch.object(rebuild, 'HERE', os.path.join(self.at, 'tools')), redirect_stdout(io.StringIO()):
            rebuild.tools_whole()
            self.put('tools/lists/a.txt', b'abd')
            self.assertRaisesRegex(rebuild.Problem, 'lists/a.txt', rebuild.tools_whole)

    def test_a_folder_dropped_on_the_program(self):
        with mock.patch.object(rebuild, 'tools_there', side_effect=rebuild.Problem('stop')), redirect_stdout(io.StringIO()) as said:
            self.assertEqual(rebuild.main(['C:/some where/the game']), 1)
        self.assertIn('It does not make the app', said.getvalue())

    def test_the_end_of_a_whole_run_needs_no_app(self):
        self.put('home/tools/recipe.json', b'{"version": "1", "archives": [], "programs": [], "finished": []}')
        self.put('home/finished/BareMetal VI Setup.exe', b'MZ new'), self.put('out/BareMetal VI Setup.exe', b'MZ old')
        at = lambda *way: os.path.join(self.at, *way)
        self.put('out/rebuild work/python/x.pyc', b''), os.makedirs(at('game'))
        with mock.patch.multiple(rebuild, HOME=at('home'), HERE=at('home', 'tools'), tools_there=mock.DEFAULT, not_too_deep=mock.DEFAULT, tools_whole=mock.DEFAULT, processor=mock.DEFAULT,
                                 leash=mock.DEFAULT, find_game=lambda *_: at('game'), drive_speed=lambda *_: 9e7), \
                mock.patch.object(rebuild.Rebuild, 'run', lambda *_: (183, 10 ** 11)), redirect_stdout(io.StringIO()) as said:
            self.assertEqual(rebuild.main(['--yes', '--to', at('out')]), 0, said.getvalue())
        self.assertIn('183 files, 100.0 GB', said.getvalue())
        self.assertIn('The app (.ipa) is not made here.', said.getvalue())
        self.assertEqual(held(at('out', 'BareMetal VI Setup.exe')), b'MZ new')
        self.assertFalse(os.path.exists(at('out', 'rebuild work', 'python')))

    def test_the_game_is_found_beside_the_folder_and_on_other_drives(self):
        for place in ('stick/Grand Theft Auto VI/game', 'stick/Games/GTA-VI', 'elsewhere/x'):
            self.put(f'{place}/{rebuild.MAP}', b'')
        nobody = mock.patch.object(rebuild.os.path, 'expanduser', lambda _: os.path.join(self.at, 'nobody'))
        nobody.start(), self.addCleanup(nobody.stop)
        with mock.patch.object(rebuild, 'HOME', os.path.join(self.at, 'stick', 'BareMetal VI rebuild')), mock.patch.object(rebuild.os, 'listdrives', lambda: [], create=True):
            self.assertEqual(rebuild.usual_places(), [os.path.join(self.at, 'stick', 'Grand Theft Auto VI', 'game')])
        with mock.patch.object(rebuild, 'HOME', os.path.join(self.at, 'y', 'z')), mock.patch.object(rebuild.os, 'listdrives', lambda: [os.path.join(self.at, 'stick')], create=True), \
                mock.patch.object(rebuild.ctypes, 'windll', mock.Mock(**{'kernel32.GetDriveTypeW.return_value': 2}), create=True), mock.patch.object(rebuild.os, 'name', 'nt'):
            self.assertEqual(rebuild.usual_places(), [os.path.join(self.at, 'stick', *p.split('/')) for p in ('Grand Theft Auto VI/game', 'Games/GTA-VI')])

    def test_a_processor_that_is_too_old_is_named(self):
        answer = lambda code, out='', err='': mock.patch.object(rebuild.subprocess, 'run', return_value=subprocess.CompletedProcess([], code, out, err))
        with mock.patch.object(rebuild.os, 'name', 'nt'), redirect_stdout(io.StringIO()) as said:
            with answer(1, err='RuntimeError: NumPy was built with baseline optimizations: (X86_V2) but your machine doesn\'t support:'):
                self.assertRaisesRegex(rebuild.Problem, 'too old', rebuild.processor)
            with answer(0xC000001D):
                self.assertRaisesRegex(rebuild.Problem, 'too old', rebuild.processor)
            with answer(1, err='no such file'):
                self.assertRaisesRegex(rebuild.Failed, 'no such file', rebuild.processor)
            with answer(0, '["AVX2", "FMA3"]\n'):
                rebuild.processor()
            self.assertEqual(said.getvalue(), '')
            with answer(0, '["SSE42"]\n'):
                rebuild.processor()
            self.assertIn('no AVX2', said.getvalue())

    def test_a_folder_that_lies_too_deep(self):
        self.put('tools/files.json', json.dumps({'lists/' + 'x' * 60: [1, '']}).encode())
        with mock.patch.object(rebuild, 'HERE', os.path.join(self.at, 'tools')):
            rebuild.not_too_deep()
            with mock.patch.object(rebuild, 'END', len(self.at) + 70):
                self.assertRaisesRegex(rebuild.Problem, 'too deep', rebuild.not_too_deep)

    def test_an_app_or_a_word_about_this_pc_in_the_folder_is_found(self):
        slash = chr(92)
        self.put('READ ME FIRST.txt', b'plain'), self.put('tools/lists/hot.txt', b'anim.rpf 1'), self.put('tools/bin/dump.exe', f'C:{slash}Users{slash}runneradmin{slash}x'.encode())
        self.assertEqual(gather.look_over(self.at), [])
        app = io.BytesIO()
        with zipfile.ZipFile(app, 'w') as z:
            z.writestr('Payload/X.app/Info.plist', 'x')
        mine = f'C:{slash}Users{slash}somebody{slash}port'
        for name, data, words in (('finished/BareMetalVI-9.ipa', b'', 'an app'), ('finished/films.bin', app.getvalue(), 'an app'), ('tools/lists/a.IPA', b'', 'an app'),
                                  ('tools/bin/opus.dll', b'x' * 99 + mine.encode() + b'x', 'somebody'), ('tools/bin/opus.dll', b'y' + mine.encode('utf-16le'), 'somebody'),
                                  ('tools/bin/opus.dll', b'MZ' + mine.encode('utf-16le'), 'somebody'), ('tools/python/a.py', b'"D:/port/tools/x"', 'D:/port'),
                                  ('tools/python/a.py', mine.replace(slash, 2 * slash).encode(), 'somebody'), ('tools/lists/hot.txt', f'G:{slash}Things{slash}a.rpf'.encode(), 'Things'),
                                  ('READ ME FIRST.txt', b'write to some.one@example.org', 'example.org'), ('tools/bin/a.dll', b'x 00001234-0123456789ABCDEF x', '00001234'),
                                  ('tools/gather.py', b'', 'does not need'), ('tools/recipes/app/x.sh', b'', 'does not need'), ('tools/libs1/numpy/lib/tests/a.py', b'', 'does not need'),
                                  ('tools/libs1/numpy/__pycache__/a.pyc', b'', 'does not need'), ('tools/lists/' + 'x' * 120, b'', 'letters')):
            path = os.path.join(self.at, *name.split('/'))
            before = held(path) if os.path.exists(path) else None
            self.put(name, data)
            found = gather.look_over(self.at)
            self.assertEqual(len(found), 1, (name, found))
            self.assertIn(words, found[0])
            os.remove(path) if before is None else self.put(name, before)

    def test_what_is_not_needed_is_moved_and_never_lost(self):
        home, kept = os.path.join(self.at, 'home'), os.path.join(self.at, 'kept')
        self.put('home/finished/a.ipa', b'app'), self.put('home/tools/recipes/app/older/a.ipa', b'older'), self.put('home/tools/lists/hot.txt', b'1')
        self.put('kept/finished/a.ipa', b'another')
        with redirect_stdout(io.StringIO()):
            gather.clean(home, kept)
        self.assertEqual([n for n, _ in gather.everything(home)], ['tools/lists/hot.txt'])
        self.assertFalse(os.path.exists(os.path.join(home, 'tools', 'recipes')))
        self.assertEqual({n: held(p) for n, p in gather.everything(kept) if n != 'moved.jsonl'},
                         {'finished/a.ipa': b'another', 'finished/a.ipa.' + hashlib.sha256(b'app').hexdigest()[:8]: b'app', 'tools/recipes/app/older/a.ipa': b'older'})

    def test_the_real_folder(self):
        folder = os.environ.get('REBUILD_FOLDER', 'H:/BareMetal VI rebuild')
        if not os.path.isdir(folder):
            self.skipTest(f'no {folder}')
        self.assertEqual(gather.look_over(folder), [])

    def test_the_map_in_the_order_of_the_phone(self):
        pack, head = bytes(range(200)), b'HEAD'
        whole = head + pack[150:200] + pack[10:60]
        for name, data in (('map-order.json', json.dumps({'bytes': len(whole), 'sha256': hashlib.sha256(whole).hexdigest()}).encode()), ('map-head.bin', head),
                           ('map-runs.bin', struct.pack('<4Q', 150, 50, 10, 50)), ('markers/levels.rpf.gpk.phone.done', b'{}'), ('pack', pack)):
            self.put(name, data)
        w = self.work([])
        w.weight, w.total, w.begun = 1, 1, time.monotonic()
        with mock.patch.object(rebuild, 'HERE', self.at):
            digest, _ = w.phone_order(archive('levels.rpf'), os.path.join(self.at, 'pack'), 'map')
            with open(os.path.join(w.set, 'levels.rpf.gpk'), 'rb') as f:
                self.assertEqual(f.read(), whole)
            self.assertEqual(digest, hashlib.sha256(whole).hexdigest())
            self.put('pack', bytes(200))
            self.assertRaises(rebuild.Failed, w.phone_order, archive('levels.rpf'), os.path.join(self.at, 'pack'), 'map')

    def test_a_whole_set_gets_its_list_and_a_damaged_file_is_found(self):
        import make_set
        head = b'GPK2' + bytes(60)
        a, program = archive('y.rpf'), dict(name='p.dll', bytes=3, sha256=hashlib.sha256(b'dll').hexdigest())
        copy = dict(key='library-cache/PREBUILT', file='library-cache+PREBUILT', name='programs', bytes=2, sha256=hashlib.sha256(b'v1').hexdigest())
        copy['from'] = copy['file']
        self.put('game/p.dll', b'dll'), self.put('home/finished/library-cache+PREBUILT', b'v1')
        w = self.work([a], [program], [copy])
        self.put(f'out/{rebuild.SET}/y.rpf.gpk', head), self.put(f'out/{rebuild.SET}/y.rpf.gpk.done', b'{}')
        w.finish('y.rpf.gpk', hashlib.sha256(head).hexdigest(), True)
        with mock.patch.object(rebuild, 'HOME', os.path.join(self.at, 'home')), redirect_stdout(io.StringIO()):
            files, size = w.run(True)
            self.assertEqual((files, size), (5, 64 + 2 + 3 + 2))
            listed = make_set.read_list(os.path.join(w.set, 'set.json'))
            self.assertEqual(sorted(listed), ['bootpack/films/films.alone', 'bootpack/y.rpf.gpk', 'bootpack/y.rpf.gpk.done', 'game/p.dll', 'library-cache/PREBUILT'])
            path, now = os.path.join(w.set, 'game+p.dll'), os.stat(os.path.join(w.set, 'game+p.dll'))
            with open(path, 'r+b') as f:
                f.write(b'X')
            os.utime(path, ns=(now.st_atime_ns, now.st_mtime_ns))
            self.assertRaisesRegex(rebuild.Problem, 'may be failing', w.run, True)
            self.assertFalse(os.path.exists(path))  # so that the next start makes it again
            self.assertFalse(os.path.exists(os.path.join(w.set, 'set.json')))

    @unittest.skipUnless(os.name == 'nt', 'Windows')
    def test_what_was_started_ends_with_the_program(self):
        child = 'import time; time.sleep(60)'
        code = f'import subprocess, sys, rebuild; j = rebuild.leash(); p = subprocess.Popen([sys.executable, "-c", {child!r}], creationflags=0x4200); print(p.pid)'
        pid = subprocess.run([sys.executable, '-B', '-c', code], cwd=HERE, capture_output=True, text=True, check=True).stdout.strip()
        time.sleep(1)
        there = subprocess.run(['tasklist', '/FI', f'PID eq {pid}', '/NH'], capture_output=True, text=True).stdout
        self.assertNotIn('python', there.lower())

    def test_the_speed_of_the_drive_leaves_nothing_behind(self):
        self.assertGreater(rebuild.drive_speed(self.at, 8 << 20, 1.0), 0)
        self.assertEqual(os.listdir(self.at), [])

    def test_words_for_sizes_and_times(self):
        self.assertEqual([rebuild.gb(n) for n in (3195, 2.2e6, 54e9)], ['3 KB', '2.2 MB', '54.0 GB'])
        self.assertEqual([rebuild.duration(n) for n in (0.2, 600, 36000)], ['1 second', '10 minutes', '10.0 hours'])


if __name__ == '__main__':
    unittest.main()
