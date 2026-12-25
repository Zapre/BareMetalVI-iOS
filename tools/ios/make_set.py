#!/usr/bin/env python3
"""Puts the finished files of the game together as a set for the iPhone, with a list to check them by.

  make_set.py                                               asks for everything it needs
  make_set.py PACKS [PACKS ...] --game GAME --to FOLDER     makes the set in FOLDER, for example on a USB-C drive
  make_set.py PACKS [PACKS ...] --game GAME --list FILE     only the list, nothing is copied
  make_set.py --check SET                                   reads a finished set and compares it with its list
  ... --graphics PROGRAMS                                   with the graphics programs an iPhone cannot make itself

PACKS   a folder with finished packs (`*.gpk` with a `*.gpk.done` beside each). Several folders become one set.
GAME    your own copy of the game, version 1.0.2.1. The program and its libraries are taken from it, and it says which
        archives there have to be. It is only read.

PROGRAMS what pack_graphics.py wrote. An iPhone that has no graphics programs yet shows no picture without them.

Start the same command again after a stop: what is finished stays, a half copied file goes on. The set is what the
app looks for: docs/first-setup.md explains the whole way for somebody who does it for the first time."""

import argparse
import collections
import concurrent.futures
import datetime
import errno
import hashlib
import json
import os
import re
import shlex
import shutil
import sys
import threading
import time

LIST = 'set.json'
COMING = '.coming'
PART = 64 << 20
PIECE = 8 << 20
END = 4096
# What belongs to a pack: the pack, the note that it is whole, and what is laid over it (crates/baremetal-hle, gpk.rs).
ENDINGS = ('.gpk', '.gpk.done', '.gpk.add', '.gpk.more', '.gpk.extra', '.gpk.views', '.gpk.views.done')
FILMS = 'films/films.bin'
# An empty file that tells the app that the packs have no films of their own any more.
ALONE = 'films/films.alone'
# The version of the game the app was made for: when its program was built and how much memory it takes, as the program's
# own header says. The app brings the code of this one program along in its own form, no other will do.
VERSION, BUILT, IMAGE = '1.0.2.1', 0x6AF783D4, 0x0B06D000
# What the game's program needs beside it, as it was on the phone it was tried on: its libraries, and the file that names
# the game, by which the app finds the saves. The original's folder has twelve more loose files, for the console's own menus
# and its installer: the phone notes every file the game asks for and does not find, and none of them is in its 372 logs.
LOOSE = ('MicrosoftGame.Config', 'Bink2Scarlett.dll', 'XCurl.dll', 'XboxBvhBuilder.dll', 'amd_fidelityfx_loader_xbox.dll',
         'amd_fidelityfx_upscaler_xbox.dll', 'concrt140.dll', 'libHttpClient.GDK.dll', 'msvcp140.dll', 'msvcp140_1.dll',
         'msvcp140_2.dll', 'msvcp140_atomic_wait.dll', 'msvcp140_codecvt_ids.dll', 'vccorlib140.dll', 'vcomp140.dll',
         'vcruntime140.dll', 'vcruntime140_1.dll')
# What pack_graphics.py writes: the first two have to be there.
GRAPHICS = ('library-cache/PREBUILT', 'library-cache/entries.bmc', 'library-cache/compile-once/created-pipelines.bin',
            'library-cache/compile-once/created-shaders.bin', 'library-cache/compile-once/limits')
TRANSLATIONS = re.compile('translations/[0-9a-f]{16}/entries.bmc')
HOMES = ('bootpack', 'game', 'library-cache', 'translations')


class Problem(Exception):
    """Something the person has to put right; the text says what."""


def gb(size):
    if size >= 1e9:
        return f'{size / 1e9:.1f} GB'
    return f'{max(size / 1e6, 0.1):.1f} MB'


def duration(seconds):
    if seconds < 90:
        return f'{round(seconds)} seconds'
    return f'{round(seconds / 60)} minutes' if seconds < 5400 else f'{seconds / 3600:.1f} hours'


def words():
    """Table of beginnings and what they are to a player: beside this file, or in the repository."""
    here = os.path.dirname(os.path.abspath(__file__))
    for path in (os.path.join(here, 'words.json'),
                 os.path.join(here, '..', '..', 'crates', 'baremetal-setup', 'src', 'words.json')):
        if os.path.isfile(path):
            with open(path, encoding='utf-8') as f:
                return json.load(f)['words']
    return []


