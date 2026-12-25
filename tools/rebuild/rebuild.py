#!/usr/bin/env python3
"""Makes the files of the game for the iPhone again, from your own copy of the game.

  Double-click "Rebuild the game files.cmd". It asks for everything it needs.
  It makes the files of the game. The app itself (.ipa) is not made here, and this program neither has nor needs it.

  rebuild.py [GAME] [--game FOLDER] [--to FOLDER] [--speed quiet|half|full] [--threads N] [--yes] [--details]
             [--only ARCHIVE ...]     only these archives (a try-out: no complete set comes of it)
             [--look]                 only look whether everything is there, make nothing

It can be stopped at any time (Ctrl+C, or just close the window) and started again: finished files stay, and most of an
unfinished one too. The folder with the game is only read.

The way of each file is written down in tools/recipe.json (made by gather.py): two rounds, as on the days the present set
was made. The first round makes a small pack of an archive, the second one makes that pack cheap to read for a phone.
`HOW IT WORKS.md` beside it explains both, and what is taken from the folder "finished" instead."""

import argparse
import ctypes
import errno
import hashlib
import json
import os
import re
import shutil
import struct
import subprocess
import sys
import time
import traceback

HERE = os.path.dirname(os.path.abspath(__file__))
HOME = os.path.dirname(HERE)
SET, WORK = 'BareMetal VI game set', 'rebuild work'
MAP = 'levels.rpf'
NAMES = ('Grand Theft Auto VI', 'GTA-VI', 'GTA VI', 'GTAVI', 'GTA6')  # folders the game may lie in, see `usual_places`
SPARE = 3e9  # bytes that stay free on the drive
LONGEST = 140  # letters of the folder for the result: Windows ends at 259, and up to 105 come after it
END = 259  # letters of a whole path that Windows takes everywhere


class Problem(Exception):
    """Something the person has to put right; the text says what."""


class Failed(Exception):
    """A tool ended with an error; the text is for the details."""


class Wrong(Failed):
    """What was made is not right. Going on from it helps nobody: it has to be made anew."""


def gb(n):
    return f'{n / 1e9:.1f} GB' if n >= 1e9 else f'{n / 1e6:.1f} MB' if n >= 1e5 else f'{max(1, round(n / 1e3))} KB'


def duration(s):
    if s < 90:
        return '1 second' if s < 1.5 else f'{round(s)} seconds'
    return f'{round(s / 60)} minutes' if s < 5400 else f'{s / 3600:.1f} hours'


def flat(archive):
    return archive.replace('/', '+') + '.gpk'


def sha(path, told=None):
    h = hashlib.sha256()
    with open(path, 'rb', buffering=0) as f:
        while piece := f.read(8 << 20):
            h.update(piece)
            if told:
                told(len(piece))
    return h.hexdigest()


def size(path):
    try:
        return os.path.getsize(path)
    except OSError:
        return 0


def move(source, target):
    """os.replace, but patient: a virus scanner may hold a new file for a moment."""
    for wait in (0.2, 0.5, 1, 3, 10, 30, None):
        try:
            return os.replace(source, target)
        except PermissionError:
            if wait is None:
                raise
            time.sleep(wait)


# ---- Windows: children end with this program, the PC does not fall asleep meanwhile

def leash():
    """A job object: whatever this program starts ends when it ends, however that is."""
    if os.name != 'nt':
        return None
    k = ctypes.WinDLL('kernel32', use_last_error=True)
    k.CreateJobObjectW.restype = ctypes.c_void_p
    k.GetCurrentProcess.restype = ctypes.c_void_p
    job = k.CreateJobObjectW(None, None)
    info = (ctypes.c_uint64 * 18)()  # JOBOBJECT_EXTENDED_LIMIT_INFORMATION, 144 bytes; the flags are at byte 16
    info[2] = 0x2000  # KILL_ON_JOB_CLOSE
    k.SetInformationJobObject(ctypes.c_void_p(job), 9, ctypes.byref(info), 144)
    k.AssignProcessToJobObject(ctypes.c_void_p(job), ctypes.c_void_p(k.GetCurrentProcess()))
    return job


def awake(on):
    if os.name == 'nt':
        ctypes.windll.kernel32.SetThreadExecutionState(0x80000001 if on else 0x80000000)


def clicks(pause):
    """Whether a click into the window holds the program until a key is pressed, as Windows does by default. One click
    would cost the night. Gives what it was."""
    if os.name != 'nt' or not sys.stdin.isatty():
        return False
    k, mode = ctypes.WinDLL('kernel32'), ctypes.c_uint32()
    k.GetStdHandle.restype = ctypes.c_void_p
    window = ctypes.c_void_p(k.GetStdHandle(-10))
    k.GetConsoleMode(window, ctypes.byref(mode))
    k.SetConsoleMode(window, mode.value & ~0x40 | 0x80 | (0x40 if pause else 0))  # ENABLE_QUICK_EDIT_MODE, ENABLE_EXTENDED_FLAGS
    return bool(mode.value & 0x40)


def filesystem(folder):
    """NTFS, exFAT, FAT32 ... of the drive with `folder`; nothing if Windows does not say."""
    if os.name != 'nt':
        return ''
    name = ctypes.create_unicode_buffer(64)
    ctypes.windll.kernel32.GetVolumeInformationW(os.path.splitdrive(os.path.abspath(folder))[0] + '\\', None, 0, None, None, None, name, 64)
    return name.value


def memory():
    """Bytes of memory of this PC."""
    if os.name != 'nt':
        return 32 << 30
    m = (ctypes.c_uint64 * 8)()
    m[0] = 64
    ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(m))
    return m[1]


# ---- The screen

class Screen:
    """One line that moves, and lines that stay. Everything technical goes to details.txt."""

    def __init__(self, log, details):
        self.live, self.log, self.details, self.width = sys.stdout.isatty(), open(log, 'a', encoding='utf-8'), details, 0

    def say(self, text=''):
        self.wipe()
        print(text, flush=True)
        self.note(text)

    def note(self, text):
        self.log.write(f'{time.strftime("%Y-%m-%d %H:%M:%S")} {text}\n')
        self.log.flush()

    def tool(self, text):
        self.note(text)
        if self.details:
            self.wipe()
            print('   ' + text, flush=True)

    def moving(self, text):
        if self.live:
            text = text[:shutil.get_terminal_size().columns - 1]
            print('\r' + text.ljust(self.width), end='', flush=True)
            self.width = len(text)

    def wipe(self):
        if self.live and self.width:
            print('\r' + ' ' * self.width + '\r', end='')
            self.width = 0


