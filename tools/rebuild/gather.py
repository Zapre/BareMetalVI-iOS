#!/usr/bin/env python3
"""Puts the folder "BareMetal VI rebuild" together: the tools rebuild.py needs, each file's recipe and what is known of the result.
README.md says in which order.

From this source, for everybody:
  gather.py program --to FOLDER                     the scripts of this source, each in its place
  gather.py tools --to FOLDER --built FOLDER        takes the programs of build_tools.py
  gather.py sums --to FOLDER                        tools/files.json: the sum of every file, which rebuild.py compares at each start
  gather.py clean --to FOLDER --kept FOLDER         moves what the program does not need to --kept, then looks the folder over
  gather.py look --to FOLDER [--all]                is anything in it that has no business there? --all: the large files, too
  gather.py zip --to FOLDER                         the whole folder as one .zip beside it, read back and compared

Only in the workshop, where the present set was made (--port, --kept):
  gather.py recipe                                  tools/recipe.json, the notes (.done), the order of the map, the program itself
  gather.py finished                                copies what cannot be made from the game alone (about 7 GB) to "finished"

The folder is meant to be carried away, to another PC: only the program and what it needs. No app (.ipa) is ever put into it, and
nothing that tells whose PC it was made on. `look` says what is wrong, and `test_rebuild.py` asks it as well.

`recipe` and `finished` read the lists and logs of the work on the present set. Everything they write is made from the game or
describes it, so it belongs on the owner's drives and never into the repository. Run them again when the present set changes; only what differs is
written. The notes of this tool lie in --kept.

The folders can be named once for all: REBUILD_FOLDER (--to), REBUILD_WORKSHOP (--port), REBUILD_KEPT (--kept), REBUILD_GAME (--game)."""

import argparse
import fnmatch
import glob
import hashlib
import json
import os
import re
import shutil
import struct
import sys
import zipfile

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.join(HERE, '..', '..')
# The scripts of this source: place in the folder -> file. The five with True have the ends of lines of Windows there, as on the
# day the present set was made: then they are the same files byte for byte, and a run that was stopped can go on with them.
SOURCES = {
    'tools/rebuild.py': ('rebuild.py', False), 'tools/whole.py': ('whole.py', False), 'tools/arm/arm_program.py': ('arm_program.py', False),
    'tools/arm/app_package.py': ('app_package.py', False), 'tools/HOW IT WORKS.md': ('HOW IT WORKS.md', False),
    'tools/make_set.py': ('../ios/make_set.py', False), 'tools/words.json': ('../../crates/baremetal-setup/src/words.json', False),
    'tools/stage1/phonepack2_map_go_on.py': ('phonepack2_map_go_on.py', False), 'tools/stage2/repack_first_five.py': ('repack_first_five.py', False),
    **{f'tools/stage1/{n}.py': (f'stage1/{n}.py', True) for n in ('phonepack2', 'phonepack2_map', 'gpk_post', 'awc_reencode', 'awc_format')},
    **{f'tools/stage2/{n}.py': (f'stage2/{n}.py', False) for n in ('repack', 'reduced')},
    **{f'tools/stage{n}/prdx.py': ('../gpk-pack/prdx.py', False) for n in (1, 2)},
}
WORDS = [('levels.rpf', 'The map'), ('audio.rpf', 'Sound and voices'), ('movies.rpf', 'Film clips'), ('shaders.rpf', 'Graphics programs of the console'),
         ('anim.rpf', 'Movements'), ('navmeshes.rpf', 'Ways for people and cars'), ('packs.rpf', 'Things and clothes'), ('core_bvh4', 'Shapes for light'),
         ('_bvh4', 'Shapes for light'), ('story000_script', 'The story\'s program'), ('script.rpf', 'The game\'s program'), ('story000.rpf', 'The story'),
         ('/terrain/', 'Pictures of the ground'), ('/maps/', 'Pictures of walls and streets'), ('/interiors/', 'Pictures of rooms'), ('/peds/', 'Pictures of people'),
         ('/props/', 'Pictures of things'), ('/vehicles/', 'Pictures of cars'), ('/weapons/', 'Pictures of weapons'), ('/ui/', 'Pictures of menus'),
         ('/vfx/', 'Pictures of effects'), ('/lighting/', 'Pictures of light'), ('.ttpf', 'Pictures'), ('', 'Data of the game')]
