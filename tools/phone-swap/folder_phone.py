"""A folder on this PC that plays the phone, for swap.py --stand-in and the tests.

<folder>/Documents/... are the phone's files; <folder>/phone.json says {"capacity": bytes, "build": "...", "locked":
false, "running": false}. The calls are those of pymobiledevice3's AfcService that swap.py makes, with their meaning on
the phone: opening with 'w' empties the file, 'a' makes a missing one, a rename silently replaces its target, a write
that finds no room leaves the part that fitted. `fault(step, path, after)` is called before and after each of them and
may raise (the cable) or change the phone (the app is started, the phone is locked).
"""
import datetime, json, os
from contextlib import asynccontextmanager
from pathlib import Path

EPOCH = datetime.datetime(2026, 12, 23, 20, 0)


class NoRoom(OSError): pass


class Phone:
    def __init__(self, folder, fault=None):
        self.top = Path(folder); self.set = {'capacity': 1 << 40, 'build': '1', 'locked': False, 'running': False}; self.fault = fault or (lambda *_: None); self.log = []; self.kept_free = []
        if (self.top / 'phone.json').exists(): self.set.update(json.loads((self.top / 'phone.json').read_text()))
        times = [p.stat().st_mtime for p in self.top.rglob('*') if p.is_file() and p.name != 'phone.json']; self.clock = max([EPOCH.timestamp(), *times])

    def used(self): return sum(p.stat().st_size for p in (self.top / 'Documents').rglob('*') if p.is_file())
    def free(self): return self.set['capacity'] - self.used()
    async def about(self): self.step('about', ''); self.step('about', '', True); return self.free(), self.set['build'], self.set['locked'], self.set['running']
    def step(self, what, path, after=False):
        if not after: self.log.append((what, path))
        self.fault(what, path, after)

    @asynccontextmanager
    async def documents(self):
        self.step('connect', ''); afc = Afc(self)
        try: yield afc
        finally: [f.close() for _, f in afc.open.values()]          # (the phone closes what a lost connection left open)


class Afc:
    def __init__(self, phone): self.phone, self.open = phone, {}
    def at(self, k): return self.phone.top / k.lstrip('/')
    def touch(self, p): self.phone.clock += 1; os.utime(p, (self.phone.clock,) * 2)

    async def listdir(self, d):
        self.phone.step('listdir', d); p = self.at(d)
        if not p.is_dir(): raise FileNotFoundError(d)
        return ['.', '..'] + sorted(os.listdir(p))

    async def makedirs(self, d): self.phone.step('makedirs', d); self.at(d).mkdir(parents=True, exist_ok=True); self.phone.step('makedirs', d, True)
    async def stat(self, k):
        self.phone.step('stat', k); p = self.at(k); s = p.stat()        # (raises when it is not there)
        return {'st_ifmt': 'S_IFDIR' if p.is_dir() else 'S_IFREG', 'st_size': s.st_size, 'st_mtime': datetime.datetime.fromtimestamp(round(s.st_mtime))}

    async def fopen(self, k, mode='r'):
        self.phone.step('fopen ' + mode, k); p = self.at(k)
        if mode == 'r': f = open(p, 'rb')
        else: f = open(p, {'w': 'wb', 'a': 'ab'}[mode], buffering=0); self.touch(p) if mode == 'w' else None
        self.open[h := len(self.open) + 1] = (k, f); self.phone.step('fopen ' + mode, k, True); return h

    async def fseek(self, h, at): self.open[h][1].seek(at)
    async def fread(self, h, n):
        k, f = self.open[h]; self.phone.step('fread', k); b = f.read(n); other = self.phone.fault('fread bytes', k, b); return other if isinstance(other, bytes) else b

    async def fwrite(self, h, data):
        k, f = self.open[h]; self.phone.step('fwrite', k); room = max(0, self.phone.free()); other = self.phone.fault('fwrite bytes', k, data); part = other if isinstance(other, bytes) else data
        f.write(part[:room]); self.touch(self.at(k)); self.phone.kept_free.append(self.phone.free())
        if room < len(part): raise NoRoom(28, 'no space left')
        self.phone.step('fwrite', k, True)

    async def fclose(self, h): k, f = self.open.pop(h); f.close(); self.phone.step('fclose', k)
    async def truncate(self, k, size): self.phone.step('truncate', k); os.truncate(self.at(k), size); self.touch(self.at(k)); self.phone.step('truncate', k, True)
    async def rename(self, a, b): self.phone.step('rename', a); os.replace(self.at(a), self.at(b)); self.phone.step('rename', a, True)
    async def rm_single(self, k): self.phone.step('rm', k); os.remove(self.at(k)); self.phone.step('rm', k, True); return True
