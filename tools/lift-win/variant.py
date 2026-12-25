r"""A variant of a lift that is already built: the same lift with other load-time patches in its input
(lift_input's switches, such as BAREMETAL_STREAM_POOL_MIB), made by replacing only the units the patches
change. The lift folder and its dist folder are read and never written.

    python tools/lift-win/variant.py <game folder> <lift dir> <dist dir> <work dir> <out dist dir>
                                     [--set NAME=VALUE ...] [--title-fixes] [--no-build] [--jobs N]

--title-fixes: the variant's input also gets the title fixes (`lift_input --title-fixes`).

What it does, and stops at the first step that does not hold:

 1. lift_input with the lift's own settings (<lift>/.settings) must write <lift>/input/<exe> byte for
    byte: the tools still make this lift's input.
 2. lift_input with the settings, every --set (and --title-fixes) writes <work>/input/<exe>; the bytes that
    differ are listed.
 3. The lifter, with the lift's options, lifts that input into <work>/<stem>. Every unit is compared with
    the lift's; the ones that differ are the variant's units. (rt.h is not compared: the variant's units are
    compiled with the lift's own rt.h, so no other unit has to be compiled again.)
 4. Control: each such unit's source in the lift, compiled here with the flags in <lift>/build.json,
    must give the lift's object byte for byte.
 5. Control: the lift's objects linked here must give <dist>/lib<stem>.dylib byte for byte.
 6. The variant's units are compiled, the image is linked from the lift's other objects and these, and
    <out dist> gets that image and a copy of every other file of <dist>.
 7. <work>/report.txt: the SHA-256 of every file in both folders, the units and lines that differ, and the
    byte ranges of the image that differ with the section each is in.

The work folder holds code made from the game: outside the repository and the game folder, like the lift.
"""
import argparse, ctypes, difflib, hashlib, json, os, shutil, subprocess, sys, time
from ctypes import wintypes
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent
LLVM = Path(os.environ.get('LIFT_LLVM') or os.environ.get('BAREMETAL_IOS_LLVM', r'C:\Program Files\LLVM\bin'))
CLANG, LLD, NM, OBJDUMP = LLVM / 'clang.exe', LLVM / 'ld64.lld.exe', LLVM / 'llvm-nm.exe', LLVM / 'llvm-objdump.exe'
TARGET_DIR = Path(os.environ.get('CARGO_TARGET_DIR', ROOT / 'target'))
LINK = ['-dylib', '-arch', 'arm64', '-platform_version', 'ios', '17.0', '17.0']
REPORT = []


def log(*a):
    print(time.strftime('%H:%M:%S'), *a, flush=True)


def note(line=''):
    REPORT.append(line)
    print(line, flush=True)


def must(cmd, **kw):
    p = subprocess.run([str(c) for c in cmd], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, **kw)
    if p.returncode != 0:
        sys.exit(f'FAILED ({p.returncode}): {" ".join(str(c) for c in cmd)}\n{p.stdout[-4000:]}')
    return p.stdout


def sha(path):
    h = hashlib.sha256()
    with open(path, 'rb') as f:
        while b := f.read(1 << 22):
            h.update(b)
    return h.hexdigest()


def same(a, b):
    if a.stat().st_size != b.stat().st_size:
        return False
    with open(a, 'rb') as fa, open(b, 'rb') as fb:
        while True:
            x, y = fa.read(1 << 22), fb.read(1 << 22)
            if x != y:
                return False
            if not x:
                return True


def ranges(a, b):
    """(byte ranges [start, end) where two files of the same length differ, runs closer than 8 bytes joined;
    the number of bytes that differ); None when more than 16 MiB of 4 KiB blocks differ (the code moved: ranges would say nothing)."""
    out, pos, blocks, count = [], 0, 0, 0
    with open(a, 'rb') as fa, open(b, 'rb') as fb:
        while True:
            x, y = fa.read(1 << 20), fb.read(1 << 20)
            if not x:
                break
            if x != y:
                for k in range(0, len(x), 4096):
                    if x[k:k + 4096] == y[k:k + 4096]:
                        continue
                    blocks += 1
                    if blocks > 4096:
                        return None
                    for i in range(k, min(k + 4096, len(x))):
                        if x[i] != y[i]:
                            count += 1
                            if out and pos + i - out[-1][1] < 8:
                                out[-1][1] = pos + i + 1
                            else:
                                out.append([pos + i, pos + i + 1])
            pos += len(x)
    return out, count


