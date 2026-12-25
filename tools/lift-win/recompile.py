r"""A built lift compiled again with another build flag of the runtime header (-DRT_LOCK_FENCE), into a dist
folder of its own. No unit is lifted again; the lift folder and the base dist folder are read and never written.

    python tools/lift-win/recompile.py <lift dir> <base dist dir> <work dir> <out dist dir>
                                       --define RT_LOCK_FENCE [--also-define RT_TSO_ALL]...
                                       [--overlay <variant work>\build] [--jobs N]

--also-define names another flag whose code each image's own rt.h already holds (RT_TSO_ALL: the thread-local
accesses ordered too). It changes what every unit's accessors mean, so every unit is compiled again (step 2 then has
no unit to compare); the flag must appear in each image's rt.h as `defined(<flag>)` or `#ifdef <flag>`.

--overlay names the `build` folder of a variant.py run (units that replace the lift's, with their objects): the
base dist folder is then that variant's, and the new one is the same variant with the flag.

What it does, and stops at the first step that does not hold:

 1. The flag's block of crates/baremetal-recomp/src/rt.h (between the `RT_LOCK_FENCE begin` and `end` lines) is
    written to <work>/rt_flag.h and passed with -include, so a lift made before the block existed is compiled with
    its own rt.h and this block. The block wraps the builtins named in it; a unit that names none of them is not
    compiled again (its preprocessed text cannot change).
 2. Control: two units that name none of them, compiled here with the new flags, must give the base's objects
    byte for byte (when the lift has such units).
 3. Control: the base's objects linked here must give <base dist>/lib<stem>.dylib byte for byte.
 4. Every other unit is compiled with the lift's flags (<lift>/build.json) plus the flag, into <work>/<stem>/.
 5. Each image is linked from those objects and the base's remaining ones; <out dist> gets the images and the
    base's librt.dylib.
 6. <work>/report.txt: flags, sites and units per image, CPU seconds and code size beside the base's, SHA-256 of
    every file in both dist folders. <work>/build.json has the per-unit numbers.

The work folder holds code made from the game: outside the repository and the game folder, like the lift.
"""
import argparse, concurrent.futures as cf, ctypes, hashlib, json, re, shutil, subprocess, sys, time
from ctypes import wintypes
from pathlib import Path
import os

ROOT = Path(__file__).resolve().parent.parent.parent
LLVM = Path(os.environ.get('LIFT_LLVM') or os.environ.get('BAREMETAL_IOS_LLVM', r'C:\Program Files\LLVM\bin'))
CLANG, LLD, NM, OBJDUMP = LLVM / 'clang.exe', LLVM / 'ld64.lld.exe', LLVM / 'llvm-nm.exe', LLVM / 'llvm-objdump.exe'
LINK = ['-dylib', '-arch', 'arm64', '-platform_version', 'ios', '17.0', '17.0']
REPORT = []


def log(*a):
    print(time.strftime('%H:%M:%S'), *a, flush=True)


def note(line=''):
    REPORT.append(line)
    print(line, flush=True)


def cpu_seconds(p):
    c, e, k, u = (wintypes.FILETIME() for _ in range(4))
    if not ctypes.windll.kernel32.GetProcessTimes(wintypes.HANDLE(int(p._handle)), *(ctypes.byref(x) for x in (c, e, k, u))):
        return 0.0
    f = lambda t: ((t.dwHighDateTime << 32) | t.dwLowDateTime) / 1e7
    return f(k) + f(u)


