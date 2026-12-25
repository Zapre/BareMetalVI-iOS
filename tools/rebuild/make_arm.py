#!/usr/bin/env python3
"""Puts together what the folder "BareMetal VI rebuild" needs to make the app: tools/arm (the ARM program) and tools/app (our own
parts of the app, as plain files). Runs on the PC where the present library was made; the result needs nothing of it.

  make_arm.py lifter OUT                          OUT/lifter.exe, from the commit whose lift is in the present library
  make_arm.py kit TOOLS --lifter FILE --game FOLDER --libraries FOLDER --bink FILE     TOOLS/arm
  make_arm.py learn TOOLS WORK                    the sums and times of every piece into TOOLS/arm/arm.json, from the work folder of a
                                                  run with --keep. Refused unless its libraries are the shipping ones
  make_arm.py app TOOLS --package FILE            TOOLS/app, from the accepted package

Nothing that comes out goes into a repository: the lists in arm.json and order.txt name functions of the game."""

import argparse
import hashlib
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import zipfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
ROOT = os.path.abspath(os.environ.get('BAREMETAL_REPOSITORY') or os.path.join(HERE, '..', '..'))
VERSION = '1.0.2.1'
LIFTER = '47014ad454e7b08baf412fc124a4678214c63b10^'  # the lift of 11 December: the commit before monitorx and mwaitx were lifted
TOOLS = 'eaa717abe'  # the patches as the last library was made with them
# Which header (crates/baremetal-recomp/src: rt.h and rt_vec.h behind it) a unit was compiled with: name, commit, sum.
HEADERS = (('lift', 'e62be16bf', 'ab8b9a48919f465d'), ('game', '47e2d38ac', 'abbd073e3d19872f'), ('hot', '443b19b82', '61c4aaaa6f77a7a7'), ('bink', 'f45d90a4a', '712dd40a1e5d7653'))
FENCE = '9ff65d4bd', 'c128944d5e84dafa'
RUNTIME = 'eaa717abe', '53ddf35c98b1f49b'
# The first forms of two patches: the units they changed were not made again when the patches were changed later.
FIRST = (('stream_patch', '45fd1221f'), ('sound_patch', 'acbf3ea3d'))
PATCHES = ('tighten.py', 'hot_patch.py', 'stream_patch.py', 'stream_patch.h', 'step_patch.py', 'step_patch.h', 'gc_patch.py', 'gc_patch.h', 'crt_patch.py', 'crt_patch.h')
CLANG = ('__stdarg___gnuc_va_list.h __stdarg___va_copy.h __stdarg_header_macro.h __stdarg_va_arg.h __stdarg_va_copy.h __stdarg_va_list.h __stddef_header_macro.h __stddef_max_align_t.h '
         '__stddef_null.h __stddef_nullptr_t.h __stddef_offsetof.h __stddef_ptrdiff_t.h __stddef_rsize_t.h __stddef_size_t.h __stddef_unreachable.h __stddef_wchar_t.h __stddef_wint_t.h '
         'arm_bf16.h arm_neon.h arm_vector_types.h stdarg.h stddef.h stdint.h').split()


def sha(path):
    with open(path, 'rb') as f:
        return hashlib.file_digest(f, 'sha256').hexdigest()


def git(what):
    return subprocess.run(['git', '-C', ROOT, 'show', what], check=True, capture_output=True).stdout


def write(path, data):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, 'wb') as f:
        f.write(data)


def known(data, digest, name):
    if hashlib.sha256(data).hexdigest()[:len(digest)] != digest:
        raise SystemExit(f'{name} is not the known one')
    return data