def sections(path):
    """(name, file offset, size) of each section of a Mach-O file, and of the tables after them."""
    out = []
    text = subprocess.run([str(OBJDUMP), '--macho', '--private-headers', str(path)], capture_output=True, text=True).stdout
    cur = {}
    for l in text.splitlines():
        w = l.split()
        if len(w) >= 2 and w[0] in ('sectname', 'segname', 'size', 'offset', 'cmd', 'dataoff', 'datasize', 'symoff', 'nsyms', 'stroff', 'strsize'):
            if w[0] == 'cmd' or w[0] == 'sectname':
                cur = {'cmd': w[1]} if w[0] == 'cmd' else {'cmd': 'section', 'sectname': w[1]}
                out.append(cur)
            else:
                cur[w[0]] = w[1]
    res = []
    for c in out:
        num = lambda k: int(c[k], 0) if k in c else None
        if c['cmd'] == 'section' and num('offset') and num('size'):
            res.append((f"{c.get('segname', '')},{c['sectname']}", num('offset'), num('size')))
        elif 'dataoff' in c and num('datasize'):
            res.append((c['cmd'], num('dataoff'), num('datasize')))
        elif c['cmd'] == 'LC_SYMTAB':
            res.append(('LC_SYMTAB symbols', num('symoff'), num('nsyms') * 16))
            res.append(('LC_SYMTAB strings', num('stroff'), num('strsize')))
    return res


def where(secs, start):
    for name, off, size in secs:
        if off <= start < off + size:
            return name
    return 'header and load commands' if start < min(off for _, off, _ in secs) else 'outside every section'


def undefined(paths):
    out = subprocess.run([str(NM), '-u', '--just-symbol-name'] + [str(p) for p in paths], capture_output=True, text=True).stdout
    return {l.strip() for l in out.splitlines() if l.strip() and not l.rstrip().endswith(':')}


