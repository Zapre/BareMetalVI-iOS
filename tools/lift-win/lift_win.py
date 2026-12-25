r"""Lift the title on a Windows PC and build the lifted code for arm64 iOS, with no Mac and no Apple SDK.
The Windows counterpart of tools/macos/lift-all.sh (docs/recompiler.md, "Running the lifted title"):

    <lift>/input/<name>.exe        the main executable with the load-time patches applied (lift_input)
    <lift>/<stem>/tu_*.c table.c   baremetal-recomp lift-split, one folder per image
    <lift>/rt/librt.dylib          the runtime (rt_host.c, -DRT_MULTI)
    <lift>/<stem>/lib<stem>.dylib  each image, linked against librt.dylib
    <lift>/build.json              per-unit CPU time and object size, sizes of every dylib

    python tools/lift-win/lift_win.py <game folder> <lift dir> [--jobs N] [--only stem,stem] [--steps a,b]
                                      [--sample K] [--mcpu apple-m1] [--target arm64-apple-ios17.0]

--steps   any of: tools,input,lift,runtime,compile,link (default: all, in that order)
--sample  compile only every K-th unit of each image (to measure; no link)
--dist    after the link, copy librt.dylib and every lib<stem>.dylib into this one flat folder: what
          tools/ios/build_ipa.py --lift takes (Frameworks/ of the app bundle)
--jobs    parallel clang processes (default 4: this PC is shared); the script and what it starts run below
          normal priority

Lift options are read from the environment by the lifter (docs/switches.md): BAREMETAL_LIFT_ABI_SPILL=1,
BAREMETAL_LIFT_WRITE_SPILL=1|check, BAREMETAL_LIFT_TSO=relaxed. A lift made with other options is another lift:
give it its own lift folder and --dist folder. The options are recorded in <lift>/.settings, and the script
refuses a lift folder that was made with different ones.

Compiler and linker: clang and ld64.lld of LLVM 19.1.7, from the folder in LIFT_LLVM or BAREMETAL_IOS_LLVM.
C library declarations: tools/ios/sysroot (shared with the app build). System symbols are bound through
.tbd stubs that tools/ios/link_stubs.py writes from each dylib's own import list.

The lift folder holds code made from the game: keep it outside the repository and the game folder; the script refuses anything else. The display switches baked into the main
executable are BAREMETAL_OUTPUT (default 1280x720), BAREMETAL_UPSCALER (default 6) and
BAREMETAL_RENDER_SCALE, as in lift-all.sh; they are recorded in <lift>/.settings.
"""
import argparse, concurrent.futures as cf, ctypes, json, os, subprocess, sys, time
from ctypes import wintypes
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent
LLVM = Path(os.environ.get('LIFT_LLVM') or os.environ.get('BAREMETAL_IOS_LLVM', r'C:\Program Files\LLVM\bin'))
CLANG, LLD, NM = LLVM / 'clang.exe', LLVM / 'ld64.lld.exe', LLVM / 'llvm-nm.exe'
RUNTIME_SRC = ROOT / 'crates' / 'baremetal-recomp' / 'src'
SYSROOT = ROOT / 'tools' / 'ios' / 'sysroot'     # hand-written C declarations, shared with the app build
TARGET_DIR = Path(os.environ.get('CARGO_TARGET_DIR', ROOT / 'target'))
LIFT_OPTIONS = ('BAREMETAL_LIFT_ABI_SPILL', 'BAREMETAL_LIFT_WRITE_SPILL', 'BAREMETAL_LIFT_TSO')   # read by the lifter


def log(*a):
    print(time.strftime('%H:%M:%S'), *a, flush=True)


def cpu_seconds(p):
    c, e, k, u = (wintypes.FILETIME() for _ in range(4))
    if not ctypes.windll.kernel32.GetProcessTimes(wintypes.HANDLE(int(p._handle)), *(ctypes.byref(x) for x in (c, e, k, u))):
        return 0.0
    f = lambda t: ((t.dwHighDateTime << 32) | t.dwLowDateTime) / 1e7
    return f(k) + f(u)


def run(cmd, **kw):
    """Runs a tool; returns (returncode, wall seconds, cpu seconds, output tail)."""
    t = time.perf_counter()
    p = subprocess.Popen([str(c) for c in cmd], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, **kw)
    out, _ = p.communicate()
    return p.returncode, time.perf_counter() - t, cpu_seconds(p), out[-4000:]


