#!/usr/bin/env python3
"""Compiles a lift's C units with this repository's runtime header and packs a dist folder from them.

    python tools/lift-win/rebuild.py <work folder> <base dist folder> <out dist folder>
        --units <folder> [--units <folder> ...] [--flag=-DX ...] [--drop=-DX ...] [--librt <dylib>]
        [--order <file>] [--reuse <work folder> ...] [--as-reused] [--jobs 8] [--compile-only]

--units   folders that hold tu_*.c, table.c and rt_unit.c of one image (tighten.py writes the tu_*.c). A file in a later
          folder stands in for the one of the same name in an earlier folder.
--flag    a compile flag on top of FLAGS below; --drop takes one of FLAGS away (-DRT_TSO_ALL).
--order   an lld order file: function symbols, one per line, in the order the image shall hold them.
--reuse   the work folder of an earlier build, only read: a unit whose text, with that build's own header and flags, is what
          an object there was made from is not compiled, the object is linked. For a change of a few units (and of helpers
          that give the same results): the other units keep the older header's code. Several times for a build that
          itself reused another's objects: the first folder that has a unit's object gives it.
--as-reused  a unit that no --reuse folder has as it is, but that one has an object of, made from another text, is
          compiled as that build compiled it: with its header and its flags (the last such folder's: the newest build
          of the unit). Its object then differs from that build's only where its text does (a change to a few
          functions of a unit: check/step_objects.py). Without it such a unit gets this checkout's header, which
          changes every function that uses a helper the header has since changed.
--librt   the runtime to link against and to pack, instead of the base dist's.

The header is crates/baremetal-recomp/src/rt.h and rt_vec.h of this checkout, joined as the lifter joins them. A unit is
compiled again only when its text, the header or the flags changed since the object in <work folder> was made. The image
is linked as recompile.py links it; every other file of the out folder is the base dist's. A report with flags, times,
sizes and SHA-256 goes to <work folder>/report.txt.

Work and output hold code made from the game: outside the repository.
"""
import argparse
import concurrent.futures as cf
import ctypes
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import time
from ctypes import wintypes
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent
sys.path[:0] = [str(Path(__file__).resolve().parent), str(ROOT / 'tools' / 'ios')]
import link_stubs  # noqa: E402
import recompile as R  # noqa: E402  its tools, link flags and symbol helpers