def lifter(a):
    """Without a word about this PC in it, and without Microsoft's runtime files beside it."""
    import build_tools
    out = os.path.abspath(a.out)
    source, target = os.path.join(out, 'lifter-source'), os.path.join(out, 'lifter-target')
    os.makedirs(source, exist_ok=True)
    tar = subprocess.run(['git', '-C', ROOT, 'archive', LIFTER], check=True, capture_output=True).stdout
    with tarfile.open(fileobj=io.BytesIO(tar)) as t:
        t.extractall(source, [m for m in t if m.isfile()], filter='data')
    flags = [f'--remap-path-prefix={source}=lifter', *build_tools.flags(os.path.abspath(a.port)), '-Ctarget-feature=+crt-static', '-Cdebuginfo=0']
    env = {k: v for k, v in os.environ.items() if k != 'RUSTFLAGS'} | dict(CARGO_ENCODED_RUSTFLAGS='\x1f'.join(flags), CARGO_TARGET_DIR=target)
    subprocess.run(['cargo', 'build', '--release', '--locked', '--offline', '-j', '6', '-p', 'baremetal-recomp'], cwd=source, env=env, check=True)
    shutil.copyfile(f'{target}/release/baremetal-recomp.exe', f'{out}/lifter.exe')


def kit(a):
    arm = os.path.join(os.path.abspath(a.tools), 'arm')
    for name in ('arm_program.py', 'app_package.py'):
        with open(os.path.join(HERE, name), 'rb') as f:
            write(f'{arm}/{name}', f.read())
    shutil.copyfile(a.lifter, f'{arm}/lifter.exe')
    for name in ('bin/clang.exe', 'bin/ld64.lld.exe', *(f'lib/clang/19/include/{n}' for n in CLANG)):
        with open(f'{a.llvm}/{name}', 'rb') as f:
            write(f'{arm}/llvm/{name}', f.read())
    for name in PATCHES:
        write(f'{arm}/patches/{name}', git(f'{TOOLS}:tools/lift-win/{name}'))
    for name, commit in FIRST:
        for end in ('.py', '.h'):
            write(f'{arm}/patches/first/{name}{end}', git(f'{commit}:tools/lift-win/{name}{end}'))
    code = 'crates/baremetal-recomp/src'
    for name, commit, digest in HEADERS:
        write(f'{arm}/headers/{name}/rt.h', known(git(f'{commit}:{code}/rt.h') + git(f'{commit}:{code}/rt_vec.h'), digest, name))
    block = re.search(rb'/\* RT_LOCK_FENCE begin \*/\n(.*?)/\* RT_LOCK_FENCE end \*/', git(f'{FENCE[0]}:{code}/rt.h'), re.S)[1]
    write(f'{arm}/headers/fence.h', known(block, FENCE[1], 'fence.h'))
    write(f'{arm}/headers/rt_host.c', known(git(f'{RUNTIME[0]}:{code}/rt_host.c'), RUNTIME[1], 'rt_host.c'))
    for name in subprocess.run(['git', '-C', ROOT, 'ls-tree', '-r', '--name-only', f'{TOOLS}:tools/ios/sysroot'], check=True, capture_output=True, text=True).stdout.split():
        write(f'{arm}/sysroot/{name}', git(f'{TOOLS}:tools/ios/sysroot/{name}'))
    licences = f'{a.licences}/'
    write(f'{arm}/licences/clang and ld64.lld, LLVM 19.1.7.txt', b'Apache License 2.0 with LLVM Exceptions\n\n' + open(licences + 'LLVM-exception.txt', 'rb').read() + b'\n\n' + open(licences + 'Apache-2.0.txt', 'rb').read())
    write(f'{arm}/licences/lifter, headers and patches, BareMetalVI.txt', git('HEAD:LICENSE'))
    shutil.copyfile(a.order, f'{arm}/order.txt')

    recipe = dict(version=VERSION, originals={}, libraries={}, hot=sorted(n for n in os.listdir(a.hot) if n.endswith('.c')), units={}, costs={}, room=int(4.5e9))
    for name in sorted(os.listdir(a.game)):
        if name.lower().endswith(('.exe', '.dll')):
            recipe['originals'][name] = [os.path.getsize(f'{a.game}/{name}'), sha(f'{a.game}/{name}')]
    for name in sorted(os.listdir(a.libraries)):
        path = a.bink if name == 'libbink2scarlett.dylib' else f'{a.libraries}/{name}'
        recipe['libraries'][name] = [os.path.getsize(path), sha(path)]
    old, new = (open(p, 'rb').read() for p in (f'{a.game}/game_scarlett_master.exe', a.changed))
    if len(old) != len(new):
        raise SystemExit('the changed .exe has another length')
    changes, at = [], 0
    while at < len(old):  # 64 KiB at a time, then byte by byte
        if old[at:at + 65536] != new[at:at + 65536]:
            here = [i for i in range(at, min(at + 65536, len(old))) if old[i] != new[i]]
            for i in here:
                if changes and changes[-1][0] + len(changes[-1][1]) == i:
                    changes[-1][1].append(new[i])
                else:
                    changes.append([i, bytearray([new[i]])])
        at += 65536
    with open(a.changed + '.known', encoding='ascii') as f:
        recipe['change'] = dict(bytes=[[i, b.hex()] for i, b in changes], sha256=sha(a.changed), known=f.read())
    sys.path.insert(0, f'{ROOT}/tools/ios')
    recipe['stub'] = ("--- !tapi-tbd\ntbd-version:     4\ntargets:         [ arm64-ios ]\ninstall-name:    '/usr/lib/libSystem.B.dylib'\ncurrent-version: 1\n"
                      "compatibility-version: 1\nexports:\n  - targets:     [ arm64-ios ]\n    symbols:     [ SYMBOLS ]\n...\n")
    symbols = lambda path: re.search(r'symbols: +\[ (.*?) \]', open(path, encoding='utf-8').read())[1].split(', ')
    recipe['symbols'] = {}
    for name in recipe['libraries']:
        stem = name[3:-6]
        recipe['symbols'][stem] = symbols({'rt': f'{a.energy}/hot2-work/rt/new/stubs/libSystem.tbd', 'game_scarlett_master': f'{a.energy}/loader-work/lift/link/stubs/libSystem.tbd'}.get(
            stem, f'{a.stubs}/{stem}/stubs/libSystem.tbd'))
    for stem in recipe['symbols']:  # only the names; the sums come with `learn`
        folder = a.units if stem == 'game_scarlett_master' else f'{a.lifted}/{stem}'
        for name in ['rt_host.c'] if stem == 'rt' else sorted(os.listdir(folder)):
            if name.endswith('.c') and (stem == 'rt' or name != 'rt_host.c'):
                recipe['units'][f'{stem}/{name}'] = dict(source=[0, None], object=[1 << 20, None])
    recipe['units'] = {u: recipe['units'][u] for u in sorted(recipe['units'], key=place)}
    tools(arm, recipe)
    save(arm, recipe)
    print(f'{arm}: {sum(len(f) for _, _, f in os.walk(arm))} files, {sum(os.path.getsize(os.path.join(d, n)) for d, _, f in os.walk(arm) for n in f) / 1e6:.0f} MB; next: a run with --keep, then learn')


