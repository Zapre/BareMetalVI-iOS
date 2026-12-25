#!/usr/bin/env python3
"""Translates the game's own program for the iPhone's ARM processor, from your copy of the game.

  arm_program.py --game FOLDER --out FOLDER [--jobs N] [--lines] [--look]

OUT/ARM program      the 18 finished libraries. Each one is compared with the known one by its SHA-256
OUT/ARM program work what lies there meanwhile; it goes away at the end. Up to 6 GB

--jobs    how many compilers work side by side; half of the PC if not named
--lines   for a program that starts this one: a line "PROGRESS <per cent> <seconds left> <what>" every second or so
--look    only look whether everything is there, make nothing

It can be stopped at any time and started again: finished pieces stay. The game is only read. No developer tools are needed:
the translator, the compiler and the linker lie beside this file. From another program:

  import arm_program
  arm_program.make(game, out, jobs, tell)      tell(per cent, seconds left or None, text); gives the folder of the libraries
  arm_program.Problem                          something the person has to put right; the text says what
  arm_program.Failed                           a tool ended with an error; the text is for whoever helps

The way (arm.json has every sum, `HOW IT WORKS.md` the reasons):
  1. the game's .exe with some bytes changed (the size of the picture, two mistakes of the game)
  2. lifter.exe writes .exe and 16 .dll as C, one function of the game after the other
  3. the tools in `patches` change that C: cheaper accesses, own loops for the sound, repairs
  4. clang compiles 332 units, ld64.lld makes 17 libraries of them; librt is the piece they all need"""

import argparse
import concurrent.futures
import ctypes
import errno
import hashlib
import json
import os
import shutil
import subprocess
import sys
import threading
import time
import traceback

HERE = os.path.dirname(os.path.abspath(__file__))
RESULT, WORK = 'ARM program', 'ARM program work'
MAIN = 'game_scarlett_master'
SPARE = 1e9  # bytes that stay free on the drive
EACH = 1.6e9  # bytes of memory one compiler may want for a moment
DEEPEST = 60  # letters below the folder for the result
AGAIN = 'Copy the whole folder "BareMetal VI rebuild" again from where you have a second one.'

BASE = ['--target=arm64-apple-ios17.0', '-O2', '-ffp-contract=off', '-mcpu=apple-m1', '-mllvm', '-disable-machine-sink',
        '-mllvm', '-enable-misched=false', '-w', '-DRT_NEON_HELPERS', '-DRT_TSO']
ORDER = ['-DRT_TSO_ALL', '-DRT_LOCK_FENCE']  # every access in the order an Intel processor gives, and a barrier at each lock
NEWER = ['-mllvm', '-disable-vector-combine']
LINK = ['-dylib', '-arch', 'arm64', '-platform_version', 'ios', '17.0', '17.0']


class Problem(Exception):
    """Something the person has to put right; the text says what."""


class Failed(Exception):
    """A tool ended with an error; the text is for whoever helps."""


class Stopped(Exception):
    """Another piece of the work failed, or the person stopped it."""


def sha(path):
    with open(path, 'rb') as f:
        return hashlib.file_digest(f, 'sha256').hexdigest()


def size(path):
    try:
        return os.path.getsize(path)
    except OSError:
        return -1


def same(path, told):
    """Is it the known file? `told`: [length, sum]; the sum is None only while make_arm.py learns the sums."""
    there = size(path)
    return there >= 0 and (told[1] is None or there == told[0] and sha(path) == told[1])


def gb(n):
    return f'{n / 1e9:.1f} GB'


def patient(what, *args):
    """A virus scanner may hold a new file for a moment."""
    for wait in (0.2, 0.5, 1, 3, 10, 30, None):
        try:
            return what(*args)
        except FileNotFoundError:
            raise
        except OSError as e:
            if wait is None or not (isinstance(e, PermissionError) or e.errno == errno.ENOTEMPTY):
                raise
            time.sleep(wait)