def flat(key):
    """The name of a file in the set. The set is one folder without folders in it, because over a cable a computer
    can only send files to an app, no folders: `pack/story000/story000.rpf.gpk` is `pack+story000+story000.rpf.gpk`."""
    home, path = key.split('/', 1)
    return (path if home == 'bootpack' else key).replace('/', '+')


def below(folder):
    """Every file below `folder` as (path with /, whole path)."""
    for at, folders, files in os.walk(folder):
        folders.sort()
        for name in sorted(files):
            whole = os.path.join(at, name)
            yield os.path.relpath(whole, folder).replace(os.sep, '/'), whole


# ---- What belongs into the set

class Entry:
    """One file: where it belongs in the app, and where it is now (nowhere: an empty one)."""

    def __init__(self, home, path, source=os.devnull):
        self.home, self.path, self.source = home, path, source
        self.bytes, self.changed = self.now()

    def now(self):
        if self.source == os.devnull:
            return 0, 0
        stat = os.stat(self.source)
        return stat.st_size, stat.st_mtime_ns

    @property
    def key(self):
        return f'{self.home}/{self.path}'

    @property
    def flat(self):
        return flat(self.key)


def find_game(folder):
    """The folder with the game's program: `folder` or one directly below it."""
    places = [folder] + sorted(e.path for e in os.scandir(folder) if e.is_dir())
    for place in places:
        programs = [n for n in os.listdir(place) if n.lower().endswith('.exe') and os.path.isfile(os.path.join(place, n))]
        if programs and any(n.lower().endswith('.rpf') for n in os.listdir(place)):
            if len(programs) > 1:
                programs = [n for n in programs if n.lower().startswith('game')] or programs
            return place, programs[0]
    raise Problem(f'{folder} does not look like the game: no program (.exe) with archives (.rpf) beside it.')


def version_problem(place, program):
    """Why the game in `place` is not the one the app was made for; None if it is."""
    with open(os.path.join(place, program), 'rb') as f:
        head = f.read(END)
    at = int.from_bytes(head[60:64], 'little')
    number = lambda place: int.from_bytes(head[place:place + 4], 'little')
    if head[:2] == b'MZ' and head[at:at + 4] == b'PE\0\0' and (number(at + 8), number(at + 80)) == (BUILT, IMAGE):
        return None
    try:
        with open(os.path.join(place, LOOSE[0]), encoding='utf-8', errors='replace') as f:
            named = re.search(r'<Identity\b[^>]*\bVersion="([\d.]+)"', f.read(1 << 20))
    except OSError:
        named = None
    if named and named[1] != VERSION:
        return f'This is version {named[1]} of the game. The app needs version {VERSION}, no other one works.'
    return f'{program} is not the program of version {VERSION} of the game, or it was changed. The app needs that one.'


