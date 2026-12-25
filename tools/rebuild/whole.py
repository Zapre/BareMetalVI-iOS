#!/usr/bin/env python3
"""Everything in one go: from the folder of the game to the app and the game's files for the iPhone.

"BareMetal VI Rebuild.exe" (window/Window.cs) is the window for it and starts this program, which does the work:

  whole.py                                asks in the text window, then does everything
  whole.py run --game GAME --to FOLDER    does everything without a question; started again it goes on
  whole.py look | game | place            what the window asks for: is a game there, is this folder right, is there room

The steps are programs of their own beside this one, each can be stopped at any moment and goes on when it is started again:

  1 the tools, the room, every byte of the game      here, with the parts of rebuild.py
  2 the game's program, translated for ARM           arm_program.py --game GAME --out FOLDER --jobs N --lines
  3 the files of the game                            rebuild.py, as it is
  4 the app                                          app_package.py --game GAME --program FOLDER --out "FOLDER/BareMetal VI.ipa"
  5 the last look at everything                      here

What a step says on its output: "PROGRESS <per cent> <seconds left, or -1> <text>" (the seconds may be left out) and "PROBLEM <what
the person can do>" (more than one such line is one text; "This does not work yet:" with the text below it is taken as well).
Everything else goes to "rebuild work/details.txt". It ends with 0 when it is finished. When it has to stop its input is closed,
and some seconds later it is ended by force.

What this program says to the window (--window): a line for each event, a name and fields with tabs between them, see `Lines`."""

import argparse
import errno
import hashlib
import json
import os
import plistlib
import queue
import re
import shutil
import subprocess
import sys
import _thread
import threading
import time
import traceback
import zipfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import make_set
import rebuild

APP, RESULT, NEXT = 'BareMetal VI.ipa', 'BareMetal VI for iPhone', 'NEXT STEPS.txt'
STEPS = ('Checking your game', "Translating the game's program for ARM", "Making the game's files", 'Putting the app together', 'Checking the result')
LIBRARY = 'libgame_scarlett_master.dylib'  # the game's own program, translated
ARM_WORK, ARM_ROOM = 21000, 7e9  # seconds of one core for step 2, and what it needs on the drive; measured on 11 and 16 December: 12,000 and 20,300; up to 6 GB and 1 GB that has to stay free
APP_ROOM = 1e9
PATIENCE = 10  # seconds between the wish to stop and the end by force
NEXT_STEPS = (
    f'Sign "{APP}" and put it on your iPhone, as you always do. Do not delete an older app first: your saved games may be in it. Open the new one once, then close it.',
    'Install "Apple Devices" on the PC, free in the Microsoft Store, and open it once.',
    'Connect and unlock the iPhone. It needs 130 GB of free room. Start "BareMetal VI Setup" from the result, press "Choose where to copy" and choose the iPhone. It takes one to two hours.',
    'Open the app on the iPhone. It puts the files in their places by itself.')


class Problem(rebuild.Problem):
    pass


# ---- Telling the window, or the person at the text window

class Lines:
    """For the window: name, tab, key=value, tab ... In a value \\n, \\t and \\\\ stand for the line's end, a tab and the stroke."""

    def __init__(self, stream=None):
        self.stream, self.lock = stream or sys.stdout, threading.Lock()

    def __call__(self, event, /, **fields):
        clean = lambda v: str(v).replace('\\', '\\\\').replace('\n', '\\n').replace('\r', '').replace('\t', '\\t')
        with self.lock:
            try:
                self.stream.write('\t'.join([event] + [f'{k}={clean(v)}' for k, v in fields.items()]) + '\n')
                self.stream.flush()
            except (OSError, ValueError):
                pass  # the window is gone; the wish to stop comes by the other way


class Text:
    """The same for a person at a text window."""

    def __init__(self):
        self.step, self.width, self.live = None, 0, sys.stdout.isatty()

    def __call__(self, event, /, **f):
        if event == 'step':
            line = f'  {f["percent"]:.0f} %  {f["text"]}'
            if f['left'] > 0:
                line += f'  (everything: {f["all"]:.0f} %, {left_words(f["left"])})'
            if self.step != f['number']:
                self.step = f['number']
                self.wipe()
                print(f'Step {f["number"]} of {len(STEPS)}: {f["name"]}', flush=True)
            if self.live:
                line = line[:shutil.get_terminal_size().columns - 1]
                print('\r' + line.ljust(self.width), end='', flush=True)
                self.width = len(line)
        elif 'text' in f:
            self.wipe()
            print(f['text'], flush=True)

    def wipe(self):
        if self.width:
            print('\r' + ' ' * self.width + '\r', end='')
            self.width = 0


