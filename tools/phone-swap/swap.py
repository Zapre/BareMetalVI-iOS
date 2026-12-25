"""Replaces archives in the phone's offline folder by complete ones, over USB, with the game closed, and can go back.

  python -B swap.py make <plan folder> --new <folder> [--new <folder over it>] --copies copies.json --app <the installed .ipa>
                                                              [--films films.bin]    (--build <n> for packs of the old form)
  python -B swap.py status <plan folder>                      this PC only: where every archive stands, what comes next
  python -B swap.py look   <plan folder>                      phone, reads only: is it what the last receipt says?
  python -B swap.py saves  <plan folder>                      a copy of the game's saves on this PC
  python -B swap.py keep   <plan folder> <archive> [--what old|versions]    reads the phone's files whole: equal to the
                                                              copy on this PC? One that has no copy here gets one
  python -B swap.py films  <plan folder>                      the film file: sends it, reads it back, and notes whether the
                                                              game's log says that the phone plays a clip of it
  python -B swap.py put    <plan folder> <archive> [--side old]    writes under names of its own and reads back; no more
  python -B swap.py switch <plan folder> <archive>            renames: the new files in, the old ones set aside
  python -B swap.py back   <plan folder> <archive>            the old files again: by renaming, or from this PC's copy
  python -B swap.py next   <plan folder>                      put + switch in the order of the plan, until room runs out
                                                              (--as-room-comes: begin though the whole set does not fit)
  python -B swap.py delete <plan folder> <archive> --what aside|versions|active --yes-delete <archive>
                                                              the only command that deletes, one archive at a time
Everything that touches the phone needs a Python with pymobiledevice3 (tools/ios/usb/README.md); `--stand-in <folder>` plays the phone.

Two sides of every archive, `old` and `new`, each a set of files `<archive>.gpk<suffix>` with an exact copy on this PC.
A side is written as `<archive>.gpk.pending-<id><suffix>` and set aside as `<archive>.gpk<suffix>.prior-<id>`; the ids
come from the plan, so a later run knows its own files without any note. The reader opens exact names only.
Packs that `repack.py` made need an app that reads them: `make` looks into the .ipa for it. Packs with the films cut out
(`"n film"` in their marker) are whole only together with the film file: none of them is switched in before that file was
read back, `baremetal.env` has BAREMETAL_FILMS=on, and the log of this build says that the phone played a clip of it.
While anything is half done a file `archives-are-being-replaced.gpk.done` lies in the folder. In offline mode the app
does not start the game when it finds a marker without its pack, and names it; so nothing half old and half new, and no
set with an archive missing, can be played. The archive's own marker also goes first and comes last.
After a break run the same command again. Nothing outside the archive folder is ever written.
"""
import argparse, asyncio, hashlib, json, os, plistlib, re, shutil, sys, time, traceback, zipfile
from contextlib import aclosing
from pathlib import Path

PREFIX = '/Documents/bootpack/'; DATA = '/Documents/baremetal/data'; LOG = '/Documents/logs/baremetal.log'
STORE = Path(os.environ.get('PHONE_RECEIPTS', Path.home() / 'BareMetalVI-iOS-work' / 'phone-files'))   # the receipts all phone tools start from
LIVE = Path(__file__).resolve().parents[1] / 'ios' / 'usb'                      # the proven USB connection
FORMAT, PART = 'gpk-swap-plan-v1', 1 << 30                  # a file is compared in parts, so that a wrong byte costs one part
STEP, READ, PATIENCE = 1 << 20, 4 << 20, 60                 # bytes per write and per read, seconds for one of them
SHUT, OFFLINE = PREFIX + 'archives-are-being-replaced.gpk.done', '/Documents/offline'      # see above; the second: the app's marker for offline mode, not needed by a build made for it
FILMS, ALONE, ENV = PREFIX + 'films/films.bin', PREFIX + 'films/films.alone', '/Documents/baremetal.env'   # the film file; the app's marker that the packs hold no other form of these films; the settings
READS = b'packed streams rebuilt for plain reads'           # texts of the app that only a build with the code has: the reader of repack.py's packs,
PLAYS = b'the video hardware plays this clip'               # the film player (and what it logs when it plays a clip),
LEVELS = b'the packs leave out the texture levels'          # and the guard that no setting asks for texture levels the packs lack
SUFFIXES = ('', '.add', '.more', '.extra', '.done')         # the marker last
ASIDE = re.compile(r'\.prior-[0-9a-f]{32}$')
GAME = 'baremetal'
SPEED = 34e6                                                # bytes a second, both ways: the average of the pushes of 23 Dec


class Stop(Exception): pass
class Room(Stop): pass


def need(ok, why, kind=Stop):
    if not ok: raise kind(why)


def gb(n): return f'{n / 1e9:.2f} GB'


# ------------------------------------------------------------------------------------------------------------- the plan
def digest(path, part=PART):
    """(length, SHA-256 of the whole, SHA-256 of every part)"""
    whole, parts, n = hashlib.sha256(), [], 0
    with open(path, 'rb') as f:
        h, left = hashlib.sha256(), part
        while b := f.read(min(READ, left)):
            whole.update(b); h.update(b); n += len(b); left -= len(b)
            if not left: parts.append(h.hexdigest()); h, left = hashlib.sha256(), part
    if n % part or not n: parts.append(h.hexdigest())
    return n, whole.hexdigest(), parts


def split(name):
    """'x/levels.rpf.gpk.add' -> ('x/levels.rpf', '.add')"""
    i = name.index('.gpk'); return name[:i], name[i + 4:]


def ident(*words): return hashlib.sha256('\0'.join(map(str, words)).encode()).hexdigest()[:32]


def order(rows, free, floor):
    """The order of the swaps. rows: {archive: (bytes now, bytes new)}. First those that get smaller, the smallest new
    file first; then those that grow, the largest old file first (after such a swap the free space is what it was
    before the old file went, less that file: the large ones need the room while there is some).
    Returns [(archive, how, free before, least free, free after, bytes written while the game cannot be started)]."""
    less = sorted((a for a, (o, n) in rows.items() if n <= o), key=lambda a: (rows[a][1], a))
    more = sorted((a for a, (o, n) in rows.items() if n > o), key=lambda a: (-rows[a][0], a)); out = []
    for a in less + more:
        o, n = rows[a]; after = free + o - n
        if free - n >= floor: out.append((a, 'beside', free, free - n, after, 0))
        elif after >= floor: out.append((a, 'old first', free, min(floor, after), after, n - max(0, free - floor)))
        else: out.append((a, 'does not fit', free, after, after, None)); continue     # (the free space stays as it is)
        free = after
    return out