def collect(packs, game=None, films=None, graphics=None, only=None, partial=False):
    """All files of the set. Raises Problem, with everything that is wrong, instead of making half a set."""
    entries, wrong = {}, []

    def add(home, path, source):
        entry = Entry(home, path, source)
        other = entries.setdefault(entry.key, entry)
        if other is not entry:
            wrong.append(f'{path} is there twice: {other.source} and {source}.')
        if '+' in path:
            wrong.append(f'{path} cannot be used, it has a + in its name.')

    for folder in packs:
        if not os.path.isdir(folder):
            raise Problem(f'There is no folder {folder}.')
        for path, whole in below(folder):
            wanted = path.endswith(ENDINGS) or path in (FILMS, ALONE)
            if wanted and (not only or any(part in path for part in only)):
                add('bootpack', path, whole)
    if not entries:
        raise Problem('There are no finished packs (*.gpk) in ' + ', '.join(packs) + '.')
    cut = 0
    for entry in list(entries.values()):
        if entry.path.endswith('.gpk'):
            marker = entries.get(entry.key + '.done')
            why = pack_problem(entry, marker, partial)
            if why:
                wrong.append(f'{entry.path}: {why}')
            else:
                cut += note_of(marker).get('n film') or 0
        elif entry.path.endswith('.gpk.done') and entry.key[:-len('.done')] not in entries:
            wrong.append(f'{entry.path[:-len(".done")]} is missing, only its note (.done) is here.')
    if films:
        add('bootpack', FILMS, films)
    if cut and f'bootpack/{FILMS}' not in entries:
        wrong.append(f'{cut} films were taken out of the packs. They are in a file of their own: --films {FILMS}.')
    if cut and f'bootpack/{ALONE}' not in entries:
        entry = Entry('bootpack', ALONE)
        entries[entry.key] = entry
    if game:
        place, program = find_game(game)
        why = version_problem(place, program)
        if why:
            wrong.append(why)
        for name in (program,) + LOOSE:
            if os.path.isfile(os.path.join(place, name)):
                add('game', name, os.path.join(place, name))
            else:
                wrong.append(f'{name} is missing in {place}.')
        if not only:
            archives = [p for p, _ in below(place) if p.lower().endswith(('.rpf', '.ttpf'))]
            without = [p for p in archives if f'bootpack/{p}.gpk' not in entries]
            if without and not partial:
                names = ', '.join(without[:5]) + (' and others' if len(without) > 5 else '')
                wrong.append(f'{len(without)} of {len(archives)} archives of the game have no pack yet: {names}.')
    if graphics:
        found = {p: whole for p, whole in below(graphics) if p in GRAPHICS or TRANSLATIONS.fullmatch(p)}
        for path, whole in found.items():
            add(*path.split('/', 1), whole)
        if any(name not in found for name in GRAPHICS[:2]):
            wrong.append(f'{graphics} has no packed graphics programs. Make them with pack_graphics.py first.')
    if wrong:
        raise Problem('\n'.join(wrong))
    return sorted(entries.values(), key=lambda e: (e.path.endswith('.gpk.done'), HOMES.index(e.home), e.path))


def note_of(marker):
    """What a pack's note (.done) says; older ones say nothing."""
    try:
        with open(marker.source, 'rb') as f:
            note = json.loads(f.read(1 << 20) or b'{}')
    except ValueError:
        return {}
    return note if isinstance(note, dict) else {}


def pack_problem(entry, marker, partial=False):
    """Why a pack cannot go into a set; None if it can."""
    if marker is None:
        return 'it is not finished (its note .done is missing). Let the packing end first.'
    note = note_of(marker)
    said, kept, original = (note.get(k) for k in ('pack', 'kept', 'original'))
    if isinstance(said, int) and said != entry.bytes:
        return f'it has {entry.bytes} bytes and its note says {said}. One of the two is old.'
    if isinstance(kept, int) and isinstance(original, int) and kept < original and not partial:
        return f'it holds only a part of its archive ({gb(kept)} of {gb(original)}). Make the whole pack.'
    with open(entry.source, 'rb') as f:
        head = f.read(48)
    tables = [int.from_bytes(head[at:at + 8], 'little') for at in (24, 32, 40)]
    if len(head) < 48 or head[:4] != b'GPK2' or max(tables) > entry.bytes:
        return 'it is damaged or was cut short. Make this pack again.'
    return None


# ---- Reading, comparing, copying

class Meter:
    """How far everything is, said once in a while."""

    def __init__(self, total, quiet=False):
        self.total, self.done, self.begun, self.quiet = total, 0, time.monotonic(), quiet
        self.lock, self.name, self.stop = threading.Lock(), '', threading.Event()
        self.seen = collections.deque([(self.begun, 0)])
        self.live = sys.stdout.isatty()

    def add(self, count, name=None):
        with self.lock:
            self.done += count
            self.name = name or self.name

    def line(self):
        with self.lock:
            now, done, name = time.monotonic(), self.done, self.name
        self.seen.append((now, done))
        while len(self.seen) > 2 and now - self.seen[1][0] > 10:
            self.seen.popleft()
        speed = (done - self.seen[0][1]) / max(now - self.seen[0][0], 1e-3)
        left = f', about {duration((self.total - done) / speed)} left' if speed > 1e5 else ''
        return f'{gb(done)} of {gb(self.total)}, {speed / 1e6:.0f} MB/s{left}  {name}'

    def run(self):
        while not self.stop.wait(1 if self.live else 15):
            if not self.quiet:
                print(('\r' + self.line()[:100].ljust(100)) if self.live else self.line(), end='' if self.live else '\n', flush=True)

    def __enter__(self):
        self.thread = threading.Thread(target=self.run, daemon=True)
        self.thread.start()
        return self

    def __exit__(self, *_):
        self.stop.set()
        self.thread.join()
        if self.live and not self.quiet:
            print('\r' + ' ' * 100 + '\r', end='')