def place(unit):
    """The linker takes the pieces in this order: the units, the table, the image's own part."""
    return unit.split('/')[0], unit.endswith('/rt_unit.c'), unit.endswith('/table.c'), unit


def tools(arm, recipe):
    """The sums of the tools themselves; arm_program.py compares them before it starts."""
    recipe['tools'] = {}
    for at, _, names in os.walk(arm):
        for name in names:
            path = os.path.join(at, name)
            if (short := os.path.relpath(path, arm).replace(os.sep, '/')) not in ('arm.json', 'arm_program.py', 'app_package.py') and not short.startswith('licences/'):
                recipe['tools'][short] = [os.path.getsize(path), sha(path)]


def save(arm, recipe):
    with open(f'{arm}/arm.json', 'w', encoding='utf-8', newline='\n') as f:
        json.dump(recipe, f, indent=1)


def learn(a):
    arm, work = os.path.join(os.path.abspath(a.tools), 'arm'), os.path.abspath(a.work)
    with open(f'{arm}/arm.json', encoding='utf-8') as f:
        recipe = json.load(f)
    for name, told in recipe['libraries'].items():
        path = os.path.join(a.made, name)
        if [os.path.getsize(path), sha(path)] != told:
            raise SystemExit(f'{name} is not the shipping one: nothing learned')
    with open(f'{work}/spent.json', encoding='utf-8') as f:
        spent = json.load(f)
    units = {}
    for at, _, names in os.walk(f'{work}/objects'):
        for name in names:
            unit = os.path.relpath(os.path.join(at, name), f'{work}/objects').replace(os.sep, '/')[:-2] + '.c'
            source = f'{arm}/headers/rt_host.c' if unit.startswith('rt/') else f'{work}/units/{unit}'
            units[unit] = dict(source=[os.path.getsize(source), sha(source)], object=[os.path.getsize(os.path.join(at, name)), sha(os.path.join(at, name))])
    recipe['units'] = {u: units[u] for u in sorted(units, key=place)}
    # A step before the compiling has the PC for itself, so it counts with all the processors of that run; a unit with its own.
    step = lambda k: 'lift' if k == 'lift game_scarlett_master' else k if k.startswith('link ') else k.replace(' ', '-')
    recipe['costs'] = {k if k in units else step(k): round(max(0.1, v[0] if k in units else v[1] * a.jobs), 1) for k, v in sorted(spent.items())}
    save(arm, recipe)
    print(f'{len(units)} pieces, {sum(recipe["costs"].values()) / 3600:.1f} hours of one processor')


