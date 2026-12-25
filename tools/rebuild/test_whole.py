#!/usr/bin/env python3
"""python -B test_whole.py: whole.py and its window with a made-up game and made-up tools (stand_in.py). Needs neither the game nor the folder."""
import io
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from unittest import mock

sys.dont_write_bytecode = True
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path[:0] = [HERE, os.path.join(HERE, '..', 'ios'), os.path.join(HERE, 'window')]
import gather
import stand_in
import whole

rebuild = whole.rebuild


def said(text):
    """What whole.py told the window: a list of (event, fields)."""
    out = []
    for line in text.splitlines():
        name, *fields = line.split('\t')
        out.append((name, {k: v.replace('\\n', '\n').replace('\\\\', '\\') for k, _, v in (f.partition('=') for f in fields)}))
    return out


class Bench(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(ignore_cleanup_errors=True)
        self.addCleanup(folder.cleanup)
        self.at = os.path.realpath(folder.name)
        self.home, self.game = map(os.path.abspath, stand_in.make(self.at))
        self.out = os.path.join(self.at, 'out')
        self.env = dict(os.environ, LOCALAPPDATA=os.path.join(self.at, 'local'), STAND_IN_SECONDS='0')
        local = mock.patch.dict(os.environ, LOCALAPPDATA=self.env['LOCALAPPDATA'])
        local.start(), self.addCleanup(local.stop)

    def start(self, *args, **env):
        return subprocess.Popen([sys.executable, '-B', os.path.join(self.home, 'tools', 'whole.py'), *args, '--window'], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                stderr=subprocess.PIPE, text=True, encoding='utf-8', env=dict(self.env, **env))

    def run_it(self, **env):
        p = self.start('run', '--game', self.game, '--to', self.out, **env)
        out, err = '', ''
        try:
            while (line := p.stdout.readline()):  # its input stays open, as the window holds it
                out += line
            err = p.stderr.read()
        finally:
            p.stdin.close(), p.stdout.close(), p.stderr.close()
        return p.wait(60), said(out), err

    def details(self):
        with open(os.path.join(self.out, 'rebuild work', 'details.txt'), encoding='utf-8') as f:
            return f.read()


class Runs(Bench):
    def test_from_the_game_to_the_app_and_a_second_start_makes_nothing_again(self):
        code, events, err = self.run_it()
        self.assertEqual((code, events[-1][0], err), (0, 'done', ''), events[-1])
        self.assertEqual(sorted(os.listdir(self.out)), ['BareMetal VI Setup.exe', 'BareMetal VI game set', 'BareMetal VI.ipa', 'NEXT STEPS.txt', 'rebuild work'])
        self.assertFalse(os.path.exists(os.path.join(self.out, 'rebuild work', 'program')))
        steps = [f for n, f in events if n == 'step']
        self.assertEqual(list(dict.fromkeys(f['name'] for f in steps)), list(whole.STEPS))
        everything = [float(f['all']) for f in steps]
        self.assertGreater(everything[-1], 99.9)
        self.assertEqual(len(events[-1][1]['next'].split('\n')), 4)
        runs = self.details().count('stage2')
        code, events, _ = self.run_it(STAND_IN_BREAK='arm_program.py')
        self.assertEqual((code, self.details().count('stage2')), (0, runs))

    def test_stopped_in_the_middle_it_goes_on(self):
        for step, broken in (('2', False), ('3', False), ('3', True)):
            p = self.start('run', '--game', self.game, '--to', self.out, STAND_IN_SECONDS='2')
            out = ''
            while (line := p.stdout.readline()):
                out += line
                if line.startswith('step\tnumber=' + step) and 'percent=0' not in line and not p.stdin.closed:
                    if broken:  # the window was ended by force
                        p.stdin.close()
                    else:
                        p.stdin.write('stop\n'), p.stdin.close()
            code = p.wait(60)
            p.stdout.close(), p.stderr.close()
            self.assertEqual((code, said(out)[-1][0]), (2, 'stopped'), said(out)[-1])
        self.assertEqual(self.run_it()[0], 0)
        self.assertEqual([self.details().count(f'unit {n} made') for n in range(20)], [1] * 20)

    def test_a_step_that_fails_says_why(self):
        for step in ('arm_program.py', 'app_package.py'):
            code, events, _ = self.run_it(STAND_IN_BREAK=step)
            self.assertEqual((code, events[-1]), (1, ('problem', {'text': 'The stand-in was told to fail.'})))
        os.remove(os.path.join(self.home, 'tools', 'arm_program.py'))
        self.assertIn('missing', self.run_it()[1][-1][1]['text'])

    def test_a_damaged_game_shows_in_the_first_step(self):
        with open(os.path.join(self.game, 'script.rpf'), 'r+b') as f:
            f.write(b'XX')
        code, events, _ = self.run_it()
        self.assertEqual((code, events[-1][0]), (1, 'problem'))
        self.assertRegex(events[-1][1]['text'], r'^This file of your game is damaged:\n.*script\.rpf\nThe size is right')
        self.assertEqual({f['number'] for n, f in events if n == 'step'}, {'1'})

    def test_a_second_work_in_the_same_folder(self):
        os.makedirs(os.path.join(self.out, 'rebuild work'))
        held = rebuild.locked(os.path.join(self.out, 'rebuild work', 'whole.lock'))
        try:
            code, events, _ = self.run_it()
        finally:
            held.close()
        self.assertEqual((code, 'already running' in events[-1][1]['text']), (1, True))


class Choices(Bench):
    def setUp(self):
        super().setUp()
        for name, value in dict(HERE=os.path.join(self.home, 'tools'), HOME=self.home).items():
            p = mock.patch.object(rebuild, name, value)
            p.start(), self.addCleanup(p.stop)
        p = mock.patch.object(whole, 'HERE', os.path.join(self.home, 'tools'))
        p.start(), self.addCleanup(p.stop)
        self.rec = whole.recipe()

    def test_which_folder_is_the_game(self):
        self.assertEqual(whole.choose_game(self.game, self.rec), self.game)
        self.assertEqual(whole.choose_game(os.path.join(self.game, 'data', 'ttdb'), self.rec), self.game)  # one inside it
        os.makedirs(os.path.join(self.at, 'above', 'x'))
        shutil.copytree(self.game, os.path.join(self.at, 'above', 'x', 'GTA'))
        self.assertEqual(whole.choose_game(os.path.join(self.at, 'above'), self.rec), os.path.join(self.at, 'above', 'x', 'GTA'))  # one above it
        os.makedirs(os.path.join(self.at, 'e', 'f', 'g', 'h'))
        for place, words in ((os.path.join(self.at, 'e', 'f', 'g', 'h'), 'Choose the folder that holds the game'), (os.path.join(self.at, 'gone'), 'Is its drive connected')):
            self.assertRaisesRegex(whole.Problem, words, whole.choose_game, place, self.rec)
        os.remove(os.path.join(self.game, 'script.rpf'))
        self.assertRaisesRegex(whole.Problem, '1 of the files of this game are missing', whole.choose_game, self.game, self.rec)

    def test_another_version_is_named(self):
        _, game = stand_in.make(os.path.join(self.at, 'old'), wrong_version=True)
        self.assertRaisesRegex(whole.Problem, r'This is version 1\.0\.0\.9 of the game', whole.choose_game, game, self.rec)

    def test_where_the_result_goes(self):
        full = os.path.join(self.at, 'full')
        os.makedirs(os.path.join(full, 'photos'))
        self.assertEqual(whole.choose_place(full, self.game, self.rec)[0], os.path.join(full, whole.RESULT))
        self.assertEqual(whole.choose_place(self.out, self.game, self.rec)[0], self.out)
        self.assertEqual((os.listdir(full), os.path.exists(self.out)), (['photos'], False))  # looking leaves nothing behind
        os.makedirs(os.path.join(self.at, 'backup', rebuild.SET))
        with open(os.path.join(self.at, 'backup', rebuild.SET, 'set.json'), 'w'):
            pass
        for place, words in ((os.path.join(self.home, 'made'), 'folder of this program'), (os.path.join(self.game, 'x'), 'only read'), (os.path.join(self.at, 'backup'), 'perhaps your backup')):
            self.assertRaisesRegex(whole.Problem, words, whole.choose_place, place, self.game, self.rec)
        with mock.patch.object(rebuild, 'filesystem', lambda _: 'FAT32'):
            self.assertRaisesRegex(whole.Problem, 'FAT32', whole.choose_place, self.out, self.game, self.rec)
        with mock.patch.object(whole, 'free', lambda _: 5e9):
            self.assertRaisesRegex(whole.Problem, r'not enough room .* 11\.0 GB are needed, 5\.0 GB are free', whole.choose_place, self.out, self.game, self.rec)

    def test_the_usual_place_is_never_in_the_folder_that_is_carried(self):
        beside = os.path.join(self.at, whole.RESULT)
        with mock.patch.object(whole, 'drives', lambda: []):
            self.assertEqual(whole.usual_place(1), beside)
            whole.remember(game=self.game, to=self.out, speed='half')
            self.assertEqual(whole.usual_place(1), beside)  # nothing was begun there
            os.makedirs(os.path.join(self.out, 'rebuild work'))
            with open(os.path.join(self.out, 'rebuild work', 'steps.json'), 'w'):
                pass
            self.assertEqual(whole.usual_place(1), self.out)

    def test_a_drive_that_was_pulled(self):
        os.makedirs(self.out)
        w = whole.Whole(lambda *_, **__: None, self.game, self.out, 1)
        w.game, w.log = self.game, io.StringIO()
        w.gone()
        shutil.move(self.game, self.game + '2')
        self.assertIn('The drive with your game is not connected any more', whole.trouble(OSError(5, 'x'), w))
        os.rmdir(self.out)
        self.assertIn('The drive with the result is not connected any more', whole.trouble(rebuild.Failed('x'), w))

    def test_time_left_does_not_count_the_sleep_of_the_pc(self):
        told, clock = [], [1000.0]
        w = whole.Whole(lambda _, **f: told.append(f), self.game, self.out, 4)
        w.plan = [0, 100, 0, 0, 0]
        with mock.patch.object(whole.time, 'monotonic', lambda: clock[0]):
            w.begin(2)
            for n in range(1, 41):
                clock[0] += 20
                w.at(n)
            before = told[-1]['left']
            self.assertAlmostEqual(before, 1200, delta=60)  # 20 seconds for each per cent, whatever the plan said
            clock[0] += 8 * 3600
            w.at(40)
            clock[0] += 20
            w.at(41)
        self.assertAlmostEqual(told[-1]['left'], before, delta=60)

    def test_only_the_app_that_was_made_here_is_right(self):
        path, arm = os.path.join(self.at, 'a.ipa'), os.path.join(self.at, 'arm')
        stand_in.put(os.path.join(arm, whole.LIBRARY), stand_in.LIBRARY)
        stand_in.app(path)
        whole.app_right(path, arm)
        for more in (dict(library=b'another'), dict(Payload__BareMetalVI_dot_app__embedded_dot_mobileprovision=b'x'), dict(other_dot_txt=b'x')):
            stand_in.app(path, **more)
            self.assertRaisesRegex(whole.Problem, 'not right', whole.app_right, path, arm)
        stand_in.app(path)
        with open(path, 'r+b') as f:
            f.seek(700)
            f.write(b'?')
        self.assertRaisesRegex(whole.Problem, 'not right', whole.app_right, path, arm)
        self.assertRaisesRegex(whole.Problem, 'not right', whole.app_right, path + 'x', arm)


class Words(unittest.TestCase):
    def test_lines_for_the_window(self):
        out = io.StringIO()
        whole.Lines(out)('x', name='a\\b\tc', text='1\n2')
        self.assertEqual(out.getvalue(), 'x\tname=a\\\\b\\tc\ttext=1\\n2\n')

    def test_texts_of_the_text_window_flow(self):
        self.assertEqual(whole.flow('one\ntwo'), 'one two')
        self.assertEqual(whole.flow('Damaged:\n  a\n  b\n  c\n  d\nGet them\nagain.'), 'Damaged:\na\nb\n... and 2 more, see "details.txt" in "rebuild work"\nGet them again.')
        self.assertEqual(whole.plain('\nThis does not work yet:\nNo.'), 'No.')
        self.assertNotIn('secret', whole.plain('Something went wrong.\nIf it stops here again, this is for the one who helps you: secret'))

    def test_ways_and_times(self):
        self.assertEqual([whole.ways(n) for n in (2, 24)], [dict(quiet=1, half=1, full=1), dict(quiet=3, half=12, full=22)])
        self.assertEqual([whole.rough(s) for s in (60, 1800, 6000, 13 * 3600, 46 * 3600, 80 * 3600)], ['about a minute', 'about 30 minutes', 'about 1 and a half hours', 'about 13 hours', 'about 2 days', 'about 3 days'])


@unittest.skipUnless(os.name == 'nt', 'Windows')
class Window(Bench):
    def setUp(self):
        super().setUp()
        import build_window
        self.exe = build_window.build(os.path.join(self.at, 'exe'))
        python = os.path.join(self.home, 'tools', 'python')  # (python.exe beside its folder: what lies in the real one is not here)
        subprocess.run(['cmd', '/c', 'mklink', '/J', python, sys.base_prefix], check=True, capture_output=True)
        self.addCleanup(os.rmdir, python)

    def test_nothing_of_this_pc_is_in_it(self):
        with open(self.exe, 'rb') as f:
            data = f.read()
        self.assertIsNone(gather.whose(data, [os.environ.get('USERNAME', 'nobody').encode()]))
        self.assertLess(len(data), 200_000)

    def test_a_start_a_stop_and_the_end(self):
        import hands
        whole.remember(game=self.game, to=self.out, speed='half')
        os.makedirs(os.path.join(self.out, 'rebuild work'))
        with open(os.path.join(self.out, 'rebuild work', 'steps.json'), 'w'):
            pass
        p = subprocess.Popen([self.exe, '--home', self.home], env=dict(self.env, STAND_IN_SECONDS='1'))
        try:
            win = hands.until(lambda: hands.windows(p.pid))[0]
            if len(hands.windows(p.pid)) == 0:
                self.skipTest('another one is open')
            sees = lambda text: lambda: any(text in t for t in hands.words(win))
            ready = lambda: any(t == 'Start' and hands.u.IsWindowEnabled(hands.ctypes.c_void_p(c)) for c, t in hands.parts(win))
            hands.until(ready)
            hands.press(win, 'Start')
            hands.until(sees('Step 3 of 5'))
            hands.press(win, 'Stop')
            hands.until(sees('Nothing is lost'))
            hands.until(ready)
            hands.press(win, 'Start')
            hands.until(lambda: 'Finished' in hands.words(win), 60)
            hands.press(win, 'Close')
            self.assertEqual(p.wait(20), 0)
        finally:
            p.kill()
        self.assertTrue(os.path.exists(os.path.join(self.out, whole.APP)))


if __name__ == '__main__':
    unittest.main()