# The first five of the evening of 23 December: repack_first_five.py says why they are named.
XZ_DICTIONARIES = {'data/ttdb/' + n + '.ttpf' for n in ('terrain/ttdb_terrain_image_based_0_1', 'terrain/ttdb_terrain_4_7', 'peds/ttdb_peds_0_3', 'weapons/weapon_liveries', 'props/ttdb_props_0_3')}
WHOLE = ('ui', 'graphics', 'lighting', 'vfx')  # nothing was halved in these folders

# What the folder holds, everything else is moved away: patterns of paths below it. `*` does not end at a folder.
NEEDED = ['READ ME FIRST.txt', 'BareMetal VI Rebuild.exe', 'If the window does not open.cmd', 'finished/*', 'tools/arm/*', 'tools/app/*', 'tools/HOW IT WORKS.md', 'tools/bin/*', 'tools/lists/*', 'tools/markers/*.done', 'tools/python/*', 'tools/libs1/*', 'tools/libs2/*',
          *('tools/' + n for n in ('whole.py', 'arm_program.py', 'app_package.py', 'rebuild.py', 'make_set.py', 'words.json', 'recipe.json', 'files.json', 'map-head.bin', 'map-order.json', 'map-runs.bin')),
          *('tools/stage1/' + n for n in ('phonepack2.py', 'phonepack2_map.py', 'phonepack2_map_go_on.py', 'gpk_post.py', 'awc_reencode.py', 'awc_format.py', 'prdx.py', 'bcert/bcert.dll')),
          *('tools/stage1/ttsynth/halfpack/target/release/' + n for n in ('halfpack.exe', 'msvcp140.dll', 'vcruntime140.dll', 'vcruntime140_1.dll')),
          *('tools/stage2/' + n for n in ('repack.py', 'repack_first_five.py', 'reduced.py', 'prdx.py'))]
# ... and of these: tests, documentation, what is only for compiling, and parts of Python nothing here asks for.
NOT_NEEDED = ['*.ipa', '*.new', '*.pyc', '*/__pycache__/*', 'tools/lists/movies_index.json', 'tools/bin/whole_check.exe', 'tools/bin/msvcp140.dll', 'tools/bin/vcruntime140_1.dll',
              *('tools/python/DLLs/' + n for n in ('_test*', '_ctypes_test.pyd', '_tkinter.pyd', 'tcl86t.dll', 'tk86t.dll', 'zlib1.dll', '*sqlite3*', '_ssl.pyd', 'libssl*', 'winsound.pyd', '*.ico', '*.cat')),
              *(f'tools/python/Lib/{n}/*' for n in ('tkinter', 'turtledemo', 'idlelib', 'venv', 'ensurepip', 'pydoc_data', 'sqlite3', 'curses', 'wsgiref', 'xmlrpc', 'dbm', '_pyrepl', '__phello__', 'test', 'site-packages')),
              *('tools/python/Lib/' + n for n in ('turtle.py', 'antigravity.py', 'this.py', '__hello__.py')),
              *(f'tools/libs?/numpy/{n}' for n in ('tests/*', '*/tests/*', 'f2py/*', '_pyinstaller/*', 'doc/*', '_core/include/*', '_core/lib/*', '*.lib', '*.pyi', '*.pxd', 'py.typed', '*/conftest.py', 'conftest.py',
                                                   '_configtool.py', '_core/*_tests.*.pyd', '_core/_simd.*.pyd', 'random/_examples/*')),
              *(f'tools/libs?/{n}' for n in ('*.dist-info/RECORD', '*.dist-info/INSTALLER', '*.dist-info/REQUESTED', '*.dist-info/WHEEL', '*.dist-info/DELVEWHEEL', '*.dist-info/entry_points.txt',
                                             '*.dist-info/direct_url.json', '*.dist-info/top_level.txt', 'zstandard/*.pyi', 'zstandard/py.typed', 'deflate/*.pyi', 'deflate/py.typed'))]