def away(folder):
    if os.path.isdir(folder):
        patient(shutil.rmtree, folder)


def leash():
    """A job object: whatever this program starts ends when it ends, however that is. The handle has to be kept."""
    k = ctypes.WinDLL('kernel32', use_last_error=True)
    k.CreateJobObjectW.restype = k.GetCurrentProcess.restype = ctypes.c_void_p
    job = k.CreateJobObjectW(None, None)
    info = (ctypes.c_uint64 * 18)()  # JOBOBJECT_EXTENDED_LIMIT_INFORMATION; the flags are at byte 16
    info[2] = 0x2000  # KILL_ON_JOB_CLOSE
    k.SetInformationJobObject(ctypes.c_void_p(job), 9, ctypes.byref(info), 144)
    k.AssignProcessToJobObject(ctypes.c_void_p(job), ctypes.c_void_p(k.GetCurrentProcess()))
    return job


def memory():
    m = (ctypes.c_uint64 * 8)()
    m[0] = 64
    ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(m))
    return m[1]


def used(process):
    """(processor seconds, most memory) of a program that has ended."""
    times, most = (ctypes.c_uint64 * 4)(), (ctypes.c_uint64 * 9)()
    handle = ctypes.c_void_p(int(process._handle))
    ctypes.windll.kernel32.GetProcessTimes(handle, *(ctypes.byref(times, 8 * i) for i in range(4)))
    ctypes.windll.kernel32.K32GetProcessMemoryInfo(handle, ctypes.byref(most), 72)
    return (times[2] + times[3]) / 1e7, most[1]


def effective(n, cores):
    """How many whole cores `n` threads are worth: two threads share a core."""
    half = max(1, cores / 2)
    return n if n <= half else half + 0.3 * (n - half)