# The shipping lift's flags (docs/recompiler.md, "Memory ordering"), and two for this header. Without vector-combine a
# scalar float compare stays an fcmp and a branch; with it clang moves the test into a vector and back (7 to 9
# instructions instead of 4, and one more each time the result is used).
FLAGS = ['--target=arm64-apple-ios17.0', '-O2', '-ffp-contract=off', '-mcpu=apple-m1', '-mllvm', '-disable-machine-sink',
         '-mllvm', '-enable-misched=false', '-mllvm', '-disable-vector-combine', '-w', '-isysroot',
         str(ROOT / 'tools' / 'ios' / 'sysroot'), '-DRT_NEON_HELPERS', '-DRT_TSO', '-DRT_TSO_ALL', '-DRT_LOCK_FENCE']


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    for name in ('work', 'dist', 'out'):
        ap.add_argument(name, type=lambda p: Path(p).resolve())
    ap.add_argument('--units', action='append', required=True, type=lambda p: Path(p).resolve())
    ap.add_argument('--flag', action='append', default=[])
    ap.add_argument('--drop', action='append', default=[])
    ap.add_argument('--librt', type=lambda p: Path(p).resolve())
    ap.add_argument('--order', type=lambda p: Path(p).resolve())
    ap.add_argument('--reuse', action='append', default=[], type=lambda p: Path(p).resolve())
    ap.add_argument('--as-reused', action='store_true')
    ap.add_argument('--stem', default='game_scarlett_master', help='the library to build, lib<stem>.dylib')
    ap.add_argument('--jobs', type=int, default=8)
    ap.add_argument('--compile-only', action='store_true')
    a = ap.parse_args()
    for d in (a.work, a.out):
        if d == ROOT or ROOT in d.parents or d == a.dist or a.dist in d.parents or d in a.units:
            sys.exit(f'{d} must be outside the repository, the base dist folder and the unit folders.')
    if not a.compile_only and a.out.exists() and any(a.out.iterdir()):
        sys.exit(f'{a.out} is not empty.')
    if set(a.drop) - set(FLAGS):
        sys.exit(f'--drop: not in FLAGS: {set(a.drop) - set(FLAGS)}')
    k = ctypes.windll.kernel32
    k.GetCurrentProcess.restype = wintypes.HANDLE
    k.SetPriorityClass(wintypes.HANDLE(k.GetCurrentProcess()), 0x4000)             # below normal, inherited

    src = {}
    for folder in a.units:
        found = [*folder.glob('tu_*.c'), *(p for p in (folder / 'table.c', folder / 'rt_unit.c') if p.exists())]
        if not found:
            sys.exit(f'{folder}: no units')
        src.update({p.name: p for p in found})
    if not {'table.c', 'rt_unit.c'} <= set(src):
        sys.exit('table.c and rt_unit.c are missing: give the lift\'s own folder first')
    names = sorted(n for n in src if n.startswith('tu_')) + ['table.c', 'rt_unit.c']
    hdr = a.work / 'hdr'
    obj = a.work / 'obj'
    cut = a.work / 'src'                                                            # a folder with no rt.h of its own
    for d in (hdr, obj, cut):
        d.mkdir(parents=True, exist_ok=True)
    text = b''.join((ROOT / 'crates' / 'baremetal-recomp' / 'src' / n).read_bytes() for n in ('rt.h', 'rt_vec.h'))
    (hdr / 'rt.h').write_bytes(text)
    flags = [f for f in FLAGS if f not in a.drop] + a.flag
    head = subprocess.run(['git', '-C', str(ROOT), 'rev-parse', 'HEAD'], capture_output=True, text=True).stdout.strip()
    R.note(f'{a.out.name}: {len(names)} units from ' + ', '.join(str(u) for u in a.units))
    R.note(f'repository at {head}, header {hashlib.sha256(text).hexdigest()[:16]}, flags: ' + ' '.join(flags))
    stamps_at = a.work / 'stamps.json'
    stamps = json.loads(stamps_at.read_text()) if stamps_at.exists() else {}

    as_built = {}                                   # unit: (header folder, header text, flags) of the build it is compiled as

    def compile_one(n):
        body = src[n].read_bytes()
        include, head, base = as_built.get(n, (hdr, text, flags))
        own = base + ([] if n == 'rt_unit.c' else ['-DRT_IMG_CONST'])               # rt_unit.c defines IMG
        o = obj / n.replace('.c', '.o')
        stamp = hashlib.sha256(b'\0'.join([body, head, ' '.join(own).encode()])).hexdigest()
        if stamps.get(n) == stamp and o.exists():
            return n, stamp, 0.0, 0.0, None
        c = cut / n
        c.write_bytes(body)
        rc, wall, cpu, out = R.run([R.CLANG] + own + ['-I', include, '-c', c, '-o', o])
        c.unlink()
        return n, stamp, wall, cpu, out if rc else None
    reused, older = {}, {}
    for reuse in a.reuse:
        old_text = (reuse / 'hdr' / 'rt.h').read_bytes()
        old_flags = re.search(r'flags: (.*)', (reuse / 'report.txt').read_text())[1].strip()
        old = json.loads((reuse / 'stamps.json').read_text())
        found = 0
        for n in names:
            own = old_flags + ('' if n == 'rt_unit.c' else ' -DRT_IMG_CONST')
            o = reuse / 'obj' / n.replace('.c', '.o')
            if n in reused or n not in old or not o.exists():
                continue
            if old[n] == hashlib.sha256(b'\0'.join([src[n].read_bytes(), old_text, own.encode()])).hexdigest():
                reused[n] = o
                found += 1
            else:
                older[n] = (reuse, old_text, old_flags.split(' '))                  # a later folder's build of it is newer
        R.note(f'{found} objects from {reuse} (header {hashlib.sha256(old_text).hexdigest()[:16]})')
    if a.as_reused:
        for n in sorted(set(older) - set(reused)):
            reuse, old_text, old_flags = older[n]
            as_built[n] = (reuse / 'hdr', old_text, old_flags)
            R.note(f'{n} is compiled as {reuse} compiled it (header {hashlib.sha256(old_text).hexdigest()[:16]})')
    todo = [n for n in names if n not in reused]
    start, cpu_total, slowest, made = time.monotonic(), 0.0, (0.0, ''), 0
    with cf.ThreadPoolExecutor(a.jobs) as pool:
        for n, stamp, wall, cpu, err in pool.map(compile_one, sorted(todo, key=lambda n: -src[n].stat().st_size)):
            if err is not None:
                sys.exit(f'{n} failed:\n{err}')
            stamps[n] = stamp
            stamps_at.write_text(json.dumps(stamps))
            if wall:
                made += 1
                cpu_total += cpu
                slowest = max(slowest, (wall, n))
                if made % 20 == 0:
                    R.log(f'{made} units compiled')
    R.note(f'compiled {made} units, {len(todo) - made} unchanged, in {(time.monotonic() - start) / 60:.1f} min at {a.jobs} jobs '
           f'({cpu_total / 60:.1f} CPU minutes; slowest {slowest[1]} {slowest[0]:.0f} s)')
    if a.compile_only:
        return
    rt = a.librt or a.dist / 'librt.dylib'
    objects = [reused.get(n, obj / n.replace('.c', '.o')) for n in names]
    system = R.undefined(objects) - R.defined(rt) - R.defined(*objects)
    link = a.work / 'link'
    link.mkdir(exist_ok=True)
    tbds = link_stubs.write_tbds(link / 'stubs', link_stubs.classify(system))
    lst = link / 'objects.txt'
    lst.write_text('\n'.join(str(o) for o in objects) + '\n')
    lib = link / f'lib{a.stem}.dylib'
    order = ['-order_file', a.order] if a.order else []
    t = time.monotonic()
    out = R.must([R.LLD] + R.LINK + ['-install_name', f'@rpath/{lib.name}', '-o', lib, '-filelist', lst] + order + [rt] + tbds)
    R.note(f'linked in {time.monotonic() - t:.0f} s' + (f', order file {a.order.name} '
           f'({sum(1 for _ in open(a.order))} symbols, {R.sha(a.order)[:16]})' if a.order else '') + (f'\n{out}' if out.strip() else ''))
    a.out.mkdir(parents=True, exist_ok=True)
    for f in sorted(a.dist.iterdir()):
        if f.is_file():
            shutil.copyfile({lib.name: lib, 'librt.dylib': rt}.get(f.name, f), a.out / f.name)
    for f in sorted(a.out.iterdir()):
        old = a.dist / f.name
        s, b = R.sha(f), R.sha(old)
        R.note(f'{f.name:36} {f.stat().st_size:>11} {s}' + ('  as the base dist' if s == b else f'  base {old.stat().st_size} {b[:16]}'))
    R.note(f'code: {R.text_size(a.out / lib.name)} bytes, base {R.text_size(a.dist / lib.name)}')
    (a.work / 'report.txt').write_text('\n'.join(R.REPORT) + '\n')


if __name__ == '__main__':
    main()
