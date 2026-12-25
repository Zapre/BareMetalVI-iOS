#!/usr/bin/env python3
"""Tests of arm_program.py and app_package.py with a tiny game and tools that only pretend: python -m unittest test_arm"""

import contextlib
import hashlib
import io
import json
import os
import shutil
import sys
import tempfile
import unittest
import zipfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import app_package  # noqa: E402
import arm_program as arm  # noqa: E402

LAYERS = {'tighten.py': b'T', 'first/stream_patch.py': b'S', 'first/sound_patch.py': b'O', 'hot_patch.py': b'H', 'step_patch.py': b'P', 'stream_patch.py': b'M', 'gc_patch.py': b'G', 'crt_patch.py': b'C'}


def digest(data):
    return hashlib.sha256(data).hexdigest()


def read_file(path):
    with open(path, 'rb') as f:
        return f.read()


class Pretend(arm.Work):
    """Its tools write what they were given and who they are, so that a wrong order or a wrong input gives another library."""
    calls, stop_at, spoil = [], None, None

    def run(self, args, name, cost=None, watch=None, **more):
        type(self).calls.append(name)
        if name == self.stop_at:
            type(self).stop_at = None
            raise KeyboardInterrupt
        read = lambda p: read_file(p if os.path.isabs(p) else self.path(p))

        def write(p, data):
            with open(p if os.path.isabs(p) else self.path(p), 'wb') as f:
                f.write(data)
        tool = os.path.basename(args[0])
        if tool == 'lifter.exe':
            for unit in ('tu_00000.c', 'tu_00001.c', 'table.c', 'rt_unit.c') if name.endswith(arm.MAIN) else ('tu_00000.c', 'table.c', 'rt_unit.c'):
                write(os.path.join(args[3], unit), unit.encode() + digest(read(args[2])).encode())
        elif tool == 'clang.exe':
            source = args[args.index('-c') + 1]
            flags = ' '.join(os.path.basename(a) for a in args[1:args.index('-c')])
            data = b'object of ' + read(source) + flags.encode()
            write(args[args.index('-o') + 1], b'spoiled' if name == self.spoil else data)
        elif tool == 'ld64.lld.exe':
            objects = read(args[args.index('-filelist') + 1]).decode().split('\n')[:-1]
            write(args[args.index('-o') + 1], b'library ' + b''.join(map(read, objects)))
        else:  # a patch: this pretended one changes tu_00000.c, the first of all changes both
            script = os.path.relpath(args[2], os.path.join(arm.HERE, 'patches')).replace(os.sep, '/')
            folders = [a for a in args[3:] if os.path.isdir(a)]
            to = next(f for f in folders if not os.listdir(f))
            givers = [f for f in folders if f != to]
            for unit in ('tu_00000.c', 'tu_00001.c') if script == 'tighten.py' else ('tu_00000.c',):
                found = [os.path.join(f, unit) for f in givers if os.path.exists(os.path.join(f, unit))]
                if found:
                    write(os.path.join(to, unit), read(found[-1]) + LAYERS[script])
        with self.lock:
            self.spent[name] = [1.0, 1.0, 1]
        return ''