def lacking(rows, free, floor):
    """How many bytes more must be free before every archive fits (to a tenth of a GB; 0: they do)."""
    fits = lambda more: all(s[1] != 'does not fit' for s in order(rows, free + more, floor)); lo, hi = 0, 1 << 40
    if fits(0): return 0
    while hi - lo > 1e8: mid = (lo + hi) // 2; lo, hi = (lo, mid) if fits(mid) else (mid, hi)
    return hi


def inside_app(path):
    """(build number, the program's bytes) of an .ipa."""
    with zipfile.ZipFile(path) as z:
        info = [n for n in z.namelist() if re.fullmatch(r'Payload/[^/]+\.app/Info\.plist', n)]; need(len(info) == 1, f'{path}: no app in it')
        about = plistlib.loads(z.read(info[0])); return str(about['CFBundleVersion']), z.read(info[0].rsplit('/', 1)[0] + '/' + about['CFBundleExecutable'])


def wants(marker, pack):
    """What the app must have for this pack: {'reader', 'films', 'levels'}, from the marker repack.py wrote and the pack's own version."""
    with open(pack, 'rb') as f: head = f.read(8)
    out = {'reader'} if 'n CPU ms' in marker or head[:4] == b'GPK2' and head[4:8] != b'\2\0\0\0' else set()
    return out | ({'films'} if marker.get('n film') else set()) | ({'levels'} if marker.get('n never shown') else set())


def newest(store):
    got = [*store.glob('published-*.json'), *store.glob('undone-*.json')]; need(got, f'no receipt in {store}')
    return max(got, key=lambda p: (p.stat().st_mtime_ns, p.name))