def left_words(seconds):
    if seconds < 90:
        return 'about a minute left'
    if seconds < 5400:
        return f'about {round(seconds / 60)} minutes left'
    hours = seconds / 3600
    if hours < 36:
        return f'about {hours:.0f} hours left' if hours >= 1.75 else 'about 1 and a half hours left'
    return f'about {hours / 24:.0f} days left' if hours >= 60 else 'about 2 days left'


def rough(seconds):
    """How long something takes, for choosing: 'about 13 hours'."""
    return left_words(seconds).removesuffix(' left')


# ---- What the person chooses

def recipe():
    with open(os.path.join(HERE, 'recipe.json'), encoding='utf-8') as f:
        return json.load(f)


def memo():
    """The last choice, noted for this user of Windows: so a second start goes on without a question."""
    return os.path.join(os.environ.get('LOCALAPPDATA') or os.path.expanduser('~'), 'BareMetal VI Rebuild', 'last.json')


def last():
    try:
        with open(memo(), encoding='utf-8') as f:
            row = json.load(f)
        return {k: v for k, v in row.items() if k in ('game', 'to', 'speed') and isinstance(v, str)}
    except (OSError, ValueError, AttributeError):
        return {}


def remember(**row):
    try:
        os.makedirs(os.path.dirname(memo()), exist_ok=True)
        with open(memo(), 'w', encoding='utf-8') as f:
            json.dump(row, f)
    except OSError:
        pass