class Arm(unittest.TestCase):
    def setUp(self):
        self.home = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.home, True)
        self.here, self.game, self.out = (os.path.join(self.home, n) for n in ('tools/arm', 'game', 'out'))
        self.before = arm.HERE, arm.SPARE, app_package.HERE, app_package.PARTS
        self.addCleanup(self.back)
        arm.HERE = app_package.HERE = self.here
        app_package.PARTS = os.path.join(self.home, 'tools', 'app')
        arm.SPARE = 1000
        Pretend.calls, Pretend.stop_at, Pretend.spoil = [], None, None
        self.put('tools/arm/headers/rt_host.c', b'host')
        self.put('tools/arm/lifter.exe', b'lifter')
        exe = self.put('game/game_scarlett_master.exe', b'a game of the known version')
        dll = self.put('game/Small.dll', b'a small library')
        crt = self.put('game/vcruntime140.dll', b'another small library')
        changed = b'A game of the known version'
        units = {f'{s}/{n}': dict(source=[0, None], object=[10, None]) for s, ns in (
            (arm.MAIN, ('tu_00000.c', 'tu_00001.c', 'table.c', 'rt_unit.c')), ('rt', ('rt_host.c',)), ('small', ('tu_00000.c', 'table.c', 'rt_unit.c')),
            ('vcruntime140', ('tu_00000.c', 'table.c', 'rt_unit.c'))) for n in ns}
        self.recipe = dict(version='1', originals={os.path.basename(p): [os.path.getsize(p), arm.sha(p)] for p in (exe, dll, crt)}, hot=['tu_00000.c'], units=units, costs={}, room=100,
                           libraries={f'lib{s}.dylib': [0, None] for s in (arm.MAIN, 'rt', 'small', 'vcruntime140')}, stub='SYMBOLS', symbols={s: ['_a'] for s in (arm.MAIN, 'rt', 'small', 'vcruntime140')},
                           change=dict(bytes=[[0, b'A'.hex()]], sha256=digest(changed), known='0x1\n'), tools={'lifter.exe': [6, digest(b'lifter')]})
        self.save()
        first = Pretend(self.game, self.out, 2)
        first.keep = True
        made = first.all()
        for unit, told in units.items():
            source = os.path.join(self.here, 'headers', 'rt_host.c') if unit.startswith('rt/') else first.path('units', *unit.split('/'))
            told.update(source=[os.path.getsize(source), arm.sha(source)], object=[os.path.getsize(o := first.path('objects', first.object(unit))), arm.sha(o)])
        self.recipe['libraries'] = {n: [os.path.getsize(p := os.path.join(made, n)), arm.sha(p)] for n in self.recipe['libraries']}
        self.recipe['costs'] = {u: 10 for u in units} | {k: 5 for k in 'lift tight stream sound hot step margin keep lift-small lift-vcruntime140 copy-vcruntime140'.split()} | {
            f'link {s}': 1 for s in (arm.MAIN, 'rt', 'small', 'vcruntime140')}
        self.save()
        self.made = {n: read_file(os.path.join(made, n)) for n in os.listdir(made)}
        shutil.rmtree(self.out)
        Pretend.calls = []

    def back(self):
        arm.HERE, arm.SPARE, app_package.HERE, app_package.PARTS = self.before

    def put(self, name, data):
        path = os.path.join(self.home, *name.split('/'))
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, 'wb') as f:
            f.write(data)
        return path

    def save(self):
        self.put('tools/arm/arm.json', json.dumps(self.recipe).encode())

    def make(self, tell=None):
        return Pretend(self.game, self.out, 2, tell).all()

    def right(self, folder):
        self.assertEqual({n: read_file(os.path.join(folder, n)) for n in os.listdir(folder)}, self.made)

    def test_whole(self):
        told = []
        self.right(self.make(lambda *a: told.append(a)))
        self.assertEqual(os.listdir(self.out), [arm.RESULT])  # the work folder is gone
        percents = [t[0] for t in told]
        self.assertEqual(percents, sorted(percents))
        self.assertEqual(percents[-1], 100)
        main = self.made[f'lib{arm.MAIN}.dylib']
        self.assertIn(b'TSOHMG', main)  # every change lies over the one before; `margin` is laid over `hot`: `step` changes other units
        self.assertIn(b'tu_00001.c' + digest(b'A game of the known version').encode() + b'T', main)
        Pretend.calls = []
        self.make()
        self.assertEqual(Pretend.calls, [])

    def test_goes_on_wherever_it_was_stopped(self):
        self.make()
        steps = list(dict.fromkeys(Pretend.calls))
        self.assertGreater(len(steps), 25)
        for step in steps:
            with self.subTest(step):
                shutil.rmtree(self.out)
                Pretend.stop_at, Pretend.calls = step, []
                with self.assertRaises(KeyboardInterrupt):
                    self.make()
                Pretend.calls = []
                told = []
                self.right(self.make(lambda *a: told.append(a[0])))
                self.assertLess(len(Pretend.calls), len(steps) + (step == 'lift ' + arm.MAIN))
                self.assertLessEqual(max(told), 100)
                self.assertEqual(told, sorted(told))

    def test_a_piece_damaged_meanwhile(self):
        Pretend.stop_at = 'link ' + arm.MAIN
        with self.assertRaises(KeyboardInterrupt):
            self.make()
        work = os.path.join(self.out, arm.WORK)
        with open(os.path.join(work, 'objects', arm.MAIN, 'table.o'), 'ab') as f:
            f.write(b'x')
        with open(os.path.join(work, 'units', arm.MAIN, 'table.c'), 'ab') as f:
            f.write(b'x')
        with self.assertRaises(arm.Failed):
            self.make()
        self.right(self.make())

    def test_a_library_lost_afterwards(self):
        os.remove(os.path.join(self.make(), 'libsmall.dylib'))
        Pretend.calls = []
        self.right(self.make())
        self.assertEqual(sorted(Pretend.calls), ['lift small', 'link small', 'small/rt_unit.c', 'small/table.c', 'small/tu_00000.c'])

    def test_a_compiler_that_writes_nonsense(self):
        Pretend.spoil = 'small/table.c'
        with self.assertRaisesRegex(arm.Failed, 'small/table.c'):
            self.make()
        self.assertNotIn('libsmall.dylib', os.listdir(os.path.join(self.out, arm.RESULT)))
        Pretend.spoil = None
        self.right(self.make())

    def problem(self, words):
        with self.assertRaisesRegex(arm.Problem, words):
            self.make()
        self.assertEqual(Pretend.calls, [])

    def test_wrong_things(self):
        self.put('game/Small.dll', b'a small librarY')
        self.problem('(?s)Small.dll.*not the one of version 1')
        os.remove(os.path.join(self.game, 'Small.dll'))
        self.problem('Small.dll.* is missing')
        self.put('game/SMALL.DLL', b'a small library')  # Windows does not mind the size of letters
        self.put('tools/arm/lifter.exe', b'Lifter')
        self.problem('missing or damaged: lifter.exe')
        self.put('tools/arm/lifter.exe', b'lifter')
        os.remove(os.path.join(self.game, 'game_scarlett_master.exe'))
        self.problem('The game is not in')

    def test_wrong_folders(self):
        for out, words in ((self.game, 'cannot go into'), (os.path.join(self.here, 'x'), 'cannot go into'), (os.path.join(self.home, *['a' * 60] * 4), 'too long')):
            self.out = out
            self.problem(words)

    def test_no_room(self):
        arm.SPARE = 1e15
        self.problem('not enough room')

    def test_command(self):
        before, arm.Work = arm.Work, Pretend
        try:
            for more, words, code in (([], 'is finished: 4 files', 0), (['--look'], '0 of 4 pieces', 0), (['--lines'], 'is finished', 0)):
                said, sys.argv = io.StringIO(), ['x', '--game', self.game, '--out', self.out, *more]
                with contextlib.redirect_stdout(said):
                    said.reconfigure = lambda **k: None
                    self.assertEqual(arm.main(), code)
                self.assertIn(words, said.getvalue())
        finally:
            arm.Work = before


