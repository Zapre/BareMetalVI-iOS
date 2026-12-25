"""Makes the test app's package on a PC, exchanges parts of a finished one, and checks one before it goes to the phone.

    python package.py build  [--config package.toml] [--dry-run]
    python package.py repack <old.ipa> --out <new.ipa> [--program FILE] [--library FILE]... [--bundle-id ID] [--name NAME]
    python package.py check  <app.ipa> [--config package.toml] [--against <older.ipa>] [--receipt FILE]

build   compiles and links the app for reading its data on the phone only (`build_ipa.py --offline`), puts the lifted
        libraries in, checks the result and writes a receipt beside it. --dry-run says what it would do, and what is missing.
repack  a new package from a finished one with the program or single libraries exchanged; every other file stays byte for
        byte. For a repair of one library this saves the whole build. A new program needs a newer build number.
check   opens a package and compares it with what this repository says a good one looks like. It changes nothing.

Nothing here signs, installs or sends anything. A package holds code made from your copy of the game: it is for your own
phone, and it never goes into the repository or to anybody else.
"""
import argparse
import hashlib
import json
import os
import plistlib
import re
import subprocess
import sys
import tomllib
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
sys.path[:0] = [str(HERE), str(HERE.parent)]
import build_ipa
import macho

APP = f'Payload/{build_ipa.APP_NAME}.app/'
PROGRAM, INFO, LIBRARIES = APP + build_ipa.APP_NAME, APP + 'Info.plist', APP + 'Frameworks/'
OFFLINE = b'OFFLINE BUILD. PC connections disabled.'
BUILD = re.compile(rb'(?<![0-9])20[0-9]{10}(?![0-9])')
SETTING = re.compile(r'BAREMETAL_[A-Z0-9_]+=.*')
# Kinds of files that have no place in the package: game data, settings, logs, profiles, scripts, somebody's signature.
FOREIGN = re.compile(r'\.(rpf|gpk|bin|env|toml|log|dll|exe|pdb|dSYM|profdata|profraw|py|sh|p12|metallib)(\.|$)|(^|/)_CodeSignature/|'
                     r'embedded\.mobileprovision$|(^|/)tests?/')
HOME = re.compile(rb'[A-Za-z]:[\\/]+Users[\\/]+|/Users/[A-Za-z]|/home/[a-z]')


class Stop(Exception):
    pass


def need(ok, why):
    if not ok:
        raise Stop(why)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def file_digest(path):
    with open(path, 'rb') as f:
        return hashlib.file_digest(f, 'sha256').hexdigest()


def git(*args):
    return subprocess.run(['git', '-C', str(REPO), *args], capture_output=True, text=True, check=True).stdout.strip()


# ------------------------------------------------------------------------------------------------------ configuration
KNOWN = {'out', 'target', 'llvm', 'lift', 'bundle-id', 'name', 'settings', 'jobs', 'profile'}


def config(path):
    c = tomllib.loads(path.read_text(encoding='utf-8'))
    need(not (odd := sorted(set(c) - KNOWN)), f'{path}: not known: {", ".join(odd)}')
    need(not (short := sorted({'out', 'target', 'lift'} - set(c))), f'{path}: missing: {", ".join(short)}')
    place = lambda p: (REPO / os.path.expandvars(p)).resolve()
    for k in ('out', 'target', 'llvm', 'settings', 'profile'):
        if k in c:
            c[k] = place(c[k])
    c['lift'] = [place(p) for p in c['lift']]
    for k in ('out', 'target'):
        need(REPO != c[k] and REPO not in c[k].parents, f'{path}: `{k}` lies in the repository')
    return c


def settings(path):
    """{name: value} of a settings file; Stop for a line the app would not take, or a name that stands twice."""
    out = {}
    raw = path.read_bytes()
    need(b'\r' not in raw and raw.endswith(b'\n'), f'{path.name}: lines must end with a plain line feed, the last one too')
    for n, line in enumerate(raw.decode('utf-8').splitlines(), 1):
        if not line.strip() or line.startswith('#'):
            continue
        need(SETTING.fullmatch(line), f'{path.name}, line {n}: not NAME=VALUE')
        name, value = line.split('=', 1)
        need(name not in out, f'{path.name}, line {n}: {name} stands twice')
        out[name] = value
    return out