DEEPEST = 110  # letters of the longest path in the folder: with "C:\\Users\\...\\Downloads" and a folder of the same name around it, far from 259
# Words that tell whose PC it was. (Names of the builders of Python and numpy, and of examples in their texts, are nobody's.)
NOBODY = {b'alex', b'guido', b'runneradmin', b'myuser', b'public', b'default', b'user', b'username', b'name'}
WHOSE = re.compile(rb'''(?i)[a-z]:[\\/]{1,2}users[\\/]{1,2}([\w .-]{2,40})|(?<![\w.])/(?:c/)?users/([\w.-]{2,40})/|/home/([a-z][\w.-]{1,40})/|([a-z]:[\\/]{1,2}port[\\/])'''
                   rb'''|(team-?identifier|application-identifier|provisioneddevices)''')
HINTS = (b'users', b'/home/', b':/port', b':\\port', b':\\\\port', b'identifier', b'provisioneddevices')  # one of them is in whatever WHOSE finds: a quick look first
DEVICE = re.compile(rb'0000[0-9A-Fa-f]{4}-[0-9A-Fa-f]{16}')  # an iPhone's number
OURS = re.compile(r'(?i)(tools/[^/]+|tools/(stage\d|lists|markers)/.*|[^/]+)\.(py|json|jsonl|txt|md|cmd|done)$')  # written here: no folder of a drive and no address at all
ANY_FOLDER = re.compile(rb'(?<![\w])[A-Za-z]:(?:\\\\|[\\/])[A-Za-z][\w .-]+|[\w.+-]+@[\w-]+\.[a-z]{2,}')
LARGE = 256 << 20

def ways(name):
    """(first round, second round) of an archive."""
    file, story = name.rsplit('/', 1)[-1], name.startswith('pack/story000/')
    if name.endswith('.rpf'):
        special = {'levels.rpf': 'map', 'audio.rpf': 'audio', 'movies.rpf': 'movies', 'shaders.rpf': 'raw', 'pack/story000/story000.rpf': 'story'}
        return special.get(name, 'bvh' if '_bvh4' in file else 'rpf'), 'archive'
    folder = name.split('/ttdb/', 1)[1].split('/')[0]
    first = 'ttpf-whole' if folder in WHOLE else 'ttpf'
    if name.startswith('data/ttdb/terrain/ttdb_terrain_image_based_'):
        return first, 'ground'
    if name.startswith('data/ttdb/terrain/'):
        return first, 'held'
    if name.startswith('data/ttdb/maps/'):
        return first, 'walls'
    if folder == 'interiors' or story and folder == 'maps':
        return first, 'rooms'
    return first, 'sharp'


def sha(path):
    with open(path, 'rb') as f:
        return hashlib.file_digest(f, 'sha256').hexdigest()


def put(source, target):
    """Copies a file unless the same bytes are there."""
    if not (os.path.exists(target) and os.path.getsize(target) == os.path.getsize(source) and (os.path.getsize(source) > 1 << 28 or sha(target) == sha(source))):
        os.makedirs(os.path.dirname(target), exist_ok=True)
        begun = os.path.getsize(target + '.new') if os.path.exists(target + '.new') else 0
        with open(source, 'rb', buffering=0) as i, open(target + '.new', 'r+b' if begun else 'wb', buffering=0) as o:
            at = max(0, min(begun, os.path.getsize(source)) - (32 << 20)) & ~0xfffff  # goes on where it was stopped; what was written last is written again
            i.seek(at), o.seek(at), o.truncate()
            while piece := i.read(16 << 20):
                o.write(piece)
        os.replace(target + '.new', target)


def write(path, data):
    with open(path + '.new', 'wb') as f:
        f.write(data)
    os.replace(path + '.new', path)


def first_round(port):
    """{(size in GB, file name): (seconds, size of the small pack)} out of the log of 10 December."""
    out = {}
    for line in open(f'{port}/phonepack/repack_log.txt', encoding='utf-8', errors='replace'):
        m = re.search(r'rc=0 (\S+): ([\d.]+) GB -> ([\d.]+) GB .*?, (\d+) s', line)
        if m:
            out.setdefault((m[1], m[2]), []).append((int(m[4]), float(m[3]) * 1e9))
    return out