class App(Arm):
    """The package: made of plain parts and the libraries."""

    def setUp(self):
        super().setUp()
        self.libraries = self.make()
        entries = [dict(name='Payload/', mode=0o40755, packed=False), dict(name='Payload/BareMetal.app/', mode=0o40755, packed=False)]
        for part, data, mode in (('BareMetal', b'program' * 1000, 0o100755), ('web/index.html', b'page', 0o100644)):
            self.put('tools/app/' + part, data)
            entries.append(dict(name='Payload/BareMetal.app/' + part, mode=mode, packed=part == 'BareMetal', part=part, bytes=len(data), sha256=digest(data)))
        for name, data in self.made.items():
            entries.append(dict(name='Payload/BareMetal.app/Frameworks/' + name, mode=0o100755, packed=True, library=name, bytes=len(data), sha256=digest(data)))
        self.entries = entries
        self.put('tools/arm/app.json', json.dumps(dict(entries=entries)).encode())

    def test_package(self):
        told = []
        path = app_package.make(self.libraries, self.out, lambda *a: told.append(a[0]))
        self.assertEqual(told[-1], 100)
        with zipfile.ZipFile(path) as z:
            self.assertEqual([(i.filename, i.external_attr >> 16, i.create_system) for i in z.infolist()], [(e['name'], e['mode'], 3) for e in self.entries])
            self.assertEqual([digest(z.read(e['name'])) for e in self.entries if 'bytes' in e], [e['sha256'] for e in self.entries if 'bytes' in e])
        first = arm.sha(path)
        self.assertEqual(arm.sha(app_package.make(self.libraries, self.out)), first)

    def test_wrong_parts(self):
        self.put('tools/app/web/index.html', b'pagE')
        with self.assertRaisesRegex(arm.Problem, 'web/index.html'):
            app_package.make(self.libraries, self.out)
        self.assertEqual(os.listdir(self.out), [arm.RESULT])
        os.remove(os.path.join(self.libraries, 'libsmall.dylib'))
        with self.assertRaisesRegex(arm.Problem, 'libsmall.dylib is missing'):
            app_package.make(self.libraries, self.out)


# The tests of Arm need not run a second time with App's start.
for name in [n for n in dir(Arm) if n.startswith('test_')]:
    setattr(App, name, None)

if __name__ == '__main__':
    unittest.main()