class Notes:
    """`set.json.work`: a line for each finished file and each finished part of a large one."""

    def __init__(self, path):
        self.path, self.files, self.parts, self.lock = path, {}, {}, threading.Lock()
        torn = False
        if os.path.exists(path):
            with open(path, encoding='utf-8', errors='replace') as f:
                for line in f:
                    torn = not line.endswith('\n')
                    try:
                        note = json.loads(line)
                        key = (note['key'], note['bytes'], note['changed'])
                    except (ValueError, KeyError, TypeError):
                        continue
                    if 'part' in note:
                        self.parts.setdefault(key, {})[note['part']] = note['sha256']
                    else:
                        self.files[key] = note['row']
        self.out = open(path, 'a', encoding='utf-8', newline='\n')
        if torn:
            self.out.write('\n')

    def put(self, entry, **more):
        with self.lock:
            json.dump(dict(key=entry.key, bytes=entry.bytes, changed=entry.changed, **more), self.out)
            self.out.write('\n')
            self.out.flush()

    def close(self, finished):
        self.out.close()
        if finished:
            os.remove(self.path)


def work(entry, target, old, notes, meter, stop):
    """What the list says of one file, which is read once for it and, if there is a `target`, copied there. `old` is
    what the list of a finished set says: a file that is still the same is only read, not written again."""
    key = (entry.key, entry.bytes, entry.changed)
    there = not target or size_of(target) == entry.bytes
    if key in notes.files and there:
        meter.add(entry.bytes, entry.path)
        return notes.files[key]
    if target and there and old:
        row = copy(entry, None, notes, meter, stop)
        if row['sha256'] == old['sha256']:
            return row
        meter.add(-entry.bytes)
    return copy(entry, target, notes, meter, stop)


def copy(entry, target, notes, meter, stop):
    """Reads one file once: hashes it as a whole and in parts, and writes it to `target` if there is one."""
    key = (entry.key, entry.bytes, entry.changed)
    before = notes.parts.get(key, {})
    whole, parts, first, last = hashlib.sha256(), [], b'', b''
    coming = target + COMING if target else None
    there = size_of(coming) if target else 0
    if target:
        os.makedirs(os.path.dirname(target), exist_ok=True)
    with open(entry.source, 'rb', buffering=0) as source:
        out = open(coming, 'r+b' if there else 'wb', buffering=0) if target else None
        try:
            at = 0
            while at < entry.bytes or not parts:
                size = min(PART, entry.bytes - at)
                part, held, begin = hashlib.sha256(), [], at
                # A part that was written before a stop is read here again, for the hash of the whole file, and
                # written only if it is not the same any more.
                keep = out is not None and len(parts) in before and begin + size <= there
                while at < begin + size:
                    if stop.is_set():
                        raise KeyboardInterrupt
                    piece = read(source, min(PIECE, begin + size - at), entry)
                    whole.update(piece)
                    part.update(piece)
                    if not first:
                        first = piece[:END]
                    last = (last + piece)[-END:]
                    if keep:
                        held.append(piece)
                    elif out:
                        write(out, at, piece)
                    at += len(piece)
                    meter.add(len(piece), entry.path)
                digest = part.hexdigest()
                if keep and before[len(parts)] != digest:
                    write(out, begin, b''.join(held))
                if out and entry.bytes > PART and not keep:
                    # What the notes say has to be on the drive, so the drive goes first.
                    os.fsync(out.fileno())
                    notes.put(entry, part=len(parts), sha256=digest)
                parts.append(digest)
            if out:
                out.truncate(entry.bytes)
                os.fsync(out.fileno())
        finally:
            if out:
                out.close()
    if entry.now() != (entry.bytes, entry.changed):
        raise Problem(f'{entry.source} was changed while it was read. Wait until nothing writes to it, then start again.')
    if target:
        os.replace(coming, target)
    done = {'path': entry.path, 'bytes': entry.bytes}
    if entry.home != 'bootpack':
        done['in'] = entry.home
    done.update(sha256=whole.hexdigest(), ends=hashlib.sha256(first + last).hexdigest())
    if len(parts) > 1:
        done['parts'] = {'mib': PART >> 20, 'sha256': parts}
    notes.put(entry, row=done)
    return done