def must(cmd, **kw):
    rc, wall, cpu, out = run(cmd, **kw)
    if rc != 0:
        sys.exit(f'FAILED ({rc}): {" ".join(str(c) for c in cmd)}\n{out}')
    return wall, cpu, out


def text_size(path):
    """Bytes of code (__text) in a Mach-O object or dylib, from the section table."""
    out = subprocess.run([str(LLVM / 'llvm-objdump.exe'), '-h', str(path)], capture_output=True, text=True).stdout
    return sum(int(l.split()[2], 16) for l in out.splitlines() if len(l.split()) >= 4 and l.split()[1] == '__text')


def undefined(paths):
    out = subprocess.run([str(NM), '-u', '--just-symbol-name'] + [str(p) for p in paths], capture_output=True, text=True).stdout
    return {l.strip() for l in out.splitlines() if l.strip() and not l.rstrip().endswith(':')}


def defined(*paths):
    out = subprocess.run([str(NM), '-g', '--defined-only', '--just-symbol-name'] + [str(p) for p in paths], capture_output=True, text=True).stdout
    return {l.strip() for l in out.splitlines() if l.strip() and not l.rstrip().endswith(':')}


def stubs(stub_dir, symbols):
    """Link stubs for the system libraries, one .tbd per library, from tools/ios/link_stubs.py (the app
    build's rules for which library exports a symbol). Returns the paths to give the linker."""
    sys.path.insert(0, str(ROOT / 'tools' / 'ios'))
    import link_stubs
    return link_stubs.write_tbds(Path(stub_dir), link_stubs.classify(symbols))


LINK = ['-dylib', '-arch', 'arm64', '-platform_version', 'ios', '17.0', '17.0']


def write_if_changed(path, data):
    """Keeps a file's modification time when it already holds `data`: what is built from it stays current."""
    if not (path.exists() and path.read_bytes() == data):
        path.write_bytes(data)
        return True
    return False