def original(game, name, length, kept):
    """The SHA-256 of an archive of the game the present set was made from; all together are read once (4 minutes from an SSD)."""
    path, note = f'{game}/{name}', f'{kept}/tools/original.json'
    known = json.load(open(note)) if os.path.exists(note) else {}
    if name not in known:
        if os.path.getsize(path) != length:
            raise SystemExit(f'{path} is not the archive the present set was made from')
        known[name] = sha(path)
        write(note, json.dumps(known, indent=1).encode())
    return known[name]


def files(tools):
    """tools/files.json: size and sum of every file the program works with. It compares them at each start."""
    out = {}
    for at, folders, names in os.walk(tools):
        folders.sort()
        for name in sorted(names):
            path = os.path.join(at, name)
            short = os.path.relpath(path, tools).replace(os.sep, '/')
            if short != 'files.json' and belongs('tools/' + short) and not short.endswith('.md'):
                out[short] = [os.path.getsize(path), sha(path)]
    write(f'{tools}/files.json', ('{\n' + ',\n'.join(f'{json.dumps(k)}: {json.dumps(v)}' for k, v in out.items()) + '\n}\n').encode())
    print(f'files.json: {len(out)} files, {sum(v[0] for v in out.values()) / 1e6:.0f} MB')


def recipe(port, tools, game, kept, map_pack):
    expected = json.load(open(f'{port}/energy/whole-proof/expected.json', encoding='utf-8'))
    log, archives, programs = first_round(port), [], []
    for name, row in expected['game'].items():
        if row['kind'] == 'program':
            programs.append({'name': name, 'bytes': row['size'], 'sha256': row['sha256']})
        if row['kind'] not in ('pack', 'map'):
            continue
        source = row.get('source') or map_pack
        first, second = ways(name)
        size, digest = row['files'][''] if 'files' in row else (os.path.getsize(source), known_sha(source, kept))
        note = json.load(open(source + '.done'))
        found = log.get((name.rsplit('/', 1)[-1], f'{row["size"] / 1e9:.3f}'), [(0, 0)])
        seconds, small = found[0]
        small = max(small, row['size'] if first == 'audio' else 0, size if first in ('raw', 'movies') else 0, 1e5)
        work = seconds * (12 if name.endswith('.rpf') else 13) + note.get('n CPU ms', 0) / 1000 + row['size'] / 400e6 + 1
        a = dict(name=name, original_sha256=original(game, name, row['size'], kept), words=next(w for part, w in WORDS if part in name), original=row['size'], small=round(small), bytes=size, sha256=digest, first=first, second=second,
                 work=round(work, 1))
        if first in ('audio', 'story'):  # CPU seconds of the sound: `cpu_s` of each file
            lines = open(f'{port}/gta6-port/derive/' + ('audio_out_k12' if first == 'audio' else 'audio_out_story000') + '/manifest.jsonl', encoding='utf-8').read()
            rows = [json.loads(x) for x in lines.splitlines()]
            a['work'] += round(sum(r.get('cpu_s', 0) for r in rows))
            a['sound_notes'] = len(lines)
            sound = sum(r['new_size'] for r in rows if r.get('file'))
        else:
            sound = 0
        # The second pass of round 1 writes about what round 2 writes, but for the map, where it saves little.
        again = small if first in ('map', 'rpf', 'bvh') else 1.15 * size if first in ('audio', 'story') else 0
        if name in XZ_DICTIONARIES:
            a['dictionaries'] = 'xz'
        a['peak'] = round(max(small + again + sound, small + size, (2.01 if first == 'map' else 0) * size))
        archives.append(a)
        if 'files' in row:
            notes = [n for n in (source + '.done', f'{port}/energy/swap-ready/plan/markers/{name}.gpk.done') if os.path.exists(n) and sha(n) == row['files']['.done'][1]]
            if not notes:
                raise SystemExit(f'{source}.done is not the note that is known')
            put(notes[0], f'{tools}/markers/{name.replace("/", "+")}.gpk.done')
    # A few small ones first, so that a mistake shows at once; then the largest, while the drive is emptiest.
    archives.sort(key=lambda a: (a['original'] > 50e6, a['original'] if a['original'] <= 50e6 else -a['original']))
    done = json.load(open(f'{port}/energy/swap-ready/plan/plan.json', encoding='utf-8'))
    films, packed = done['films'], f'{port}/energy/phone-room/packed'
    graphics = json.load(open(f'{packed}/plan/plan.json', encoding='utf-8'))
    ready = [dict(key='bootpack/films/films.bin', name='the films', source=films['file'], bytes=films['length'], sha256=films['sha256'])]
    for kind, key in (('libraries', 'library-cache/entries.bmc'), ('translations', f'translations/{graphics["translator"]}/entries.bmc')):
        k = graphics['kinds'][kind]
        ready.append(dict(key=key, name='the graphics programs for the iPhone', source=f'{packed}/{k["file"]}', bytes=k['length'], sha256=k['sha256']))
    for name in ('PREBUILT', 'compile-once/created-pipelines.bin', 'compile-once/created-shaders.bin'):
        path = f'{port}/bmvi-data/metal-cache/{name}'
        ready.append(dict(key='library-cache/' + name, name='the graphics programs for the iPhone', source=path, bytes=os.path.getsize(path), sha256=sha(path)))
    for r in ready:
        home, path = r['key'].split('/', 1)
        r['file'] = (path if home == 'bootpack' else r['key']).replace('/', '+')
        r['from'] = r['file']
    write(f'{kept}/tools/sources.json', json.dumps({r['file']: r['source'] for r in ready}, indent=1).encode())
    for r in ready:
        del r['source']
    head = dict(version='1.0.2.1', note='made by gather.py; work: seconds of one core', archives=archives, programs=programs, finished=ready)
    rows = lambda k: f' "{k}": [\n' + ',\n'.join('  ' + json.dumps(x, ensure_ascii=False) for x in head[k]) + '\n ]'
    write(f'{tools}/recipe.json', ('{' + f' "version": "{head["version"]}", "note": "{head["note"]}",\n' + ',\n'.join(map(rows, ('archives', 'programs', 'finished'))) + '\n}\n').encode())
    print(f'recipe.json: {len(archives)} archives, {sum(a["bytes"] for a in archives) / 1e9:.1f} GB, {sum(a["work"] for a in archives) / 3600:.0f} hours of one core')


