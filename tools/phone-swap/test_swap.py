"""swap.py against a folder that plays the phone, with everything going wrong that can. Invented files, no game data.

  python -B -m unittest test_swap      (from this folder; about a minute)
"""
import asyncio, hashlib, json, os, plistlib, random, shutil, sys, tempfile, unittest, zipfile
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parent))
import folder_phone, swap
from swap import PREFIX, Stop, Room

MB = 1 << 20; PART = 2 * MB
rnd = lambda n, s: hashlib.shake_128(s.encode()).digest(n)
sha = lambda b: hashlib.sha256(b).hexdigest()
A, B, C = 'a.rpf', 'data/b.ttpf', 'c.rpf'                   # A grows and does not fit beside its old files, B gets smaller, C has no new form
SAVE = 'Documents/baremetal/data/7/saves/x/manifest'


class Gone(Exception): pass


class World(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(ignore_cleanup_errors=True); self.addCleanup(self.tmp.cleanup); d = self.dir = Path(self.tmp.name); self.said = []
        self.old = {A: {'': rnd(3 * MB + 5, 'a'), '.add': rnd(2 * MB, 'a+'), '.done': b'{"pack": %d}' % (3 * MB + 5)}, B: {'': rnd(3 * MB, 'b'), '.done': b'{}'}, C: {'': rnd(900, 'c'), '.done': b'{}'}}
        self.fresh = {A: rnd(9 * MB + 77, 'A'), B: rnd(MB + 3, 'B')}; self.version = rnd(MB, 'v')
        self.top = d / 'phone'; self.pc = d / 'pc'; active, copies = {}, {}; t = folder_phone.EPOCH.timestamp() - 9000
        def lay(name, data, copy=True):
            p = self.top / 'Documents/bootpack' / name; p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(data); os.utime(p, (t, t))
            if copy: q = self.pc / name; q.parent.mkdir(parents=True, exist_ok=True); q.write_bytes(data); copies[name] = dict(path=str(q), sha=sha(data))
        for x, files in self.old.items():
            for s, data in files.items(): lay(f'{x}.gpk{s}', data, copy=(x, s) != (A, '.add')); active[f'{PREFIX}{x}.gpk{s}'] = [len(data), folder_phone.datetime.datetime.fromtimestamp(t).isoformat()]
        self.ver = f'{A}.gpk.prior-{"ab" * 16}'; lay(self.ver, self.version); p = self.top / SAVE; p.parent.mkdir(parents=True); p.write_bytes(b'the save'); os.utime(p, (t, t)); (self.top / 'Documents/offline').write_bytes(b'')
        for x, data in self.fresh.items(): p = d / 'new' / (x + '.gpk'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(data); Path(str(p) + '.done').write_text('{"made": "here"}')
        self.store = d / 'store'; self.store.mkdir(); self.capacity = 19 * MB; (self.top / 'phone.json').write_text(json.dumps(dict(capacity=self.capacity, build='7')))
        (self.store / 'published-1.json').write_text(json.dumps(dict(active=active, retained={PREFIX + self.ver: MB}, digests={}, build='7', free=self.phone().free()))); (d / 'copies.json').write_text(json.dumps(copies))
        self.plan = d / 'plan'; self.run_('make', '--new', str(d / 'new'), '--copies', str(d / 'copies.json'), '--floor', str(4 * MB / 1e9), '--part', str(PART))

    def phone(self, fault=None): return folder_phone.Phone(self.top, fault)
    def setting(self, **more): p = self.top / 'phone.json'; p.write_text(json.dumps({**json.loads(p.read_text()), **more}))

    def run_(self, command, *more, phone=None):
        a = swap.options([command, str(self.plan), *more, '--store', str(self.store)])
        phone = phone or self.phone(); asyncio.run(swap.main(a, None if command in ('make', 'status') else phone, lambda *m: self.said.append(' '.join(map(str, m))))); return phone

    def fails(self, text, *args, phone=None, kind=Stop):
        with self.assertRaises(kind) as e: self.run_(*args, phone=phone)
        self.assertIn(text, str(e.exception)); return str(e.exception)

    # -- what must always hold
    def on(self, name): p = self.top / 'Documents/bootpack' / name; return p.read_bytes() if p.is_file() else None
    def in_use(self, x):
        """'old', 'new', 'shut' (the app does not start the game) or a failure: never a mixture that could be played."""
        if self.on(swap.SHUT[len(PREFIX):]) is not None: return 'shut'
        have = {s: b for s in swap.SUFFIXES if (b := self.on(f'{x}.gpk{s}')) is not None}
        if have == self.old[x]: return 'old'
        self.assertTrue({s: b for s, b in have.items() if s != '.done'} == {'': self.fresh[x]}, f'{x}: a mixture that could be played'); self.assertEqual(json.loads(have['.done'])['pack'], len(self.fresh[x])); return 'new'

    def receipt_true(self):
        r = json.loads(swap.newest(self.store).read_text()); seen = {}
        for p in (self.top / 'Documents/bootpack').rglob('*'):
            if p.is_file() and p.parent.name != 'films' and '.pending-' not in p.name and p.name != swap.SHUT.rsplit('/', 1)[1]: seen[PREFIX + p.relative_to(self.top / 'Documents/bootpack').as_posix()] = p.stat().st_size
        self.assertEqual({**{k: v[0] for k, v in r['active'].items()}, **r['retained']}, seen)
        for k, h in r['digests'].items(): self.assertEqual(sha(self.on(k[len(PREFIX):])), h)

    def safe(self):
        self.assertEqual((self.top / SAVE).read_bytes(), b'the save'); self.assertEqual(self.on(C + '.gpk'), self.old[C]['']); [self.in_use(x) for x in (A, B)]

    def ready(self, *archives):
        self.run_('saves')
        for x in archives: self.run_('keep', x)


class Plan(World):
    def test_plan(self):
        p = json.loads((self.plan / 'plan.json').read_text()); self.assertEqual(list(p['archives']), [B, A]); text = ' '.join(self.said); self.assertIn('old first', text); self.assertIn('1 old files without a copy', text); self.assertIn('1 archives have no new form', text)
    def test_a_set_that_does_not_fit_is_not_begun(self):
        shutil.rmtree(self.plan); self.run_('make', '--new', str(self.dir / 'new'), '--floor', str(4 * MB / 1e9), '--part', str(PART), '--free', str(4 * MB)); self.assertIn('NOT ENOUGH ROOM', self.said[-1]); ph = self.phone(); self.fails('nothing is begun', 'next', phone=ph); self.assertFalse([x for x in ph.log if x[0] in ('fopen w', 'rename')])
    def test_order(self):
        o = swap.order({'big': (18, 54), 'small': (5, 1), 'grows': (3, 14), 'film': (4, 9)}, 17, 4); self.assertEqual([x[:2] for x in o], [('small', 'beside'), ('big', 'does not fit'), ('film', 'beside'), ('grows', 'old first')])
        o = swap.order({'big': (18, 54), 'small': (5, 1)}, 40, 4); self.assertEqual(o[1], ('big', 'old first', 44, 4, 8, 14))
    def test_status(self): self.run_('status'); self.assertIn('in use: old', ' '.join(self.said))
    def test_look_changes_nothing(self):
        ph = self.run_('look'); self.assertFalse([x for x in ph.log if x[0] in ('fopen w', 'fopen a', 'fwrite', 'rename', 'rm', 'truncate')]); self.receipt_true()


class Needs(World):
    """Packs of the new form: an app that reads them; films that were cut out: the film file, and a phone that plays it."""
    def app(self, *texts, build='7'):
        p = self.dir / 'app.ipa'
        with zipfile.ZipFile(p, 'w') as z: z.writestr('Payload/X.app/Info.plist', plistlib.dumps(dict(CFBundleVersion=build, CFBundleExecutable='X'))); z.writestr('Payload/X.app/X', b'..'.join((b'code', *texts, b'more')))
        return str(p)
    def new(self, *more, **marker):
        shutil.rmtree(self.plan, ignore_errors=True); (self.dir / 'new' / (B + '.gpk.done')).write_text(json.dumps(marker)); self.run_('make', '--new', str(self.dir / 'new'), '--copies', str(self.dir / 'copies.json'), '--floor', str(4 * MB / 1e9), '--part', str(PART), '--archives', B, *more)
    def refused(self, text, *more, **marker):
        with self.assertRaises(Stop) as e: self.new(*more, **marker)
        self.assertIn(text, str(e.exception))

    def test_an_app_that_cannot_read_the_packs(self):
        new = {'n CPU ms': 5}; self.refused('nothing shows', **new); self.refused('nothing shows', '--build', '7', **new); self.refused('cannot read it', '--app', self.app(), **new); self.refused('not [', '--app', self.app(swap.READS), '--build', '8', **new)
        self.new('--app', self.app(swap.READS, build='9'), **new); self.assertEqual(json.loads((self.plan / 'plan.json').read_text())['builds'], ['9']); self.fails('the app is build 7', 'put', B)
        self.new('--app', self.app(swap.READS), **new); self.run_('put', B); self.new(**{'made': 1})
        self.said.clear(); self.new('--app', self.app(swap.READS), **new, **{'n never shown': 3}); self.assertIn('DROP_TOP_MIP', ' '.join(self.said)); self.said.clear(); self.new('--app', self.app(swap.READS, swap.LEVELS), **new, **{'n never shown': 3}); self.assertNotIn('DROP_TOP_MIP', ' '.join(self.said))
        p = self.dir / 'new' / (B + '.gpk'); p.write_bytes(b'GPK2\3\0\0\0' + p.read_bytes()[8:]); self.refused('nothing shows', made=1)

    def test_films_that_were_cut_out(self):
        cut = {'n CPU ms': 5, 'n film': 2}; film = self.dir / 'films.bin'; film.write_bytes(rnd(2 * MB + 9, 'films')); reader = self.app(swap.READS)
        self.refused('no film player', '--app', reader, **cut); both = self.app(swap.READS, swap.PLAYS); self.refused('--films', '--app', both, **cut); self.new('--app', both, '--films', str(film), **cut)
        bin_, alone, env, log = (self.top / 'Documents' / x for x in ('bootpack/films/films.bin', 'bootpack/films/films.alone', 'baremetal.env', 'logs/baremetal.log')); log.parent.mkdir()
        ph = self.phone(); self.fails('`films` first', 'next', phone=ph); self.assertFalse([x for x in ph.log if x[0] == 'fwrite']); self.run_('put', B); self.fails('`films` first', 'switch', B); self.assertEqual(self.in_use(B), 'old')
        with self.assertRaises(Gone): self.run_('films', phone=self.phone(Broken.at(self, 'fwrite', 'films.gpk', 2, after=True)))
        self.run_('films'); self.assertEqual(bin_.read_bytes(), film.read_bytes()); self.assertIn('played no clip', self.said[-1]); self.fails('BAREMETAL_FILMS=on', 'switch', B)
        env.write_text('X=1\nBAREMETAL_FILMS=on\n'); self.fails('nobody has seen', 'switch', B)
        head = '=== baremetal-ios 0.1.0 (7-B-x) started ===\n'; good = 'films: the video hardware plays this clip archive=x'
        for text in ('', good + '\n' + head, good + '\nfilms: this clip stays with the title\'s library: x', good.replace('7', '6')): log.write_text((head if text != good else head.replace('7', '6')) + text); self.run_('films'); self.assertIn('played no clip', self.said[-1])
        log.write_text(head + good); self.run_('films'); self.assertFalse(alone.exists()); env.write_text('BAREMETAL_FILMS=on\nBAREMETAL_FILMS=0\n'); self.fails('BAREMETAL_FILMS=on', 'switch', B); env.write_text('BAREMETAL_FILMS=on'); self.assertEqual(self.in_use(B), 'old')
        self.run_('switch', B); self.assertEqual(self.in_use(B), 'new'); self.receipt_true(); self.assertEqual(json.loads(swap.newest(self.store).read_text())['films']['played'], True); self.assertTrue(alone.exists()); self.run_('back', B); self.assertEqual(self.in_use(B), 'old'); self.assertFalse(alone.exists())
        b = bytearray(film.read_bytes()); b[7] ^= 1; bin_.write_bytes(b); self.fails('`films` first', 'switch', B); self.fails('not the one of this plan', 'films')

    def test_as_far_as_the_room_goes(self):
        self.assertEqual(swap.lacking({'a': (0, 10 << 30)}, 20 << 30, 4 << 30), 0); self.assertAlmostEqual(swap.lacking({'a': (0, 10 << 30)}, 8 << 30, 4 << 30), 6 << 30, delta=2e8)
        shutil.rmtree(self.plan); self.run_('make', '--new', str(self.dir / 'new'), '--copies', str(self.dir / 'copies.json'), '--floor', str(4 * MB / 1e9), '--part', str(PART), '--free', str(4 * MB)); self.assertIn('more must become free', self.said[-1])
        self.fails('nothing is begun', 'next'); self.fails('needs the owner', 'next', '--as-room-comes', kind=Room); self.assertEqual((self.in_use(B), self.in_use(A)), ('new', 'old')); self.receipt_true()


class Way(World):
    def test_the_whole_way_and_back(self):
        """Smaller one beside, the large one with its old files gone first, and everything back again."""
        e = self.fails('needs the owner', 'next', kind=Room); self.assertIn(B, e); self.assertEqual((self.in_use(B), self.in_use(A)), ('new', 'old')); self.receipt_true()
        self.fails('`saves` first', 'delete', B, '--what', 'aside', '--yes-delete', B); self.run_('saves'); self.fails('`keep` first', 'delete', B, '--what', 'aside', '--yes-delete', B)
        self.run_('keep', B); self.run_('delete', B, '--what', 'aside', '--yes-delete', B); self.receipt_true()
        e = self.fails('older versions', 'next', kind=Room); self.run_('keep', A, '--what', 'versions'); self.run_('delete', A, '--what', 'versions', '--yes-delete', A); self.receipt_true()
        e = self.fails('cannot be started', 'next', kind=Room); self.fails('`keep` first', 'delete', A, '--what', 'active', '--yes-delete', A); self.assertEqual(self.in_use(A), 'old')
        self.run_('keep', A); self.assertTrue(list((self.plan / 'kept').rglob('a.rpf.gpk.add')))            # (the file that had no copy here)
        self.run_('delete', A, '--what', 'active', '--yes-delete', A); self.assertEqual(self.in_use(A), 'shut'); self.run_('look'); self.assertEqual(self.in_use(A), 'shut'); self.receipt_true(); ph = self.run_('next')
        self.assertEqual((self.in_use(B), self.in_use(A)), ('new', 'new')); self.receipt_true(); self.safe(); self.assertGreaterEqual(min(ph.kept_free), 4 * MB); self.assertIn('every archive of the plan', self.said[-1])
        self.run_('back', B); self.assertEqual(self.in_use(B), 'old'); self.receipt_true()                                 # from this PC's copy
        self.fails('no room', 'back', A, kind=Room); self.run_('delete', B, '--what', 'aside', '--yes-delete', B); self.fails('no room', 'back', A, kind=Room)
        self.run_('delete', A, '--what', 'active', '--yes-delete', A); self.run_('back', A); self.assertEqual((self.in_use(B), self.in_use(A)), ('old', 'old')); self.receipt_true(); self.safe()

    def test_back_by_renaming(self):
        self.run_('put', B); self.assertEqual(self.in_use(B), 'old'); self.run_('switch', B); self.assertEqual(self.in_use(B), 'new'); ph = self.run_('back', B); self.assertEqual(self.in_use(B), 'old'); self.receipt_true()
        self.assertFalse([x for x in ph.log if x[0] == 'fwrite' and x[1] != swap.SHUT]); self.run_('switch', B); self.assertEqual(self.in_use(B), 'new'); self.receipt_true()


class Refused(World):
    def quiet(self, text, *args):
        ph = self.phone(); self.fails(text, *args, phone=ph); self.assertFalse([x for x in ph.log if x[0] in ('fopen w', 'fopen a', 'fwrite', 'rename', 'rm', 'truncate')]); self.receipt_true() if text != 'does not hold' else None
    def test_open(self): self.setting(running=True); self.quiet('the game is open', 'put', B)
    def test_locked(self): self.setting(locked=True); self.quiet('locked', 'put', B)
    def test_not_offline(self):
        (self.top / 'Documents/offline').unlink(); self.quiet('not said in its log', 'put', B); log = self.top / 'Documents/logs/baremetal.log'; log.parent.mkdir()
        for text in ('=== baremetal-ios 0.1.0 (7-B-x) started ===\nsync', '=== baremetal-ios 0.1.0 (6-B-x) started ===\nOFFLINE BUILD.'): log.write_text(text); self.quiet('not said in its log', 'put', B)
        log.write_text('=== baremetal-ios 0.1.0 (7-B-x) started ===\nOFFLINE BUILD.'); self.run_('put', B)
    def test_build(self): self.setting(build='8'); self.quiet('build 8', 'put', B)
    def test_other_size(self): p = self.top / 'Documents/bootpack' / (C + '.gpk'); s = p.stat(); p.write_bytes(b'x'); os.utime(p, (s.st_mtime,) * 2); self.quiet('does not hold', 'put', B)
    def test_other_time(self): os.utime(self.top / 'Documents/bootpack' / (C + '.gpk'), (1.8e9, 1.8e9)); self.quiet('does not hold', 'put', B)
    def test_missing(self): (self.top / 'Documents/bootpack' / (C + '.gpk.done')).unlink(); self.quiet('does not hold', 'look')
    def test_version_missing(self): (self.top / 'Documents/bootpack' / self.ver).unlink(); self.quiet('does not hold', 'look')
    def test_unknown_layer(self): (self.top / 'Documents/bootpack' / (B + '.gpk.more')).write_bytes(b'x'); self.fails('no receipt knows', 'put', B)
    def test_switch_before_put(self): self.quiet('`put` first', 'switch', B)
    def test_put_twice(self): self.run_('put', B); self.run_('switch', B); self.quiet('in use already', 'put', B)
    def test_unknown_archive(self): self.quiet('not in this plan', 'put', C)

    def test_delete_needs_its_word(self):
        self.run_('put', B); self.run_('switch', B); self.ready(B)
        for word in ((), ('--yes-delete', A), ('--yes-delete', 'all')): self.quiet('nothing is deleted', 'delete', B, '--what', 'aside', *word)
        self.quiet('say --what', 'delete', B, '--yes-delete', B)

    def test_delete_when_not_needed(self): self.ready(B); self.quiet('not needed', 'delete', B, '--what', 'active', '--yes-delete', B)
    def test_delete_when_it_would_not_fit(self): self.ready(A); self.setting(capacity=self.phone().used() + 5 * MB); self.quiet('would not fit even then', 'delete', A, '--what', 'active', '--yes-delete', A)

    def test_delete_with_a_damaged_copy(self):
        self.ready(A); q = self.pc / (A + '.gpk'); b = bytearray(q.read_bytes()); b[9] ^= 1; q.write_bytes(b); self.run_('keep', B); self.quiet('is not what it was', 'delete', A, '--what', 'active', '--yes-delete', A)

    def test_keep_finds_a_wrong_copy(self): q = self.pc / (A + '.gpk'); b = bytearray(q.read_bytes()); b[9] ^= 1; q.write_bytes(b); self.quiet('NOT the phone', 'keep', A)

    def test_delete_after_a_newer_save(self):
        self.run_('put', B); self.run_('switch', B); self.ready(B); (self.top / SAVE).write_bytes(b'played on'); self.quiet('`saves` first', 'delete', B, '--what', 'aside', '--yes-delete', B)

    def test_somebody_elses_receipt(self):
        """Another tool added to the archive since: the plan is void for it."""
        r = json.loads((self.store / 'published-1.json').read_text()); p = self.top / 'Documents/bootpack' / (B + '.gpk.extra'); p.write_bytes(b'more'); os.utime(p, (1.8e9,) * 2); r['active'][PREFIX + B + '.gpk.extra'] = [4, folder_phone.datetime.datetime.fromtimestamp(1.8e9).isoformat()]
        q = self.store / 'published-2.json'; q.write_text(json.dumps(r)); os.utime(q, (4e9,) * 2); self.quiet('make a new plan', 'put', B)

    def test_guard(self):
        d = swap.Docs(None)
        for k in ('/Documents/baremetal/data/7/saves/x', '/Documents/bootpack/../baremetal/x.gpk', '/Documents/bootpack/gpk-misses.txt'):
            with self.assertRaises(Stop): d.inside(k)
        with self.assertRaises(Stop): asyncio.run(d.remove(PREFIX + 'a.rpf.gpk'))
        with self.assertRaises(Stop): asyncio.run(d.cut(PREFIX + 'a.rpf.gpk', 0))

    def test_two_runs_at_once(self):
        with swap.Alone(self.plan): self.fails('another run', 'look')


class Broken(World):
    def at(self, step, name, n=1, act=None, after=False):
        """At the n-th such step: act, default the cable goes for good."""
        count = [0]
        def fault(s, path, when):
            if count[0] == -1: raise Gone('cable')
            if s == step and name in path and when == after:
                count[0] += 1
                if count[0] == n:
                    if act: count[0] = 10 ** 9; return act()
                    count[0] = -1; raise Gone('cable')
        return fault

    def then(self): self.run_('next') if self.in_use(A) == 'new' else self.run_('put', B); self.run_('switch', B); self.assertEqual(self.in_use(B), 'new'); self.receipt_true(); self.safe()

    def test_locked_or_started_in_the_middle(self):
        for word, text in (('locked', 'locked'), ('running', 'the game is open')):
            with self.subTest(word):
                f = self.at('fwrite', '.pending-', 1, lambda: self.flip(ph, word)); ph = self.phone(f); self.fails(text, 'put', A, phone=ph); self.assertEqual(self.in_use(A), 'old'); self.setting(**{word: False})
        self.fails('no room', 'put', A, kind=Room)

    def flip(self, ph, word): ph.set[word] = True

    def test_started_just_before_the_switch(self):
        """The game is opened between the last look and the file that shuts it: nothing is renamed, the file goes again."""
        self.run_('put', B); f = self.at('fopen w', 'being-replaced', 1, lambda: self.flip(ph, 'running')); ph = self.phone(f); self.fails('the game is open', 'switch', B, phone=ph); self.assertFalse([x for x in ph.log if x[0] == 'rename']); self.assertEqual(self.in_use(B), 'old'); self.receipt_true(); self.run_('switch', B); self.assertEqual(self.in_use(B), 'new'); self.receipt_true()

    def test_disk_full(self):
        """Something else fills the phone while a part is under way."""
        def fill(): ph.set['capacity'] = ph.used() + 300
        f = self.at('fwrite', '.pending-', 1, fill); ph = self.phone(f); self.fails('no space', 'put', B, phone=ph, kind=OSError); self.assertEqual(self.in_use(B), 'old'); self.receipt_true(); self.then()

    def test_wrong_byte_written(self):
        done = [0]
        def fault(s, path, b):
            if s == 'fwrite bytes' and '.pending-' in path and not done[0]: done[0] = 1; return b[:-1] + bytes([b[-1] ^ 1])
        self.run_('put', B, phone=self.phone(fault)); self.assertIn('differs: writing again', ' '.join(self.said)); self.run_('switch', B); self.assertEqual(self.in_use(B), 'new')

    def test_wrong_byte_every_time(self):
        fault = lambda s, path, b: b[:-1] + bytes([b[-1] ^ 1]) if s == 'fwrite bytes' else None; self.fails('three times', 'put', B, phone=self.phone(fault)); self.quiet_switch()

    def quiet_switch(self): self.fails('`put` first', 'switch', B); self.assertEqual(self.in_use(B), 'old')

    def test_write_cut_short(self):
        short = lambda s, path, b: b[:1000] if s == 'fwrite bytes' and not self.said.append('x') and self.said.count('x') == 1 else None
        self.fails('bytes long, not', 'put', B, phone=self.phone(short)); self.quiet_switch(); self.then()

    def test_changed_after_the_check(self):
        self.run_('put', B); p = next((self.top / 'Documents/bootpack/data').glob('*.pending-*')); os.utime(p, (1.9e9,) * 2); self.quiet_switch(); self.then()

    def test_carries_on(self):
        ph = self.phone(self.at('fwrite', '.pending-', 3, after=True)); self.fails('cable', 'put', A, phone=ph, kind=Gone)
        ph = self.phone(); self.fails('no room', 'put', A, phone=ph, kind=Room); first = [i for i, x in enumerate(ph.log) if x[0] == 'fopen a']; self.assertTrue(first); self.assertFalse([x for x in ph.log if x[0] == 'fopen w'])

    def test_torn_journal(self):
        self.run_('put', B); j = self.plan / 'journal.jsonl'; j.write_bytes(j.read_bytes() + b'{"what": "che'); self.run_('switch', B); self.assertEqual(self.in_use(B), 'new'); [json.loads(x) for x in j.read_text().splitlines()]


class Everywhere(World):
    """The cable goes at every single step of a command, before it or after it, and stays away; the same command again
    must finish the work. At no moment may the archive be a playable mixture, a save be touched, or a file be lost
    whose deletion nobody asked for."""
    def every(self, *command, end, floor=None):
        keep = self.dir / 'before'; [shutil.copytree(self.dir / x, keep / x) for x in ('phone', 'plan', 'store')]; n = cut = 0
        while True:
            for x in ('phone', 'plan', 'store'): shutil.rmtree(self.dir / x); shutil.copytree(keep / x, self.dir / x)
            count = [0]
            def fault(s, path, after):
                if isinstance(after, bytes): return
                if count[0] == n: raise Gone('cable')
                count[0] += 1
            try: self.run_(*command, phone=self.phone(fault)); self.assertEqual(end(), True); break
            except Gone: pass
            cut += 1; self.safe(); files = {p.read_bytes() for p in (self.top / 'Documents').rglob('*') if p.is_file()}
            if command[0] != 'delete': self.assertTrue(set(self.saved) <= files, f'step {n}: something is lost')
            try: self.run_(*command)
            except Stop as e: self.assertTrue(end(), f'step {n}: {e}')      # (it was all done, only the word of it did not arrive)
            self.assertTrue(end(), f'step {n}'); self.receipt_true(); self.safe(); n += 1
        self.assertGreater(cut, 10); print(f'\n   {command[0]} {command[1]}: cut at each of {cut} steps', end='', flush=True)

    @property
    def saved(self): return [b for x in (A, B, C) for b in self.old[x].values()] + [self.version] if not getattr(self, 'less', None) else self.less

    def test_put(self): self.every('put', B, end=lambda: any(b == self.fresh[B] for b in (p.read_bytes() for p in (self.top / 'Documents/bootpack/data').iterdir())))
    def test_switch(self): self.run_('put', B); self.every('switch', B, end=lambda: self.in_use(B) == 'new')
    def test_back(self): self.run_('put', B); self.run_('switch', B); self.every('back', B, end=lambda: self.in_use(B) == 'old')

    def test_delete_aside(self):
        self.run_('put', B); self.run_('switch', B); self.ready(B); self.every('delete', B, '--what', 'aside', '--yes-delete', B, end=lambda: self.in_use(B) == 'new' and not [p for p in (self.top / 'Documents/bootpack/data').iterdir() if '.prior-' in p.name])

    def test_delete_active(self):
        self.fails('no room', 'put', A, kind=Room); self.ready(A); self.every('delete', A, '--what', 'active', '--yes-delete', A, end=lambda: not [s for s in swap.SUFFIXES if self.on(f'{A}.gpk{s}') is not None])

    def test_back_from_the_pc(self):
        self.run_('put', B); self.run_('switch', B); self.ready(B); self.run_('delete', B, '--what', 'aside', '--yes-delete', B); self.less = [b for x in (A, C) for b in self.old[x].values()]; self.every('back', B, end=lambda: self.in_use(B) == 'old')


if __name__ == '__main__': unittest.main()