def make(a, say):
    """The plan: this PC only. Reads every new file whole."""
    origin = a.state or newest(a.store); state = json.loads(origin.read_text()); need(not (a.plan / 'plan.json').exists(), f'{a.plan} holds a plan already')
    copies = json.loads(a.copies.read_text()) if a.copies else {}; a.plan.mkdir(parents=True, exist_ok=True); rows = {}
    build, program = inside_app(a.app) if a.app else (None, b''); need(not a.app or not a.build or a.build == [build], f'{a.app} is build {build}, not {a.build}')
    families = {}
    for k, v in state['active'].items(): x, s = split(k[len(PREFIX):]); families.setdefault(x, {})[s] = v
    versions = {}
    for k, n in state['retained'].items(): versions.setdefault(split(k[len(PREFIX):])[0], []).append((k[len(PREFIX):], n))

    def copy(name, size):
        c = copies.get(name) or {}; p = c.get('path')
        return dict(path=p, sha256=c['sha']) if p and Path(p).is_file() and Path(p).stat().st_size == size else None

    todo = a.archives or sorted(families); need(set(todo) <= set(families), f'not on the phone: {sorted(set(todo) - set(families))[:3]}'); skipped = []
    for x in todo:
        found = {s: f for top in a.new for s in SUFFIXES if (f := top / (x + '.gpk' + s)).is_file()}
        if '' not in found: skipped.append(x); continue
        need('.done' in found, f'{found[""]}: no marker beside it'); new = []
        for s in SUFFIXES[:-1]:
            if s in found: n, h, parts = digest(found[s], a.part); new.append(dict(suffix=s, file=str(found[s]), length=n, sha256=h, parts=parts)); say(f'{x}.gpk{s}: {n:,} bytes')
        marker = json.loads(found['.done'].read_text() or '{}'); need(marker.get('pack') in (None, new[0]['length']), f'{x}: the marker names another length'); must = wants(marker, found[''])
        need('reader' not in must or READS in program, f'{x}: a pack of the new form, and ' + (f'the app {a.app} cannot read it' if a.app else 'nothing shows that the installed app can read it: give its .ipa with --app'))
        need('films' not in must or PLAYS in program, f'{x}: its films are cut out, and the app has no film player: give the .ipa of one that has, or a pack with its films')
        need('films' not in must or a.films, f'{x}: its films are cut out: give the film file with --films')
        if 'levels' in must and LEVELS not in program: say(f'{x}: WITHOUT the texture levels the phone does not show, and this app shows them if a setting asks: BAREMETAL_TEXTURE_DROP_TOP_MIP=2,retained must stay in baremetal.env')
        p = a.plan / 'markers' / (x + '.gpk.done'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(json.dumps({**marker, 'pack': new[0]['length'], 'sha256': new[0]['sha256']}).encode())
        n, h, parts = digest(p, a.part); new.append(dict(suffix='.done', file=str(p), length=n, sha256=h, parts=parts))
        old = [dict(suffix=s, length=v[0], time=v[1], copy=copy(x + '.gpk' + s, v[0])) for s, v in sorted(families[x].items(), key=lambda q: SUFFIXES.index(q[0]))]
        same = lambda side, key: {f['suffix']: key(f) for f in side if f['suffix'] != '.done'}
        if same(new, lambda f: f['sha256']) == same(old, lambda f: (f['copy'] or {}).get('sha256')): say(f'{x}: the phone has this very file'); continue
        rows[x] = dict(new=new, old=old, films='films' in must, versions=[dict(name=v, length=n, copy=copy(v, n)) for v, n in sorted(versions.get(x, ()))])
    if skipped: say(f'{len(skipped)} archives have no new form and stay as they are: {", ".join(skipped[:5])}')
    size = lambda side: sum(f['length'] for f in side); free = a.free or state.get('free'); need(free, 'the receipt names no free space: give --free')
    films = None
    if a.films and any(r['films'] for r in rows.values()): n, h, parts = digest(a.films, a.part); films = dict(file=str(a.films), length=n, sha256=h, parts=parts); say(f'the film file: {n:,} bytes' + (', on the phone already' if a.films_there else ', goes first'))
    sizes = {x: (size(r['old']), size(r['new'])) for x, r in rows.items()}; room = free + (sum(state['retained'].values()) if a.versions_go else 0) - (films['length'] if films and not a.films_there else 0)
    steps = order(sizes, room, a.floor * 1e9); unfit = [s[0] for s in steps if s[1] == 'does not fit']
    plan = dict(format=FORMAT, name=a.plan.name, made=time.strftime('%Y-%m-%d %H:%M:%S'), state=str(origin), builds=[build] if a.app else a.build or [state['build']], films=films, floor=int(a.floor * 1e9), part=a.part, free=free, unfit=unfit, archives={s[0]: rows[s[0]] for s in steps})
    (a.plan / 'plan.json').write_text(json.dumps(plan, indent=1)); table(steps, say); none = [f'{x}.gpk{f["suffix"]}' for x, r in rows.items() for f in r['old'] if not f['copy']]
    say(f'{len(rows)} archives, {gb(sum(size(r["old"]) for r in rows.values()))} now, {gb(sum(size(r["new"]) for r in rows.values()))} new; {len(none)} old files without a copy on this PC' + (': ' + ', '.join(none[:8]) if none else ''))
    total = sum(size(r['new']) for r in rows.values()); say(f'writing and reading back: about {2 * total / SPEED / 60:.0f} minutes; reading the old files for `keep`: about {sum(size(r["old"]) for r in rows.values()) / SPEED / 60:.0f}')
    if unfit: say(f'NOT ENOUGH ROOM for {len(unfit)} archives: {", ".join(unfit[:8])}: {gb(lacking(sizes, room, a.floor * 1e9))} more must become free; `next` will not begin' + ('' if a.versions_go else '; look at it with --versions-go too'))


def table(steps, say):
    for x, how, before, least, after, shut in steps: say(f'  {x:<62} {how:<12} free {before / 1e9:6.2f} -> {least / 1e9:6.2f} -> {after / 1e9:6.2f} GB' + (f'; not playable while {gb(shut)} are written and read back' if shut else ''))


# ------------------------------------------------------------------------------------------------------------ the phone
def usb():
    """The phone behind the cable: connect() and documents() of tools/ios/usb; the rest from lockdown."""
    sys.path.insert(0, str(LIVE))
    from phone import Phone, BUNDLE
    from pymobiledevice3.lockdown import create_using_usbmux
    from pymobiledevice3.services.installation_proxy import InstallationProxyService
    from pymobiledevice3.services.os_trace import OsTraceService

    class Usb(Phone):
        async def about(self):
            """(free bytes, build of the app, locked?, is the game running?)"""
            async with await create_using_usbmux(serial=self.serial, connection_type='USB', autopair=False) as ld:
                locked = bool(await ld.get_value(key='PasswordProtected'))
                async with InstallationProxyService(ld) as inst: build = (await inst.get_apps(bundle_identifiers=[BUNDLE]))[BUNDLE]['CFBundleVersion']
                free = int(await ld.get_value(domain='com.apple.disk_usage', key='AmountDataAvailable'))
                self.offered = await ld.get_value(domain='com.apple.disk_usage', key='TotalDataAvailable')     # (only shown: what iOS says beside the really free bytes; nothing is decided by it)
                async with OsTraceService(ld) as trace: names = [str(p.get('ProcessName') or '') for p in (await asyncio.wait_for(trace.get_pid_list(), 15))['Payload'].values()]
            need(any(names), 'the phone named no process at all')
            return free, build, locked, any(GAME in n.lower() for n in names)
    return Usb


async def now(op): return await asyncio.wait_for(op, PATIENCE)


class Docs:
    """The phone's files, with the rule that nothing outside the archive folder can be changed and no name is ever
    written over; `may_delete` holds the only paths that can be removed."""
    def __init__(self, raw): self.raw, self.may_delete = raw, set()
    def inside(self, k): need(k == FILMS or k.startswith(PREFIX) and '..' not in k.split('/') and '.gpk' in k, f'refused: {k} is not an archive file')

    async def meta(self, k):
        m = await now(self.raw.stat(k)); need(m['st_ifmt'] == 'S_IFREG', f'{k} is not a file'); return [int(m['st_size']), m['st_mtime'].isoformat()]

    async def walk(self, d, out):
        for n in sorted(await now(self.raw.listdir(d))):
            if n in ('', '.', '..'): continue
            p = d.rstrip('/') + '/' + n; st = await now(self.raw.stat(p))
            if st['st_ifmt'] == 'S_IFDIR': await self.walk(p, out)
            elif st['st_ifmt'] == 'S_IFREG': out[p] = [int(st['st_size']), st['st_mtime'].isoformat()]
        return out

    async def rename(self, a, b):
        self.inside(a); self.inside(b); folder, leaf = b.rsplit('/', 1)
        need(leaf.casefold() not in {n.casefold() for n in await now(self.raw.listdir(folder))}, f'{b} exists already'); await now(self.raw.rename(a, b))

    async def remove(self, k): self.inside(k); need(k in self.may_delete, f'refused: nobody allowed to delete {k}'); await now(self.raw.rm_single(k))
    async def shut(self):
        fd = await now(self.raw.fopen(SHUT, 'w'))
        try: await now(self.raw.fwrite(fd, b'{"why": "swap.py is replacing archives; it removes this file when every archive is whole"}'))
        finally: await now(self.raw.fclose(fd))

    async def text(self, k, most=64 << 20):
        """A small file outside the archive folder, for reading; b'' if there is none. Of a longer one the end."""
        d, leaf = k.rsplit('/', 1)
        for part in range(2, d.count('/') + 1):
            up = '/'.join(d.split('/')[:part])
            if d.split('/')[part] not in await now(self.raw.listdir(up)): return b''
        if leaf not in await now(self.raw.listdir(d)): return b''
        size = (await self.meta(k))[0]; return b''.join([b async for b in self.read(k, max(0, size - most), size, Count(lambda *_: 0, '', size))])

    async def film_folder(self):
        if 'films' not in await now(self.raw.listdir(PREFIX.rstrip('/'))): await now(self.raw.makedirs(FILMS.rsplit('/', 1)[0]))
        return set(await now(self.raw.listdir(FILMS.rsplit('/', 1)[0])))

    async def alone(self, there):
        """The app's marker that the packs hold these films in no other form: made and taken away here only."""
        have = ALONE.rsplit('/', 1)[1] in await self.film_folder()
        if there and not have: await now(self.raw.fclose(await now(self.raw.fopen(ALONE, 'w'))))
        if have and not there: await now(self.raw.rm_single(ALONE))

    async def reopen(self):
        if SHUT.rsplit('/', 1)[1] in await now(self.raw.listdir(PREFIX.rstrip('/'))): await now(self.raw.rm_single(SHUT))

    async def cut(self, k, size): self.inside(k); need('.pending-' in k, f'refused: {k} is not an unfinished file of ours'); await now(self.raw.truncate(k, size))

    async def append(self, k, path, start, end, count):
        self.inside(k); need('.pending-' in k, f'refused: {k} is not an unfinished file of ours'); fd = await now(self.raw.fopen(k, 'a' if start else 'w'))
        try:
            with open(path, 'rb') as f:
                f.seek(start)
                while start < end:
                    b = f.read(min(STEP, end - start)); need(b, f'{path}: shorter than planned'); await now(self.raw.fwrite(fd, b)); start += len(b); count.add(len(b))
        finally: await now(self.raw.fclose(fd))

    async def read(self, k, start, end, count):
        fd = await now(self.raw.fopen(k, 'r'))
        try:
            if start: await now(self.raw.fseek(fd, start))
            while start < end:
                b = await now(self.raw.fread(fd, min(READ, end - start))); need(b and len(b) <= end - start, f'{k}: short read'); start += len(b); count.add(len(b)); yield b
        finally: await now(self.raw.fclose(fd))


class Count:
    """How much of a long transfer is through: a line every half minute, and one at the end."""
    def __init__(self, say, what, total): self.say, self.what, self.total, self.n = say, what, total, 0; self.start = self.shown = time.time()
    def add(self, n):
        self.n += n; t = time.time()
        if t - self.shown > 30: self.shown = t; self.say(f'    {self.what} {gb(self.n)} of {gb(self.total)}, {self.n / 1e6 / (t - self.start):.0f} MB/s')
    def end(self):
        if self.n: self.say(f'    {self.what} {self.n:,} bytes, {self.n / 1e6 / max(time.time() - self.start, 1e-3):.0f} MB/s')


# ---------------------------------------------------------------------------------------------------------- the journal
class Journal:
    """One line per fact, on disk before the next step. A last line that was cut off does not count."""
    def __init__(self, path):
        self.path, self.rows = path, []
        if path.exists():
            whole = path.read_bytes(); lines = whole.split(b'\n'); self.rows = [json.loads(x) for x in lines[:-1] if x.strip()]
            if lines[-1]:                                   # (cut off in the middle of a line: end it, so that the next one is whole)
                with open(path, 'r+b') as f: f.truncate(len(whole) - len(lines[-1]))

    def add(self, what, **more):
        row = dict(what=what, at=time.strftime('%Y-%m-%d %H:%M:%S'), **more); self.path.parent.mkdir(parents=True, exist_ok=True)
        with open(self.path, 'ab') as f: f.write(json.dumps(row).encode() + b'\n'); f.flush(); os.fsync(f.fileno())
        self.rows.append(row); return row

    def last(self, what, **like): return next((r for r in reversed(self.rows) if r['what'] in what.split('|') and all(r.get(k) == v for k, v in like.items())), None)


class Swap:
    def __init__(self, folder, store, say, phone=None):
        self.folder, self.store, self.say, self.phone = folder, store, say, phone; self.plan = json.loads((folder / 'plan.json').read_text())
        need(self.plan.get('format') == FORMAT, f'{folder} holds no plan of this tool'); self.journal = Journal(folder / 'journal.jsonl'); self.reload()

    def reload(self): self.origin = newest(self.store); self.state = json.loads(self.origin.read_text())

    # -- names and sides
    def row(self, x): need(x in self.plan['archives'], f'{x} is not in this plan'); return self.plan['archives'][x]
    def id(self, x, side): return ident(self.plan['name'], self.plan['made'], x, side)
    def name(self, x, s): return f'{PREFIX}{x}.gpk{s}'
    def pending(self, x, side, s): return f'{PREFIX}{x}.gpk.pending-{self.id(x, side)}{s}'
    def aside(self, x, side, s): return f'{PREFIX}{x}.gpk{s}.prior-{self.id(x, side)}'

    def side(self, x, side):
        """The files of a side: suffix, length, and where this PC has them (`file`, `sha256`; None: nowhere)."""
        out = []
        for f in self.row(x)[side]:
            if side == 'old':
                kept = self.journal.last('kept', name=self.name(x, f['suffix'])) or self.journal.last('kept', name=self.aside(x, side, f['suffix']))
                c = dict(path=kept['path'], sha256=kept['sha256']) if kept else f['copy']; f = dict(f, file=c and c['path'], sha256=c and c['sha256'])
            out.append(f)
        return out

    def now(self, x):
        """Which side the last receipt says is in use: 'old', 'new' or None: the archive cannot be opened; `rest` then
        says of which side some files are still there under their own names, if any."""
        got = {k: v for k, v in self.state['active'].items() if split(k[len(PREFIX):])[0] == x}; known = self.state.get('digests', {})
        self.rest = None
        if not got: return None
        for side in ('old', 'new'):
            files = {self.name(x, f['suffix']): f for f in self.side(x, side)}
            if set(got) <= set(files) and all(v[0] == files[k]['length'] and (v[1] == files[k].get('time') or files[k]['sha256'] and known.get(k) == files[k]['sha256']) for k, v in got.items()):
                if set(got) == set(files): return side
                if self.name(x, '.done') not in got: self.rest = side; return None      # (a deletion was cut off: what is left cannot be played)
        raise Stop(f'{x}: its files on the phone changed since the plan was made ({self.origin.name}): make a new plan')

    def set_aside(self, x, side): return all(self.aside(x, side, f['suffix']) in self.state['retained'] for f in self.row(x)[side])

    # -- the phone, looked at before anything is done
    async def gate(self):
        free, build, locked, running = await now(self.phone.about())
        need(not locked, 'the phone is locked: unlock it, then the same command again'); need(not running, 'the game is open on the phone: close it, then the same command again')
        need(build in self.plan['builds'], f'the app is build {build}, this plan is for {self.plan["builds"]}: its pack reader may be another'); self.build, self.free = build, free; return free

    async def begin(self, docs, look=False):
        """Finishes what was cut off, then compares every archive file with the last receipt."""
        await self.gate(); need(await self.offline(docs), f'build {self.build} has not said in its log that it is an offline build, and {OFFLINE} is not there: it might fetch archives by itself and start a half finished set. If it was never opened since it was installed: open it once, close it, try again'); seen = await docs.walk(PREFIX.rstrip('/'), {}); t = self.journal.last('begin'); e = self.journal.last('end')
        open_ = t if t and (not e or e['n'] != t['n']) else None; touched = {n for m in open_['moves'] for n in m[:2]} | set(open_.get('gone', ())) if open_ else set()
        self.compare(seen, touched)
        if look:
            if open_: self.say(f'{open_["archive"]}: a {open_["kind"]} was cut off; the next command that is not `look` finishes it')
            if SHUT in seen: self.say('the game is shut on the phone until every archive is whole')
            return seen
        if open_: await self.finish(docs, open_, seen); seen = await docs.walk(PREFIX.rstrip('/'), {}); self.compare(seen)
        if SHUT in seen: await self.open_again(docs)
        return seen

    async def offline(self, docs):
        """Does the app look for markers without a pack before it starts the game? Only offline mode does. The log of its last launch says so."""
        if OFFLINE.rsplit('/', 1)[1] in await now(docs.raw.listdir('/Documents')): return True
        if 'logs' not in await now(docs.raw.listdir('/Documents')) or LOG.rsplit('/', 1)[1] not in await now(docs.raw.listdir('/Documents/logs')): return False
        size = (await docs.meta(LOG))[0]; head = b''.join([b async for b in docs.read(LOG, 0, min(size, 65536), Count(lambda *_: 0, '', size))])
        return any(b'(' + self.build.encode() in part[:200] and b'OFFLINE BUILD' in part for part in head.split(b'=== baremetal-ios')[1:])

    async def open_again(self, docs):
        """Lets the game start again, if every archive of the plan has one whole side in use."""
        if lost := [x for x in self.plan['archives'] if not self.now(x)]: return self.say(f'the game stays shut: {", ".join(lost[:4])} is not whole')
        if self.plan.get('films') and self.journal.last('alone') and not any(r.get('films') and self.now(x) == 'new' for x, r in self.plan['archives'].items()): await docs.alone(False)
        await docs.reopen()

    # -- the film file
    def film_row(self): return dict(self.plan['films'], suffix='')
    def film_pending(self): return f'{PREFIX}films/films.gpk.pending-{self.id("films", "new")}'

    async def films(self, docs):
        """Sends the film file, reads it back, brings it in; then notes whether this build has played a clip of it."""
        need(self.plan.get('films'), 'no pack of this plan needs a film file'); f = self.film_row(); names = await docs.film_folder(); k = self.film_pending(); leaf = FILMS.rsplit('/', 1)[1]
        if leaf not in names:
            have = (await docs.meta(k))[0] if k.rsplit('/', 1)[1] in names else 0; need(have <= f['length'], f'{k}: longer than its original'); good = self.journal.last('checked', name=k, sha256=f['sha256']); done = good['size'] if good and good['size'] <= have else 0
            for turn in range(3):
                have = await self.write(docs, k, f, have); bad = await self.check(docs, k, f, done, have) if have > done else None
                if bad is None: break
                done = have = bad[1]; await docs.cut(k, have)
            else: raise Stop(f'{k}: read back differs three times')
            await self.gate(); await docs.rename(k, FILMS)
        size, when = await docs.meta(FILMS); need(size == f['length'], f'another film file is on the phone: {size:,} bytes, not {f["length"]:,}')
        if not self.film_proven([size, when]): need(await self.check(docs, FILMS, f, 0, size) is None, 'the film file on the phone is not the one of this plan')
        self.state['films'] = dict(file=[size, when], sha256=f['sha256'], played=False)
        log = await docs.text(LOG); mine = b'=== baremetal-ios' + log.rsplit(b'=== baremetal-ios', 1)[-1]
        if b'(' + self.build.encode() in mine[:200] and PLAYS in mine and b'played all the same' not in mine and b'stays with the title' not in mine:
            self.journal.add('played', build=self.build, sha256=f['sha256']); self.state['films']['played'] = True; self.say('the film file is right, and the last launch played a clip of it')
        else: self.say('the film file is right. The last launch played no clip of it, or not every one: set BAREMETAL_FILMS=on in baremetal.env, open the game, watch a film, close the game, then `films` again')
        await self.gate(); self.receipt()

    def film_proven(self, meta): return any(r['what'] == 'checked' and r['name'] in (FILMS, self.film_pending()) and r['sha256'] == self.plan['films']['sha256'] and [r['size'], r['time']] == meta for r in self.journal.rows)

    async def films_ready(self, docs):
        """Without the film file, the switch and a phone that plays it, the title would read zeros where its films were."""
        need(FILMS.rsplit('/', 1)[1] in await docs.film_folder() and self.film_proven(await docs.meta(FILMS)), 'the films are cut out of this pack and the film file is not on the phone, or not read back: `films` first')
        on = [l.split(b'=', 1)[1].strip().strip(b'"\'').lower() for l in (await docs.text(ENV)).splitlines() if l.strip().startswith(b'BAREMETAL_FILMS=')]; need(on and on[-1] in (b'on', b'1'), 'the films are cut out of this pack, and baremetal.env does not say BAREMETAL_FILMS=on')
        need(self.journal.last('played', build=self.build, sha256=self.plan['films']['sha256']), f'nobody has seen build {self.build} play the film file: `films` says what to do')

    async def close_game(self, docs):
        """From here on the app does not start the game; whoever started it just before is seen by the second look."""
        await self.gate(); await docs.shut()
        try: await self.gate()
        except Stop: await self.open_again(docs); raise

    def compare(self, seen, touched=()):
        act, ret = self.state['active'], self.state['retained']
        bad = [f'{k}: {seen.get(k)} instead of {v}' for k, v in act.items() if k not in touched and seen.get(k) != v]
        bad += [f'{k}: {seen.get(k)} instead of {n}' for k, n in ret.items() if k not in touched and seen.get(k, [None])[0] != n]
        need(not bad, f'the phone does not hold what {self.origin.name} says: ' + '; '.join(bad[:4])); ours = {self.pending(x, side, f['suffix']) for x, r in self.plan['archives'].items() for side in ('old', 'new') for f in r[side]}
        strange = [k for k in seen if k not in act and k not in ret and k not in touched and k not in ours and '.gpk' in k and split(k[len(PREFIX):])[0] in self.plan['archives'] and not ASIDE.search(k)]
        need(not strange, f'a file that no receipt knows: {strange[:3]}')

    def receipt(self, **more):
        """The state others start from: written whole under another name, then renamed."""
        self.store.mkdir(parents=True, exist_ok=True); stem = time.strftime('published-%Y%m%d-%H%M%S'); out = self.store / (stem + '.json'); n = 0
        while out.exists(): n += 1; out = self.store / f'{stem}{chr(96 + min(n, 26))}{n if n > 26 else ""}.json'
        body = {**self.state, 'sets': [self.plan['name']], 'free': self.free, 'build': self.build, 'from': str(self.origin), **more}; body.pop('reason', None)
        part = out.with_suffix('.writing'); part.write_text(json.dumps(body, indent=1))
        old = self.origin.stat().st_mtime_ns; os.utime(part, ns=(max(time.time_ns(), old + 1000000),) * 2); part.rename(out); self.reload(); need(self.origin == out, f'{self.origin} is newer than our own receipt'); return out

    # -- write and read back
    async def put(self, docs, x, side):
        """Writes the side's files under names of their own and reads them back; carries on where the last run stopped."""
        files = self.side(x, side); lost = [f['suffix'] or '.gpk' for f in files if not f.get('file') or not Path(f['file']).is_file()]; need(not lost, f'{x}: this PC has no copy of its {side} files {lost}: `keep` first')
        need(self.now(x) != side, f'{x}: the {side} files are in use already'); need(not self.set_aside(x, side), f'{x}: the {side} files are set aside on the phone: `switch` or `back` brings them in without writing'); seen = await docs.walk(PREFIX.rstrip('/'), {}); full = None
        for f in files:
            k = self.pending(x, side, f['suffix']); have = seen.get(k, [0])[0]; need(have <= f['length'], f'{k}: longer than its original')
            if 'parts' not in f: n, h, parts = digest(f['file'], self.plan['part']); need((n, h) == (f['length'], f['sha256']), f'{f["file"]}: not the file it was'); f['parts'] = parts
            good = self.journal.last('checked', name=k, sha256=f['sha256']); good = good if good and have >= good['size'] and k in seen and (have > good['size'] or seen[k] == [good['size'], good['time']]) else None; done = good['size'] if good else 0
            if done == f['length'] and f['length']: continue
            if have: self.say(f'{k[len(PREFIX):]}: {gb(have)} are there, {gb(done)} of them compared')
            for turn in range(3):
                try: have = await self.write(docs, k, f, have)
                except Room as e: full = e; have = (await docs.meta(k))[0] if have or k in await docs.walk(PREFIX.rstrip('/'), {}) else 0
                bad = await self.check(docs, k, f, done, have) if have > done else None
                if bad is None: break
                self.say(f'    part {bad[0] + 1} differs: writing again from {gb(bad[1])}'); done = have = bad[1]; await docs.cut(k, have)
            else: raise Stop(f'{k}: read back differs three times')
            if full: raise full
        self.say(f'{x}: all {side} files are on the phone and every byte is right')

    async def write(self, docs, k, f, have):
        c = Count(self.say, 'sent', f['length'] - have); size = self.plan['part']
        while have < f['length']:
            end = min(have - have % size + size, f['length']); free = await self.gate()
            if free - (end - have) < self.plan['floor']: c.end(); raise Room(f'only {gb(free)} are free: {gb(f["length"] - have)} of {k[len(PREFIX):]} have no room above the {gb(self.plan["floor"])} that stay free')
            await docs.append(k, f['file'], have, end, c); got = (await docs.meta(k))[0]; need(got == end, f'{k}: {got} bytes long, not {end}'); have = end
        c.end(); return have

    async def check(self, docs, k, f, done, end):
        """Reads [done, end) back, part by part. None: right. Otherwise (number, start) of the first wrong part."""
        before = await docs.meta(k); need(before[0] == end, f'{k}: length changed'); size = self.plan['part']; c = Count(self.say, 'read back', end - done); at = done
        while at < end:
            first = at - at % size; stop = min(first + size, end); h = hashlib.sha256()
            async with aclosing(docs.read(k, first, stop, c)) as data:
                async for b in data: h.update(b)
            whole = min(first + size, f['length']); want = f['parts'][first // size] if stop == whole else local(f['file'], first, stop)
            if h.hexdigest() != want: return first // size, first
            at = stop; await self.gate()
        c.end(); need(await docs.meta(k) == before, f'{k}: changed while it was read'); self.journal.add('checked', name=k, sha256=f['sha256'], size=end, time=before[1]); return None

    # -- renames
    async def switch(self, docs, x, side):
        """Brings `side` in; the other side, if it is in use, is set aside."""
        there = self.now(x); need(there != side, f'{x}: the {side} files are in use already'); other = there or self.rest; moves = []; seen = await docs.walk(PREFIX.rstrip('/'), {}); source = self.aside if self.set_aside(x, side) else self.pending
        come = {f['suffix']: f for f in self.side(x, side)}; go = {f['suffix'] for f in self.row(x)[other] if self.name(x, f['suffix']) in self.state['active']} if other else set()
        for s, f in come.items():
            k = source(x, side, s); need(k in seen and seen[k][0] == f['length'], f'{k} is not complete: `put` first')
            if source == self.pending: c = self.journal.last('checked', name=k); need(c and [c['size'], c['time']] == seen[k] and c['sha256'] == f['sha256'], f'{k}: not read back yet: `put` first')
        for s in sorted(go, key=lambda s: s != '.done'): k = self.name(x, s); moves.append([k, self.aside(x, other, s), *seen[k]])       # the old marker first
        for s in sorted(come, key=lambda s: s == '.done'): k = source(x, side, s); moves.append([k, self.name(x, s), *seen[k]])        # the new marker last
        names = {n.casefold() for n in seen}; left = {m[0].casefold() for m in moves}; need(not [m for m in moves if m[1].casefold() in names - left], f'{x}: a target name is taken')
        if side == 'new' and self.row(x).get('films'): await self.films_ready(docs); self.journal.add('alone'); await docs.alone(True)
        await self.close_game(docs); free = self.free; t = self.journal.add('begin', n=len(self.journal.rows), kind='switch', archive=x, side=side, moves=moves, digests={self.name(x, s): f['sha256'] for s, f in come.items()}); self.say(f'{x}: {len(moves)} renames, {gb(free)} free')
        await self.finish(docs, t, seen)

    async def finish(self, docs, t, seen):
        """Does what is left of a transaction, whoever began it, and writes the receipt."""
        x = t['archive']
        if t['kind'] == 'switch':
            is_ = lambda k, m: seen.get(k) == m[2:4]
            for m in t['moves']:
                a, b = is_(m[0], m), is_(m[1], m); need(a != b, f'{x}: {m[0]} and {m[1]}: cannot tell what happened: look by hand')
                if a: await docs.rename(m[0], m[1]); seen[m[1]] = seen.pop(m[0])
            for m in t['moves']: got = await docs.meta(m[1]); need(got == m[2:4], f'{m[1]}: {got} instead of {m[2:4]}')
            act, ret, dig = self.state['active'], self.state['retained'], self.state.setdefault('digests', {})
            for m in t['moves']:
                for k in m[:2]: act.pop(k, None); ret.pop(k, None)
            for m in t['moves']:
                if ASIDE.search(m[1]): ret[m[1]] = m[2]; dig.pop(m[0], None)
                else: act[m[1]] = m[2:4]
            dig.update({k: h for k, h in t['digests'].items() if h})
        else:                                               # a deletion that was cut off is not carried on by itself: only written down
            act, ret, dig = self.state['active'], self.state['retained'], self.state.setdefault('digests', {})
            for k in t['gone']:
                if k not in seen: act.pop(k, None); ret.pop(k, None); dig.pop(k, None)
        await self.gate(); out = self.receipt(); await self.open_again(docs); self.journal.add('end', n=t['n'], receipt=str(out)); self.say(f'{x}: {t["kind"]} done; free {gb(self.free)}; receipt {out.name}')

    # -- the copies on this PC, and the only deletion
    def group(self, x, what):
        """[(path on the phone, length, local file, its SHA-256)] of what a word on the command line means."""
        if what == 'versions': return [(PREFIX + v['name'], v['length'], *self.kept(PREFIX + v['name'], v['copy'])) for v in self.row(x)['versions'] if PREFIX + v['name'] in self.state['retained']]
        there = self.now(x)
        used = there or self.rest
        if used and (what == 'active' or what == 'old' == used): return [(k, f['length'], f.get('file'), f['sha256']) for f in self.side(x, used) if (k := self.name(x, f['suffix'])) in self.state['active']]
        sides = [s for s in ('old', 'new') if any(self.aside(x, s, f['suffix']) in self.state['retained'] for f in self.row(x)[s])] if what in ('aside', 'old') else []
        return [(k, f['length'], f.get('file'), f['sha256']) for s in sides for f in self.side(x, s) if (k := self.aside(x, s, f['suffix'])) in self.state['retained']]

    def kept(self, k, copy):
        r = self.journal.last('kept', name=k); return (r['path'], r['sha256']) if r else (copy['path'], copy['sha256']) if copy else (None, None)

    async def keep(self, docs, x, what, seen):
        """Reads the phone's files whole and compares them with the copies here; makes the copies that are missing."""
        files = self.group(x, what); need(files, f'{x}: no such files on the phone')
        for k, length, path, sha in files:
            size, when = seen[k]
            if self.proven(k, seen, path, sha): self.say(f'{k[len(PREFIX):]}: compared already'); continue
            fresh = not path or not Path(path).is_file(); h = hashlib.sha256(); c = Count(self.say, 'read', size); target = Path(path) if not fresh else self.folder / 'kept' / k.lstrip('/'); part = target.with_name(target.name + '.part')
            if fresh:
                target.parent.mkdir(parents=True, exist_ok=True); need(shutil.disk_usage(target.parent).free - size > 10e9, 'less than 10 GB would stay free on this PC'); need(not target.exists(), f'{target} exists already')
            out = open(part, 'wb') if fresh else None
            try:
                async with aclosing(docs.read(k, 0, size, c)) as data:
                    async for b in data:
                        h.update(b)
                        if out: out.write(b)
                if out: out.flush(); os.fsync(out.fileno())
            finally:
                if out: out.close()
            c.end(); need(await docs.meta(k) == [size, when], f'{k}: changed while it was read'); got = h.hexdigest()
            need(digest(part if fresh else target)[1] == got, f'{k}: the copy {target} is NOT the phone\'s file' + ('' if fresh else ': take it out of the plan\'s copies and `keep` again'))
            if fresh: part.rename(target)
            self.journal.add('kept', name=k, size=size, time=when, sha256=got, path=str(target)); self.say(f'{k[len(PREFIX):]}: equal to {target}')

    def proven(self, k, seen, path, sha):
        """Were the phone's own bytes of this file read and found equal to the copy here, and is it still that file?"""
        x, s = split(k[len(PREFIX):]); names = {k}
        if x in self.plan['archives'] and (s := ASIDE.sub('', s)) in SUFFIXES: names |= {f(x, side, s) for side in ('old', 'new') for f in (self.aside, self.pending)} | {self.name(x, s)}
        return path and sha and any(r['what'] in ('kept', 'checked') and r['name'] in names and r['sha256'] == sha and [r['size'], r['time']] == seen[k] for r in self.journal.rows)

    async def delete(self, docs, x, what, word, seen):
        need(word == x, 'nothing is deleted without --yes-delete and the exact name of this one archive'); files = self.group(x, what); need(files, f'{x}: nothing of that kind on the phone')
        saves = self.journal.last('saves'); need(saves and saves['files'] == await self.saves_now(docs), 'no copy on this PC of the saves as they are now: `saves` first')
        missing = [k[len(PREFIX):] for k, _, path, sha in files if not self.proven(k, seen, path, sha)]; need(not missing, f'not read from the phone and compared with a copy on this PC: {missing[:4]}: `keep` first')
        for k, length, path, sha in files: need(Path(path).is_file() and digest(path)[:2] == (length, sha), f'{path}: the copy on this PC is not what it was')
        if what == 'active':
            there = self.now(x); side = 'new' if (there or self.rest) == 'old' else 'old'; come = self.side(x, side); need(all(f.get('file') and Path(f['file']).is_file() for f in come), f'{x}: this PC has no {side} files to put in their place')
            left = sum(f['length'] - seen.get(self.pending(x, side, f['suffix']), [0])[0] for f in come); gain = sum(f[1] for f in files); need(not self.set_aside(x, side), f'{x}: the {side} files are on the phone: switch instead')
            need(not there or self.free - left < self.plan['floor'], f'not needed: the {gb(left)} to come fit beside the files in use'); need(self.free + gain - left >= self.plan['floor'], f'{gb(left)} would not fit even then: nothing deleted')
            await self.check_pending(docs, x, side, seen); self.say(f'{x}: the game cannot be started from now on until {gb(left)} more are written and switched in')
        elif what == 'aside': need(self.now(x), f'{x}: no side is in use: switch first')
        await (self.close_game(docs) if what == 'active' else self.gate()); docs.may_delete = {f[0] for f in files}; t = self.journal.add('begin', n=len(self.journal.rows), kind='delete', archive=x, moves=[], gone=[f[0] for f in files])
        for k in sorted(docs.may_delete, key=lambda k: '.gpk.done' not in k): await docs.remove(k); seen.pop(k); self.say(f'    deleted {k[len(PREFIX):]}')
        docs.may_delete = set(); await self.finish(docs, t, seen)

    async def check_pending(self, docs, x, side, seen):
        for f in self.side(x, side):
            k = self.pending(x, side, f['suffix'])
            if k in seen: c = self.journal.last('checked', name=k); need(c and [c['size'], c['time']] == seen[k], f'{k}: not compared yet: `put` first')

    async def saves_now(self, docs):
        """{path: [size, time]} of the game's saves."""
        out = {}
        for title in await now(docs.raw.listdir(DATA)):
            if title in ('', '.', '..'): continue
            if 'saves' in await now(docs.raw.listdir(f'{DATA}/{title}')): await docs.walk(f'{DATA}/{title}/saves', out)
        return out

    async def saves(self, docs):
        files = await self.saves_now(docs); top = self.folder / 'saves' / time.strftime('%Y%m%d-%H%M%S'); need(files, 'no saves found on the phone'); need(sum(v[0] for v in files.values()) < 256 << 20, 'unexpectedly large saves')
        while top.exists(): top = top.with_name(top.name + '+')
        for k, (size, when) in files.items():
            data = b''.join([b async for b in docs.read(k, 0, size, Count(lambda *_: 0, '', size))]); p = top / k.lstrip('/'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(data); need(p.read_bytes() == data and await docs.meta(k) == [size, when], f'{k}: changed while it was copied')
        need(await self.saves_now(docs) == files, 'the saves changed while they were copied'); self.journal.add('saves', files=files, folder=str(top)); self.say(f'{len(files)} files of saves copied to {top}')

    # -- what the command line asks for
    def status(self):
        room = self.state.get('free') or self.plan['free']; self.say(f'last receipt {self.origin.name}; {gb(room)} free then; at least {gb(self.plan["floor"])} stay free')
        for x, r in self.plan['archives'].items():
            size = lambda side: sum(f['length'] for f in r[side]); beside = [s for s in ('old', 'new') if self.set_aside(x, s)]
            self.say(f'  {x:<62} in use: {self.now(x) or "NONE":<5} old {gb(size("old")):>9} new {gb(size("new")):>9}' + (f'; set aside: {", ".join(beside)}' if beside else ''))

    async def next(self, docs, anyway=False):
        if self.plan.get('films') and any(r.get('films') and self.now(x) != 'new' for x, r in self.plan['archives'].items()): await self.films_ready(docs)      # (before the first archive, not at the eighteenth)
        need(anyway or not self.plan.get('unfit'), f'the whole set does not fit ({", ".join(self.plan.get("unfit", [])[:4])}): nothing is begun; single archives can still be done with `put` and `switch`, or all that find room with --as-room-comes')
        for x in self.plan['archives']:
            if self.now(x) == 'new': continue
            try: await self.put(docs, x, 'new')
            except Room as e:
                there = self.now(x); kept = [y for y in self.plan['archives'] if self.now(y) and any(self.set_aside(y, s) for s in ('old', 'new') if s != self.now(y))]; olds = [y for y in self.plan['archives'] if self.group(y, 'versions')]
                raise Room(f'{e}. Room can only come from a deletion, which needs the owner\'s yes: ' + (f'the old files set aside of {", ".join(kept[:6])} (--what aside)' if kept else f'older versions of {", ".join(olds[:6])} (--what versions)' if olds else f'the files in use of {x} (--what active; the game cannot be started until the new ones are in)' if there else 'nothing left that this plan could delete')) from None
            await self.switch(docs, x, 'new')
        self.say('every archive of the plan is in its new form')

    async def do(self, a):
        need(a.command in ('next', 'look', 'saves', 'films') or a.archive, 'name one archive')
        async with self.phone.documents() as raw:
            docs = Docs(raw); seen = await self.begin(docs, a.command == 'look'); x = a.archive; self.say(f'the phone holds what {self.origin.name} says; build {self.build}; {gb(self.free)} free' + (f' (iOS also names {gb(int(offered))}; nothing here counts on that)' if (offered := getattr(self.phone, 'offered', None)) else ''))
            if x: self.row(x)
            if a.command == 'look': return
            if a.command == 'saves': return await self.saves(docs)
            if a.command == 'keep': return await self.keep(docs, x, a.what or 'old', seen)
            if a.command == 'put': return await self.put(docs, x, a.side)
            if a.command == 'switch': return await self.switch(docs, x, 'new')
            if a.command == 'next': return await self.next(docs, a.as_room_comes)
            if a.command == 'films': return await self.films(docs)
            if a.command == 'delete': need(a.what in ('aside', 'versions', 'active'), 'say --what'); return await self.delete(docs, x, a.what, a.yes_delete, seen)
            if a.command == 'back':
                if not self.set_aside(x, 'old'): await self.put(docs, x, 'old')
                return await self.switch(docs, x, 'old')


def local(path, start, end):
    h = hashlib.sha256()
    with open(path, 'rb') as f:
        f.seek(start)
        while start < end: b = f.read(min(READ, end - start)); need(b, f'{path}: shorter than planned'); h.update(b); start += len(b)
    return h.hexdigest()


class Alone:
    """One run at a time per plan; the lock goes with the process."""
    def __init__(self, folder): self.path = folder / 'lock'
    def __enter__(self):
        import msvcrt
        self.f = open(self.path, 'a+b'); self.f.seek(0)
        try: msvcrt.locking(self.f.fileno(), msvcrt.LK_NBLCK, 1)
        except OSError: self.f.close(); raise Stop('another run of this plan is at work') from None
    def __exit__(self, *_):
        import msvcrt
        self.f.seek(0); msvcrt.locking(self.f.fileno(), msvcrt.LK_UNLCK, 1); self.f.close()


def options(argv=None):
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('command', choices='make status look saves films keep put switch back next delete'.split()); p.add_argument('plan', type=Path); p.add_argument('archive', nargs='?')
    p.add_argument('--what', choices=('old', 'aside', 'versions', 'active')); p.add_argument('--side', choices=('new', 'old'), default='new'); p.add_argument('--yes-delete', metavar='ARCHIVE')
    p.add_argument('--store', type=Path, default=STORE); p.add_argument('--stand-in', type=Path, help='a folder that plays the phone')
    p.add_argument('--new', type=Path, action='append', default=[]); p.add_argument('--copies', type=Path); p.add_argument('--build', action='append'); p.add_argument('--state', type=Path); p.add_argument('--archives', nargs='*')
    p.add_argument('--app', type=Path, help='make: the .ipa that is installed; its build number and what it can read are taken from it'); p.add_argument('--films', type=Path, help='make: the film file that goes with packs whose films are cut out'); p.add_argument('--films-there', action='store_true', help='make: the film file is on the phone already, its room is used')
    p.add_argument('--as-room-comes', action='store_true', help='next: begin although the whole set does not fit now; it stops at the floor, with every archive whole')
    p.add_argument('--versions-go', action='store_true', help='make: reckon with the room of the older versions (they still go only by `delete`)')
    p.add_argument('--floor', type=float, default=4, help='GB that always stay free (4)'); p.add_argument('--free', type=int, help='bytes free, if not the receipt\'s'); p.add_argument('--part', type=int, default=PART)
    return p.parse_args(argv)


async def main(a, phone=None, say=None):
    t0 = time.time(); say = say or (lambda *m: print(f'{time.time() - t0:7.1f} s', *m, flush=True))
    if a.command == 'make': return make(a, say)
    with Alone(a.plan):
        swap = Swap(a.plan, a.store, say, phone)
        if a.command == 'status': return swap.status()
        if phone is None and a.stand_in: need(a.store.resolve() != STORE.resolve(), 'a stand-in must not write to the receipts of the real phone: give --store'); import folder_phone; swap.phone = folder_phone.Phone(a.stand_in)
        elif phone is None: swap.phone = await now(usb().connect())
        await swap.do(a)


if __name__ == '__main__':
    try: asyncio.run(main(options()))
    except Stop as e: raise SystemExit(f'stopped: {e}')
    except Exception as e:                                  # (texts of the device library can name the phone: type and place only)
        raise SystemExit(f'stopped: {type(e).__name__} at ' + ', '.join(f'{Path(f.filename).name}:{f.lineno}' for f in traceback.extract_tb(e.__traceback__)[-4:]) + '. Nothing is lost: the same command again carries on')
