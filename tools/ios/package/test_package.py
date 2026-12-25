"""package.py against made-up packages: no game, no compiler, no phone.

    python -m unittest discover -s tools/ios/package
"""
import contextlib
import io
import plistlib
import struct
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import package
from package import APP, INFO, LIBRARIES, OFFLINE, PROGRAM, Stop

NEW, OLD = '202612251200', '202612240900'


def macho(name=None, needs=(), exports=(), extra=b'', platform=2):
    """The smallest file that says what the checks read."""
    def text(command, value, head):
        value = value.encode() + b'\0'
        value += b'\0' * (-(head + len(value)) % 8)
        body = struct.pack('<4I', head, 0, 0, 0) if head == 24 else b''
        return struct.pack('<2I', command, 8 + len(body) + len(value)) + body + value
    commands = [struct.pack('<6I', 0x32, 24, platform, 0x110000, 0x110000, 0)]
    commands += [text(0xd, name, 24)] if name else []
    commands += [text(0xc, n, 24) for n in needs]
    size = sum(map(len, commands)) + 24
    strings = b'\0' + b''.join(e.encode() + b'\0' for e in exports)
    rows, at = b'', 1
    for e in exports:
        rows += struct.pack('<IBBHQ', at, 0xf, 1, 0, 0)
        at += len(e) + 1
    commands.append(struct.pack('<6I', 2, 24, 32 + size, len(exports), 32 + size + len(rows), len(strings)))
    head = struct.pack('<8I', 0xfeedfacf, 0x0100000c, 0, 6 if name else 2, len(commands), size, 0, 0)
    return head + b''.join(commands) + rows + strings + extra


def program(build=NEW, extra=b''):
    return macho(needs=['@rpath/librt.dylib', '/usr/lib/libSystem.B.dylib'], extra=OFFLINE + b'\0' + build.encode() + b'\0BAREMETAL_SMOOTH\0' + extra)


def library(name, exports=('_a',), extra=b''):
    return macho('@rpath/' + name, exports=exports, extra=extra)