def known_sha(path, kept):
    """The SHA-256 of the map's pack: 54 GB are read once, then it is noted."""
    note, stat = f'{kept}/tools/map-sha.json', os.stat(path)
    if os.path.exists(note):
        old = json.load(open(note))
        if old['now'] == [stat.st_size, stat.st_mtime_ns]:
            return old['sha256']
    digest = sha(path)
    write(note, json.dumps(dict(now=[stat.st_size, stat.st_mtime_ns], sha256=digest)).encode())
    return digest


def map_order(port, tools, backup):
    """The map on the iPhone came in portions: the same content in another order. Its head with the tables, and the stretches."""
    sys.path.insert(0, f'{port}/release-ui/final')
    sys.path.insert(0, f'{port}/energy/map-plan/portions')
    import portions
    p = portions.Plan(f'{port}/energy/map-plan/portions/real2')
    slots = [None, None]
    cur = 0
    for row in map(json.loads, open(f'{port}/energy/map-plan/portions/map/journal.jsonl', encoding='utf-8')):
        if row['what'] == 'begin' and row['kind'] == 'switch':
            slots, cur = [1, None], 1
        if row['what'] == 'slot':
            slots[row['slot']] = row['portion']
        if row['what'] == 'grown':
            cur = row['portion']
    if cur != p.n:
        raise SystemExit('the map on the phone is not whole yet')
    pad = lambda b, n: b + bytes(n - len(b))
    head = pad(p.head(slots.index(cur)), portions.FIRST) + b''.join(pad(p.index(n) if n else b'', p.j['slot']) for n in slots)
    runs = b''.join(struct.pack('<QQ', int(a), int(e - t)) for t, a, e in zip(p.run_to, p.run_at, p.run_end))
    total = len(head) + sum(n for _, n in struct.iter_unpack('<QQ', runs))
    if total != p.ends[-1]:
        raise SystemExit('the map: another length')
    write(f'{tools}/map-head.bin', head)
    write(f'{tools}/map-runs.bin', runs)
    write(f'{tools}/map-order.json', json.dumps({'bytes': total, 'sha256': known_order(backup, total)}).encode())
    put(f'{port}/energy/map-plan/portions/map/portion-1.gpk.done', f'{tools}/markers/levels.rpf.gpk.phone.done')
    print(f'the order of the map: {len(head) / 1e6:.0f} MB of tables, {len(runs) // 16} stretches')