def defined(*paths):
    out = subprocess.run([str(NM), '-g', '--defined-only', '--just-symbol-name'] + [str(p) for p in paths], capture_output=True, text=True).stdout
    return {l.strip() for l in out.splitlines() if l.strip() and not l.rstrip().endswith(':')}


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    for name in ('game', 'lift', 'dist', 'work', 'out'):
        ap.add_argument(name)
    ap.add_argument('--set', action='append', default=[], metavar='NAME=VALUE', help='a lift_input switch of the variant')
    ap.add_argument('--title-fixes', action='store_true', help="the title fixes in the variant's input (lift_input --title-fixes)")
    ap.add_argument('--no-build', action='store_true', help='use the lifter and lift_input as they are built')
    ap.add_argument('--jobs', type=int, default=4)
    ap.add_argument('--per-unit', type=int, default=2000)
    a = ap.parse_args()
    game, lift, dist, work, out = (Path(p).resolve() for p in (a.game, a.lift, a.dist, a.work, a.out))
    for d in (work, out):
        for root in (game, ROOT, lift, dist):
            if d == root or root in d.parents:
                sys.exit(f'{d} must be outside the game folder, the repository, the lift and its dist folder.')
    if out.exists() and any(out.iterdir()):
        sys.exit(f'{out} is not empty.')
    sets = dict(s.split('=', 1) for s in a.set)
    if not sets and not a.title_fixes:
        sys.exit('Nothing to change: give --set NAME=VALUE or --title-fixes.')
    kernel32 = ctypes.windll.kernel32
    kernel32.GetCurrentProcess.restype = wintypes.HANDLE
    kernel32.SetPriorityClass(wintypes.HANDLE(kernel32.GetCurrentProcess()), 0x4000)   # below normal, inherited

    settings = dict(l.split('=', 1) for l in (lift / '.settings').read_text().splitlines() if '=' in l)
    base_env = {k: v for k, v in os.environ.items() if not k.startswith('BAREMETAL_')}
    base_env.update({k: v for k, v in settings.items() if v})
    base_env['BAREMETAL_LIFT_JOBS'] = str(a.jobs)
    for k in sets:
        if k.startswith('BAREMETAL_LIFT_'):
            sys.exit(f'{k} is a lift option: it changes every unit, so that is another lift, not a variant.')
    var_env = dict(base_env, **sets)
    build = json.loads((lift / 'build.json').read_text())
    cflags = build['cflags']
    note(f'variant of {lift} ({dist}): ' + ' '.join(f'{k}={v}' for k, v in sets.items())
         + (' title fixes' if a.title_fixes else ''))
    note('lift settings: ' + ' '.join(f'{k}={v}' for k, v in settings.items() if v))
    note('compile flags: ' + ' '.join(cflags))

    if not a.no_build:
        log('build the lifter and lift_input')
        env = dict(os.environ, CARGO_TARGET_DIR=str(TARGET_DIR))
        must(['cargo', 'build', '--release', '--locked', '-j', a.jobs, '--manifest-path', ROOT / 'Cargo.toml', '-p', 'baremetal-recomp'], env=env)
        must(['cargo', 'build', '--release', '-j', a.jobs, '--manifest-path', ROOT / 'tools' / 'lift-win' / 'Cargo.toml'], env=env)
    recomp, lift_input = TARGET_DIR / 'release' / 'baremetal-recomp.exe', TARGET_DIR / 'release' / 'lift_input.exe'
    head = subprocess.run(['git', '-C', str(ROOT), 'rev-parse', 'HEAD'], capture_output=True, text=True).stdout.strip()
    note(f'tools: repository at {head}, lifter {sha(recomp)[:16]}, lift_input {sha(lift_input)[:16]}')

    (work / 'input').mkdir(parents=True, exist_ok=True)
    (work / 'control').mkdir(exist_ok=True)
    exes = sorted(game.glob('*.exe'))
    changed_images = []
    for pe in exes:
        ours = lift / 'input' / pe.name
        ctl = work / 'control' / pe.name
        must([lift_input, pe, ctl], env=base_env)
        if not same(ctl, ours) or Path(str(ctl) + '.known').read_bytes() != Path(str(ours) + '.known').read_bytes():
            sys.exit(f'step 1: lift_input no longer writes {ours} from the lift\'s settings.')
        note(f'step 1: lift_input with the lift\'s settings writes {ours.name} byte for byte ({sha(ours)[:16]})')
        ctl.unlink(); Path(str(ctl) + '.known').unlink()
        new = work / 'input' / pe.name
        text = must([lift_input, pe, new] + (['--title-fixes'] if a.title_fixes else []), env=var_env)
        print(''.join('  ' + l + '\n' for l in text.splitlines()), end='')
        if Path(str(new) + '.known').read_bytes() != Path(str(ours) + '.known').read_bytes():
            sys.exit('step 2: the list of known functions changed; that needs a full lift.')
        if new.stat().st_size != ours.stat().st_size:
            sys.exit('step 2: the input changed size.')
        r, n = ranges(ours, new) or sys.exit('step 2: more than 16 MiB of the input changed.')
        if r:
            changed_images.append((pe, new))
            note(f'step 2: {new.name} ({sha(new)[:16]}) differs in {n} bytes, in {len(r)} runs at file offsets '
                 + ' '.join(f'{s:#x}..{e:#x}' for s, e in r[:40]) + (' ...' if len(r) > 40 else ''))
        else:
            note(f'step 2: {new.name} is unchanged by the variant')
    if not changed_images:
        sys.exit('The variant changes nothing in the input.')

    relinked = {}
    for pe, new in changed_images:
        stem = pe.stem.lower()
        src, d = lift / stem, work / stem
        d.mkdir(exist_ok=True)
        args = [recomp, 'lift-split', new, d, a.per_unit]
        if (src / 'seeds.txt').exists():
            shutil.copyfile(src / 'seeds.txt', d / 'seeds.txt')
            args.append(d / 'seeds.txt')
        args += ['--known', Path(str(new) + '.known')]
        log(f'lift {stem}')
        text = must(args, env=var_env)
        (d / 'lift.log').write_text(text)
        summary = [l for l in text.splitlines() if ' functions, ' in l]
        was = build['images'][stem].get('lift', '')
        cut = lambda s: s.split(' in ')[0]
        note(f'step 3: lifted {stem}: {cut(summary[-1]) if summary else "?"} (the lift: {cut(was)})')
        (d / 'rt_host.c').unlink(missing_ok=True)
        ours_c, new_c = sorted(p.name for p in src.glob('*.c')), sorted(p.name for p in d.glob('*.c'))
        if ours_c != new_c:
            sys.exit(f'step 3: the set of units changed ({len(ours_c)} to {len(new_c)}); that needs a full lift.')
        units = [n for n in new_c if not same(src / n, d / n)]
        note(f'step 3: {len(new_c) - len(units)} of {len(new_c)} units are byte for byte the lift\'s; differ: {" ".join(units)}')
        note(f'        rt.h the lifter writes now is {"the same as" if same(src / "rt.h", d / "rt.h") else "not"} the lift\'s; '
             'the lift\'s is used')
        if not units:
            sys.exit('step 3: no unit differs although the input does.')
        if len(units) > 20:
            sys.exit('step 3: more than 20 units differ; that is a lift of its own.')
        for n in units:
            x, y = (src / n).read_text().splitlines(), (d / n).read_text().splitlines()
            diff = [l for l in difflib.unified_diff(x, y, f'lift/{stem}/{n}', f'variant/{stem}/{n}', n=0, lineterm='')]
            minus = sum(1 for l in diff if l.startswith('-') and not l.startswith('---'))
            plus = sum(1 for l in diff if l.startswith('+') and not l.startswith('+++'))
            (work / f'{stem}-{n}.diff').write_text('\n'.join(diff) + '\n')
            note(f'        {n}: {len(x)} lines, {minus} replaced by {plus}; the diff is {work / f"{stem}-{n}.diff"}')

        # The variant's units are compiled in a folder that holds nothing else, so `#include "rt.h"` finds the
        # lift's header through -I and not the newer one the lifter wrote beside the source.
        cdir, bdir = work / 'control' / stem, work / 'build' / stem
        cdir.mkdir(parents=True, exist_ok=True); bdir.mkdir(parents=True, exist_ok=True)
        for n in units:
            shutil.copyfile(src / n, cdir / n)
            o = (cdir / n).with_suffix('.o')
            log(f'control compile {n}')
            must([CLANG] + cflags + ['-I', src, '-c', cdir / n, '-o', o])
            if not same(o, (src / n).with_suffix('.o')):
                sys.exit(f'step 4: {n} of the lift, compiled here, is not the lift\'s object.')
            note(f'step 4: the lift\'s {n}, compiled here, gives the lift\'s object byte for byte ({sha(o)[:16]})')
            o.unlink(); (cdir / n).unlink()
            shutil.copyfile(d / n, bdir / n)
            log(f'compile {n}')
            must([CLANG] + cflags + ['-I', src, '-c', bdir / n, '-o', (bdir / n).with_suffix('.o')])
            note(f'        the variant\'s {n}: object {sha((bdir / n).with_suffix(".o"))[:16]}, '
                 f'{(bdir / n).with_suffix(".o").stat().st_size} bytes (the lift\'s: {(src / n).with_suffix(".o").stat().st_size})')

        objs = [c.with_suffix('.o') for c in sorted(src.glob('tu_*.c')) + [src / 'table.c', src / 'rt_unit.c']]
        new_objs = [(bdir / o.name) if o.with_suffix('.c').name in units else o for o in objs]
        rt = lift / 'rt' / 'librt.dylib'
        if not same(rt, dist / 'librt.dylib'):
            sys.exit('The dist folder\'s librt.dylib is not the lift\'s.')
        sys.path.insert(0, str(ROOT / 'tools' / 'ios'))
        import link_stubs

        def link(objects, folder, tag):
            folder.mkdir(parents=True, exist_ok=True)
            system = undefined(objects) - defined(rt) - defined(*objects)
            tbds = link_stubs.write_tbds(folder / 'stubs', link_stubs.classify(system))
            lst = folder / 'objects.txt'
            lst.write_text('\n'.join(str(o) for o in objects) + '\n')
            lib = folder / f'lib{stem}.dylib'
            log(f'{tag} link {stem}')
            must([LLD] + LINK + ['-install_name', f'@rpath/lib{stem}.dylib', '-o', lib, '-filelist', lst, rt] + tbds)
            return lib

        ctl = link(objs, cdir, 'control')
        if not same(ctl, dist / ctl.name):
            sys.exit(f'step 5: the lift\'s objects, linked here, are not {dist / ctl.name}.')
        note(f'step 5: the lift\'s objects, linked here, give {ctl.name} of the dist folder byte for byte ({sha(ctl)[:16]})')
        ctl.unlink()
        relinked[ctl.name] = link(new_objs, bdir, 'variant')

    out.mkdir(parents=True, exist_ok=True)
    note()
    note(f'step 6: {out}')
    note(f'{"file":44} {"sha256 in " + dist.name:66} {"sha256 in " + out.name:66}')
    differ = []
    for f in sorted(dist.iterdir()):
        dst = out / f.name
        shutil.copyfile(relinked.get(f.name, f), dst)
        x, y = sha(f), sha(dst)
        if x != y:
            differ.append(f.name)
        note(f'{f.name:44} {x:66} {y:66} {"DIFFERS" if x != y else "same"}')
    if sorted(differ) != sorted(relinked):
        sys.exit('step 6: the files that differ are not exactly the relinked images.')
    note(f'{len(list(dist.iterdir())) - len(differ)} files byte for byte the same, {len(differ)} differ: {" ".join(differ)}')
    for name in differ:
        x, y = dist / name, out / name
        note()
        if x.stat().st_size != y.stat().st_size:
            note(f'{name}: {x.stat().st_size} bytes became {y.stat().st_size}; no byte ranges to compare')
            continue
        secs, found = sections(y), ranges(x, y)
        if found is None:
            note(f'{name}: the same size, and more than 16 MiB of it differs: code moved')
            continue
        r, n = found
        note(f'{name}: the same size ({x.stat().st_size} bytes); {n} bytes differ, in {len(r)} runs')
        by = {}
        for s, e in r:
            by.setdefault(where(secs, s), []).append((s, e))
        for sec, rs in by.items():
            note(f'  {sec}: {len(rs)} runs between file offsets {rs[0][0]:#x} and {rs[-1][1]:#x}')
    (work / 'report.txt').write_text('\n'.join(REPORT) + '\n')
    log(f'done; the report is {work / "report.txt"}')


main()