# ---- The work on one archive

class Rebuild:
    def __init__(self, recipe, game, out, threads, screen, only=None):
        self.recipe, self.game, self.screen = recipe, game, screen
        self.set, self.work = os.path.join(out, SET), os.path.join(out, WORK)
        # Each worker of the first round holds up to 1.5 GB for a moment.
        self.threads = max(1, min(threads, 61, int(memory() / 1.5e9)))
        self.archives = [a for a in recipe['archives'] if not only or a['name'].lower() in only]
        self.state_path, self.state = os.path.join(self.work, 'state.jsonl'), {}
        if os.path.exists(self.state_path):
            with open(self.state_path, encoding='utf-8') as f:
                for line in f:
                    try:
                        row = json.loads(line)
                        self.state[row['file']] = row
                    except (ValueError, KeyError):
                        pass  # a line that was cut off by a stop
        # What each file of the set has to be now. After a newer recipe, what was made by an older one is not finished any more.
        order = ''
        if os.path.exists(os.path.join(HERE, 'map-order.json')):
            with open(os.path.join(HERE, 'map-order.json'), encoding='utf-8') as f:
                order = ' ' + str(json.load(f).get('sha256'))
        self.known = {flat(a['name']): a['sha256'] + (order if a['name'] == MAP else '') for a in recipe['archives']}
        self.known |= {f.get('file') or 'game+' + f['name']: f['sha256'] for f in recipe['programs'] + recipe['finished']}
        self.child, self.different, self.right = None, [], set()
        self.total = sum(a['work'] for a in self.archives)
        self.left, self.spent, self.did = self.total, 0.0, 0.0

    # -- notes about finished files

    def finished(self, name):
        """Is this file of the set done, and as it was when it was checked?"""
        path, row = os.path.join(self.set, name), self.state.get(name)
        return row if row and row.get('known') == self.known.get(name) and os.path.exists(path) and [size(path), os.stat(path).st_mtime_ns] == row['now'] else None

    def finish(self, name, digest, same):
        path = os.path.join(self.set, name)
        row = dict(file=name, now=[size(path), os.stat(path).st_mtime_ns], sha256=digest, same=same, known=self.known.get(name))
        self.keep(row)

    def keep(self, row):
        self.state[row['file']] = row
        with open(self.state_path, 'a', encoding='utf-8') as f:
            f.write(json.dumps(row) + '\n')

    # -- running a tool

    def tool(self, args, libs, watch=None, expected=0, title='', share=(0, 1)):
        """Runs a tool, shows how far its file `watch` is, and gives its last line."""
        env = {k: v for k, v in os.environ.items() if not k.upper().startswith('PYTHON')}
        env.update(PYTHONPATH=os.path.join(HERE, libs), PYTHONNOUSERSITE='1', PYTHONIOENCODING='utf-8',
                   LIBOPUS=os.path.join(HERE, 'bin', 'opus.dll'), LIBDEFLATE=os.path.join(HERE, 'bin', 'libdeflate.dll'), TMP=self.work, TEMP=self.work,
                   PYTHONPYCACHEPREFIX=os.path.join(self.work, 'python'))  # (what Python compiles for a quick start: never among the tools)
        said = os.path.join(self.work, 'tool.txt')
        self.screen.note('run ' + subprocess.list2cmdline(args))
        begun = time.monotonic()
        with open(said, 'w', encoding='utf-8') as out:
            # BELOW_NORMAL_PRIORITY_CLASS | CREATE_NEW_PROCESS_GROUP: Ctrl+C is this program's to handle
            self.child = subprocess.Popen(args, stdin=subprocess.DEVNULL, stdout=out, stderr=out, env=env, cwd=self.work,
                                          creationflags=0x4200 if os.name == 'nt' else 0)
            while self.child.poll() is None:
                try:
                    self.child.wait(1)
                except subprocess.TimeoutExpired:
                    pass
                part = min(1.0, max((size(w) for w in watch or ()), default=0) / expected) if expected else 0
                self.progress(title, share[0] + (share[1] - share[0]) * part)
        code, self.child = self.child.returncode, None
        with open(said, encoding='utf-8', errors='replace') as f:
            text = f.read().strip()
        for line in text.splitlines()[-40:]:
            self.screen.tool(line)
        self.screen.note(f'exit {code} after {time.monotonic() - begun:.1f} s')
        if code:
            raise Failed(f'{os.path.basename(args[1] if args[0] == sys.executable else args[0])} ended with {code}: ' + ' | '.join(text.splitlines()[-3:]))
        return text.splitlines()[-1] if text else ''

    def progress(self, title, part):
        now = self.did + self.weight * part
        text = f'{title}: {100 * part:.0f} %'
        elapsed = time.monotonic() - self.begun
        if elapsed > 120 and now > 0:
            text += f'.  Everything: {100 * (1 - (self.left - self.weight * part) / self.total):.0f} %, about {duration((self.left - self.weight * part) * elapsed / now)} left'
        self.screen.moving(text)

    def python(self, script, *args):
        return [sys.executable, os.path.join(HERE, *script.split('/')), *map(str, args)]

    def lists(self, name):
        return os.path.join(HERE, 'lists', name)

    # -- the first round

    def first(self, a, folder, title):
        """The small pack of the archive `a`; gives its path."""
        original, kind, jobs = os.path.join(self.game, a['name']), a['first'], ('--jobs', self.threads)
        ready = os.path.join(folder, 'first.gpk')
        if os.path.exists(ready):
            return ready
        one, two = os.path.join(folder, 'one.gpk'), os.path.join(folder, 'two.gpk')
        begin = 0.0
        sound = os.path.join(folder, 'sound')
        if kind in ('audio', 'story'):
            index = self.lists('awc_index.jsonl' if kind == 'audio' else 'awc_index_story000.jsonl')
            base = ('batch', index, original, sound, '--sfx-kbps', 12, '--music-kbps', 12, '--min-kbps', 16, '--workers', self.threads)
            # Two runs for audio.rpf: the voices were left out in the first one, and only files without a result get the second.
            for n, more in enumerate(((), ('--dialogue-kbps', 6)) if kind == 'audio' else (('--dialogue-kbps', 6),)):
                if not os.path.exists(sound + f'.{n}.done'):
                    self.tool(self.python('stage1/awc_reencode.py', *base, *more), 'libs1', [os.path.join(sound, 'manifest.jsonl')], a['sound_notes'], title + ', sound', (0, 0.5))
                    open(sound + f'.{n}.done', 'w').close()
            begin = 0.5
        if kind not in ('raw', 'movies') and not os.path.exists(one):
            more = {'rpf': (), 'map': (), 'audio': (), 'story': (), 'bvh': ('--bvh-blob',)}.get(kind)
            if more is None:
                more = ('--map', self.lists('ttdb_map2.jsonl'), '--drop-top', 512, '--lambda', 2.0, '--half-top', 0 if kind == 'ttpf-whole' else 512,
                        '--drop-scores', self.lists('drop_scores.jsonl'), '--drop-psnr', 0)
            self.tool(self.python('stage1/phonepack2_map_go_on.py' if kind == 'map' else 'stage1/phonepack2.py', 'ttpf' if kind.startswith('ttpf') else 'rpf', original, one, *jobs, *more), 'libs1',
                      [one, one + '.part'], a['small'], title + ', round 1', (begin, 0.7))
        if kind.startswith('ttpf'):
            move(one, ready)
            return ready
        more = []
        if kind in ('audio', 'story'):
            more += ['--awc', sound]
        if kind in ('movies', 'story'):
            more += ['--movies', self.lists('movies_done'), '--movies-out', self.stand_ins(), '--archive', 'movies' if kind == 'movies' else 'story000']
        source = ['--from-raw', original] if kind in ('raw', 'movies') else [one, original]
        self.tool(self.python('stage1/gpk_post.py', *source, two, *jobs, *more), 'libs1', [two, two + '.part'], a['small'], title + ', round 1', (0.7, 0.75))
        move(two, ready)
        for path in (one, sound):
            shutil.rmtree(path, ignore_errors=True) if os.path.isdir(path) else os.path.exists(path) and os.remove(path)
        return ready

    def stand_ins(self):
        """The films lie in a file of their own, so round 2 throws the clips of round 1 away. A byte stands for each."""
        folder = os.path.join(self.work, 'films')
        os.makedirs(folder, exist_ok=True)
        for note in os.scandir(self.lists('movies_done')):
            with open(note.path, encoding='utf-8') as f:
                path = os.path.join(folder, json.load(f)['file'])
            if not os.path.exists(path):
                os.makedirs(os.path.dirname(path), exist_ok=True)
                with open(path, 'wb') as f:
                    f.write(b'-')
        return folder

    # -- the second round

    def second(self, a, folder, first, title):
        out = os.path.join(folder, 'pack.gpk')
        if os.path.exists(out):
            os.remove(out)
        more = ['--name', a['name'], '--jobs', self.threads]
        for k, name in (('hot', 'hot.txt'), ('plain', 'plain.txt'), ('never', 'never.txt')):
            more += ['--' + k, self.lists(name)]
        kind, held = a['second'], self.lists('held.txt')
        if kind == 'archive':
            more += ['--films', self.lists('films791.txt')]
        else:
            more += {'sharp': ['--exact', 'all', '--fast', 'all'], 'ground': ['--exact', held, '--fast', 'exact', '--ready', 'DUMP'],
                     'held': ['--exact', held, '--fast', 'all', '--ready', 'DUMP'], 'walls': ['--exact', held, '--fast', 'all', '--ready', 'DUMP', '--slow'],
                     'rooms': ['--exact', held, 'tops', '--fast', 'all']}[kind]
            more = [os.path.join(HERE, 'bin', 'dump.exe') if m == 'DUMP' else m for m in more]
        # (The tool notes the path of `first` to know its own unfinished work again. Below the work folder it stays the same when a
        # USB drive gets another letter.)
        self.tool(self.python('stage2/repack_first_five.py' if a.get('dictionaries') == 'xz' else 'stage2/repack.py', os.path.relpath(first, self.work), os.path.join(self.game, a['name']), out, *more), 'libs2', [out + '.part', out], a['bytes'],
                  title + ', round 2', (0.75, 0.95))

    # -- one archive from the beginning to the end

    def archive(self, a, number, of):
        """Makes one archive. When a tool fails, it goes on once from what is there, then once more from the beginning: what a stop or a
        full drive left behind may be the reason."""
        folder = os.path.join(self.work, a['name'].replace('/', '+'))
        for attempt in (1, 2, 3):
            try:
                return self.make(a, number, of, folder)
            except Failed as e:
                self.screen.note(f'{a["name"]}, attempt {attempt}: {e}')
                free = shutil.disk_usage(self.work).free
                if free < SPARE / 3:
                    raise Problem(f'The drive is full, only {gb(free)} are free. Something else was written to it meanwhile. Make room, then start again: it goes on.') from None
                self.original_right(a)
                if attempt == 3 or attempt == 2 and isinstance(e, Wrong):
                    raise
                if attempt == 2 or isinstance(e, Wrong):
                    shutil.rmtree(folder, ignore_errors=True)
                self.screen.say(f'{number} of {of}  {a["words"]} ({a["name"]}): that did not work. It is tried again{" from its beginning" if not os.path.exists(folder) else ""}.')
                time.sleep(5)

    def originals(self):
        """Reads each archive of the game that is still needed once, before the work: the sizes were looked at already, now every byte is.
        A pack of a damaged archive would be faithful to the damage, and no later check against that archive would find anything."""
        todo, bad = [], []
        for a in self.archives:
            stat = os.stat(os.path.join(self.game, a['name']))
            row = dict(file='original ' + a['name'], now=[stat.st_size, stat.st_mtime_ns], sha256=a.get('original_sha256'))
            if row['sha256'] and not self.finished(flat(a['name'])) and self.state.get(row['file']) != row:
                todo.append((a, row))
        if not todo:
            return
        self.screen.say('First your game is read once, to see whether it is undamaged. From a quick drive that takes some minutes, from a slow one an hour.')
        total, seen, begun = sum(a['original'] for a, _ in todo), 0, time.monotonic()

        def told(n):
            nonlocal seen
            seen += n
            spent = time.monotonic() - begun
            self.screen.moving(f'Reading the game: {100 * seen / total:.0f} %' + (f', about {duration((total - seen) * spent / seen)} left' if spent > 5 else ''))
        for a, row in todo:
            if sha(os.path.join(self.game, a['name']), told) == row['sha256']:
                self.keep(row)
            else:
                bad.append(a['name'])
        if bad:
            raise self.damaged(bad)

    def damaged(self, names):
        for name in names:
            shutil.rmtree(os.path.join(self.work, name.replace('/', '+')), ignore_errors=True)  # it was made from the damaged one
        return Problem(f'{len(names)} files of your game are damaged:\n' * (len(names) > 1) + 'This file of your game is damaged:\n' * (len(names) == 1)
                       + ''.join(f'  {os.path.join(self.game, *n.split("/"))}\n' for n in names[:20])
                       + f'The size is right, but not the contents of version {self.recipe["version"]}. Get {"this one file" if len(names) == 1 else "these files"} (or the game) again '
                         'from where you have it, then start again.\nWhat is finished stays.')

    def original_right(self, a):
        """After something went wrong: did the original change since it was read, or does its drive read it wrongly now?"""
        if a.get('original_sha256') and a['name'] not in self.right:
            self.screen.moving(f'Reading {a["name"]} of the game once more, to see whether it is undamaged')
            if sha(os.path.join(self.game, a['name'])) != a['original_sha256']:
                raise self.damaged([a['name']])
            self.right.add(a['name'])

    def make(self, a, number, of, folder):
        name = flat(a['name'])
        done = self.finished(name)
        if done and os.path.exists(os.path.join(self.set, name + '.done')):
            if not done['same']:
                self.different.append(a['name'])
            self.left -= a['work']
            return
        title, self.weight = f'{number} of {of}  {a["words"]} ({a["name"]})', a['work']
        begun = time.monotonic()
        os.makedirs(folder, exist_ok=True)
        need = a['peak'] - sum(size(os.path.join(d, f)) for d, _, fs in os.walk(folder) for f in fs)
        free = shutil.disk_usage(self.work).free
        if free < need + SPARE:
            raise Problem(f'The drive has {gb(free)} free, {a["name"]} needs {gb(need + SPARE)} while it is made. Make room, then start again.')
        first, out = os.path.join(folder, 'first.gpk'), os.path.join(folder, 'pack.gpk')
        if not (os.path.exists(out) and os.path.exists(out + '.done')):
            self.first(a, folder, title)
            self.second(a, folder, first, title)
        self.progress(title + ', check', 0.96)
        digest = sha(out)
        same = digest == a['sha256']
        if same:
            if os.path.exists(first):
                os.remove(first)  # (the map needs the room)
            note = os.path.join(HERE, 'markers', name + '.done')
            shutil.copyfile(note if os.path.exists(note) else out + '.done', os.path.join(self.set, name + '.done'))
        else:
            # Another file than the one of the present set. If the game's own file is right, the app's own reader has to read every byte of it.
            self.original_right(a)
            check = subprocess.run([os.path.join(HERE, 'bin', 'gpk_check.exe'), out, out + '.more', os.path.join(self.game, a['name']), str(self.threads), first],
                                   input='whole\n', text=True, capture_output=True)
            last = (check.stdout.strip().splitlines() or [check.stderr.strip() or 'no answer'])[-1]
            self.screen.tool(f'{a["name"]}: another file than before ({digest}); the check says: {last}')
            if check.returncode or not last.startswith('ok like-source '):
                raise Wrong(f'{a["name"]}: the finished file is not right: {last}')
            shutil.copyfile(out + '.done', os.path.join(self.set, name + '.done'))
            self.different.append(a['name'])
        if a['name'] == MAP and same and os.path.exists(os.path.join(HERE, 'map-order.json')):
            digest, same = self.phone_order(a, out, title)
        else:
            move(out, os.path.join(self.set, name))
        self.finish(name, digest, same)
        shutil.rmtree(folder, ignore_errors=True)
        took = time.monotonic() - begun
        self.spent += took
        self.did += a['work']
        self.left -= a['work']
        self.screen.say(f'{number} of {of}  {a["words"]} ({a["name"]}): {gb(a["original"])} became {gb(size(os.path.join(self.set, name)))} in {duration(took)}, '
                        + ('exactly the file of the present set.' if same else 'checked. Not the same bytes as in the present set.'))

    def phone_order(self, a, pack, title):
        """The map came to the iPhone in portions, so its file there has the same content in another order. The set has it in that order, too:
        then a repair in the app has nothing to do. The tables of that order are ready in tools/."""
        with open(os.path.join(HERE, 'map-order.json'), encoding='utf-8') as f:
            order = json.load(f)
        target = os.path.join(self.set, flat(MAP))
        with open(os.path.join(HERE, 'map-head.bin'), 'rb') as f:
            head = f.read()
        with open(os.path.join(HERE, 'map-runs.bin'), 'rb') as f:
            runs = list(struct.iter_unpack('<QQ', f.read()))
        whole, at = hashlib.sha256(head), len(head)
        with open(pack, 'rb', buffering=0) as source, open(target + '.new', 'wb', buffering=0) as out:
            out.write(head)
            held, count = [], 0
            for place, length in runs:
                source.seek(place)
                while length:
                    piece = source.read(min(length, 8 << 20))
                    if not piece:
                        raise Wrong('the map is cut short')
                    held.append(piece)
                    count += len(piece)
                    length -= len(piece)
                    if count >= 16 << 20:
                        data = b''.join(held)
                        whole.update(data)
                        out.write(data)
                        at += count
                        held, count = [], 0
                        self.progress(title + ', order', 0.96 + 0.04 * at / order['bytes'])
            data = b''.join(held)
            whole.update(data)
            out.write(data)
            os.fsync(out.fileno())
        if size(target + '.new') != order['bytes'] or order.get('sha256') and whole.hexdigest() != order['sha256']:
            raise Wrong('the map in the order of the phone is not what it was')
        move(target + '.new', target)
        shutil.copyfile(os.path.join(HERE, 'markers', flat(MAP) + '.phone.done'), os.path.join(self.set, flat(MAP) + '.done'))
        return whole.hexdigest(), True

    # -- the rest of the set

    def copies(self):
        """The programs of the game, from the game; and what cannot be made here, from the folder `finished`."""
        rows = [(os.path.join(self.game, p['name']), 'game+' + p['name'], p) for p in self.recipe['programs']]
        rows += [(os.path.join(HOME, 'finished', f['from']), f['file'], f) for f in self.recipe['finished']]
        for source, name, f in rows:
            if self.finished(name):
                continue
            if size(source) != f['bytes']:
                raise Problem(f'{source} is missing or is not the right one. {self.whence(f)}')
            self.screen.moving(f'Copying {f["name"]} ({gb(f["bytes"])})')
            target, h = os.path.join(self.set, name), hashlib.sha256()
            with open(source, 'rb', buffering=0) as i, open(target + '.new', 'wb', buffering=0) as o:
                while piece := i.read(8 << 20):
                    h.update(piece)
                    o.write(piece)
                os.fsync(o.fileno())
            if h.hexdigest() != f['sha256']:
                os.remove(target + '.new')
                raise Problem(f'{source} is damaged: it has the right size, but not the right contents. {self.whence(f)}')
            move(target + '.new', target)
            self.finish(name, h.hexdigest(), True)
        alone = os.path.join(self.set, 'films+films.alone')
        if not os.path.exists(alone):
            open(alone, 'wb').close()

    def whence(self, f):
        if 'file' in f:
            return ('It cannot be made from the game. Copy it again from where you have this folder a second time, or from a finished set: '
                    f'"{SET}", {f["file"]}. Then start again.')
        return 'Get this one file (or the game) again from where you have it, then start again.'

    def older(self):
        """Files this program made for an older recipe and that the set does not have any more: out of the set."""
        ours = {n + end for n in self.known for end in ('', '.done')}
        for name in (n for n in self.state if not n.startswith('original ')):
            for file in (name, name + '.done'):
                if file not in ours and os.path.exists(os.path.join(self.set, file)):
                    os.makedirs(os.path.join(self.work, 'older'), exist_ok=True)
                    move(os.path.join(self.set, file), os.path.join(self.work, 'older', file))

    def list(self):
        """set.json, the list the app checks everything by. Reads the whole set once more from the drive."""
        sys.path.insert(0, HERE)
        import make_set
        entries, known = [], {}
        for a in self.recipe['archives']:
            for end in ('', '.done'):
                entries.append(make_set.Entry('bootpack', a['name'] + '.gpk' + end, os.path.join(self.set, flat(a['name']) + end)))
        for home, path, name in [('game', p['name'], 'game+' + p['name']) for p in self.recipe['programs']] \
                + [(*f['key'].split('/', 1), f['file']) for f in self.recipe['finished']] + [('bootpack', make_set.ALONE, 'films+films.alone')]:
            entries.append(make_set.Entry(home, path, os.path.join(self.set, name)))
        by = {e.key: e for e in entries}
        for e in entries:
            if e.path.endswith('.gpk'):
                why = make_set.pack_problem(e, by.get(e.key + '.done'))
                if why:
                    raise Failed(f'{e.path}: {why}')
        entries.sort(key=lambda e: (e.path.endswith('.gpk.done'), make_set.HOMES.index(e.home), e.path))
        path = make_set.make(entries, list_file=os.path.join(self.set, make_set.LIST), name=SET, jobs=2)
        with open(path, encoding='utf-8') as f:
            rows = json.load(f)['files']
        for row in rows:
            name = make_set.flat(f"{row.get('in', 'bootpack')}/{row['path']}")
            if name in self.state and self.state[name]['sha256'] != row['sha256']:
                os.remove(path)
                os.remove(os.path.join(self.set, name))
                raise Problem(f'{name} on the drive was not what had been written there. The drive may be failing, or the PC was switched off while it wrote.\n'
                              'Start again: only this one file is made again. If it happens twice, use another drive.')
        return len(rows), sum(r['bytes'] for r in rows)

    def run(self, whole):
        self.begun, self.weight = time.monotonic(), 0
        for f in os.scandir(self.work):  # what the tools leave when they are ended by force
            if f.is_dir() and re.fullmatch('tmp[a-z0-9_]{8}', f.name):
                shutil.rmtree(f.path, ignore_errors=True)
        if whole:
            if os.path.exists(os.path.join(self.set, 'set.json')) and not all(self.finished(n) for n in self.known):
                os.remove(os.path.join(self.set, 'set.json'))  # (it would vouch for files that are being made anew)
            self.copies()  # first, so that a damaged one shows now and not after a night
            self.older()
        self.originals()
        self.begun = time.monotonic()
        for n, a in enumerate(self.archives, 1):
            self.archive(a, n, len(self.archives))
        if not whole:
            return None
        self.screen.say('Everything is made. Now the whole set is read once more, for its list.')
        return self.list()

    def stop(self):
        if self.child:
            if os.name == 'nt':  # with its helpers: this window may stay open for hours, and they would go on working
                subprocess.run(['taskkill', '/T', '/F', '/PID', str(self.child.pid)], stdin=subprocess.DEVNULL, capture_output=True, creationflags=0x200)
            self.child.kill()
            self.child.wait()


