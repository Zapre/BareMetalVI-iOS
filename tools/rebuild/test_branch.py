#!/usr/bin/env python3
"""python -B test_branch.py: nothing of the game, no app and nobody's personal data in the builder, neither in its files nor in the
commits it adds to main. `cargo xtask policy` looks at the kinds of files in the whole repository; this looks closer, and back.

The commits are those from BUILDER_BASE (or origin/main, or main) to HEAD. Where none of the three is known, only the files are looked at,
and the test says so. A find in an old commit is not mended by a new one: docs/asset-policy.md, "If something slips through"."""
import os
import re
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, '..', '..'))

# What the builder brought along; the rest of the tree is main's.
BUILDER = ('apps/baremetal-setup-pc/', 'crates/baremetal-cable/', 'crates/baremetal-json/', 'crates/baremetal-setup/', 'docs/first-setup.md', 'docs/pc-setup.md',
           'tools/ios/make_set.py', 'tools/ios/test_make_set.py', 'tools/ios/pack_graphics.py', 'tools/pc/', 'tools/rebuild/')

# ---- Files of the game, apps, programs
GAME = ('rpf', 'ttpf', 'gpk', 'more', 'awc', 'bik', 'bk2', 'bmc', 'metallib', 'air', 'dxbc', 'cso', 'xvc', 'xvd', 'ysc', 'bin', 'dat', 'pak', 'dds', 'done')
APPS = ('ipa', 'app', 'apk', 'mobileprovision', 'p12', 'zip', '7z', 'rar', 'exe', 'dll', 'pyd', 'whl', 'lib', 'obj', 'o', 'a', 'so', 'dylib', 'pdb', 'jsonl', 'gz', 'xz', 'zst')
STARTS = ((b'GPK2', 'a pack of the game'), (b'RDS5', 'pictures of the game'), (b'RPF', 'an archive of the game'), (b'TADA', 'sound of the game'), (b'ADAT', 'sound of the game'), (b'MTLB', 'graphics programs'),
          (b'DXBC', 'graphics programs'), (b'KB2', 'a film'), (b'BIK', 'a film'), (b'MZ', 'a program for Windows'), (b'PK\3\4', 'a zip (an app is one)'),
          (b'\xcf\xfa\xed\xfe', "Apple's machine code"), (b'\xca\xfe\xba\xbe', "Apple's machine code"), (b'\x28\xb5\x2f\xfd', 'packed data'), (b'\xfd7zXZ', 'packed data'), (b'\x1f\x8b', 'packed data'))
# Main's own exceptions, each with its reason in xtask/src/policy.rs or docs/asset-policy.md.
KNOWN = re.compile(r'crates/baremetal-formats/src/bcpack-tables\.bin|crates/baremetal-metal/tests/.*\.dxil')
# In tools/rebuild the lists of the workshop would look like ours, so there every kind that may lie there is named.
HERE_MAY = re.compile(r'tools/rebuild/(?:[^/]+\.(?:py|rs|md|cmd)|READ ME FIRST\.txt|\.gitignore|stage[12]/\w+\.py|lists/\w+\.py|window/[\w./-]+\.(?:py|cs|manifest|html|css|js|svg)|stage1/bcert/bcert\.cpp|stage1/ttsynth/(?:halfpack/)?(?:Cargo\.(?:toml|lock)|src/[\w/]+\.rs))')
NAMES = re.compile(rb'[\w/+]+\.(?:rpf|ttpf)\b')
MOST_NAMES = 24  # archives of the game named in one file: rules name some, only a list names most of the 79
LARGEST = 512 << 10

# ---- Personal data
NOBODY = {'somebody', 'someone', 'username', 'user', 'name', 'you', 'public', 'default', 'runner', '...', '…'}
FOLDER = re.compile(rb'''(?i)[a-z]:[\\/]{1,2}users[\\/]{1,2}([^\\/"'<>|\s]+)|(?<![\w.])/(?:c/)?users/([^/"'<>|\s]+)/|/home/([a-z][^/"'<>|\s]*)/''')
WORKSHOP = re.compile(rb'(?i)(?<![\w])(?:[a-z]:[\\/]{1,2}|/[c-z]/)(?:' + b'po' + rb'rt|bare' + rb'metal(?:vi| vi)[ -](?:rebuild|backup|ios))(?![\w])')
MAIL = re.compile(rb'[\w.+-]+@([\w-]+(?:\.[\w-]+)*\.[a-z]{2,})\b')
MAILS = (b'example.org', b'example.com', b'users.noreply.github.com')
DEVICE = re.compile(rb'(?<![0-9A-Fa-f])0000[0-9A-Fa-f]{4}-[0-9A-Fa-f]{16}(?![0-9A-Fa-f])')
MADE_UP = re.compile(rb'0000[0-9A-Fa-f]{4}-(?:0{12}|([0-9A-Fa-f])\1{7}|0123|001122|00112233)')
ADDRESS = re.compile(rb'(?<![\w.])(?:192\.168|10\.\d{1,3}|100\.(?:6[4-9]|[7-9]\d|1[01]\d|12[0-7]))\.\d{1,3}(?:\.\d{1,3})?(?![\w.])')