def libraries(folders):
    """{file name: path} of the lifted libraries, as build_ipa.py takes them."""
    out = {}
    for folder in folders:
        need(folder.is_dir(), f'{folder}: no such folder')
        for f in build_ipa.lifted_dylibs(folder):
            need(f.name not in out, f'{f.name} is in two of the folders')
            out[f.name] = f
    need(out, 'no lifted library in ' + ', '.join(map(str, folders)))
    return out


# ------------------------------------------------------------------------------------------------------------- check
def check(ipa, lift=None, wanted=None, against=None, bundle_id=None, name=None, say=print):
    """Looks a package over. Returns what a receipt says about it, or raises Stop with every problem found."""
    bad = []

    def ok(good, what):
        say(('ok   ' if good else 'BAD  ') + what)
        if not good:
            bad.append(what)

    with zipfile.ZipFile(ipa) as z:
        entries = z.infolist()
        names = [e.filename for e in entries]
        ok(z.testzip() is None and len(set(names)) == len(names), f'{len(names)} entries, none twice, checksums good')
        need(PROGRAM in names and INFO in names, 'not a package of this app')
        ok(all(n == 'Payload/' or n.startswith(APP) for n in names), 'everything lies in the app\'s folder')
        ok(not (odd := [n for n in names if FOREIGN.search(n)]), f'no data, settings, logs or signatures inside {odd[:5] or ""}'.rstrip())
        files = {n: z.read(n) for n in names if not n.endswith('/')}
        code = {n: macho.about(b) for n, b in files.items() if b[:4] == b'\xcf\xfa\xed\xfe'}
        rights = {e.filename: e.external_attr >> 16 for e in entries}
        ok(all(rights[n] == (0o100755 if n in code else 0o100644) for n in files), 'file rights: programs 755, the rest 644')
    info, program = plistlib.loads(files[INFO]), files[PROGRAM]
    build = info['CFBundleVersion']
    ok(bundle_id in (None, info['CFBundleIdentifier']) and name in (None, info['CFBundleDisplayName']),
       f'the app is {info["CFBundleIdentifier"]}, "{info["CFBundleDisplayName"]}", build {build}')
    ok({v.decode() for v in BUILD.findall(program)} == {build}, 'the program carries this build number and no other')
    ok(OFFLINE in program, 'the program reads its data on the phone only (offline build)')
    ok(not HOME.search(program), 'no user folder of the building PC in the program')
    ok(all(a['platform'] and a['platform'][0] == macho.IOS and a['cpu'][0] == 0x0100000c for a in code.values()),
       f'{len(code)} programs and libraries, all arm64 for iOS')
    if bare := [n.rsplit('/', 1)[1] for n, a in code.items() if not a['signature']]:
        say(f'note {len(bare)} files have no place for a signature yet: the signing service must add it ({bare[0]}, ...)')
    inside = {n[len(LIBRARIES):] for n in code if n.startswith(LIBRARIES)}
    lost = sorted({x for a in code.values() for x in a['needs'] if x.startswith('@') and x.rsplit('/', 1)[1] not in inside})
    ok(not lost, f'every library that another one needs is inside {lost or ""}'.rstrip())
    if lift is not None:
        differ = [n for n, p in lift.items() if files.get(LIBRARIES + n) != p.read_bytes()]
        ok(not differ, f'{len(lift)} lifted libraries are the ones in the lift folder {differ or ""}'.rstrip())
        if more := sorted(inside - set(lift)):
            say('note other libraries inside: ' + ', '.join(more))
    if wanted is not None:
        everything = [files[n] for n in code]
        unknown = [k for k in wanted if not any(k.encode() in b for b in everything)]
        ok(not unknown, f'all {len(wanted)} settings are known to the program or a library {unknown or ""}'.rstrip())
    if against is not None:
        with zipfile.ZipFile(against) as z:
            older = {n: z.read(n) for n in z.namelist() if not n.endswith('/')}
        old = plistlib.loads(older[INFO])
        ok(build >= old['CFBundleVersion'], f'not older than {old["CFBundleVersion"]}')
        say('note gone since then: ' + (', '.join(sorted(set(older) - set(files))) or 'nothing'))
        say('note new since then: ' + (', '.join(sorted(set(files) - set(older))) or 'nothing'))
        say('note changed since then: ' + (', '.join(n[len(APP):] for n in sorted(files) if n in older and files[n] != older[n]) or 'nothing'))
        for n in sorted(set(code) & set(older)):
            was = macho.about(older[n])
            if n != PROGRAM and files[n] != older[n]:
                lacks = was['exports'] - code[n]['exports']
                ok(not lacks and was['name'] == code[n]['name'], f'{n[len(LIBRARIES):]}: same name, nothing gone from its exports {sorted(lacks)[:4] or ""}'.rstrip())
    need(not bad, f'{len(bad)} problem(s): ' + '; '.join(bad))
    return {'package': ipa.name, 'bytes': ipa.stat().st_size, 'sha256': file_digest(ipa), 'build': build,
            'bundle-id': info['CFBundleIdentifier'], 'program': digest(program),
            'libraries': {n[len(LIBRARIES):]: digest(files[n]) for n in sorted(code) if n.startswith(LIBRARIES)}}