# ---- Before the start

def usual_places():
    """Folders on this PC that look like the game: beside this folder, in the usual folders of the user, near the beginning of each
    drive that is built in or plugged in. (Not network drives: one that is away holds Windows up for half a minute.)"""
    me = os.path.expanduser('~')
    roots = [os.path.dirname(HOME), HOME, os.path.join(me, 'Downloads'), os.path.join(me, 'Desktop'), os.path.join(me, 'Documents'), me]
    if os.name == 'nt':
        drives = [d for d in os.listdrives() if ctypes.windll.kernel32.GetDriveTypeW(d) in (2, 3)]
        roots += [os.path.join(d, *more) for d in drives for more in ((), ('Games',), ('XboxGames',), ('Downloads',))]
    found = []
    for root in roots:
        for name in ('', *NAMES):
            for below in ('', *NAMES, 'game', 'Content'):
                place = os.path.join(root, name, below).rstrip('\\/') if name or below else root
                if os.path.isfile(os.path.join(place, MAP)) and os.path.normcase(place) not in map(os.path.normcase, found):
                    found.append(place)
    return found


def find_game(asked, recipe, talk):
    """The folder with the game's archives, or a Problem."""
    sys.path.insert(0, HERE)
    import make_set
    places = [asked] if asked else usual_places()
    while True:
        why = 'I did not find the game by myself.'
        for place in places:
            try:
                if not os.path.isdir(place):
                    raise make_set.Problem(f'There is no folder {place}.')
                found, program = make_set.find_game(place)
                why = make_set.version_problem(found, program)
                if not why:
                    wrong = [a['name'] for a in recipe['archives'] if size(os.path.join(found, a['name'])) != a['original']]
                    if not wrong:
                        return found
                    why = f'{len(wrong)} of the files of this game are missing or have another size, for example {wrong[0]}. It has to be the unchanged game, version {recipe["version"]}.'
            except make_set.Problem as e:
                why = str(e)
            except OSError as e:
                why = f'{place} cannot be read ({e.strerror}).'
        if not talk:
            raise Problem(why)
        print(why + '\n')
        places = [ask('Where is the folder with the game? You can drag it into this window, then press Enter:')]