def whoever():
    """Who is signed in here, as git and the system know it: the best guess at a name that must not be in the files."""
    words = [os.environ.get(n, '') for n in ('USERNAME', 'USER', 'COMPUTERNAME')]
    for key in ('user.name', 'user.email'):
        words.append(subprocess.run(['git', 'config', '--global', key], capture_output=True, text=True).stdout.strip())
    return [w.encode() for w in words if len(w) > 3 and w.lower() not in NOBODY | {'runneradmin', 'root', 'administrator'}]


def is_builder(name):
    return name.startswith(BUILDER)


def foreign(name, data):
    """What of the game, or which program, this file is; None if it is none."""
    if KNOWN.fullmatch(name):
        return None
    ending = name.lower().rsplit('/', 1)[-1].rsplit('.', 1)[-1] if '.' in name else ''
    if ending in GAME:
        return f'.{ending} is a file of the game or made from it'
    if ending in APPS:
        return f'.{ending} is an app, a program or packed data'
    for start, what in STARTS:
        if data.startswith(start) and (b'\0' in data[:4096] or len(start) > 3):
            return f'it is {what}'
    if not is_builder(name):
        return None
    if name.startswith('tools/rebuild/') and not HERE_MAY.fullmatch(name):
        return 'a kind of file that has no business in tools/rebuild (lists of the workshop stay there)'
    if len(data) > LARGEST:
        return f'{len(data)} bytes: too large for something written by hand'
    if (n := len(set(NAMES.findall(data)))) > MOST_NAMES:
        return f'names {n} archives of the game: a list'
    return None


def personal(data, names=()):
    """The first thing in a text that tells who made it or where; None if there is none."""
    for m in FOLDER.finditer(data):
        who = (m[1] or m[2] or m[3]).decode('utf-8', 'replace')
        if who.lower().rstrip('.,;:)`') not in NOBODY and len(who) > 1 and re.search(r'\w', who):
            return m[0].decode('utf-8', 'replace')
    if m := WORKSHOP.search(data):
        return m[0].decode()
    for m in MAIL.finditer(data):
        if not m[1].lower().endswith(MAILS):
            return m[0].decode()
    for m in DEVICE.finditer(data):
        if not MADE_UP.match(m[0]):
            return m[0].decode()
    if m := ADDRESS.search(data):
        return m[0].decode()
    low = data.lower()
    return next((n.decode('utf-8', 'replace') for n in names if re.search(rb'(?<![a-z0-9])' + re.escape(n.lower()) + rb'(?![a-z0-9])', low)), None)


def git(root, *what, data=None):
    return subprocess.run(['git', '-C', root, *what], input=data, capture_output=True, check=True).stdout


def tree(root, names):
    """Every file git knows or would take."""
    for name in dict.fromkeys(git(root, 'ls-files', '-z', '--cached', '--others', '--exclude-standard').decode().split('\0')):
        path = os.path.join(root, name)
        if not name or not os.path.isfile(path):
            continue
        with open(path, 'rb') as f:
            data = f.read()
        yield from look(name, data, names)


def look(name, data, names, where=''):
    if found := foreign(name, data):
        yield f'{where}{name}: {found}'
    if is_builder(name):
        if (found := personal(name.encode() + b'\n' + data, names)):
            yield f'{where}{name}: has "{found}" in it'


# The first three commits of the branch were uploaded before this check existed. They name a work folder of
# the PC they were written on, nothing of a person.
UPLOADED = '3436efe9a'


def base(root):
    for name in (os.environ.get('BUILDER_BASE'), 'origin/main', 'main'):
        if name and subprocess.run(['git', '-C', root, 'rev-parse', '-q', '--verify', name + '^{commit}'], capture_output=True).returncode == 0:
            return name
    return None