# ------------------------------------------------------------------------------------------------------------ repack
def repack(old, out, program=None, new_libraries=(), bundle_id=None, name=None):
    """`out` is `old` with the given parts exchanged. The build number is the new program's own."""
    need(not out.exists(), f'{out} exists already')
    need(program or new_libraries or bundle_id or name, 'nothing to exchange')
    with zipfile.ZipFile(old) as z:
        swap, info = {}, plistlib.loads(z.read(INFO))
        before = dict(info)
        if program:
            data = program.read_bytes()
            found = {v.decode() for v in BUILD.findall(data)}
            need(len(found) == 1, f'{program.name}: build numbers inside: {sorted(found)}')
            build, = found
            need(build > info['CFBundleVersion'], f'{program.name}: build {build} is not newer than {info["CFBundleVersion"]}')
            info['CFBundleVersion'] = build
            swap[PROGRAM] = data
        for lib in new_libraries:
            place = LIBRARIES + lib.name
            need(place in z.namelist(), f'{lib.name}: not in the old package')
            was, now = macho.about(z.read(place)), macho.about(lib.read_bytes())
            for k in was:
                same = was[k] <= now[k] if k == 'exports' else was[k] == now[k]
                need(same, f'{lib.name}: its {k} differ: {macho.unlike(was[k], now[k])}')
            swap[place] = lib.read_bytes()
        info.update({k: v for k, v in (('CFBundleIdentifier', bundle_id), ('CFBundleDisplayName', name)) if v})
        if info != before:
            swap[INFO] = plistlib.dumps(info, fmt=plistlib.FMT_BINARY)
        part = out.with_name(out.name + '.part')
        try:
            with zipfile.ZipFile(part, 'w') as n:
                for e in z.infolist():
                    i = zipfile.ZipInfo(e.filename, e.date_time)
                    i.external_attr, i.create_system, i.compress_type = e.external_attr, e.create_system, e.compress_type
                    n.writestr(i, swap[e.filename] if e.filename in swap else z.read(e), compresslevel=6)
            with zipfile.ZipFile(part) as n:
                need(n.testzip() is None and n.namelist() == z.namelist(), 'the new package is damaged')
                for a, b in zip(z.infolist(), n.infolist()):
                    need(a.external_attr == b.external_attr, f'{a.filename}: its rights changed')
                    need(n.read(b) == (swap[a.filename] if a.filename in swap else z.read(a)), f'{a.filename} changed')
            os.replace(part, out)
        finally:
            part.unlink(missing_ok=True)
    return sorted(swap)