class Packages(unittest.TestCase):
    def setUp(self):
        t = tempfile.TemporaryDirectory()
        self.addCleanup(t.cleanup)
        self.dir = Path(t.name)

    def ipa(self, name='a.ipa', build=NEW, more=(), modes=None, **change):
        files = {APP + 'BareMetal': program(build), LIBRARIES + 'librt.dylib': library('librt.dylib'), LIBRARIES + 'libgame.dylib': library('libgame.dylib'),
                 INFO: plistlib.dumps({'CFBundleVersion': build, 'CFBundleIdentifier': 'org.example.app', 'CFBundleDisplayName': 'App'}), APP + 'PkgInfo': b'APPL????'}
        files.update(dict(more))
        files = {k: v for k, v in files.items() if v is not None}
        path = self.dir / name
        with zipfile.ZipFile(path, 'w') as z:
            for n, b in files.items():
                i = zipfile.ZipInfo(n)
                i.external_attr = (modes or {}).get(n, 0o100755 if b[:4] == b'\xcf\xfa\xed\xfe' else 0o100644) << 16
                z.writestr(i, b)
        return path

    def check(self, *args, **kw):
        self.said = []
        return package.check(*args, say=self.said.append, **kw)

    def refused(self, text, *args, **kw):
        with self.assertRaises(Stop) as e:
            self.check(*args, **kw)
        self.assertIn(text, str(e.exception))

    def test_a_good_package(self):
        told = self.check(self.ipa(), bundle_id='org.example.app', name='App', wanted={'BAREMETAL_SMOOTH': '0'})
        self.assertEqual((told['build'], sorted(told['libraries'])), (NEW, ['libgame.dylib', 'librt.dylib']))

    def test_what_must_not_be_inside(self):
        for name in ('data/bootpack/a.rpf.gpk', 'baremetal.env', 'logs/x.log', '_CodeSignature/CodeResources', 'embedded.mobileprovision', 'host.profdata'):
            with self.subTest(name):
                self.refused('no data, settings, logs', self.ipa(more={APP + name: b'x'}))

    def test_a_program_that_does_not_fit(self):
        self.refused('this build number and no other', self.ipa(more={PROGRAM: program(OLD)}))
        self.refused('offline build', self.ipa(more={PROGRAM: macho(extra=NEW.encode())}))
        self.refused('no user folder', self.ipa(more={PROGRAM: program(extra=b'C:\\Users\\somebody\\x')}))
        self.refused('all arm64 for iOS', self.ipa(more={LIBRARIES + 'librt.dylib': macho('@rpath/librt.dylib', platform=1)}))
        self.refused('another one needs', self.ipa(more={LIBRARIES + 'librt.dylib': None}))
        self.refused('file rights', self.ipa(modes={PROGRAM: 0o100644}))
        self.refused('all 1 settings', self.ipa(), wanted={'BAREMETAL_NO_SUCH': '1'})

    def test_against_an_older_one(self):
        older = self.ipa('old.ipa', OLD)
        self.check(self.ipa(), against=older)
        self.assertIn('note changed since then: BareMetal, Info.plist', self.said)
        self.refused('not older', older, against=self.ipa())
        self.refused('nothing gone from its exports', self.ipa(more={LIBRARIES + 'libgame.dylib': library('libgame.dylib', ('_b',))}), against=older)

    def test_repack(self):
        old, out = self.ipa('old.ipa', OLD), self.dir / 'new.ipa'
        (self.dir / 'program').write_bytes(program())
        (self.dir / 'libgame.dylib').write_bytes(library('libgame.dylib', ('_a', '_b'), b'repaired'))
        self.assertEqual(package.repack(old, out, self.dir / 'program', [self.dir / 'libgame.dylib'], name='Two'),
                         sorted([PROGRAM, LIBRARIES + 'libgame.dylib', INFO]))
        self.check(out, against=old, name='Two', bundle_id='org.example.app')
        with zipfile.ZipFile(old) as a, zipfile.ZipFile(out) as b:
            self.assertEqual(a.namelist(), b.namelist())
            self.assertEqual(a.read(APP + 'PkgInfo'), b.read(APP + 'PkgInfo'))
        with self.assertRaisesRegex(Stop, 'exists already'):
            package.repack(old, out, name='x')

    def test_repack_refuses(self):
        old, out = self.ipa(), self.dir / 'new.ipa'
        (self.dir / 'program').write_bytes(program(OLD))
        (self.dir / 'libgame.dylib').write_bytes(library('libgame.dylib', ('_b',)))
        (self.dir / 'libother.dylib').write_bytes(library('libother.dylib'))
        for text, how in (('not newer', dict(program=self.dir / 'program')), ('exports differ', dict(new_libraries=[self.dir / 'libgame.dylib'])),
                          ('not in the old package', dict(new_libraries=[self.dir / 'libother.dylib'])), ('nothing to exchange', {})):
            with self.subTest(text), self.assertRaisesRegex(Stop, text):
                package.repack(old, out, **how)
        self.assertEqual(sorted(p.name for p in self.dir.glob('new*')), [])


class Files(unittest.TestCase):
    def file(self, text, name='x'):
        t = tempfile.TemporaryDirectory()
        self.addCleanup(t.cleanup)
        p = Path(t.name) / name
        p.write_bytes(text.encode())
        return p

    def test_the_settings_of_the_test_build(self):
        s = package.settings(package.HERE / 'debug-settings.txt')
        self.assertEqual(s['BAREMETAL_KEPT_WORK'], '0')
        table = (package.REPO / 'docs/switches.md').read_text(encoding='utf-8')
        self.assertEqual([k for k in s if f'`{k}`' not in table], [])

    def test_settings_that_the_app_would_not_take(self):
        for text, why in (('BAREMETAL_A=1\r\n', 'line feed'), ('BAREMETAL_A=1', 'line feed'), ('PATH=1\n', 'not NAME=VALUE'), ('BAREMETAL_A=1\nBAREMETAL_A=2\n', 'twice')):
            with self.subTest(why), self.assertRaisesRegex(Stop, why):
                package.settings(self.file(text))

    def test_the_example_config(self):
        c = package.config(package.HERE / 'package.example.toml')
        self.assertTrue(c['settings'].is_file())
        base = 'target = "D:/x"\nlift = ["D:/y"]\n'
        with self.assertRaisesRegex(Stop, 'lies in the repository'):
            package.config(self.file('out = "out"\n' + base))
        with self.assertRaisesRegex(Stop, 'not known: outt'):
            package.config(self.file('outt = "D:/x"\n' + base))

    def test_a_dry_run_names_what_is_missing(self):
        said = []
        c = {'out': Path('D:/none'), 'target': Path('D:/none'), 'lift': [Path('D:/no-such-folder')]}
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertFalse(package.build(c, True, said.append))
        self.assertTrue(any('no-such-folder: no such folder' in s for s in said))


if __name__ == '__main__':
    unittest.main()