def app(a):
    out = os.path.join(os.path.abspath(a.tools), 'app')
    if os.path.exists(out):
        raise SystemExit(f'{out} is there already')
    entries = []
    with zipfile.ZipFile(a.package) as z:
        for i in z.infolist():
            row = dict(name=i.filename, mode=i.external_attr >> 16, packed=i.compress_type != zipfile.ZIP_STORED)
            if not i.is_dir():
                data = z.read(i)
                row.update(bytes=len(data), sha256=hashlib.sha256(data).hexdigest())
                if i.filename.endswith('.dylib'):
                    row['library'] = os.path.basename(i.filename)
                else:
                    row['part'] = i.filename.removeprefix('Payload/BareMetal.app/')
                    write(f'{out}/{row["part"]}', data)
            entries.append(row)
    with open(f'{os.path.abspath(a.tools)}/arm/app.json', 'w', encoding='utf-8', newline='\n') as f:
        json.dump(dict(entries=entries), f, indent=0)
    print(f'{out}: {sum("part" in e for e in entries)} parts, {sum(e["bytes"] for e in entries if "part" in e) / 1e6:.1f} MB')


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    s = p.add_subparsers(required=True)
    c = s.add_parser('lifter')
    c.add_argument('out')
    c.add_argument('--port', required=True)
    c.set_defaults(do=lifter)
    c = s.add_parser('kit')
    c.add_argument('tools')
    c.add_argument('--lifter', required=True)
    c.add_argument('--game', required=True)
    c.add_argument('--libraries', required=True)
    c.add_argument('--bink', required=True)
    c.add_argument('--changed', required=True, help="lift_input's .exe that the library was made from")
    c.add_argument('--energy', required=True)
    c.add_argument('--stubs', required=True)
    c.add_argument('--hot', required=True, help='the units hot_patch.py was used for')
    c.add_argument('--order', required=True, help='the functions that run most, from recordings on the phone')
    c.add_argument('--units', required=True, help='an earlier lift of the game: only the names of the units')
    c.add_argument('--lifted', required=True, help='the same of the libraries')
    c.add_argument('--llvm', required=True)
    c.add_argument('--licences', default=os.path.expanduser('~/.rustup/toolchains/1.98.1-x86_64-pc-windows-msvc/share/doc/rust/licenses'))
    c.set_defaults(do=kit)
    c = s.add_parser('learn')
    c.add_argument('tools')
    c.add_argument('work')
    c.add_argument('made')
    c.add_argument('--jobs', type=int, default=6, help='how many worked side by side in that run')
    c.set_defaults(do=learn)
    c = s.add_parser('app')
    c.add_argument('tools')
    c.add_argument('--package', required=True)
    c.set_defaults(do=app)
    a = p.parse_args()
    a.do(a)


if __name__ == '__main__':
    main()