def ask(text, usual=''):
    print(text)
    try:
        said = input(f'[{usual}] > ' if usual else '> ').strip().strip('"').strip()
    except EOFError:
        raise Problem('Nobody answered. Start it again, or name the folders with --game and --to.') from None
    return said or usual


def place_for(game):
    """Checks a folder for the result: gives why it cannot be, or None."""
    import make_set

    def why(out):
        inside = lambda a, b: (os.path.normcase(os.path.abspath(a)).rstrip('\\/') + os.sep).startswith(os.path.normcase(os.path.abspath(b)).rstrip('\\/') + os.sep)
        if inside(out, game):
            return 'The finished files cannot go into the folder of the game: that one is only read.'
        if any(inside(out, os.path.join(HOME, n)) for n in ('tools', 'finished')):
            return 'The finished files cannot go into "tools" or "finished": this program needs them as they are.'
        if len(out) > LONGEST:
            return f'The name of this folder is too long for Windows ({len(out)} letters, {LONGEST} are possible). Take one that is nearer to the beginning of the drive.'
        if os.path.exists(out) and not os.path.isdir(out):
            return f'{out} is a file. A folder is needed.'
        if not os.path.isdir(os.path.splitdrive(out)[0] + os.sep):
            return f'There is no drive {os.path.splitdrive(out)[0]} at the moment. Connect it, or name another folder.'
        if filesystem(out).upper() in ('FAT', 'FAT32'):
            return 'This drive has the format FAT32, which cannot hold files of more than 4 GB. Take another drive (NTFS or exFAT).'
        here = os.path.join(out, SET)
        for place in (out, here):
            if os.path.exists(os.path.join(place, 'set.json')) and not os.path.exists(os.path.join(out, WORK, 'state.jsonl')) \
                    or place == out and os.path.basename(out) == SET:
                return f'In {out} is a finished game set that was not made here, perhaps your backup. Nothing of it may be overwritten. Name another folder, a new one for example.'
        if os.path.isdir(here) and not os.path.exists(os.path.join(out, WORK, 'state.jsonl')) and any(n.endswith('.gpk') for n in os.listdir(here)):
            return f'In {here} are game files that were not made here. Nothing of them may be overwritten. Name another folder, a new one for example.'
        at = out
        while True:  # another copy of the game, in it or below it
            try:
                if at == out or os.path.isfile(os.path.join(at, MAP)):
                    make_set.find_game(at)
                    return 'That is a folder with the game. The finished files need a folder of their own.'
            except (make_set.Problem, OSError):
                pass
            if os.path.dirname(at) == at:
                break
            at = os.path.dirname(at)
        try:
            os.makedirs(os.path.join(out, WORK), exist_ok=True)
            with open(os.path.join(out, WORK, 'try'), 'wb'):
                pass
            os.remove(os.path.join(out, WORK, 'try'))
        except OSError as e:
            return f'Windows does not let me write in {out} ({e.strerror}). Name another folder.'
        return None
    return why