def known_order(backup, total):
    """The sum of the map in that order, from the list of the backup's set, if there is one."""
    for path in glob.glob(f'{backup}/**/set.json', recursive=True) if backup else ():
        for row in json.load(open(path, encoding='utf-8'))['files']:
            if row['path'] == 'levels.rpf.gpk' and row['bytes'] == total:
                return row['sha256']
    return None


def program(home):
    """The scripts of this source, and Microsoft's runtime library beside the programs that need it."""
    for name, (source, windows) in SOURCES.items():
        with open(os.path.join(HERE, *source.split('/')), 'rb') as f:
            data = f.read().replace(b'\r\n', b'\n')
        put_data(f'{home}/{name}', data.replace(b'\n', b'\r\n') if windows else data)
    import build_window
    build_window.build(home)
    for name in ('If the window does not open.cmd', 'READ ME FIRST.txt'):
        with open(os.path.join(HERE, name), encoding='utf-8') as f:
            put_data(f'{home}/{name}', f.read().replace('\n', '\r\n').encode())
    # These programs need Microsoft's C++ library, which a fresh Windows does not have: beside each of them.
    for folder, names in (('bin', ('vcruntime140.dll',)), ('stage1/ttsynth/halfpack/target/release', ('vcruntime140.dll', 'vcruntime140_1.dll', 'msvcp140.dll'))):
        for name in names if os.name == 'nt' else ():
            put(f'{os.environ["SystemRoot"]}/System32/{name}', f'{home}/tools/{folder}/{name}')


def put_data(path, data):
    """Writes a file unless the same bytes are there."""
    if os.path.exists(path):
        with open(path, 'rb') as f:
            if f.read() == data:
                return
    os.makedirs(os.path.dirname(path), exist_ok=True)
    write(path, data)


def clips(port, tools):
    """The notes of the clips that were taken in the first round: those that had become smaller. The others stayed as they were."""
    folder, kept = f'{tools}/lists/movies_done', 0
    os.makedirs(folder, exist_ok=True)
    for path in glob.glob(f'{port}/gta6-port/derive/movies_work/done/*.json'):
        note, target = json.load(open(path, encoding='utf-8')), f'{folder}/{os.path.basename(path)}'
        clip = f'{port}/gta6-port/derive/movies_out/{note["file"]}'
        if os.path.exists(clip) and os.path.getsize(clip) < note['original_size']:
            del note['archive_path']  # (a folder of the PC it was made on)
            data = json.dumps(note, indent=1).encode()
            if not (os.path.exists(target) and open(target, 'rb').read() == data):
                write(target, data)
            kept += 1
        elif os.path.exists(target):
            os.remove(target)
    print(f'{kept} clips of the first round')


def finished(port, home, tools, kept):
    recipe = json.load(open(f'{tools}/recipe.json', encoding='utf-8'))
    sources = json.load(open(f'{kept}/tools/sources.json', encoding='utf-8'))
    for f in recipe['finished']:
        target = f'{home}/finished/{f["from"]}'
        put(sources[f['file']], target)
        if sha(target) != f['sha256']:
            os.remove(target)
            raise SystemExit(f'{sources[f["file"]]} is not the file that is known')
        print(f'{f["from"]}: {f["bytes"] / 1e6:.1f} MB', flush=True)
    path = f'{port}/release-ui/out/pc/BareMetal VI Setup.exe'
    put(path, f'{home}/finished/{os.path.basename(path)}')
    print(f'{os.path.basename(path)}: {sha(path)}')


# ---- The folder is carried away: what is in it?

def matches(name, patterns):
    return any(fnmatch.fnmatchcase(name.lower(), p.lower()) for p in patterns)


def belongs(name):
    """Does the program need this file? `name`: its path below the folder, with /."""
    return matches(name, NEEDED) and not matches(name, NOT_NEEDED)