def ways(cores=None):
    """How hard the PC may work: threads for each choice."""
    cores = cores or os.cpu_count() or 4
    return {'quiet': max(1, min(3, cores // 4)), 'half': max(1, cores // 2), 'full': max(1, cores - 2)}


def seconds(rec, threads, cores=None, speed=90e6):
    """About how long each step takes with a drive that writes `speed` bytes a second. As rebuild.py reckons."""
    cores = cores or os.cpu_count() or 4
    speed, power = min(300e6, max(1e6, speed)), rebuild.effective(threads, cores)
    total = lambda k: sum(a[k] for a in rec['archives'])
    copies = sum(f['bytes'] for f in rec['finished'])
    return (60 + total('original') / 400e6 + copies / speed, ARM_WORK / power,
            total('work') / power + (total('bytes') * 4 + total('small') * 3) / speed / 1.5, 60, 60)


def is_result(folder):
    """Did this program work in `folder` before?"""
    return os.path.isfile(os.path.join(folder, rebuild.WORK, 'state.jsonl')) or os.path.isfile(os.path.join(folder, rebuild.WORK, 'steps.json'))


def drives():
    if os.name != 'nt':
        return []
    return [d for d in os.listdrives() if rebuild.ctypes.windll.kernel32.GetDriveTypeW(d) in (2, 3)]


def free(folder):
    """Free bytes on the drive with `folder`, which need not be there yet."""
    while not os.path.isdir(folder):
        above = os.path.dirname(folder)
        if above == folder:
            return 0
        folder = above
    try:
        return shutil.disk_usage(folder).free
    except OSError:
        return 0


def usual_place(need):
    """Where the result goes if nobody says otherwise: where it was begun; beside this folder; the drive with the most room. Never into
    this folder: it is there to be carried away, without an app in it."""
    beside = os.path.join(os.path.dirname(rebuild.HOME), RESULT)
    begun = [os.path.join(rebuild.HOME, 'made again'), beside] + [os.path.join(d, RESULT) for d in drives()]
    if (to := last().get('to')) and is_result(to):
        return to
    for place in begun:
        if is_result(place):
            return place
    fits = lambda p: free(p) >= need and rebuild.filesystem(p).upper() not in ('FAT', 'FAT32') and len(p) <= rebuild.LONGEST
    if fits(beside):
        return beside
    others = sorted((os.path.join(d, RESULT) for d in drives()), key=free, reverse=True)
    return next((p for p in others if fits(p)), beside)


def room(rec, to, only=()):
    """(bytes that have to be free, bytes that are free) for what is still to be made in `to`."""
    work = rebuild.Rebuild(rec, '', to, 1, None, only)
    there = lambda a: work.finished(rebuild.flat(a['name']))
    need = rebuild.room([a for a in work.archives], there) + rebuild.SPARE + APP_ROOM + ARM_ROOM
    need += sum(f['bytes'] for f in rec['finished'] + rec['programs'] if not work.finished(f.get('file') or 'game+' + f['name']))
    need -= sum(rebuild.size(os.path.join(d, f)) for d, _, fs in os.walk(work.work) for f in fs)
    return max(rebuild.SPARE, need), free(to)


def choose_game(asked, rec):
    """The game's folder, or a Problem that says in one sentence what is wrong with this one."""
    if asked and not os.path.isdir(asked):
        raise Problem(f'There is no folder {asked}. Is its drive connected?')
    try:
        return os.path.abspath(rebuild.find_game(asked, rec, False))
    except (rebuild.Problem, make_set.Problem) as e:
        text = str(e)
        if 'does not look like the game' in text or 'cannot be read' in text:  # perhaps they took a folder above it, or one inside it
            for place in around(asked):
                try:
                    return os.path.abspath(rebuild.find_game(place, rec, False))
                except (rebuild.Problem, make_set.Problem):
                    pass
            text = f'The game is not in {asked}. Choose the folder that holds the game: a program (.exe) and many files that end in .rpf.'
        raise Problem(text) from None


def around(folder):
    """Two folders up and two folders down from the chosen one, only where the map of the game lies."""
    up = [os.path.dirname(folder), os.path.dirname(os.path.dirname(folder))]
    down = []
    for depth in (1, 2):
        try:
            level = [folder] if depth == 1 else down[:50]
            down += [e.path for f in level for e in os.scandir(f) if e.is_dir()]
        except OSError:
            pass
    return [p for p in dict.fromkeys(up + down[:500]) if os.path.isfile(os.path.join(p, rebuild.MAP))]


def choose_place(asked, game, rec, only=(), keep=False):
    """The folder for the result as (folder, bytes needed, bytes free), or a Problem. A folder of its own is made in a folder with other
    things. Unless `keep`, nothing is left behind by looking."""
    to = os.path.abspath(asked)
    ours = lambda n: n in (rebuild.SET, rebuild.WORK, APP, NEXT, 'BareMetal VI Setup.exe')
    if os.path.isdir(to) and not is_result(to) and os.path.basename(to) not in (RESULT, rebuild.SET) and not os.path.isdir(os.path.join(to, rebuild.SET)):
        try:
            if os.path.dirname(to) == to or any(not ours(n) for n in os.listdir(to)):
                to = os.path.join(to, RESULT)
        except OSError:
            pass
    inside = (os.path.normcase(to) + os.sep).startswith(os.path.normcase(rebuild.HOME) + os.sep)
    if inside and not is_result(to):
        raise Problem('The result cannot go into the folder of this program: that one stays small, so that you can carry it. Choose another place.')
    before = [p for p in (os.path.join(to, rebuild.WORK), to) if not os.path.exists(p)]
    if why := rebuild.place_for(game or os.path.join(HERE, 'no game'))(to):
        raise Problem(why.replace('Name another folder', 'Choose another folder').replace('name another folder', 'choose another folder'))
    try:
        need, have = room(rec, to, only)
    finally:
        if not keep:
            for p in before:
                try:
                    os.rmdir(p)
                except OSError:
                    pass
    if have < need:
        raise Problem(f'There is not enough room in {to}: {rebuild.gb(need)} are needed, {rebuild.gb(have)} are free. Make room, or choose another drive.')
    return to, need, have


# ---- The work

class Whole:
    def __init__(self, tell, game, to, threads, only=()):
        self.tell, self.rec, self.asked, self.to, self.threads, self.only = tell, recipe(), game, to, threads, only
        self.game = self.child = self.log = None
        self.stopping, self.number, self.kept = False, 0, {}
        self.plan = list(seconds(self.rec, threads))
        self.done = [0.0] * len(STEPS)

    # -- how far it is

    def begin(self, number):
        self.number, self.first, self.slept = number, None, 0.0
        self.since = self.tick = time.monotonic()
        self.note(f'--- step {number}: {STEPS[number - 1]}')
        self.at(0, '')

    def at(self, percent, text=None, seconds=None):
        """The present step is `percent` done. Time left: what the step says itself, or from its real speed once there is one, from the
        plan before."""
        n, now, part = self.number - 1, time.monotonic(), max(0.0, min(1.0, percent / 100))
        if now - self.tick > 60:  # the PC slept, or this program stood still
            self.slept += now - self.tick
        self.tick, self.text = now, self.text if text is None else text
        if self.first is None and part:
            self.first, self.since, self.slept = part, now, 0.0  # after a stop a step does not begin at 0
        spent, gained = now - self.since - self.slept, part - (self.first or 0)
        here = self.plan[n] * (1 - part)
        if gained > 0 and spent > 60:
            real = spent / gained * (1 - part)
            trust = min(1.0, gained / 0.03, spent / 600)
            here = trust * real + (1 - trust) * here
        if seconds is not None:
            here = seconds
        self.done[n] = part
        whole = sum(self.plan)
        self.left = here + sum(self.plan[self.number:])
        self.tell('step', number=self.number, name=STEPS[n], percent=round(100 * part, 1), left=round(self.left), text=self.text,
                  all=round(100 * sum(p * d for p, d in zip(self.plan, self.done)) / whole, 1))

    def end(self):
        self.done[self.number - 1] = 1.0
        if self.stopping:
            raise KeyboardInterrupt

    def note(self, text):
        try:
            if self.log:
                self.log.write(f'{time.strftime("%Y-%m-%d %H:%M:%S")} {text}\n')
                self.log.flush()
        except (OSError, ValueError):
            pass

    # -- a step that is a program of its own

    def program(self, args, percent=(0, 100), patience=PATIENCE):
        """Runs it and passes on what it says. Raises Problem with its own words, or with ours when it had none."""
        env = {k: v for k, v in os.environ.items() if not k.upper().startswith('PYTHON')}
        work = os.path.join(self.to, rebuild.WORK)
        env.update(PYTHONNOUSERSITE='1', PYTHONIOENCODING='utf-8', PYTHONUNBUFFERED='1', PYTHONPYCACHEPREFIX=os.path.join(work, 'python'), TMP=work, TEMP=work)
        self.note('run ' + subprocess.list2cmdline(args))
        self.child = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, env=env, cwd=work, text=True, encoding='utf-8', errors='replace',
                                      creationflags=0x200 if os.name == 'nt' else 0)  # a group of its own: Ctrl+C is this program's to handle
        said, problem, tail, deadline, child = queue.SimpleQueue(), [], [], None, self.child  # tail: what it says after its last words began

        def listen():
            try:
                for line in child.stdout:
                    said.put(line)
            except (OSError, ValueError):
                pass
            said.put(None)
        threading.Thread(target=listen, daemon=True).start()
        try:
            shown, seconds = 0.0, None
            while True:
                try:
                    line = said.get(timeout=0.5)
                except queue.Empty:
                    line = ''
                except KeyboardInterrupt:
                    self.stopping, line = True, ''
                if line is None:
                    break
                line = line.rstrip()
                if m := re.match(r'PROGRESS +([\d.]+) *%? *(-?\d+(?= ))? *(.*)', line):
                    seconds = float(m[2]) if m[2] and m[2] != '-1' else None
                    shown = percent[0] + (percent[1] - percent[0]) * min(100.0, float(m[1])) / 100
                    if not self.stopping:
                        self.at(shown, m[3], seconds)
                elif line.startswith('PROBLEM '):
                    problem.append(line[8:])
                    self.note(line)
                elif line:
                    self.note(line)
                    tail.append(line)
                    if line.startswith(('This does not work yet', 'Something went wrong', 'The drive is full', 'Windows says')):
                        problem = tail = [line]  # its last words, up to its end
                elif not self.stopping and time.monotonic() - self.tick > 5:
                    self.at(shown, None, seconds)
                if self.stopping and deadline is None:
                    deadline = time.monotonic() + patience
                    self.tell('stopping', text='Stopping. This can take some seconds.')
                    try:
                        child.stdin.close()
                    except OSError:
                        pass
                if deadline and time.monotonic() > deadline:
                    self.kill()
                    deadline = time.monotonic() + PATIENCE
            code = child.wait()
        finally:
            self.kill()
            self.child = None
        self.note(f'exit {code}')
        if self.stopping:
            raise KeyboardInterrupt
        if code:
            self.gone()
            raise Problem(plain('\n'.join(problem)) or f'"{STEPS[self.number - 1]}" did not work. Start again: it goes on at the same place. '
                          'If it stops here again, send "details.txt" from the folder "rebuild work" to whoever helps you.')

    def kill(self):
        """Ends the present step with all its helpers."""
        child = self.child
        if child and child.poll() is None:
            if os.name == 'nt':
                subprocess.run(['taskkill', '/T', '/F', '/PID', str(child.pid)], stdin=subprocess.DEVNULL, capture_output=True, creationflags=0x200)
            child.kill()

    def stop(self):
        """From another thread: the person wants to stop."""
        self.stopping = True
        if not self.child:
            _thread.interrupt_main()

    def gone(self):
        """A drive that was pulled is the reason for many strange errors: say so."""
        for what, folder in (('this program', HERE), ('the result', self.to), ('your game', self.game)):
            if folder and not os.path.isdir(folder if self.log or folder != self.to else os.path.splitdrive(folder)[0] + os.sep):  # (the result's is made late)
                raise Problem(f'The drive with {what} is not connected any more ({os.path.splitdrive(folder)[0] or folder}). Connect it again, then start again: it goes on.')

    def python(self, script, *args):
        path = os.path.join(HERE, 'arm', script)  # where make_arm.py puts the two of the app
        if not os.path.isfile(path):
            path = os.path.join(HERE, script)
        if not os.path.isfile(path):
            raise Problem(f'A part of this program is missing (tools/{script}). Copy the whole folder "{os.path.basename(rebuild.HOME)}" again, with everything in it.')
        return [sys.executable, '-B', path, *map(str, args)]

    # -- what is finished, over a stop

    def marks(self):
        try:
            with open(self.steps, encoding='utf-8') as f:
                self.kept = json.load(f)
        except (OSError, ValueError):
            self.kept = {}
        if not isinstance(self.kept, dict) or self.kept.get('tools') != self.version:
            self.kept = {'tools': self.version}  # what another version of this program made is looked at anew

    def mark(self, step, path):
        s = os.stat(path)
        self.kept[step] = [s.st_size, s.st_mtime_ns]
        with open(self.steps + '.new', 'w', encoding='utf-8') as f:
            json.dump(self.kept, f)
        rebuild.move(self.steps + '.new', self.steps)

    def marked(self, step, path):
        try:
            s = os.stat(path)
        except OSError:
            return False
        return self.kept.get(step) == [s.st_size, s.st_mtime_ns]

    # -- the five steps

    def run(self):
        self.text = ''
        self.begin(1)
        self.check()
        app, arm = os.path.join(self.to, APP), os.path.join(self.to, rebuild.WORK, 'program')
        ready = self.marked('app', app)
        self.begin(2)
        if not ready:
            self.program(self.python('arm_program.py', '--game', self.game, '--out', arm, '--jobs', max(1, min(self.threads, int(rebuild.memory() / 1.6e9))), '--lines'), patience=2)
        self.end()
        self.begin(3)
        listed = os.path.join(self.to, rebuild.SET, 'set.json')
        work = rebuild.Rebuild(self.rec, self.game, self.to, self.threads, None)
        if self.only or not self.marked('files', listed) or not all(work.finished(n) for n in work.known):
            self.program(self.python('whole.py', 'files', '--game', self.game, '--to', self.to, '--threads', self.threads, *(('--only', *self.only) if self.only else ())))
            if not self.only:
                self.mark('files', listed)
        self.end()
        self.begin(4)
        if not ready:
            self.program(self.python('app_package.py', '--game', self.game, '--program', libraries(arm), '--out', app, '--lines'), patience=2)
        self.end()
        self.begin(5)
        self.look(app, None if ready else arm)
        if not self.only:
            self.mark('app', app)
        with open(os.path.join(self.to, NEXT), 'w', encoding='utf-8-sig', newline='\r\n') as f:
            f.write(next_steps())
        for left in ('program', 'python'):  # several GB nobody needs any more
            shutil.rmtree(os.path.join(self.to, rebuild.WORK, left), ignore_errors=True)
        self.at(100, '')
        self.end()

    def check(self):
        """Step 1: everything that can be wrong should show now, and not in the night."""
        self.at(0, 'The program itself')
        rebuild.tools_there()
        rebuild.not_too_deep()
        for script in ('arm_program.py', 'app_package.py'):
            self.python(script)
        self.quietly(rebuild.tools_whole)
        self.at(5, 'The processor')
        if note := self.quietly(rebuild.processor):
            self.tell('hint', text='This PC has no AVX2. It works, but takes longer than usual.')
        self.at(6, 'The folder of the game')
        self.game = choose_game(self.asked, self.rec)
        self.to, need, have = choose_place(self.to, self.game, self.rec, self.only, keep=True)
        self.lock = rebuild.locked(os.path.join(self.to, rebuild.WORK, 'whole.lock'))
        self.log = open(os.path.join(self.to, rebuild.WORK, 'details.txt'), 'a', encoding='utf-8')
        self.steps = os.path.join(self.to, rebuild.WORK, 'steps.json')
        self.version = rebuild.sha(os.path.join(HERE, 'files.json'))
        self.marks()
        self.tell('places', game=self.game, to=self.to)
        self.note(f'game {self.game}, result {self.to}, {self.threads} threads, needed {rebuild.gb(need)}, free {rebuild.gb(have)}')
        os.makedirs(os.path.join(self.to, rebuild.SET), exist_ok=True)
        self.at(7, 'The speed of the drive')
        speed = rebuild.drive_speed(os.path.join(self.to, rebuild.WORK)) if have > rebuild.SPARE else 90e6
        self.plan = list(seconds(self.rec, self.threads, speed=speed))
        if speed < 30e6:
            self.tell('hint', text=f'The drive of the result writes only {rebuild.gb(speed)} a second at the moment, so it takes much longer. Another drive would be quicker.')
        self.program(self.python('whole.py', 'read', '--game', self.game, '--to', self.to, '--threads', self.threads, *(('--only', *self.only) if self.only else ())), (8, 100))
        self.end()

    def quietly(self, what):
        """Runs a part of rebuild.py and gives what it would have printed."""
        said = []
        rebuild.print = lambda *a, **_: said.append(' '.join(map(str, a)))
        try:
            what()
        finally:
            del rebuild.print
        return '\n'.join(s for s in said if s.strip() and not s.startswith(('\r', 'Looking')))

    def look(self, app, arm):
        """Step 5: is the app whole, and is it the one that was made here; is every file of the set there?"""
        self.at(1, 'The app')
        app_right(app, arm, lambda part: self.at(1 + 79 * part, 'The app'))
        if self.only:
            return
        self.at(85, 'The files of the game')
        listed = make_set.read_list(os.path.join(self.to, rebuild.SET, 'set.json'))
        wrong = [k for k, row in listed.items() if rebuild.size(os.path.join(self.to, rebuild.SET, make_set.flat(k))) != row['bytes']]
        if not listed or wrong:
            raise Problem(f'{len(wrong) or "All"} of the finished files are missing or were changed{", for example " + make_set.flat(wrong[0]) if wrong else ""}. Start again: what is missing is made again.')


def libraries(arm):
    """The folder in the result of step 2 with the translated program."""
    found = [at for at, _, names in os.walk(arm) if LIBRARY in names]
    if len(found) != 1:
        raise Problem('The translated program is not there. Start again: it is made anew.')
    return found[0]


def app_right(path, arm=None, told=lambda part: None):
    """Reads the finished app once. It has to be whole and unsigned, and has to have the program that was translated here."""
    bad = Problem('The finished app is not right. Start again: it is put together anew.')
    if not os.path.isfile(path):
        raise bad
    made = {}
    for at, _, names in os.walk(arm) if arm else ():
        made |= {n: os.path.join(at, n) for n in names if n.endswith('.dylib')}
    try:
        with zipfile.ZipFile(path) as z:
            names = z.namelist()
            home = {m[0] for n in names if (m := re.match(r'Payload/[^/]+\.app/', n))}
            if len(home) != 1 or any(not n.startswith('Payload/') for n in names) or any(re.search(r'/embedded\.mobileprovision$', n) for n in names):
                raise bad
            home = home.pop()
            info = plistlib.loads(z.read(home + 'Info.plist'))
            with z.open(home + info['CFBundleExecutable']) as f:
                if f.read(8) != b'\xcf\xfa\xed\xfe\x0c\0\0\1':  # Mach-O, 64 bit, arm64
                    raise bad
            total, seen, libraries = max(1, sum(i.file_size for i in z.infolist())), 0, set()
            for i in z.infolist():
                h, short = hashlib.sha256(), i.filename.rsplit('/', 1)[-1]
                with z.open(i) as f:  # (reading to the end compares its sum)
                    while piece := f.read(4 << 20):
                        h.update(piece)
                        seen += len(piece)
                        told(seen / total)
                if short.endswith('.dylib'):
                    libraries.add(short)
                if short == LIBRARY and arm and (short not in made or h.hexdigest() != rebuild.sha(made[short])):
                    raise bad
            if LIBRARY not in libraries:
                raise bad
    except (zipfile.BadZipFile, KeyError, plistlib.InvalidFileException, EOFError, zipfile.zlib.error):
        os.remove(path)
        raise bad from None


def next_steps():
    return 'BAREMETAL VI: ONTO THE IPHONE\n\n' + '\n\n'.join(f'{n}. {t}' for n, t in enumerate(NEXT_STEPS, 1)) + (
        f'\n\nIs the iPhone somewhere else? Take "{APP}", "BareMetal VI Setup" and the folder "{rebuild.SET}" with you.\n'
        f'The folder "{rebuild.WORK}" can be deleted when everything runs on the iPhone.\n')


# ---- rebuild.py as a step: it stays as it is, only its words go another way

def as_step(a):
    """`read`: everything of the game is read and what cannot be made is copied. `files`: the whole work of rebuild.py."""
    out, held = sys.stdout, []

    def say(line):
        out.write(line + '\n')
        out.flush()

    def problem(text):
        for line in text.strip().splitlines():
            say('PROBLEM ' + line)
    shown = [0.0, 0.0]

    def told(percent, text):
        if time.monotonic() - shown[0] > 0.5 or percent >= 100 or percent - shown[1] > 1:
            shown[:] = time.monotonic(), percent
            say(f'PROGRESS {percent:.2f} {text}')

    class Screen(rebuild.Screen):
        def moving(self, text):
            if m := re.match(r'(Reading the game): (\d+) %', text):
                told(5 + 0.95 * float(m[2]), m[1])
            else:
                told(shown[1], text)

        def say(self, text=''):
            held.append(text)
            self.note(text)

    class Rebuild(rebuild.Rebuild):
        def progress(self, title, part):
            m = re.match(r'(\d+) of (\d+)  (.*?) \(', title)
            told(97 * (1 - (self.left - self.weight * part) / self.total), f'{m[3]}, {m[1]} of {m[2]}' if m else title)

        def list(self):
            entries = sum(f['bytes'] for f in self.recipe['archives'] + self.recipe['finished'] + self.recipe['programs'])
            seen, lock = [0], threading.Lock()

            class Meter(make_set.Meter):
                def add(self, count, name=None):
                    super().add(count, name)
                    with lock:
                        seen[0] += count
                        told(97 + min(3, 3 * seen[0] / max(1, entries)), 'Reading the finished files once more, for their list')

                def run(self):
                    pass
            with_ours, make_set.Meter = make_set.Meter, Meter
            try:
                return super().list()
            finally:
                make_set.Meter = with_ours

    def wait_for_the_end():
        try:
            while os.read(0, 1):
                pass
        except OSError:
            pass
        _thread.interrupt_main()
    threading.Thread(target=wait_for_the_end, daemon=True).start()
    rebuild.Screen, rebuild.Rebuild, rebuild.print = Screen, Rebuild, lambda *a, **_: held.append(' '.join(map(str, a)))
    make_set.print = lambda *a, **_: None  # (details.txt is written by one program at a time)
    rebuild.tools_whole = rebuild.processor = lambda: None  # (step 1 did that)
    more = ['--only', *a.only] if a.only else []
    if a.what == 'files':
        code = rebuild.main(['--yes', '--game', a.game, '--to', a.to, '--threads', str(a.threads), *more])
    else:
        # Only the beginning of its work: main() with a run() that ends after the reading.
        Rebuild.run = lambda self, whole: (setattr(self, 'begun', time.monotonic()), setattr(self, 'weight', 0), self.copies() if whole else None, self.originals(), None)[-1]
        code = rebuild.main(['--yes', '--game', a.game, '--to', a.to, '--threads', str(a.threads), *more])
    if code == 1:
        text = held[-1] if held else ''
        try:
            with open(os.path.join(a.to, rebuild.WORK, 'details.txt'), 'a', encoding='utf-8') as f:
                f.write(text + '\n')
        except OSError:
            pass
        problem(plain(text))
    return code


def plain(text):
    """What rebuild.py says at its end, without its headline and without what is only for a helper."""
    text = text.strip().removeprefix('This does not work yet:').strip()
    if (at := text.find('If it stops here again, this is for the one who helps you')) >= 0:
        return text[:at].strip() + '\nIf it stops here again, send "details.txt" from the folder "rebuild work" to whoever helps you.'
    return text


# ---- The ways to start it

def look(tell):
    """For the window's first page: is a game there, where could the result go, how long would it take?"""
    try:
        rebuild.tools_there()
        rebuild.not_too_deep()
    except rebuild.Problem as e:
        return tell('broken', text=e)
    rec, before, why = recipe(), last(), ''
    for place in ([before['game']] if before.get('game') else []) + rebuild.usual_places():
        try:
            tell('game', path=choose_game(place, rec), text=f'Version {rec["version"]}, found on this PC')
            break
        except Problem as e:
            why = why or f'{e}'
    else:
        tell('nogame', text=why)
    need = room(rec, os.path.join(HERE, 'nothing'))[0]
    show_place(tell, usual_place(need), '', rec)
    tell('ways', chosen=before.get('speed') if before.get('speed') in ways() else 'half', **{k: rough(sum(seconds(rec, n))) for k, n in ways().items()})


def show_place(tell, asked, game, rec):
    try:
        to, need, have = choose_place(asked, game, rec)
        begun = is_result(to)
        tell('place', path=to, begun=int(begun), text=f'{rebuild.gb(have)} free, {rebuild.gb(need)} needed' + ('. Work was begun here: it goes on' if begun else ''))
    except Problem as e:
        tell('noplace', path=os.path.abspath(asked), text=e)


def run(tell, a):
    whole, job = None, None
    try:
        a.to = os.path.abspath(a.to)
        whole = Whole(tell, a.game, a.to, a.threads or ways()[a.speed or 'half'], {x.lower().replace('\\', '/') for x in a.only or ()})
        if a.window:
            def listen():
                try:
                    while (piece := os.read(0, 64)) and b's' not in piece:
                        pass
                except OSError:
                    pass
                whole.stop()
            threading.Thread(target=listen, daemon=True).start()
        remember(game=a.game, to=a.to, speed=a.speed or 'half')
        job = rebuild.leash()
        rebuild.awake(True)
        whole.run()
        remember(game=whole.game, to=whole.to, speed=a.speed or 'half')
        tell('done', to=whole.to, app=os.path.join(whole.to, APP), text=f'Finished. The result is in {whole.to}', next='\n'.join(NEXT_STEPS))
        return 0
    except KeyboardInterrupt:
        if whole:
            whole.kill()
        tell('stopped', text='Stopped. Nothing is lost: start again and it goes on where it was.')
        return 2
    except Exception as e:
        text = trouble(e, whole)
        if whole:
            whole.kill()
            whole.note(text + '\n' + traceback.format_exc())
        if not (whole and whole.log):
            traceback.print_exc()
        tell('problem', text=text)
        return 1
    finally:
        rebuild.awake(False)


def flow(text, most=2):
    """rebuild.py breaks its lines for a text window. As one text again; only names of files keep a line of their own, and not all of a
    long list: the rest is in details.txt."""
    out, files, more = '', [], 0
    for line in text.strip().splitlines():
        if line.startswith('  '):
            files.append(line.strip())
            more += len(files) > most
            out += '' if len(files) > most else '\n' + line.strip()
        elif files:
            out += (f'\n... and {more} more, see "details.txt" in "rebuild work"' if more else '') + '\n' + line
            files, more = [], 0
        else:
            out += (' ' if out else '') + line
    return out


def trouble(e, whole):
    """One plain text for whatever happened."""
    if isinstance(e, rebuild.Problem) or type(e) is make_set.Problem:
        return flow(str(e))
    try:
        if whole:
            whole.gone()
    except Problem as p:
        return str(p)
    if isinstance(e, OSError):
        if e.errno == errno.ENOSPC:
            return 'The drive is full. Make room, then start again: it goes on.'
        return f'Windows says: {e.strerror or e}' + (f' ({e.filename})' if e.filename else '') + '. Put that right, then start again: it goes on.'
    if isinstance(e, rebuild.Failed):
        return plain(f'Something went wrong. Start again: it goes on at the same place. If it stops here again, this is for the one who helps you: {e}')
    return 'Something went wrong that nobody thought of. Start again: that is safe, and it goes on.\nIf it stops here again, send "details.txt" from the folder "rebuild work" to whoever helps you.'


def talk(tell):
    """The text way: the questions of the window, one after the other."""
    print('BareMetal VI: from your copy of the game to the app and the files for your iPhone\n')
    rebuild.tools_there()
    rec, before, asked = recipe(), last(), None
    while True:
        try:
            game = choose_game(asked, rec)
            print(f'Your game: {game}\nVersion {rec["version"]}, all archives are there.\n')
            break
        except Problem as e:
            print(f'{e}\n')
        asked = os.path.abspath(rebuild.ask('Where is the folder with the game? You can drag it into this window, then press Enter:') or '.')
    usual = usual_place(room(rec, os.path.join(HERE, 'nothing'))[0])
    while True:
        try:
            to, need, have = choose_place(rebuild.ask('Where shall the result go? Press Enter for this place, or name another folder:', usual), game, rec)
            print(f'Result: {to}\n{rebuild.gb(have)} free, {rebuild.gb(need)} needed.\n')
            break
        except Problem as e:
            print(f'{e}\n')
    names = dict(zip('123', ways().items()))
    print('How hard may the PC work?')
    for key, words in zip('123', ('quietly', 'half of it', 'nearly all of it')):
        print(f'  {key}  {words}: {rough(sum(seconds(rec, names[key][1])))}')
    while (key := rebuild.ask('1, 2 or 3?', '2')) not in names:
        print('Type 1, 2 or 3, then press Enter.')
    print('\nIt can be stopped at any time with Ctrl+C, and goes on when it is started again.\n')
    clicks = rebuild.clicks(False)
    try:
        return run(tell, argparse.Namespace(game=game, to=to, speed=names[key][0], threads=None, only=None, window=False))
    finally:
        rebuild.clicks(clicks)


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('what', nargs='?', default='talk', choices=('talk', 'run', 'look', 'game', 'place', 'read', 'files'))
    p.add_argument('path', nargs='?', default='')
    p.add_argument('--game', default='')
    p.add_argument('--to', default='')
    p.add_argument('--speed', choices=('quiet', 'half', 'full'))
    p.add_argument('--threads', type=int)
    p.add_argument('--only', nargs='+', help='only these archives: a try-out')
    p.add_argument('--window', action='store_true', help='speak to the window')
    a = p.parse_args(argv)
    if a.what in ('read', 'files'):
        return as_step(a)
    tell = Lines() if a.window or a.what in ('look', 'game', 'place') else Text()
    if a.what == 'talk':
        try:
            return talk(tell)
        except KeyboardInterrupt:
            print('\nStopped. Nothing is lost.')
            return 2
        except rebuild.Problem as e:
            print(f'\n{e}')
            return 1
    if a.what == 'run':
        return run(tell, a)
    if a.what == 'look':
        look(tell)
    elif a.what == 'game':
        rec = recipe()
        try:
            tell('game', path=choose_game(a.path, rec), text=f'Version {rec["version"]}, all archives are there')
        except Problem as e:
            tell('nogame', text=e)
    else:
        show_place(tell, a.path, a.game, recipe())
    return 0


if __name__ == '__main__':
    try:
        code = main()
    except SystemExit as e:  # argparse
        code = e.code or 0
    if len(sys.argv) == 1 and sys.stdin.isatty():
        try:
            input('\nEnter closes this window.')
        except (EOFError, KeyboardInterrupt):
            pass
    try:
        sys.stdout.flush()
    except OSError:
        pass
    os._exit(code)  # (a thread may still wait for input, and would hold the end up)