def tools_whole():
    """tools/files.json has the sum of every file this program works with. One wrong byte in a list would cost the night."""
    path = os.path.join(HERE, 'files.json')
    with open(path, encoding='utf-8') as f:
        known = json.load(f)
    print('Looking whether the tools are whole (up to a minute) ...', end='', flush=True)
    bad = [n for n, (length, _) in known.items() if size(os.path.join(HERE, n)) != length]
    bad = bad or [n for n, (_, digest) in known.items() if sha(os.path.join(HERE, n)) != digest]
    print('\r' + ' ' * 60 + '\r', end='')
    if bad:
        raise Problem(f'{len(bad)} of the files of this program are missing or damaged, for example tools/{bad[0]}. Copy the whole folder "BareMetal VI rebuild" again from where\n'
                      'you have a second one. If this happened by itself, the drive may be failing.')


def processor():
    """Does this PC have what the tools need? They are asked themselves: numpy, which every step uses, knows what it was built for."""
    if os.name != 'nt':
        return
    ask = 'import json, numpy; from numpy._core._multiarray_umath import __cpu_features__ as f; print(json.dumps([k for k, v in f.items() if v]))'
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith('PYTHON')}
    for libs in ('libs1', 'libs2'):
        r = subprocess.run([sys.executable, '-B', '-c', ask], env=dict(env, PYTHONPATH=os.path.join(HERE, libs), PYTHONNOUSERSITE='1'), stdin=subprocess.DEVNULL, capture_output=True, text=True, errors='replace')
        if r.returncode:
            if 'baseline' in r.stderr or r.returncode in (0xC000001D, -0x3FFFFFE3):  # STATUS_ILLEGAL_INSTRUCTION
                raise Problem('The processor of this PC is too old for the tools: they need SSE4.2 and POPCNT (nearly every PC made since 2010 has them).\nTake another PC.')
            raise Failed(f'the tools do not start ({r.returncode}): ' + ' | '.join(r.stderr.strip().splitlines()[-3:]))
    if not {'AVX2', 'FMA3'} <= set(json.loads(r.stdout.strip().splitlines()[-1])):
        print('The processor of this PC has no AVX2 (nearly every PC made since 2015 has it). It works without, but takes longer. Files may come\n'
              'out with other bytes than the known ones; then every byte of them is read against your game before they count.\n')