def everything(home):
    """(path below the folder with /, whole path) of each file. What the program itself makes there on a run is not part of it."""
    for at, folders, names in os.walk(home):
        if os.path.normcase(at) == os.path.normcase(home):
            folders[:] = [f for f in folders if f != 'made again']
        folders.sort()
        for name in sorted(names):
            path = os.path.join(at, name)
            yield os.path.relpath(path, home).replace(os.sep, '/'), path


def is_app(path):
    """An .ipa under another name is a zip with a folder Payload."""
    with open(path, 'rb') as f:
        if f.read(4) != b'PK\3\4':
            return False
    try:
        with zipfile.ZipFile(path) as z:
            return any(n.startswith('Payload/') for n in z.namelist())
    except zipfile.BadZipFile:
        return False


def whose(data, names=()):
    """The first word in `data` that tells whose PC it was, in letters of 8 or 16 bits; None if there is none."""
    for text in (data, data[::2], data[1::2]) if b'\0' in data else (data,):  # (letters of 16 bits: every other byte)
        low = text.lower()
        for m in WHOSE.finditer(text) if any(h in low for h in HINTS) else ():
            who = m[1] or m[2] or m[3]
            if not who or not any(who.lower() == n or who.lower().startswith(n + b' ') for n in NOBODY):
                return m[0].decode('latin1')
        if (m := DEVICE.search(text)):
            return m[0].decode('latin1')
        for n in names:
            if (at := text.find(n)) >= 0:
                return text[at:at + len(n)].decode('latin1')
    return None


def look_over(home, everywhere=False):
    """What is wrong with the folder, as a list of texts: an app, words about this PC, files nobody needs, too long paths."""
    names = [n.encode() for n in (os.environ.get('USERNAME', ''), os.environ.get('COMPUTERNAME', '')) if len(n) > 3 and n.lower().encode() not in NOBODY]
    wrong = []
    for name, path in everything(home):
        if name.lower().endswith('.ipa') or is_app(path):
            wrong.append(f'{name}: an app (.ipa). It does not belong here')
            continue
        if not belongs(name):
            wrong.append(f'{name}: the program does not need it')
            continue
        if len(name) > DEEPEST:
            wrong.append(f'{name}: {len(name)} letters, {DEEPEST} are possible')
        if (found := whose(name.encode(), names)):
            wrong.append(f'{name}: its name has "{found}"')
        if os.path.getsize(path) > LARGE and not everywhere:
            continue
        with open(path, 'rb') as f:
            kept, ours = b'', OURS.match(name) and name != 'tools/files.json'
            while piece := f.read(32 << 20):
                found = whose(kept + piece, names)
                if not found and ours and (m := ANY_FOLDER.search(kept + piece)):
                    found = m[0].decode('latin1')
                if found:
                    wrong.append(f'{name}: has "{found}" in it')
                    break
                kept = piece[-200:]
    return wrong


def clean(home, kept):
    """Moves what does not belong to the program to `kept`, under the same names. Nothing is lost: on the same drive it is the same
    file, onto another drive it is copied, compared and only then taken away."""
    moved = size = 0
    for name, path in list(everything(home)):
        if belongs(name):
            continue
        target, digest = f'{kept}/{name}', sha(path)
        if os.path.exists(target) and sha(target) != digest:  # another one of that name lies there already
            target = f'{target}.{digest[:8]}'
        os.makedirs(os.path.dirname(target), exist_ok=True)
        moved, size = moved + 1, size + os.path.getsize(path)
        if os.path.exists(target) and sha(target) == digest and not os.path.samefile(target, path):
            os.remove(path)
        else:
            try:
                os.rename(path, target)
            except OSError:
                shutil.copy2(path, target)
                if sha(target) != digest:
                    raise SystemExit(f'{target} is not what {path} is') from None
                os.remove(path)
        if sha(target) != digest:
            raise SystemExit(f'{target} is not what it was')
        with open(f'{kept}/moved.jsonl', 'a', encoding='utf-8') as f:
            f.write(json.dumps(dict(file=name, to=os.path.relpath(target, kept).replace(os.sep, '/'), bytes=os.path.getsize(target), sha256=digest)) + '\n')
    for at, folders, names in os.walk(home, topdown=False):
        if not os.listdir(at) and at != home:
            os.rmdir(at)
    print(f'{moved} files, {size / 1e6:.0f} MB, moved to {kept} and compared')


