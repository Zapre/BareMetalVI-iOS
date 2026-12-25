#!/usr/bin/env python3
"""A made-up game and made-up tools of a few KB, for trying whole.py and the window without the real ones.

  stand_in.py FOLDER [--python FOLDER]     FOLDER/home (as "BareMetal VI rebuild") and FOLDER/game; --python: the packed Python

rebuild.py, make_set.py and whole.py in it are the real ones. The tools they start are this file under other names: they wait a
little, write a little and can be stopped. STAND_IN_SECONDS: how long each takes. STAND_IN_BREAK: the name of one that fails."""
import hashlib
import json
import os
import plistlib
import shutil
import struct
import subprocess
import sys
import time
import zipfile

HERE = os.path.dirname(os.path.abspath(__file__))
ME = os.path.basename(__file__)
LIBRARY = b'\xcf\xfa\xed\xfe\x0c\0\0\x01' + b'translated' * 1000


def packed(data):
    return b'GPK2' + bytes(60) + hashlib.sha256(data).digest() * 100


def held(path):
    with open(path, 'rb') as f:
        return f.read()


def put(path, data=b'x'):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, 'wb') as f:
        f.write(data)


def slowly(path, data):
    """Writes in twenty portions, as a tool that works; the last portion makes the file whole."""
    for n in range(1, 21):
        with open(path + '.part', 'wb') as f:
            f.write(data[:len(data) * n // 20])
        time.sleep(float(os.environ.get('STAND_IN_SECONDS', '0')) / 20)
    os.replace(path + '.part', path)


def value(name):
    return sys.argv[sys.argv.index(name) + 1]


def play():
    a = sys.argv[1:]
    if os.environ.get('STAND_IN_BREAK') == ME:
        print('PROBLEM The stand-in was told to fail.' if ME == 'app_package.py' else 'one line\n\nThis does not work yet:\nThe stand-in was told\nto fail.')
        sys.exit(3)
    if ME in ('phonepack2.py', 'phonepack2_map_go_on.py'):
        slowly(a[2], b'small' + held(a[1])[:1000])
    elif ME == 'gpk_post.py':
        slowly(a[2], b'small' + held(a[1])[:1000])
    elif ME == 'repack.py':
        slowly(a[2], packed(held(a[1])))
        put(a[2] + '.done', b'{}')
    elif ME == 'arm_program.py':
        out = value('--out')
        for n in range(20):
            unit = f'{out}/ARM program work/{n}.o'
            if not os.path.exists(unit):
                time.sleep(float(os.environ.get('STAND_IN_SECONDS', '0')) / 20)
                put(unit)
                print('unit', n, 'made', flush=True)
            print(f'PROGRESS {5 * n + 5}.0 {19 - n if n % 2 else -1} Part {n + 1} of 20', flush=True)
        put(f'{out}/ARM program/libgame_scarlett_master.dylib', LIBRARY)
    elif ME == 'app_package.py':
        print('PROGRESS 10 Putting the parts together', flush=True)
        time.sleep(float(os.environ.get('STAND_IN_SECONDS', '0')))
        app(value('--out'), held(value('--program') + '/libgame_scarlett_master.dylib'))


def app(path, library=LIBRARY, **more):
    with zipfile.ZipFile(path + '.new', 'w') as z:
        home = 'Payload/BareMetalVI.app/'
        z.writestr(home + 'Info.plist', plistlib.dumps({'CFBundleExecutable': 'BareMetalVI'}))
        z.writestr(home + 'BareMetalVI', LIBRARY[:64])
        z.writestr(home + 'Frameworks/libgame_scarlett_master.dylib', library)
        for name, data in more.items():
            z.writestr(name.replace('__', '/').replace('_dot_', '.'), data)
    os.replace(path + '.new', path)


def program(built=0x6AF783D4, image=0x0B06D000):
    """The head of a Windows program as make_set.py looks at it."""
    head = bytearray(4096)
    head[:2], head[60:64], head[64:68] = b'MZ', struct.pack('<I', 64), b'PE\0\0'
    head[72:76], head[144:148] = struct.pack('<I', built), struct.pack('<I', image)
    return bytes(head)


def make(folder, python=None, wrong_version=False):
    home, game = os.path.join(folder, 'home'), os.path.join(folder, 'game')
    tools = os.path.join(home, 'tools')
    root = os.path.join(HERE, '..', '..')
    names = {'levels.rpf': ('map', 'The map'), 'script.rpf': ('rpf', "The game's program"), 'data/ttdb/ui/ttdb_ui.ttpf': ('ttpf-whole', 'Pictures of menus'),
             'data/ttdb/maps/ttdb_maps_0_7.ttpf': ('ttpf', 'Pictures of walls and streets')}
    archives = []
    for name, (first, words) in names.items():
        data = (name * 3000).encode()
        put(f'{game}/{name}', data)
        pack = packed(data)
        archives.append(dict(name=name, original_sha256=hashlib.sha256(data).hexdigest(), words=words, original=len(data), small=1005, bytes=len(pack), sha256=hashlib.sha256(pack).hexdigest(),
                             first=first, second='archive' if name.endswith('.rpf') else 'sharp', work=100.0, peak=20000))
    put(f'{game}/game_scarlett_master.exe', program(1 if wrong_version else 0x6AF783D4))
    put(f'{game}/MicrosoftGame.Config', b'<Identity Name="x" Version="1.0.0.9"/>' if wrong_version else b'<Identity Name="x" Version="1.0.2.1"/>')
    put(f'{home}/finished/library-cache+PREBUILT', b'v1')
    put(f'{home}/finished/BareMetal VI Setup.exe', b'MZ setup')
    row = lambda data: dict(bytes=len(data), sha256=hashlib.sha256(data).hexdigest())
    copy = dict(key='library-cache/PREBUILT', name='the graphics programs for the iPhone', file='library-cache+PREBUILT', **row(b'v1'))
    copy['from'] = copy['file']
    put(f'{tools}/recipe.json', json.dumps(dict(version='1.0.2.1', archives=archives, finished=[copy], programs=[dict(name='MicrosoftGame.Config', **row(held(f'{game}/MicrosoftGame.Config')))])).encode())
    for name in ('rebuild.py', 'whole.py'):
        shutil.copyfile(os.path.join(HERE, name), f'{tools}/{name}')
    shutil.copyfile(os.path.join(root, 'tools', 'ios', 'make_set.py'), f'{tools}/make_set.py')
    shutil.copyfile(os.path.join(root, 'crates', 'baremetal-setup', 'src', 'words.json'), f'{tools}/words.json')
    for name in ('arm_program.py', 'app_package.py', 'stage1/phonepack2.py', 'stage1/phonepack2_map_go_on.py', 'stage1/gpk_post.py', 'stage2/repack.py'):
        put(f'{tools}/{name}', held(os.path.abspath(__file__)))
    for name in ('bin/opus.dll', 'bin/libdeflate.dll', 'bin/gpk_check.exe', 'bin/dump.exe', 'stage1/awc_reencode.py', 'stage1/bcert/bcert.dll', 'stage1/ttsynth/halfpack/target/release/halfpack.exe',
                 'lists/ttdb_map2.jsonl', 'lists/drop_scores.jsonl', 'lists/hot.txt', 'lists/held.txt'):
        put(f'{tools}/{name}')
    for libs in ('libs1', 'libs2'):
        put(f'{tools}/{libs}/numpy/__init__.py', b''), put(f'{tools}/{libs}/numpy/_core/__init__.py', b'')
        put(f'{tools}/{libs}/numpy/_core/_multiarray_umath.py', b'__cpu_features__ = {"AVX2": True, "FMA3": True}')
    sums = {}
    for at, _, files in os.walk(tools):
        for n in files:
            path = os.path.join(at, n)
            sums[os.path.relpath(path, tools).replace(os.sep, '/')] = [os.path.getsize(path), hashlib.sha256(held(path)).hexdigest()]
    sums.pop('files.json', None)
    put(f'{tools}/files.json', json.dumps(sums).encode())
    if python and not os.path.exists(f'{tools}/python'):
        subprocess.run(['cmd', '/c', 'mklink', '/J', os.path.normpath(f'{tools}/python'), os.path.normpath(python)], check=True, capture_output=True)
    return home, game


if __name__ == '__main__':
    if ME != 'stand_in.py':
        play()
    elif len(sys.argv) < 2:
        sys.exit(__doc__)
    else:
        print('\n'.join(make(sys.argv[1], value('--python') if '--python' in sys.argv else None)))