def not_too_deep():
    """Windows ends at 259 letters. If this folder lies too deep, some of its files are missing after unpacking, or cannot be opened."""
    with open(os.path.join(HERE, 'files.json'), encoding='utf-8') as f:
        longest = max(map(len, json.load(f)), default=0)
    if len(HERE) + 1 + longest > END:
        raise Problem(f'This folder lies too deep for Windows: {HOME}\nMove the whole folder "BareMetal VI rebuild" nearer to the beginning of a drive, then start again.')


def tools_there():
    missing = [p for p in ('recipe.json', 'files.json', 'make_set.py', 'words.json', 'bin/opus.dll', 'bin/libdeflate.dll', 'bin/gpk_check.exe', 'bin/dump.exe', 'stage1/phonepack2.py', 'stage1/gpk_post.py',
                           'stage1/awc_reencode.py', 'stage1/bcert/bcert.dll', 'stage1/ttsynth/halfpack/target/release/halfpack.exe', 'stage2/repack.py',
                           'lists/ttdb_map2.jsonl', 'lists/drop_scores.jsonl', 'lists/hot.txt', 'lists/held.txt') if not os.path.exists(os.path.join(HERE, p))]
    if missing:
        raise Problem(f'{len(missing)} of the tools are missing, for example tools/{missing[0]}. Copy the whole folder "BareMetal VI rebuild" again, with everything in it.\n'
                      'Did you unpack it from a .zip? Then unpack it again, nearer to the beginning of a drive: Windows leaves files with long names out.')