def history(root, since, names):
    """The same over every state of every file the commits since `since` brought, their messages and who made them."""
    old = [f'^{UPLOADED}'] if subprocess.run(['git', '-C', root, 'cat-file', '-e', UPLOADED + '^{commit}'], capture_output=True).returncode == 0 else []
    for commit in git(root, 'rev-list', f'{since}..HEAD', *old).decode().split():
        where = commit[:9] + ' '
        head = git(root, 'show', '-s', '--format=%an%n%ae%n%cn%n%ce%n%B', commit)
        if found := personal(head, names):
            yield f'{where}its author or message has "{found}"'
        # (a merge from main brings main's files: --cc has only what the merge itself changed)
        rows = git(root, 'diff-tree', '--root', '-r', '--cc', '--raw', '--no-renames', '--no-commit-id', '--abbrev=40', '-z', commit).split(b'\0')
        for row, name in zip(rows[::2], rows[1::2]):
            blob = row.split()[-2].decode()
            if not blob.strip('0'):
                continue  # deleted
            yield from look(name.decode(), git(root, 'cat-file', 'blob', blob), names, where)


class ThisBranch(unittest.TestCase):
    def test_the_files(self):
        self.assertEqual(list(tree(ROOT, whoever())), [])

    def test_the_commits(self):
        since = base(ROOT)
        if not since:
            self.skipTest('neither BUILDER_BASE nor main is known here: the commits were not looked at')
        self.assertEqual(list(history(ROOT, since, whoever())), [])


class TheLook(unittest.TestCase):
    """Does it find what it is for? Everything here is made up, and put together from halves so that it does not find itself."""
    def test_files_of_the_game_and_apps(self):
        for name, data in (('a/levels.rp' + 'f', b''), ('tools/x.ipa', b''), ('docs/x.md', b'GPK2' + bytes(60)), ('docs/y.txt', b'PK\3\4' + bytes(60)), ('docs/z.md', b'MZ' + bytes(60)), ('tools/rebuild/lists/hot.txt', b'1 2 3'),
                           ('tools/rebuild/recipe.json', b'{}'), ('tools/rebuild/a.py', b' '.join(b'x%d.ttpf' % n for n in range(60))), ('tools/rebuild/a.py', bytes(1 << 20)), ('tools/rebuild/stage1/bcert/bcert.dll', b'')):
            self.assertIsNotNone(foreign(name, data), name)
        for name, data in (('README.md', b'MZ is how a program begins'), ('tools/rebuild/rebuild.py', b"'levels.rpf'"), ('crates/baremetal-formats/src/bcpack-tables.bin', bytes(9)), ('tools/rebuild/READ ME FIRST.txt', b'')):
            self.assertIsNone(foreign(name, data), name)

    def test_personal_data(self):
        for text in ('C:/Users/' + 'karl/x', r'"D:\\Users\\' + r'karl\\x"', '/home/' + 'karl/x', 'D:/po' + 'rt/x', '/d/po' + 'rt', 'H:/BareMetal VI ' + 'backup/App', 'karl@' + 'mail.net', '00008150-' + '000A1C2E3F40801C',
                     '192.168.' + '1.7', '100.101.' + '102.7', 'by ' + 'Karla.'):
            self.assertIsNotNone(personal(text.encode(), [b'karla']), text)
        for text in ('C:/Users/somebody/x', r'C:\\Users\\...\\Downloads', 'port@localhost', 'a@example.org', 'support/x', '127.0.0.1', 'version 1.0.2.1', 'Karlas'):
            self.assertIsNone(personal(text.encode(), [b'karla']), text)

    def test_what_was_taken_away_again_is_still_found(self):
        with tempfile.TemporaryDirectory() as at:
            def commit(message, mail='port@localhost'):
                git(at, 'add', '-A')
                git(at, '-c', 'user.name=port', '-c', f'user.email={mail}', '-c', 'commit.gpgsign=false', 'commit', '-q', '--allow-empty', '--no-verify', '-m', message)

            def put(name, data):
                os.makedirs(os.path.dirname(os.path.join(at, name)), exist_ok=True)
                with open(os.path.join(at, name), 'wb') as f:
                    f.write(data)
            git(at, 'init', '-q', '-b', 'main')
            git(at, 'config', 'core.autocrlf', 'false')
            put('docs/a.md', b'a'), commit('first')
            git(at, 'checkout', '-q', '-b', 'builder')
            put('tools/rebuild/a.py', b'1'), commit('fine')
            self.assertEqual((list(tree(at, [])), list(history(at, 'main', []))), ([], []))
            put('tools/rebuild/a.py', b'"D:/po' + b'rt/x"'), put('tools/b.ipa', b'x')
            self.assertEqual(len(list(tree(at, []))), 2)
            commit('bad')
            put('tools/rebuild/a.py', b'1'), os.remove(os.path.join(at, 'tools/b.ipa')), commit('taken away')
            self.assertEqual((list(tree(at, [])), len(list(history(at, 'main', [])))), ([], 2))
            commit('a name', 'karl@' + 'mail.net')
            self.assertEqual(len(list(history(at, 'main', []))), 3)


if __name__ == '__main__':
    sys.exit(unittest.main())