class Work:
    keep = False  # leave the work folder: make_arm.py learns from it

    def __init__(self, game, out, jobs=0, tell=None):
        with open(os.path.join(HERE, 'arm.json'), encoding='utf-8') as f:
            self.recipe = json.load(f)
        self.game, self.out = os.path.abspath(game), os.path.abspath(out)
        self.work, self.result = os.path.join(self.out, WORK), os.path.join(self.out, RESULT)
        self.cores = os.cpu_count() or 4
        self.jobs = max(1, min(jobs or self.cores // 2, self.cores, int(memory() / EACH)))
        self.tell, self.lock, self.children, self.stop = tell or (lambda *a: None), threading.Lock(), set(), False
        self.units, self.libraries = self.recipe['units'], self.recipe['libraries']
        self.costs = self.recipe['costs']
        self.done = self.total = self.had = 0.0
        self.begun, self.text, self.log, self.spent = time.monotonic(), '', None, {}

    # ---- telling how far it is

    def part(self, name):
        return self.costs.get(name, 1.0)

    def progress(self, text=None, more=0.0):
        self.text = text or self.text
        done, elapsed = self.done + more, time.monotonic() - self.begun
        made, left = done - self.had, max(0.0, self.total - done)
        if made > 0.04 * (self.total - self.had) and elapsed > 20:
            seconds = left * elapsed / made
        else:
            seconds = max(0.0, left / effective(self.jobs, self.cores) - elapsed * (made <= 0))
        self.tell(min(100.0, 100 * done / max(1e-9, self.total)), seconds, self.text)

    def note(self, text):
        with self.lock:
            if self.log:
                self.log.write(f'{time.strftime("%Y-%m-%d %H:%M:%S")} {text}\n')
                self.log.flush()

    # ---- running a tool

    def run(self, args, name, cost=None, watch=None, **more):
        """Runs a tool of this folder in the work folder. `watch` gives how much of it is done, 0 to 1."""
        # Only what a tool needs from Windows: a variable of a developer's PC could change what the compiler writes.
        env = {k: v for k, v in os.environ.items() if k.upper() in ('SYSTEMROOT', 'WINDIR', 'SYSTEMDRIVE', 'COMSPEC', 'PATHEXT', 'NUMBER_OF_PROCESSORS', 'PROCESSOR_ARCHITECTURE')}
        env.update(PATH=os.path.join(env.get('SYSTEMROOT', r'C:\Windows'), 'System32'), TEMP=self.work, TMP=self.work, PYTHONIOENCODING='utf-8', PYTHONNOUSERSITE='1',
                   PYTHONDONTWRITEBYTECODE='1', **more)
        began = time.monotonic()
        with open(os.path.join(self.work, f'said-{threading.get_ident()}.txt'), 'w+b') as said:
            with self.lock:
                if self.stop:
                    raise Stopped
                # BELOW_NORMAL_PRIORITY_CLASS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW: Ctrl+C is this program's to handle
                child = subprocess.Popen(args, stdin=subprocess.DEVNULL, stdout=said, stderr=said, env=env, cwd=self.work, creationflags=0x8004200)
                self.children.add(child)
            try:
                while True:
                    try:
                        child.wait(1)
                        break
                    except subprocess.TimeoutExpired:
                        if watch:
                            self.progress(more=cost * min(0.98, watch()))
            finally:
                with self.lock:
                    self.children.discard(child)
            said.seek(0)
            text = said.read().decode('utf-8', 'replace').strip()
        seconds, most = used(child)
        with self.lock:
            self.spent[name] = [round(seconds, 1), round(time.monotonic() - began, 1), most]
        self.note(f'{name}: exit {child.returncode}, {time.monotonic() - began:.1f} s, processor {seconds:.1f} s, memory {most / 1e6:.0f} MB' + (f'\n{text}' if text and (child.returncode or cost) else ''))
        if self.stop:
            raise Stopped
        if child.returncode:
            if shutil.disk_usage(self.work).free < 2e8:
                raise Problem('The drive is full. Make room, then start again: it goes on.')
            if child.returncode & 0xFFFFFFFF in (0xC0000017, 0xC000012D) or 'out of memory' in text.lower():
                raise Problem('The PC ran out of memory. Close other programs, or start this with less work side by side; it goes on.')
            raise Failed(f'{name} ended with {child.returncode & 0xFFFFFFFF:#x}: ' + ' | '.join(text.splitlines()[-4:]))
        return text

    def end(self):
        """Stops everything that runs."""
        with self.lock:
            self.stop = True
            for child in self.children:
                try:
                    child.kill()
                except OSError:
                    pass
        for child in list(self.children):
            try:
                child.wait(10)
            except subprocess.TimeoutExpired:
                pass

    def path(self, *names):
        return os.path.join(self.work, *names)

    # ---- before the work

    def look(self):
        """Is everything there, and is it what it has to be? Says it in plain words if not. Gives what is still to do."""
        if os.name != 'nt' or sys.maxsize < 1 << 32:
            raise Problem('This needs Windows with 64 bit.')
        for name, (length, digest) in self.recipe['tools'].items():
            path = os.path.join(HERE, *name.split('/'))
            if not same(path, [length, digest]):
                raise Problem(f'A tool of this program is missing or damaged: {name}. {AGAIN}')
        names = {n.lower(): n for n in os.listdir(self.game)} if os.path.isdir(self.game) else {}
        if MAIN + '.exe' not in names:
            raise Problem(f'The game is not in {self.game}\nName the folder in which "{MAIN}.exe" lies.')
        for name, (length, digest) in self.recipe['originals'].items():
            path = os.path.join(self.game, names.get(name.lower(), name))
            if size(path) < 0:
                raise Problem(f'The game is not whole: "{name}" is missing in {self.game}\nInstall or copy the game again.')
            if not same(path, [length, digest]):
                raise Problem(f'"{name}" in {self.game}\nis not the one of version {self.recipe["version"]}. Another version of the game, or one that somebody changed, cannot be used: the repairs\n'
                              'are made for exactly this one. If it should be this version, the file is damaged: install or copy the game again.')
        if any(os.path.normcase(self.out + os.sep).startswith(os.path.normcase(p + os.sep)) for p in (self.game, HERE)):
            raise Problem('The result cannot go into the folder of the game or of the tools. Name another folder.')
        if len(self.out) + DEEPEST > 255:
            raise Problem(f'The name of the folder for the result is too long for Windows: {self.out}\nName one nearer to the beginning of a drive.')
        self.objects = [n for n in self.units if not same(self.path('objects', self.object(n)), self.units[n]['object'])]
        self.missing = [n for n, told in self.libraries.items() if not same(os.path.join(self.result, n), told)]
        need = [n for n in self.objects if self.library(n) in self.missing]
        self.objects = need
        images = {n.split('/')[0] for n in need} - {'rt'}
        self.sources = sorted((i for i in images if not os.path.exists(self.path('units', i + '.done'))), key=lambda i: i != MAIN)
        return self.missing

    def room(self):
        """Bytes that are needed beside what lies there already."""
        if not self.missing:
            return 0
        later = sum(self.units[n]['object'][0] for n in self.objects) + sum(self.libraries[n][0] for n in self.missing) * 2
        if MAIN in self.sources:
            there = sum(size(os.path.join(at, f)) for at, _, fs in os.walk(self.path('layers')) for f in fs)
            later = max(self.recipe['room'] - there, later + self.recipe['room'] / 2)
        return int(later + SPARE)

    @staticmethod
    def object(unit):
        return unit[:-2].replace('/', os.sep) + '.o'

    def library(self, unit):
        return f'lib{unit.split("/")[0]}.dylib'

    # ---- the C of each image

    def original(self, stem):
        name = next(n for n in self.recipe['originals'] if n.lower().rsplit('.', 1)[0] == stem)
        return os.path.join(self.game, name)

    def layer(self, name, make, files=0):
        """One step that writes a folder of units; a step that was cut off is made again from its beginning."""
        folder, cost = self.path('layers', name), self.part(name)
        if os.path.exists(folder + '.done'):
            self.had += cost
        else:
            away(folder)
            os.makedirs(folder)
            make(folder, cost, (lambda: len(os.listdir(folder)) / files) if files else None)
            with open(folder + '.done', 'w'):
                pass
        with self.lock:
            self.done += cost
        self.progress()
        return folder

    def tool(self, script, *args):
        return [sys.executable, '-B', os.path.join(HERE, 'patches', *script.split('/')), *map(str, args)]

    def lift(self, stem, source, known=None):
        def make(folder, cost, watch):
            self.run([os.path.join(HERE, 'lifter.exe'), 'lift-split', source, folder, '2000', *(['--known', known] if known else [])], 'lift ' + stem, cost, watch,
                     BAREMETAL_LIFT_ABI_SPILL='1', BAREMETAL_LIFT_WRITE_SPILL='1', BAREMETAL_LIFT_JOBS=str(self.jobs))
        return make

    def main_program(self):
        """The game's .exe with our bytes in it, as C, with every change laid over it in the order it came about."""
        exe, known = self.path('layers', MAIN + '.exe'), self.path('layers', MAIN + '.exe.known')
        change, jobs = self.recipe['change'], ('--jobs', self.jobs)
        if size(exe) < 0 or sha(exe) != change['sha256']:
            with open(self.original(MAIN), 'rb') as f:
                data = bytearray(f.read())
            for at, new in change['bytes']:
                data[at:at + len(new) // 2] = bytes.fromhex(new)
            if hashlib.sha256(data).hexdigest() != change['sha256']:
                raise Failed('the changed program is not the known one')
            with open(exe, 'wb') as f:
                f.write(data)
        with open(known, 'w', newline='\n') as f:
            f.write(change['known'])
        python, units, layers = self.tool, lambda ls: [x for l in ls for x in ('--units', l)], []
        first = self.layer('lift', self.lift(MAIN, exe, known), 285)
        layers.append(self.layer('tight', lambda to, c, w: self.run(python('tighten.py', first, exe, to, '--skip', 'run', *jobs), 'tight', c, w), 280))
        for unit in os.listdir(layers[0]):  # each of these has its successor: 2 GB of room
            os.path.exists(p := os.path.join(first, unit)) and patient(os.remove, p)
        layers.append(self.layer('stream', lambda to, c, w: self.run(python('first/stream_patch.py', layers[0], exe, to), 'stream', c, w)))
        layers.append(self.layer('sound', lambda to, c, w: self.run(python('first/sound_patch.py', *units(layers), exe, to), 'sound', c, w)))
        layers.append(self.layer('hot', lambda to, c, w: self.run(python('hot_patch.py', to, *units(layers), '--only', ','.join(self.recipe['hot']), '--skip', 'vector', *jobs), 'hot', c, w), 75))
        layers.append(self.layer('step', lambda to, c, w: self.run(python('step_patch.py', *units(layers), exe, to), 'step', c, w)))
        layers.append(self.layer('margin', lambda to, c, w: self.run(python('stream_patch.py', layers[3], exe, to, '--only', 'tu_00003.c,tu_00167.c'), 'margin', c, w)))
        layers.append(self.layer('keep', lambda to, c, w: self.run(python('gc_patch.py', *layers, exe, to), 'keep', c, w)))
        return [first, *layers]

    def library_program(self, stem):
        folder = self.layer('lift-' + stem, self.lift(stem, self.original(stem)))
        layers = [folder]
        if stem == 'bink2scarlett':
            layers.append(self.layer('tight-' + stem, lambda to, c, w: self.run(self.tool('tighten.py', folder, self.original(stem), to, '--jobs', 1), 'tight ' + stem, c, w)))
        if stem == 'vcruntime140':
            layers.append(self.layer('copy-' + stem, lambda to, c, w: self.run(self.tool('crt_patch.py', folder, to), 'copy ' + stem, c, w)))
        return layers

    def source(self, stem):
        """units/<stem> with the finished C of an image: of each unit the one of the last step that changed it."""
        os.makedirs(self.path('layers'), exist_ok=True)
        layers = self.main_program() if stem == MAIN else self.library_program(stem)
        target, last, wrong = self.path('units', stem), {}, None
        for unit in (n for n in self.units if n.startswith(stem + '/')):
            name = unit.split('/')[1]
            last[name] = next((p for l in reversed(layers) if os.path.exists(p := os.path.join(l, name))), None)
            if not last[name] or not same(last[name], self.units[unit]['source']):
                wrong = wrong or unit
        for l in layers:  # from here on a stop means: these steps again. And nothing that came of a wrong step may stay
            os.remove(l + '.done')
        if wrong:
            raise Failed(f'{wrong} is not the known one')
        away(target)
        os.makedirs(target)
        for name, path in last.items():
            patient(os.replace, path, os.path.join(target, name))
        with open(target + '.done', 'w'):
            pass
        for l in layers:
            away(l)

    # ---- compiling and linking

    def flags(self, unit):
        """The way this unit was compiled in the present library: with the header and the flags of its day."""
        stem, name = unit.split('/')
        head = lambda h: ['-I', os.path.join(HERE, 'headers', h)]
        constant = [] if name == 'rt_unit.c' else ['-DRT_IMG_CONST']
        if stem == 'rt':
            return [*BASE, '-DRT_MULTI', *head('hot')]
        if stem == MAIN:
            return [*BASE, *NEWER, *ORDER, *constant, *head('hot' if name in self.recipe['hot'] else 'game')]
        if stem == 'vcruntime140':
            return [*BASE, *NEWER, *ORDER, *constant, *head('hot')]
        if stem == 'bink2scarlett':
            return [*BASE, *NEWER, *ORDER, *constant, *head('bink')] if name.startswith('tu_') else [*BASE, *head('lift')]
        return [*BASE, *ORDER, '-include', os.path.join(HERE, 'headers', 'fence.h'), *head('lift')]

    def compile(self, unit):
        source = os.path.join(HERE, 'headers', 'rt_host.c') if unit.startswith('rt/') else os.path.join('units', *unit.split('/'))
        there = source if os.path.isabs(source) else self.path(source)
        if not same(there, self.units[unit]['source']):
            os.path.exists(d := self.path('units', unit.split('/')[0] + '.done')) and os.remove(d)
            raise Failed(f'{unit} is damaged on the drive. Start again: it is made anew')
        target = self.path('objects', self.object(unit))
        for again in (False, True):
            self.run([os.path.join(HERE, 'llvm', 'bin', 'clang.exe'), *self.flags(unit), '-isysroot', os.path.join(HERE, 'sysroot'), '-c', source, '-o', target + '.part'], unit)
            if same(target + '.part', self.units[unit]['object']):
                break
            if again:
                raise Failed(f'the compiler wrote something else for {unit} than it has to, twice. If this happens with other names each time, the memory of this PC may be faulty')
        patient(os.replace, target + '.part', target)
        with self.lock:
            self.done += self.part(unit)

    def link(self, name):
        stem, links = name[3:-6], self.path('link')
        os.makedirs(links, exist_ok=True)
        stub, listed, made = (os.path.join('link', stem + end) for end in ('.tbd', '.txt', '.part'))
        names = [n for n in self.units if n.startswith(stem + '/')]
        with open(self.path(stub), 'w', newline='\n') as f:
            f.write(self.recipe['stub'].replace('SYMBOLS', ', '.join(self.recipe['symbols'][stem])))
        with open(self.path(listed), 'w', encoding='utf-8', newline='\n') as f:
            f.write(''.join(os.path.join('objects', self.object(n)) + '\n' for n in names))
        more = ['-unexported_symbol', '_rt_monitorx', '-unexported_symbol', '_rt_mwaitx'] if stem == 'rt' else [os.path.join(self.result, 'librt.dylib')]
        if stem == MAIN:
            more = ['-order_file', os.path.join(HERE, 'order.txt'), *more]
        self.run([os.path.join(HERE, 'llvm', 'bin', 'ld64.lld.exe'), *LINK, '-install_name', '@rpath/' + name, '-o', made, '-filelist', listed, *more, stub], 'link ' + stem)
        if not same(self.path(made), self.libraries[name]):
            raise Failed(f'{name} is not the known one')
        patient(os.replace, self.path(made), os.path.join(self.result, name))
        with self.lock:
            self.done += self.part('link ' + stem)
        self.progress()

    # ---- all of it

    def all(self):
        self.look()
        if not self.missing:
            away(self.work)
            return self.result
        os.makedirs(self.path('objects'), exist_ok=True)
        os.makedirs(self.result, exist_ok=True)
        if self.keep and os.path.exists(self.path('spent.json')):
            with open(self.path('spent.json')) as f:
                self.spent = json.load(f)
        self.log = open(self.path('details.txt'), 'a', encoding='utf-8')
        need, free = self.room(), shutil.disk_usage(self.out).free
        if free < need:
            raise Problem(f'There is not enough room in {self.out}: {gb(need)} are needed for a while, {gb(free)} are free. Make room or name another drive.')
        # `total` is the whole way, `had` what an earlier start has done of it.
        steps = [k for k in self.costs if k not in self.units and not k.startswith('link ')]
        mine = lambda k: k.split('-', 1)[1] if '-' in k else MAIN
        self.total = sum(self.costs.values())
        self.had = self.done = sum(self.part(k) for k in steps if mine(k) not in self.sources) + sum(self.part(u) for u in self.units if u not in self.objects) \
            + sum(self.part('link ' + n[3:-6]) for n in self.libraries if n not in self.missing)
        self.begun = time.monotonic()
        try:
            self.progress('Translating the program')
            for stem in self.sources:
                self.source(stem)
            self.progress('Compiling the program')
            for unit in self.objects:
                os.makedirs(os.path.dirname(self.path('objects', self.object(unit))), exist_ok=True)
            with concurrent.futures.ThreadPoolExecutor(self.jobs) as pool:
                waits = {pool.submit(self.compile, u) for u in sorted(self.objects, key=lambda u: -self.part(u))}
                try:
                    while waits:
                        ready, waits = concurrent.futures.wait(waits, 1, concurrent.futures.FIRST_COMPLETED)
                        for w in ready:
                            w.result()
                        self.progress()
                except BaseException:
                    pool.shutdown(wait=False, cancel_futures=True)
                    self.end()
                    raise
            self.progress('Putting the program together')
            for name in sorted(self.missing, key=lambda n: (n != 'librt.dylib', n)):
                self.link(name)
        except BaseException:
            self.end()
            raise
        finally:
            self.note(f'{time.monotonic() - self.begun:.0f} s with {self.jobs} side by side, processor {sum(s[0] for s in self.spent.values()):.0f} s')
            with open(self.path('spent.json'), 'w') as f:
                json.dump(self.spent, f, indent=0)
            self.log.close()
            self.log = None
        if not self.keep:
            away(self.work)
        self.done = self.total
        self.progress('Finished')
        return self.result


def make(game, out, jobs=0, tell=None):
    return Work(game, out, jobs, tell).all()


def duration(s):
    return 'less than a minute' if s < 50 else 'about 1 minute' if s < 90 else f'about {round(s / 60)} minutes' if s < 5400 else f'about {s / 3600:.1f} hours'


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--game', required=True)
    p.add_argument('--out', required=True)
    p.add_argument('--jobs', type=int, default=0)
    p.add_argument('--lines', action='store_true')
    p.add_argument('--look', action='store_true')
    p.add_argument('--keep', action='store_true', help='leave the work folder (for whoever changes this program)')
    a = p.parse_args()
    live, width = sys.stdout.isatty() and not a.lines, 0
    told = ['']

    def tell(percent, seconds, text):
        nonlocal width
        if a.lines:
            line = f'PROGRESS {percent:.1f} {-1 if seconds is None else round(seconds)} {text}'
        else:
            line = f'{text}: {percent:.0f} %' + (f', {duration(seconds)} left' if seconds and percent < 100 else '')
        if line != told[0]:
            told[0] = line
            print(('\r' + line.ljust(width)) if live else line, end='' if live else '\n', flush=True)
            width = len(line)
    try:
        for stream in (sys.stdout, sys.stderr):
            stream.reconfigure(errors='replace')
        work = Work(a.game, a.out, a.jobs, tell)
        work.keep = a.keep
        if a.look:
            work.look()
            print(f'Everything is there. {len(work.missing)} of {len(work.libraries)} pieces are still to be made; {gb(work.room())} of room are needed.')
            return 0
        job = leash()
        folder = work.all()
        print(('\n' if live else '') + f'The program for the iPhone is finished: {len(work.libraries)} files in {folder}')
        return 0 if job is not None else 0
    except Problem as e:
        print(f'\nThis does not work yet:\n{e}')
        return 1
    except Failed as e:
        print(f'\nSomething went wrong. Starting it again is safe and goes on at the same place.\nIf it stops here again, this is for the one who helps you: {e}')
        return 1
    except (KeyboardInterrupt, Stopped):
        print('\nStopped. Nothing is lost: start it again and it goes on.')
        return 2
    except OSError as e:
        if e.errno == errno.ENOSPC:
            print('\nThe drive is full. Make room, then start again: it goes on.')
        else:
            print(f'\nWindows says: {e.strerror or e}' + (f' ({e.filename})' if e.filename else '') + '\nStart it again when that is put right; it goes on.')
        return 1
    except Exception:
        print(f'\nSomething went wrong that nobody thought of. Starting it again is safe.\nIf it stops here again, this is for the one who helps you:\n{traceback.format_exc()}')
        return 1


if __name__ == '__main__':
    sys.exit(main())