def size_of(path):
    try:
        return os.path.getsize(path)
    except OSError:
        return 0


def read(source, count, entry):
    pieces = []
    while count:
        piece = source.read(count)
        if not piece:
            raise Problem(f'{entry.source} ends before its size. Is something still writing to it?')
        pieces.append(piece)
        count -= len(piece)
    return pieces[0] if len(pieces) == 1 else b''.join(pieces)


def write(out, at, piece):
    out.seek(at)
    view = memoryview(piece)
    while view:
        view = view[out.write(view):]


def disk_kind(path):
    """The file system of the drive, where Windows says it: FAT32 cannot hold a file of 4 GB."""
    if os.name != 'nt':
        return ''
    import ctypes
    name = ctypes.create_unicode_buffer(64)
    drive = os.path.splitdrive(os.path.abspath(path))[0] + '\\'
    ok = ctypes.windll.kernel32.GetVolumeInformationW(drive, None, 0, None, None, None, name, 64)
    return name.value if ok else ''


# ---- The list

def line(entry):
    """What the list's own sum is made over: as `line` in crates/baremetal-setup/src/set.rs."""
    parts = entry.get('parts')
    key = f"{entry.get('in', 'bootpack')}/{entry['path']}"
    mib, digests = (parts['mib'], ','.join(parts['sha256'])) if parts else (0, '')
    return f"{key} {entry['bytes']} {entry['sha256']} {mib} {digests}\n"


def digest_of(entries):
    return hashlib.sha256(''.join(map(line, entries)).encode()).hexdigest()


def list_text(entries, name, made):
    """The list, a line for each file."""
    head = {'version': 1, 'name': name, 'made': made, 'bytes': sum(e['bytes'] for e in entries), 'sum': digest_of(entries)}
    head = json.dumps(head, ensure_ascii=False)[:-1]
    return head + ', "files": [\n' + ',\n'.join(json.dumps(e, ensure_ascii=False) for e in entries) + '\n]}\n'


def write_list(path, text):
    with open(path + '.new', 'w', encoding='utf-8', newline='\n') as f:
        f.write(text)
        f.flush()
        os.fsync(f.fileno())
    os.replace(path + '.new', path)


def read_list(path):
    """What an earlier list says of each file; nothing if there is none or it is damaged."""
    try:
        with open(path, encoding='utf-8') as f:
            found = json.load(f)
        if found['sum'] == digest_of(found['files']):
            return {f"{e.get('in', 'bootpack')}/{e['path']}": e for e in found['files']}
    except (OSError, ValueError, KeyError, TypeError):
        pass
    return {}


def by_words(entries):
    """[(words, bytes, files)], the heaviest first."""
    sums = {}
    for entry in entries:
        weight = sums.setdefault(entry.get('what', 'Files'), [0, 0])
        weight[0] += entry['bytes']
        weight[1] += not entry['path'].endswith('.gpk.done')
    return sorted(((what, *weight) for what, weight in sums.items()), key=lambda row: -row[1])


# ---- The two jobs