def room(todo, there):
    """Bytes the drive needs: the most that lies on it at one time, on the way through the list."""
    most = held = 0
    for a in todo:
        if there(a):
            continue
        most = max(most, held + a['peak'])
        held += a['bytes']
    return max(most, held)


def locked(path):
    """The lock of a result's folder, held until this program ends."""
    lock = open(path, 'a+')
    if os.name == 'nt':
        import msvcrt
        try:
            lock.seek(0)
            msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
        except OSError:
            lock.close()
            raise Problem('This is already running for the same folder, in another window. Leave that one, and close this one.') from None
    return lock


def drive_speed(folder, most=512 << 20, longest=6.0):
    """Bytes a second that the drive writes now. A large USB disk can be ten times slower than usual for hours after a lot of writing."""
    path, piece, wrote = os.path.join(folder, 'speed.tmp'), os.urandom(32 << 20), 0
    begun = time.monotonic()
    try:
        with open(path, 'wb', buffering=0) as f:
            while wrote < most and time.monotonic() - begun < longest:
                f.write(piece)
                os.fsync(f.fileno())
                wrote += len(piece)
        return wrote / max(1e-3, time.monotonic() - begun)
    finally:
        if os.path.exists(path):
            os.remove(path)


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('dropped', nargs='?', metavar='GAME', help='the folder of the game, as when it is dropped on the .cmd')
    p.add_argument('--game')
    p.add_argument('--to')
    p.add_argument('--speed', choices=('quiet', 'half', 'full'))
    p.add_argument('--threads', type=int)
    p.add_argument('--only', nargs='+')
    p.add_argument('--yes', action='store_true')
    p.add_argument('--details', action='store_true')
    p.add_argument('--look', action='store_true')
    a = p.parse_args(argv)
    talk, job, cores, out, game = sys.stdin.isatty() and not a.yes, None, os.cpu_count() or 4, None, None
    try:
        print('BareMetal VI: make the game files for the iPhone again\n\n'
              'This makes the files of the game, from your own copy of it. It does not make the app: the app (.ipa) with the translated\n'
              'program of the game is a file of its own. It is not in this folder, and nothing here needs it.\n')
        tools_there()
        not_too_deep()
        with open(os.path.join(HERE, 'recipe.json'), encoding='utf-8') as f:
            recipe = json.load(f)
        only = {x.lower().replace('\\', '/') for x in a.only or ()}
        unknown = only - {x['name'].lower() for x in recipe['archives']}
        if unknown:
            raise Problem(f'There is no archive {sorted(unknown)[0]} in the game.')
        tools_whole()
        processor()
        game = os.path.abspath(find_game(a.game or a.dropped, recipe, talk))
        print(f'The game: {game}\nVersion {recipe["version"]}, all {len(recipe["archives"])} archives are there.\n')
        usual, why_not = os.path.join(HOME, 'made again'), place_for(game)
        to = os.path.abspath(a.to or usual)
        if talk and not a.to:
            while True:
                to = os.path.abspath(ask('Where shall the finished files go? Press Enter for this place, or name another folder:', usual))
                if not (why := why_not(to)):
                    break
                print(why + '\n')
        elif why := why_not(to):
            raise Problem(why)
        out = to
        threads = a.threads or {'quiet': 3, 'half': cores // 2, 'full': cores - 2}.get(a.speed or '')
        todo = [x for x in recipe['archives'] if not only or x['name'].lower() in only]
        lock = locked(os.path.join(out, WORK, 'lock'))
        speed = drive_speed(os.path.join(out, WORK)) if shutil.disk_usage(out).free > SPARE else 90e6
        usual = min(300e6, speed) if speed >= 30e6 else 90e6
        # Computing, and what goes to the drive and comes back from it. The game itself is read meanwhile.
        hours = lambda n: sum(x['work'] for x in todo) / effective(n, cores) + sum(x['bytes'] * 4 + x['small'] * 3 for x in todo) / usual / 1.5
        if speed < 30e6:
            print(f'The drive writes only {gb(speed)} a second at the moment; about 90 MB are usual for a hard disk. Some large USB disks are this slow for\n'
                  'hours after a lot was written, or while another program uses them. It works like this, but takes much longer than what\n'
                  'is said below, perhaps days. Better: leave the disk connected and unused for some hours, then start this again.\n')
        if not threads:
            if talk:
                print('How hard may the PC work?')
                for key, n, text in ((1, 3, 'quietly, you can use the PC for other things'), (2, cores // 2, 'half of it'), (3, cores - 2, 'nearly all of it, best over night')):
                    print(f'  {key}  {text}: about {duration(hours(n))}')
                ways = {'1': 3, '2': cores // 2, '3': cores - 2}
                while not (threads := ways.get(ask('1, 2 or 3?', '2'))):
                    print('Type 1, 2 or 3, then press Enter.')
            else:
                threads = cores // 2
        os.makedirs(os.path.join(out, SET), exist_ok=True)
        with lock:
            screen = Screen(os.path.join(out, WORK, 'details.txt'), a.details)
            work = Rebuild(recipe, game, out, threads, screen, only)
            there = lambda x: work.finished(flat(x['name']))
            extra = 0 if only else sum(f['bytes'] for f in recipe['finished'] + recipe['programs'] if not work.finished(f.get('file') or 'game+' + f['name']))
            need = room(todo, there) + extra + SPARE
            in_work = sum(size(os.path.join(d, f)) for d, _, fs in os.walk(work.work) for f in fs)
            free = shutil.disk_usage(out).free
            begun = sum(1 for x in todo if there(x))
            if begun:
                screen.say(f'{begun} of {len(todo)} archives are finished already. It goes on from there.')
            share = sum(x['work'] for x in todo if not there(x)) / max(1e-9, sum(x['work'] for x in todo))
            screen.say(f'Finished files go to: {work.set}\nRoom: {gb(need)} are needed while it works, {gb(free)} are free.\n'
                       + ('Time: a few minutes, for the last look at everything.' if not share else
                       f'Time: about {duration(hours(work.threads) * share)} with {work.threads} of {cores} threads. This is an estimate; the real time shows after a while.'))
            if free + in_work < need:
                raise Problem(f'There is not enough room in {out}: {gb(need - free - in_work)} too little. Choose another drive.')
            if not only and recipe['finished']:
                missing = [f['from'] for f in recipe['finished'] if size(os.path.join(HOME, 'finished', f['from'])) != f['bytes']]
                if missing:
                    raise Problem(f'In the folder "finished" is no good {missing[0]}. It cannot be made from the game alone. Copy it again from where you have this folder a second\n'
                                  f'time, or from a finished set: it is in "{SET}" under the same name.')
                screen.say('Not made here but copied from the folder "finished", because the game alone is not enough for them: '
                           + ', '.join(dict.fromkeys(f['name'] for f in recipe['finished'])) + '.')
            if a.look:
                return 0
            if talk:
                ask('\nIt can be stopped at any time with Ctrl+C and goes on when it is started again. Enter begins:')
            job = leash()
            awake(True)
            before = clicks(False)
            try:
                result = work.run(not only)
            except KeyboardInterrupt:
                screen.say('\nStopped. Nothing is lost: start it again and it goes on.')
                work.stop()
                return 2
            finally:
                awake(False)
                clicks(before)
            same = len(work.archives) - len(work.different)
            screen.say(f'\n{same} of {len(work.archives)} archives are exactly the files of the present set'
                       + (f'; {len(work.different)} are others, but checked: {", ".join(work.different[:8])}.' if work.different else '.'))
            if result:
                setup = 'BareMetal VI Setup.exe'
                source, target = os.path.join(HOME, 'finished', setup), os.path.join(out, setup)
                if os.path.exists(source) and (size(target) != size(source) or sha(target) != sha(source)):
                    shutil.copyfile(source, target)
                for left in ('films', 'python'):
                    shutil.rmtree(os.path.join(work.work, left), ignore_errors=True)
                screen.say(f'Finished: {result[0]} files, {gb(result[1])}, in\n  {work.set}\n'
                           + (f'Beside it: {setup}, which brings them onto the iPhone.\n' if os.path.exists(target) else '')
                           + 'The app (.ipa) is not made here. It has to be on the iPhone first. The steps: "READ ME FIRST.txt".')
            return 0
    except Problem as e:
        print(f'\nThis does not work yet:\n{e}')
        return 1
    except Failed as e:
        print(f'\nSomething went wrong. Starting it again is safe and goes on at the same place.\nIf it stops here again, this is for the one who helps you: {e}')
        return 1
    except KeyboardInterrupt:
        print('\nStopped. Nothing is lost.')
        return 2
    except OSError as e:
        if e.errno == errno.ENOSPC:
            print('\nThe drive is full. Make room, then start again: it goes on.')
            return 1
        for what, folder in (('the finished files', out), ('the game', game)):
            if folder and not os.path.isdir(folder):
                print(f'\nThe drive with {what} is not there any more: {folder}\nConnect it again, then start again: it goes on.')
                return 1
        print(f'\nWindows says: {e.strerror or e}' + (f' ({e.filename})' if e.filename else '') + '\nStart it again when that is put right; it goes on.')
        return 1


    except Exception as e:
        if type(e).__name__ == 'Problem':  # make_set has its own
            print(f'\nThis does not work yet:\n{e}')
            return 1
        print(f'\nSomething went wrong that nobody thought of. Starting it again is safe.\nIf it stops here again, this is for the one who helps you:\n{traceback.format_exc()}')
        return 1


def effective(n, cores):
    """How many whole cores `n` threads are worth: two threads share a core."""
    half = cores / 2
    return n if n <= half else half + 0.3 * (n - half)


if __name__ == '__main__':
    try:
        code = main()
    except SystemExit as e:  # argparse
        code = e.code or 0
    if sys.stdin.isatty() and '--yes' not in sys.argv:
        try:
            input('\nEnter closes this window.')
        except (EOFError, KeyboardInterrupt):
            pass
        if code == 2 and os.environ.get('REBUILD_WINDOW'):  # after Ctrl+C the .cmd would ask "Terminate batch job (Y/N)?" now
            k = ctypes.WinDLL('kernel32')
            k.GetConsoleWindow.restype = ctypes.c_void_p
            ctypes.windll.user32.PostMessageW(ctypes.c_void_p(k.GetConsoleWindow()), 0x10, 0, 0)  # WM_CLOSE
            time.sleep(3)
    sys.exit(code)