def newer(out, *inputs):
    """True if `out` exists and is newer than every input."""
    return out.exists() and all(out.stat().st_mtime > i.stat().st_mtime for i in inputs)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument('game'); ap.add_argument('lift')
    ap.add_argument('--jobs', type=int, default=4)
    ap.add_argument('--only', default='')
    ap.add_argument('--steps', default='tools,input,lift,runtime,compile,link')
    ap.add_argument('--sample', type=int, default=0)
    ap.add_argument('--mcpu', default='apple-m1')
    ap.add_argument('--target', default='arm64-apple-ios17.0')
    ap.add_argument('--per-unit', type=int, default=2000)
    ap.add_argument('--dist', default='', help='copy librt.dylib and every lib<stem>.dylib here, flat (for build_ipa.py --lift)')
    a = ap.parse_args()
    game, lift = Path(a.game).resolve(), Path(a.lift).resolve()
    for root in (game, ROOT):
        if lift == root or root in lift.parents or lift in root.parents:
            sys.exit('The lift directory must be separate from the game folder and the repository.')
    steps = a.steps.split(',')
    kernel32 = ctypes.windll.kernel32
    kernel32.GetCurrentProcess.restype = wintypes.HANDLE
    kernel32.SetPriorityClass(wintypes.HANDLE(kernel32.GetCurrentProcess()), 0x4000)   # below normal, inherited
    lift.mkdir(parents=True, exist_ok=True)
    options = {k: os.environ.get(k, '') for k in LIFT_OPTIONS}
    settings = lift / '.settings'
    if settings.exists():
        was = dict(l.split('=', 1) for l in settings.read_text().splitlines() if '=' in l)
        if any(was.get(k, '') != v for k, v in options.items()):
            sys.exit(f'{lift} was lifted with ' + ' '.join(f'{k}={was.get(k, "")}' for k in LIFT_OPTIONS)
                     + '; a lift with other options goes into its own folder.')
    if any(options.values()):
        log('lift options:', ' '.join(f'{k}={v}' for k, v in options.items() if v))
    (lift / 'input').mkdir(exist_ok=True); (lift / 'rt').mkdir(exist_ok=True)
    os.environ.setdefault('BAREMETAL_UPSCALER', '6')
    os.environ.setdefault('BAREMETAL_OUTPUT', '1280x720')
    os.environ['BAREMETAL_LIFT_JOBS'] = str(a.jobs)
    recomp, lift_input = TARGET_DIR / 'release' / 'baremetal-recomp.exe', TARGET_DIR / 'release' / 'lift_input.exe'
    images = sorted(list(game.glob('*.exe')) + list(game.glob('*.dll')), key=lambda p: (p.suffix.lower() != '.exe', p.name.lower()))
    only = {s.lower() for s in a.only.split(',') if s}
    images = [p for p in images if not only or p.stem.lower() in only]
    if not images:
        sys.exit(f'No input images in {game}')
    cflags = [f'--target={a.target}', '-O2', '-ffp-contract=off', f'-mcpu={a.mcpu}', '-mllvm', '-disable-machine-sink',
              '-mllvm', '-enable-misched=false', '-DRT_TSO', '-w', '-isysroot', str(SYSROOT)]
    if os.environ.get('BAREMETAL_LIFT_NEON_HELPERS', '1') != '0':
        cflags.append('-DRT_NEON_HELPERS')
    report_path = lift / 'build.json'
    report = json.loads(report_path.read_text()) if report_path.exists() else {}
    report.setdefault('units', {}); report.setdefault('images', {})
    report['cflags'] = cflags; report['jobs'] = a.jobs; report['options'] = options
    save = lambda: report_path.write_text(json.dumps(report, indent=1))

    if 'tools' in steps:
        log('build the lifter and lift_input')
        env = dict(os.environ, CARGO_TARGET_DIR=str(TARGET_DIR))
        must(['cargo', 'build', '--release', '--locked', '-j', a.jobs, '--manifest-path', ROOT / 'Cargo.toml', '-p', 'baremetal-recomp'], env=env)
        must(['cargo', 'build', '--release', '-j', a.jobs, '--manifest-path', ROOT / 'tools' / 'lift-win' / 'Cargo.toml'], env=env)

    stems, inputs = [], []
    for pe in images:
        stem = pe.stem.lower()
        stems.append(stem)
        if pe.suffix.lower() == '.exe':
            patched = lift / 'input' / pe.name
            if 'input' in steps:
                _, _, out = must([lift_input, pe, patched])
                print(''.join('  ' + l + '\n' for l in out.splitlines()), end='')
            pe = patched
        inputs.append(pe)
    settings.write_text(''.join(f'{k}={os.environ.get(k, "")}\n' for k in
                        ('BAREMETAL_OUTPUT', 'BAREMETAL_RENDER_SCALE', 'BAREMETAL_UPSCALER', 'BAREMETAL_NO_HANG_WATCHDOG') + LIFT_OPTIONS))

    if 'lift' in steps:
        for pe, stem in zip(inputs, stems):
            d = lift / stem
            d.mkdir(exist_ok=True)
            args = [recomp, 'lift-split', pe, d, a.per_unit]
            seeds = lift / 'runtime-seeds.txt'
            if seeds.exists():
                rvas = sorted({l.split()[1] for l in seeds.read_text().splitlines() if len(l.split()) >= 2 and l.split()[0] == stem})
                (d / 'seeds.txt').write_text('\n'.join(rvas) + '\n')
                args.append(d / 'seeds.txt')
            known = Path(str(pe) + '.known')
            if known.exists():
                args += ['--known', known]
            rc, wall, cpu, out = run(args)
            (d / 'lift.log').write_text(out)
            summary = [l for l in out.splitlines() if ' functions, ' in l]
            log(f'lift {stem}: {summary[-1] if summary else out[-200:]} ({wall:.0f} s)')
            if rc != 0:
                sys.exit(f'lift FAILED {stem} (see {d / "lift.log"})')
            (d / 'rt_host.c').unlink(missing_ok=True)   # only the shared runtime defines rt_host.c
            report['images'].setdefault(stem, {})['lift'] = summary[-1] if summary else ''
            report['images'][stem]['c_bytes'] = sum(f.stat().st_size for f in d.glob('*.c'))
        save()

    rt = lift / 'rt'
    if 'runtime' in steps:
        rt.mkdir(exist_ok=True)
        write_if_changed(rt / 'rt_host.c', (RUNTIME_SRC / 'rt_host.c').read_bytes())
        write_if_changed(rt / 'rt.h', (lift / stems[0] / 'rt.h').read_bytes())
        flags_changed = write_if_changed(rt / 'cflags.txt', ' '.join(cflags).encode())
        if flags_changed or not newer(rt / 'librt.dylib', rt / 'rt_host.c', rt / 'rt.h'):
            log('runtime')
            must([CLANG] + cflags + ['-DRT_MULTI', '-I', rt, '-c', rt / 'rt_host.c', '-o', rt / 'rt_host.o'])
            must([LLD] + LINK + ['-install_name', '@rpath/librt.dylib', '-o', rt / 'librt.dylib', rt / 'rt_host.o']
                 + stubs(rt / 'stubs', undefined([rt / 'rt_host.o'])))
        else:
            log('runtime: current')
        report['runtime'] = dict(bytes=(rt / 'librt.dylib').stat().st_size, code=text_size(rt / 'librt.dylib'))
        save()

    if 'compile' in steps:
        work = []
        for stem in stems:
            d = lift / stem
            units = sorted(d.glob('tu_*.c'))
            if a.sample:
                units = units[::a.sample]
            for c in units + ([] if a.sample else [d / 'table.c', d / 'rt_unit.c']):
                o = c.with_suffix('.o')
                if not (o.exists() and o.stat().st_mtime > c.stat().st_mtime and o.stat().st_mtime > (d / 'rt.h').stat().st_mtime):
                    work.append((stem, c, o))
        log(f'compile {len(work)} units with {a.jobs} jobs')
        t0 = time.perf_counter()
        failed = []

        def one(job):
            stem, c, o = job
            rc, wall, cpu, out = run([CLANG] + cflags + ['-I', c.parent, '-c', c, '-o', o])
            if rc != 0:
                o.unlink(missing_ok=True)
                failed.append((c, out))
                return
            report['units'][f'{stem}/{c.name}'] = dict(c_bytes=c.stat().st_size, cpu=round(cpu, 1), wall=round(wall, 1),
                                                       object=o.stat().st_size, code=text_size(o))

        with cf.ThreadPoolExecutor(a.jobs) as ex:
            for i, _ in enumerate(ex.map(one, work), 1):
                if i % 10 == 0 or i == len(work):
                    log(f'  {i}/{len(work)} units, {time.perf_counter() - t0:.0f} s')
                    save()
        save()
        if failed:
            for c, out in failed[:5]:
                print(f'COMPILE FAILED {c}\n{out}')
            sys.exit(f'{len(failed)} units failed')

    if 'link' in steps and not a.sample:
        for stem in stems:
            d = lift / stem
            objs = [c.with_suffix('.o') for c in sorted(d.glob('tu_*.c')) + [d / 'table.c', d / 'rt_unit.c']]
            missing = [o for o in objs if not o.exists()]
            if missing:
                sys.exit(f'{stem}: {len(missing)} objects are missing (compile first)')
            if newer(d / f'lib{stem}.dylib', rt / 'librt.dylib', *objs):
                continue                                    # nothing it is made of changed
            und = undefined(objs)
            # what neither the image's own objects nor the runtime define comes from the system
            system = und - defined(rt / 'librt.dylib') - defined(*objs)
            lst = d / 'objects.txt'
            lst.write_text('\n'.join(str(o) for o in objs) + '\n')
            rc, wall, cpu, out = run([LLD] + LINK + ['-install_name', f'@rpath/lib{stem}.dylib', '-o', d / f'lib{stem}.dylib',
                                                     '-filelist', lst, rt / 'librt.dylib'] + stubs(d / 'stubs', system))
            if rc != 0:
                sys.exit(f'link FAILED {stem}\n{out}')
            lib = d / f'lib{stem}.dylib'
            report['images'].setdefault(stem, {}).update(dylib=lib.stat().st_size, code=text_size(lib), link_wall=round(wall, 1),
                                                         link_cpu=round(cpu, 1), objects=sum(o.stat().st_size for o in objs))
            log(f'link {stem}: {lib.stat().st_size / (1 << 20):.1f} MB ({text_size(lib) / (1 << 20):.1f} MB code), {wall:.0f} s')
            save()
    if a.dist:
        # The form the app bundle takes (docs/history/port-start.md, shell conventions 3): one flat folder, librt.dylib and
        # lib<stem>.dylib, install names @rpath/<file>; `tools/ios/build_ipa.py --lift <this folder>`.
        dist = Path(a.dist).resolve()
        for root in (game, ROOT):
            if dist == root or root in dist.parents:
                sys.exit('The dist directory must be outside the game folder and the repository.')
        dist.mkdir(parents=True, exist_ok=True)
        total, copied = 0, 0
        for src in [rt / 'librt.dylib'] + [lift / stem / f'lib{stem}.dylib' for stem in stems]:
            if not src.exists():
                sys.exit(f'{src} is missing (link first)')
            dst = dist / src.name
            if not (newer(dst, src) and dst.stat().st_size == src.stat().st_size):
                dst.write_bytes(src.read_bytes())
                copied += 1
            total += src.stat().st_size
        log(f'dist: {len(stems) + 1} dylibs, {total / (1 << 20):.1f} MB in {dist} ({copied} copied)')
    log('done')


main()