def make(entries, to=None, list_file=None, name='BareMetal VI game set', jobs=4, quiet=False):
    """Makes the set and gives the path of its list."""
    total = sum(e.bytes for e in entries)
    if to:
        try:
            os.makedirs(to, exist_ok=True)
        except OSError:
            raise Problem(f'{to} cannot be used. Is the drive connected, and is this its letter?') from None
        home = os.path.normpath(os.path.join(to, name))
        list_file = os.path.join(home, LIST)
        if any(os.path.abspath(e.source) == os.path.abspath(os.path.join(home, e.flat)) for e in entries):
            raise Problem('The set would lie on top of the packs it is made from. Choose another folder for it.')
        large = max(entries, key=lambda e: e.bytes)
        if disk_kind(to).upper() in ('FAT', 'FAT32') and large.bytes >= 4 << 30:
            raise Problem(f'{to} is formatted as FAT32, which cannot hold {large.path} ({gb(large.bytes)}). Format the '
                          'drive as exFAT and start again. Formatting deletes everything that is on the drive.')
        have = sum(max(size_of(p), size_of(p + COMING)) for p in (os.path.join(home, e.flat) for e in entries))
        free = shutil.disk_usage(to).free
        if free < total - have + 1e9:
            raise Problem(f'{to} has {gb(free)} free, the set needs {gb(total - have + 1e9)}.')
    os.makedirs(os.path.dirname(os.path.abspath(list_file)), exist_ok=True)
    notes, table, finished = Notes(list_file + '.work'), words(), False
    old = read_list(list_file) if to else {}
    stop, begun = threading.Event(), time.monotonic()
    try:
        with Meter(total, quiet) as meter, concurrent.futures.ThreadPoolExecutor(jobs) as pool:
            # The largest first: one thread has to read it from one end to the other.
            order = sorted(entries, key=lambda e: -e.bytes)
            target = (lambda e: os.path.join(home, e.flat)) if to else (lambda e: None)
            futures = {pool.submit(work, e, target(e), old.get(e.key), notes, meter, stop): e for e in order}
            try:
                done = {futures[f].key: f.result() for f in concurrent.futures.as_completed(futures)}
            except BaseException:
                stop.set()
                pool.shutdown(cancel_futures=True)
                raise
        out = []
        for entry in entries:
            row = dict(done[entry.key])
            what = next((w for start, w in table if entry.key.startswith(start)), None)
            if what:
                row['what'] = what
            out.append(row)
        made = datetime.datetime.now().astimezone().isoformat(timespec='minutes')
        write_list(list_file, list_text(out, name, made))
        finished = True
    except OSError as e:
        if e.errno == errno.ENOSPC:
            raise Problem('The drive is full. Make room on it and start the same command again.') from None
        if e.errno == errno.EFBIG:
            raise Problem('This drive cannot hold files this large. Format it as exFAT and start again.') from None
        raise
    finally:
        notes.close(finished)
    took = max(time.monotonic() - begun, 1e-3)
    if not quiet:
        packs = sum(e.path.endswith('.gpk') for e in entries)
        print(f'Done: {packs} packs and {len(entries) - packs} small files, {gb(total)}, in {duration(took)} ({total / took / 1e6:.0f} MB/s).')
        for what, weight, count in by_words(out):
            print(f'  {gb(weight):>9}  {what} ({count})')
        print(f'The list is {list_file}.')
        if to:
            print(f'The set is the folder {home}. Choose this folder in the app.')
    return list_file


def check(folder, jobs=4, quiet=False):
    """Reads a set and compares every byte with its list. Gives the paths that are not right."""
    lists = [os.path.join(folder, LIST), os.path.join(folder, 'bootpack', LIST)]
    path = next((p for p in lists if os.path.isfile(p)), None)
    if not path:
        raise Problem(f'There is no set in {folder}: its list ({LIST}) is missing.')
    with open(path, encoding='utf-8') as f:
        found = json.load(f)
    entries = found['files']
    if found['bytes'] != sum(e['bytes'] for e in entries) or found.get('sum') not in (None, digest_of(entries)):
        raise Problem('The list itself is damaged. Make the set again.')

    def place(entry):
        home = entry.get('in', 'bootpack')
        inside = os.path.join(folder, home, *entry['path'].split('/'))
        return inside if os.path.exists(inside) else os.path.join(folder, flat(f"{home}/{entry['path']}"))

    def one(entry):
        file, digests = place(entry), entry.get('parts', {}).get('sha256') or [entry['sha256']]
        part = entry.get('parts', {}).get('mib', 0) << 20 or max(entry['bytes'], 1)
        if not os.path.isfile(file):
            return 'missing'
        if os.path.getsize(file) != entry['bytes']:
            return 'not complete'
        with open(file, 'rb', buffering=0) as f:
            for i, digest in enumerate(digests):
                left, h = min(part, entry['bytes'] - i * part), hashlib.sha256()
                while left:
                    piece = f.read(min(PIECE, left))
                    if not piece:
                        return 'not complete'
                    h.update(piece)
                    left -= len(piece)
                    meter.add(len(piece), entry['path'])
                if h.hexdigest() != digest:
                    return 'damaged'
        return None

    with Meter(found['bytes'], quiet) as meter, concurrent.futures.ThreadPoolExecutor(jobs) as pool:
        answers = list(pool.map(one, entries))
    wrong = [(e['path'], why) for e, why in zip(entries, answers) if why]
    if not quiet:
        for name, why in wrong:
            print(f'{name}: {why}')
        print(f'{len(entries) - len(wrong)} of {len(entries)} files are right, {gb(found["bytes"])} in all.')
    return [name for name, _ in wrong]