def take_tools(tools, built):
    """The programs of build_tools.py, which have no word about this PC in them."""
    for name, folder in (('gpk_check.exe', 'bin'), ('dump.exe', 'bin'), ('halfpack.exe', 'stage1/ttsynth/halfpack/target/release'), ('bcert.dll', 'stage1/bcert')):
        with open(f'{built}/{name}', 'rb') as f:
            data = f.read()
        if (found := whose(data)):
            raise SystemExit(f'{name} has "{found}" in it: build_tools.py')
        put_data(f'{tools}/{folder}/{name}', data)


def pack(home):
    """The whole folder in one .zip beside it. Hardly anything in it can be made smaller, so it is only put together: quick, and
    Windows unpacks it by itself. Then each file is read back out of it."""
    target, top = home.rstrip('/\\') + '.zip', os.path.basename(home.rstrip('/\\'))
    with zipfile.ZipFile(target + '.new', 'w', zipfile.ZIP_STORED) as z:
        for name, path in everything(home):
            z.write(path, f'{top}/{name}')
    with zipfile.ZipFile(target + '.new') as z:
        for name, path in everything(home):
            with z.open(f'{top}/{name}') as f:
                if hashlib.file_digest(f, 'sha256').hexdigest() != sha(path):
                    raise SystemExit(f'{name} is not the same in the .zip')
        n = len(z.namelist())
    os.replace(target + '.new', target)
    print(f'{target}: {n} files, {os.path.getsize(target) / 1e9:.2f} GB, read back and the same')


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('what', choices=('program', 'tools', 'sums', 'clean', 'look', 'zip', 'recipe', 'finished'))
    place = lambda flag, name, text: p.add_argument(flag, default=os.environ.get(name), help=f'{text} ({name})')
    place('--to', 'REBUILD_FOLDER', 'the folder "BareMetal VI rebuild"')
    place('--port', 'REBUILD_WORKSHOP', 'the workshop: lists and logs of the work on the present set')
    place('--kept', 'REBUILD_KEPT', 'what the program does not need: the notes of this tool, older things')
    place('--game', 'REBUILD_GAME', 'the game the present set was made from; only read')
    p.add_argument('--map-pack', help='the finished pack of the map, if it does not lie where the workshop\'s list says')
    p.add_argument('--backup', help='a folder with a finished set (set.json), which knows the sum of the map in the order of the phone')
    p.add_argument('--built', help='folder with the programs of build_tools.py')
    p.add_argument('--all', action='store_true')
    a = p.parse_args()
    needed = {'tools': ('built',), 'clean': ('kept',), 'recipe': ('port', 'kept', 'game', 'map_pack'), 'finished': ('port', 'kept')}
    for name in ('to', *needed.get(a.what, ())):
        if not getattr(a, name):
            p.error(f'--{name.replace("_", "-")} is missing')
    tools = f'{a.to}/tools'
    if a.what == 'program':
        program(a.to)
    elif a.what == 'recipe':
        os.makedirs(f'{tools}/markers', exist_ok=True)
        os.makedirs(f'{a.kept}/tools', exist_ok=True)
        program(a.to)
        recipe(a.port, tools, a.game, a.kept, a.map_pack)
        map_order(a.port, tools, a.backup)
        clips(a.port, tools)
        files(tools)
    elif a.what == 'finished':
        finished(a.port, a.to, tools, a.kept)
    elif a.what == 'tools':
        take_tools(tools, a.built)
    elif a.what == 'sums':
        files(tools)
    elif a.what == 'clean':
        clean(a.to, a.kept)
        files(tools)
    elif a.what == 'zip' and not look_over(a.to):
        pack(a.to)
    if a.what in ('clean', 'look', 'zip', 'finished'):
        wrong = look_over(a.to, a.all)
        print('\n'.join(wrong) or f'{a.to}: only the program and what it needs, no app, no word about this PC')
        return bool(wrong)
    return 0


if __name__ == '__main__':
    sys.exit(main())