def run(cmd):
    t = time.perf_counter()
    p = subprocess.Popen([str(c) for c in cmd], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    out, _ = p.communicate()
    return p.returncode, time.perf_counter() - t, cpu_seconds(p), out[-4000:]


def must(cmd):
    rc, wall, cpu, out = run(cmd)
    if rc != 0:
        sys.exit(f'FAILED ({rc}): {" ".join(str(c) for c in cmd)}\n{out}')
    return out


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


def text_size(path):
    out = subprocess.run([str(OBJDUMP), '--macho', '--section-headers', str(path)], capture_output=True, text=True).stdout
    return sum(int(l.split()[2], 16) for l in out.splitlines() if len(l.split()) >= 3 and l.split()[1] == '__text')


def undefined(paths):
    out = subprocess.run([str(NM), '-u', '--just-symbol-name'] + [str(p) for p in paths], capture_output=True, text=True).stdout
    return {l.strip() for l in out.splitlines() if l.strip() and not l.rstrip().endswith(':')}


def defined(*paths):
    out = subprocess.run([str(NM), '-g', '--defined-only', '--just-symbol-name'] + [str(p) for p in paths], capture_output=True, text=True).stdout
    return {l.strip() for l in out.splitlines() if l.strip() and not l.rstrip().endswith(':')}


def sites(path, pattern):
    n = 0
    with open(path, 'rb') as f:
        tail = b''
        while b := f.read(1 << 24):
            b = tail + b
            cut = b.rfind(b'\n') + 1
            n += len(pattern.findall(b[:cut]))
            tail = b[cut:]
        n += len(pattern.findall(tail))
    return n


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    for name in ('lift', 'dist', 'work', 'out'):
        ap.add_argument(name)
    ap.add_argument('--define', required=True, help='the build flag; rt.h must hold a block "<flag> begin" ... "<flag> end"')
    ap.add_argument('--also-define', action='append', default=[], metavar='FLAG',
                    help='another flag whose code is already in each image\'s own rt.h (RT_TSO_ALL); every unit is '
                         'compiled again')
    ap.add_argument('--overlay', help='the build folder of a variant.py run whose units replace the lift\'s')
    ap.add_argument('--jobs', type=int, default=4)
    a = ap.parse_args()
    lift, dist, work, out = (Path(p).resolve() for p in (a.lift, a.dist, a.work, a.out))
    overlay = Path(a.overlay).resolve() if a.overlay else None
    for d in (work, out):
        for root in (ROOT, lift, dist) + ((overlay,) if overlay else ()):
            if d == root or root in d.parents:
                sys.exit(f'{d} must be outside the repository, the lift, the base dist folder and the overlay.')
    if out.exists() and any(out.iterdir()):
        sys.exit(f'{out} is not empty.')
    kernel32 = ctypes.windll.kernel32
    kernel32.GetCurrentProcess.restype = wintypes.HANDLE
    kernel32.SetPriorityClass(wintypes.HANDLE(kernel32.GetCurrentProcess()), 0x4000)   # below normal, inherited

    # Step 1: the flag's block.
    rt_h = (ROOT / 'crates' / 'baremetal-recomp' / 'src' / 'rt.h').read_text()
    m = re.search(r'/\* %s begin \*/\n(.*?)/\* %s end \*/' % (a.define, a.define), rt_h, re.S)
    if not m:
        sys.exit(f'rt.h has no block for {a.define}.')
    block = m.group(1)
    names = re.findall(r'^#define (\w+)\(\.\.\.\)', block, re.M)
    if not names:
        sys.exit('The block wraps nothing.')
    pattern = re.compile(('(?<![A-Za-z0-9_])(?:' + '|'.join(names) + r')\(').encode())
    work.mkdir(parents=True, exist_ok=True)
    hdr = work / 'rt_flag.h'
    hdr.write_text(block)
    build = json.loads((lift / 'build.json').read_text())
    base_flags = build['cflags']
    also = [f'-D{f}' for f in a.also_define]
    cflags = base_flags + also + [f'-D{a.define}', '-include', str(hdr)]
    head = subprocess.run(['git', '-C', str(ROOT), 'rev-parse', 'HEAD'], capture_output=True, text=True).stdout.strip()
    note(f'{lift} ({dist}) compiled again with {" ".join(also + [f"-D{a.define}"])}'
         + (f', units of {overlay} in place of the lift\'s' if overlay else ''))
    note(f'repository at {head}; block of rt.h: {hashlib.sha256(block.encode()).hexdigest()[:16]}, wraps {" ".join(names)}')
    note('compile flags: ' + ' '.join(cflags))
    rt = lift / 'rt' / 'librt.dylib'
    if not same(rt, dist / 'librt.dylib'):
        sys.exit('The base dist folder\'s librt.dylib is not the lift\'s.')
    sys.path.insert(0, str(ROOT / 'tools' / 'ios'))
    import link_stubs

    def link(stem, objects, folder, tag):
        folder.mkdir(parents=True, exist_ok=True)
        system = undefined(objects) - defined(rt) - defined(*objects)
        tbds = link_stubs.write_tbds(folder / 'stubs', link_stubs.classify(system))
        lst = folder / 'objects.txt'
        lst.write_text('\n'.join(str(o) for o in objects) + '\n')
        lib = folder / f'lib{stem}.dylib'
        log(f'{tag} link {stem}')
        must([LLD] + LINK + ['-install_name', f'@rpath/lib{stem}.dylib', '-o', lib, '-filelist', lst, rt] + tbds)
        return lib

    # The units of every image: (source, the base's object, the header folder).
    images, jobs, untouched = {}, [], []
    for stem in sorted(build['images']):
        src = lift / stem
        own = (src / 'rt.h').read_bytes()
        if pattern.search(own):
            sys.exit(f'{src / "rt.h"} itself names a wrapped builtin: every unit would change.')
        for flag in a.also_define:
            if not re.search(rb'defined\(%s\)|#ifdef %s\b' % (flag.encode(), flag.encode()), own):
                sys.exit(f'{src / "rt.h"} has no code for {flag}: --also-define is for a flag the lift\'s header holds.')
        units = []
        for c in sorted(src.glob('tu_*.c')) + [src / 'table.c', src / 'rt_unit.c']:
            over = overlay / stem / c.name if overlay else None
            if over and over.exists():
                c = over
            base_o = c.with_suffix('.o')
            if not base_o.exists():
                sys.exit(f'{base_o} is missing.')
            n = sites(c, pattern)
            again = bool(n or a.also_define)
            new_o = work / stem / base_o.name if again else base_o
            units.append((c, base_o, new_o, n))
            if again:
                jobs.append((stem, c, src, new_o))
            else:
                untouched.append((stem, c, src, base_o))
        images[stem] = units
    total_sites = sum(n for u in images.values() for _, _, _, n in u)
    note(f'{len(images)} images, {sum(len(u) for u in images.values())} units; {total_sites} sites in {len(jobs)} units; '
         f'{len(untouched)} units name none and keep the base\'s object')
    report = {'cflags': cflags, 'units': {}}
    state = work / 'build.json'
    if state.exists():
        old = json.loads(state.read_text())
        if old.get('cflags') == cflags:
            report = old

    # Step 2: units without a site do not change.
    (work / 'control').mkdir(exist_ok=True)
    picks = sorted((u for u in untouched if u[1].name.startswith('tu_')), key=lambda u: -u[1].stat().st_size)[:2]
    for stem, c, src, base_o in picks:
        o = work / 'control' / f'{stem}-{base_o.name}'
        must([CLANG] + cflags + ['-I', src, '-c', c, '-o', o])
        if not same(o, base_o):
            sys.exit(f'step 2: {c} has no site, and its object changed with the flag.')
        note(f'step 2: {stem}/{c.name} (no site) compiled with the flag gives the base\'s object byte for byte ({sha(o)[:16]})')
        o.unlink()
    if not picks:
        note('step 2: no unit without a site to compile as a control')

    # Step 3: the base's objects, linked here, are the base's images.
    for stem, units in images.items():
        lib = link(stem, [b for _, b, _, _ in units], work / 'control' / stem, 'control')
        if not same(lib, dist / lib.name):
            sys.exit(f'step 3: the base\'s objects, linked here, are not {dist / lib.name}.')
        note(f'step 3: the base\'s objects, linked here, give {lib.name} byte for byte ({sha(lib)[:16]})')
        lib.unlink()

    # Step 4: compile.
    todo = [j for j in jobs if not (j[3].exists() and f'{j[0]}/{j[1].name}' in report['units']
                                    and j[3].stat().st_mtime > j[1].stat().st_mtime and j[3].stat().st_mtime > hdr.stat().st_mtime)]
    todo.sort(key=lambda j: -j[1].stat().st_size)
    for stem in images:
        (work / stem).mkdir(exist_ok=True)
    log(f'compile {len(todo)} of {len(jobs)} units with {a.jobs} jobs')
    t0, failed = time.perf_counter(), []

    def one(job):
        stem, c, src, o = job
        rc, wall, cpu, text = run([CLANG] + cflags + ['-I', src, '-c', c, '-o', o])
        if rc != 0:
            o.unlink(missing_ok=True)
            failed.append((c, text))
            return
        report['units'][f'{stem}/{c.name}'] = dict(cpu=round(cpu, 1), wall=round(wall, 1), object=o.stat().st_size, code=text_size(o))

    with cf.ThreadPoolExecutor(a.jobs) as ex:
        for i, _ in enumerate(ex.map(one, todo), 1):
            if i % 10 == 0 or i == len(todo):
                log(f'  {i}/{len(todo)} units, {time.perf_counter() - t0:.0f} s')
                state.write_text(json.dumps(report, indent=1))
    if failed:
        for c, text in failed[:5]:
            print(f'COMPILE FAILED {c}\n{text}')
        sys.exit(f'{len(failed)} units failed')
    note(f'step 4: {len(jobs)} units compiled ({len(todo)} in this run, {time.perf_counter() - t0:.0f} s wall at {a.jobs} jobs)')

    # Step 5: link, and the numbers beside the base's.
    out.mkdir(parents=True, exist_ok=True)
    note()
    note(f'{"image":36} {"units":>5} {"again":>5} {"sites":>7} {"cpu s":>8} {"base":>8} {"code bytes":>13} {"base":>13} {"added":>10}')
    tot = [0] * 7
    libs = {}
    for stem, units in images.items():
        libs[f'lib{stem}.dylib'] = link(stem, [n for _, _, n, _ in units], work / stem, 'new')
        again = [(c, b, n, k) for c, b, n, k in units if n != b]
        cpu = sum(report['units'][f'{stem}/{c.name}']['cpu'] for c, _, _, _ in again)
        code = sum(report['units'][f'{stem}/{c.name}']['code'] for c, _, _, _ in again)
        base_units = build['units']
        key = lambda c: f'{stem}/{c.name}'
        # An overlay unit's base numbers are not in the lift's build.json: measure its object.
        base_cpu = sum(base_units[key(c)]['cpu'] for c, b, _, _ in again if b.parent == lift / stem)
        base_code = sum(base_units[key(c)]['code'] if b.parent == lift / stem else text_size(b) for c, b, _, _ in again)
        row = [len(units), len(again), sum(k for _, _, _, k in units), cpu, base_cpu, code, base_code]
        tot = [x + y for x, y in zip(tot, row)]
        note(f'{stem:36} {row[0]:5} {row[1]:5} {row[2]:7} {row[3]:8.0f} {row[4]:8.0f} {row[5]:13} {row[6]:13} {row[5] - row[6]:10}')
    note(f'{"all":36} {tot[0]:5} {tot[1]:5} {tot[2]:7} {tot[3]:8.0f} {tot[4]:8.0f} {tot[5]:13} {tot[6]:13} {tot[5] - tot[6]:10}')
    note(f'code of the units compiled again: {tot[5] / tot[6] * 100 - 100:+.2f} %; {(tot[5] - tot[6]) / 4 / max(tot[2], 1):.2f} instructions a site')

    note()
    note(f'step 5: {out}')
    note(f'{"file":44} {"bytes in " + dist.name:>22} {"bytes in " + out.name:>26}  sha256 in {dist.name} / in {out.name}')
    for f in sorted(dist.iterdir()):
        dst = out / f.name
        if f.name in libs:
            shutil.copyfile(libs[f.name], dst)
        elif f.name == 'librt.dylib':
            shutil.copyfile(f, dst)
        else:
            sys.exit(f'{f} is neither an image of the lift nor librt.dylib.')
        note(f'{f.name:44} {f.stat().st_size:22} {dst.stat().st_size:26}  {sha(f)[:32]} / {sha(dst)[:32]}'
             + ('  same' if same(f, dst) else ''))
    (work / 'report.txt').write_text('\n'.join(REPORT) + '\n')
    log(f'done; the report is {work / "report.txt"}')


if __name__ == '__main__':
    main()