def ask():
    """The command line for somebody who started this without one: four questions."""

    def folder(question, optional=False):
        while True:
            answer = input(f'\n{question}\n> ').strip()
            if os.name == 'nt':
                answer = answer.strip('"')
            else:
                # The Mac's Terminal writes a space in a dragged name as a backslash and a space.
                try:
                    answer = ' '.join(shlex.split(answer))
                except ValueError:
                    pass
            if not answer and optional:
                return None
            if os.path.isdir(answer):
                return answer
            print(f'There is no folder {answer}. Drag the folder into this window, then press Enter.')

    print('This puts the game set for your iPhone together. Drag a folder into this window and press Enter.')
    packs = [folder('1. The folder with the finished packs (the .gpk files):')]
    while more := folder('   One more folder with packs? Just press Enter if not.', optional=True):
        packs.append(more)
    game = folder('2. The folder with your own copy of the game (it is only read):')
    graphics = folder('3. The folder with the graphics programs (pack_graphics.py made it). Just press Enter if your iPhone '
                      'has them already:', optional=True)
    to = folder('4. Where the set goes, for example your USB-C drive:')
    return [*packs, '--game', game, '--to', to] + (['--graphics', graphics] if graphics else [])


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('packs', nargs='*', metavar='PACKS')
    p.add_argument('--game', help='your own copy of the game (only read)')
    p.add_argument('--films', help='the file with the converted films (films.bin), if they are not in the packs')
    p.add_argument('--graphics', help='the folder pack_graphics.py wrote the graphics programs to')
    where = p.add_mutually_exclusive_group()
    where.add_argument('--to', help='where the set is made, for example the USB-C drive')
    where.add_argument('--list', help='only write the list, to this file')
    where.add_argument('--check', metavar='SET', help='compare a finished set with its list')
    p.add_argument('--name', default='BareMetal VI game set', help='name of the set and of its folder')
    p.add_argument('--jobs', type=int, default=4, help='files read at the same time (4; 1 for a slow hard disk)')
    p.add_argument('--only', nargs='+', metavar='TEXT', help='only packs with one of these in their path (to try it)')
    p.add_argument('--partial', action='store_true', help='also when packs are missing or hold only a part (to try it)')
    alone = argv is None and len(sys.argv) == 1 and sys.stdin.isatty()
    try:
        a = p.parse_args(ask() if alone else argv)
        if a.check:
            return 1 if check(a.check, a.jobs) else 0
        if not a.packs or not (a.to or a.list):
            p.error('say where the packs are, and --to or --list')
        if not a.game and not a.only and not a.partial:
            p.error('--game is missing: without it the set has no program (--partial makes it all the same)')
        entries = collect(a.packs, a.game, a.films, a.graphics, a.only, a.partial)
        print(f'{len(entries)} files, {gb(sum(e.bytes for e in entries))}. You can stop with Ctrl+C at any time and go on later.')
        make(entries, a.to, a.list, a.name, max(1, a.jobs))
        if not a.graphics:
            print('There are no graphics programs in it: an iPhone that has none yet shows no picture (--graphics).')
        return 0
    except Problem as e:
        print(f'\nThis does not work yet:\n{e}', file=sys.stderr)
        return 1
    except (KeyboardInterrupt, EOFError):
        print('\nStopped. Start it again the same way to go on from here.', file=sys.stderr)
        return 130
    finally:
        if alone:
            try:
                input('\nPress Enter to close this window.')
            except (KeyboardInterrupt, EOFError):
                pass


if __name__ == '__main__':
    sys.exit(main())