# ------------------------------------------------------------------------------------------------------------- build
def build(c, dry_run, say=print):
    lift, wanted = {}, None
    problems = []

    def look(what, get):
        try:
            return get()
        except (Stop, OSError) as e:
            problems.append(f'{what}: {e}')

    if 'llvm' in c:
        os.environ['BAREMETAL_IOS_LLVM'] = str(c['llvm'])
    lift = look('lifted libraries', lambda: libraries(c['lift']))
    if 'settings' in c:
        wanted = look('settings', lambda: settings(c['settings']))
    look('compiler', lambda: need((build_ipa.ios_env.llvm_bin() / ('clang.exe' if os.name == 'nt' else 'clang')).is_file(),
                                  f'no clang in {build_ipa.ios_env.llvm_bin()}'))
    if 'profile' in c:
        look('profile', lambda: need(c['profile'].is_file(), f'no {c["profile"]}'))
    commit, changes = git('rev-parse', '--short=8', 'HEAD'), git('status', '--porcelain', '--untracked-files=no')
    if changes:
        problems.append('the working tree has changes that are not committed: a receipt could not say what was built')
    bundle_id, name = c.get('bundle-id', build_ipa.BUNDLE_ID), c.get('name', build_ipa.APP_NAME)
    command = [sys.executable, HERE.parent / 'build_ipa.py', '--offline', '--out', c['out'], '--target-dir', c['target'],
               '-j', c.get('jobs', 3), '--bundle-id', bundle_id, '--name', name]
    for folder in c['lift']:
        command += ['--lift', folder]
    if 'profile' in c:
        command += ['--host-profile', c['profile']]
    command = [str(x) for x in command]
    say(f'commit {commit}; {len(lift or {})} lifted libraries, {len(wanted or {})} settings')
    say(subprocess.list2cmdline(command))
    for p in problems:
        say('missing: ' + p)
    if dry_run:
        return not problems
    need(not problems, 'not everything is there')
    c['out'].mkdir(parents=True, exist_ok=True)
    subprocess.run(command, check=True, cwd=REPO)
    made = c['out'] / f'{build_ipa.APP_NAME}.ipa'
    told = check(made, lift, wanted, None, bundle_id, name, say)
    final = made.with_name(f'BareMetalVI-{told["build"]}.ipa')
    need(not final.exists(), f'{final} exists already')
    made.rename(final)
    receipt = {**told, 'package': final.name, 'commit': commit, 'profile': str(c.get('profile', ''))}
    final.with_suffix('.json').write_text(json.dumps(receipt, indent=1) + '\n', encoding='utf-8')
    say(f'ready: {final}')
    return True


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = p.add_subparsers(dest='command', required=True)
    q = commands.add_parser('build')
    q.add_argument('--config', type=Path, default=HERE / 'package.toml')
    q.add_argument('--dry-run', action='store_true')
    q = commands.add_parser('repack')
    q.add_argument('old', type=Path)
    q.add_argument('--out', type=Path, required=True)
    q.add_argument('--program', type=Path)
    q.add_argument('--library', type=Path, action='append', default=[])
    q.add_argument('--bundle-id')
    q.add_argument('--name')
    q = commands.add_parser('check')
    q.add_argument('ipa', type=Path)
    q.add_argument('--config', type=Path, help='also compare with its lift folders, settings file, identifier and name')
    q.add_argument('--against', type=Path, help='an older package: what differs, and nothing gone that the app needs')
    q.add_argument('--receipt', type=Path, help='write what was found to this new file')
    a = p.parse_args(argv)
    try:
        if a.command == 'build':
            need(a.config.is_file(), f'no {a.config}: copy package.example.toml and set your folders')
            if not build(config(a.config), a.dry_run):
                raise Stop('something is missing, see above')
        elif a.command == 'repack':
            print('exchanged: ' + ', '.join(repack(a.old, a.out, a.program, a.library, a.bundle_id, a.name)))
            print(f'{a.out}: {a.out.stat().st_size:,} bytes, sha256 {file_digest(a.out)}')
        else:
            c = config(a.config) if a.config else {}
            told = check(a.ipa, libraries(c['lift']) if c else None, settings(c['settings']) if 'settings' in c else None,
                         a.against, c.get('bundle-id'), c.get('name'))
            if a.receipt:
                with a.receipt.open('x', encoding='utf-8') as f:
                    json.dump(told, f, indent=1)
            print(f'good: {told["sha256"]}')
    except Stop as e:
        sys.exit(f'stopped: {e}')


if __name__ == '__main__':
    main()
