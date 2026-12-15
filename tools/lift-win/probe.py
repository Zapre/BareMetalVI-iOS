r"""A built lift with an entry probe in a few lifted functions, into a dist folder of its own. Only the units that
define those functions are compiled again; no unit is lifted again, and the lift, the base dist folder and the
folders it was built from are read and never written.

    python tools/lift-win/probe.py <lift dir> <base dist dir> <work dir> <out dist dir> --rva [<image>:]<rva>,...
                                   [--overlay <variant work>\build] [--base-build <recompile.py work dir>]

--rva lists the functions (hex, f_<rva>); <image> (the dylib's stem, e.g. game_scarlett_master) is needed only when
the rva names a function in more than one image. --overlay is the `build` folder of a variant.py run, and
--base-build the work folder of a recompile.py run (e.g. the -DRT_LOCK_FENCE one): the base dist folder is then the
one that run made, and the probed units are compiled with its flags.

At run time BAREMETAL_PROBE says what each probe logs (crates/baremetal-recomp/src/rt.h, the block between
`RT_PROBE begin` and `end`); unset, nothing. What the tool does, stopping at the first step that does not hold:

 1. Finds the unit that defines each function (the overlay's copy of a unit before the lift's).
 2. Control: the base's objects of each image it changes, linked here, must give that image of the base dist
    folder byte for byte.
 3. Writes each such unit to <work>/<image>/ with the block after `#include "rt.h"` and RT_PROBE_ENTRY(<rva>)
    at the entry of each listed function (before its prologue), and compiles it with the base's flags and -DRT_PROBE.
 4. Compares the new object with the base's function by function: every function but the listed ones and the
    probe's own must be the same instruction for instruction, and each listed one must call rt_probe_hit.
 5. Links the images; <out dist> gets them and every other file of the base dist folder.
 6. <work>/report.txt: the units, the functions changed, and the SHA-256 of every file in both dist folders.

The work folder holds code made from the game: outside the repository and the game folder, like the lift.
"""
import argparse, json, re, shutil, sys, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
sys.path.insert(0, str(HERE / 'check'))
sys.path.insert(0, str(ROOT / 'tools' / 'ios'))
import fence_cmp  # noqa: E402  (function-by-function disassembly)

REPORT = []


def note(line=''):
    REPORT.append(line)
    print(line, flush=True)


def block_text():
    rt_h = (ROOT / 'crates' / 'baremetal-recomp' / 'src' / 'rt.h').read_text()
    m = re.search(r'/\* RT_PROBE begin \*/\n.*?/\* RT_PROBE end \*/\n', rt_h, re.S)
    if not m:
        sys.exit('rt.h has no RT_PROBE block.')
    return m.group(0)


INCLUDE = re.compile(rb'^#include "rt\.h"[ \t]*\r?\n', re.M)


def head(rva):
    return re.compile(rb'^void f_%x\(Cpu \*c\) \{ (?=FUNC_PROLOGUE(?:_Y)?\(\);)' % rva, re.M)


def probed_source(text, rvas, block):
    """The unit's text with the block after its `#include "rt.h"` and a probe after each listed prologue."""
    m = INCLUDE.search(text)
    if not m:
        raise ValueError('the unit has no #include "rt.h" line')
    out = text[:m.end()] + b'#ifndef RT_PROBE\n#define RT_PROBE 1\n#endif\n' + block.encode() + text[m.end():]
    for rva in rvas:
        out, n = head(rva).subn(lambda mm: mm.group(0) + b'RT_PROBE_ENTRY(0x%xull); ' % rva, out)
        if n != 1:
            raise ValueError(f'f_{rva:x} is defined {n} times in the unit')
    return out


def changed_functions(base_o, new_o):
    """(names whose code differs, names only in one of the two objects), addresses dropped."""
    a, b = fence_cmp.functions(base_o), fence_cmp.functions(new_o)
    # A constant-pool label is numbered by its function's place in the unit (lCPI<n>_<k>): the probe's functions
    # come before the lifted ones, so every later function's labels are renumbered without its code changing.
    pool = re.compile(r'\b([lL]CPI)\d+_(\d+)')
    norm = lambda ins: [(mn, ops, tuple(pool.sub(r'\1_\2', r) for r in rel)) for mn, ops, rel in fence_cmp.normal(ins)]
    differ = {n for n in a.keys() & b.keys() if norm(a[n]) != norm(b[n])}
    return differ, a.keys() ^ b.keys(), b


def calls_probe(ins):
    """Whether a disassembled function (fence_cmp.functions) calls rt_probe_hit."""
    return any(i[1] in ('bl', 'b', 'call', 'jmp') and any('rt_probe_hit' in r for r in i[3]) or 'rt_probe_hit' in i[2]
               for i in ins)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    for name in ('lift', 'dist', 'work', 'out'):
        ap.add_argument(name)
    ap.add_argument('--rva', required=True, help='[<image>:]<rva>,... (hex)')
    ap.add_argument('--overlay', help="the build folder of a variant.py run whose units replace the lift's")
    ap.add_argument('--base-build', help='the work folder of the recompile.py run that made the base dist folder')
    a = ap.parse_args()
    lift, dist, work, out = (Path(p).resolve() for p in (a.lift, a.dist, a.work, a.out))
    overlay = Path(a.overlay).resolve() if a.overlay else None
    base_build = Path(a.base_build).resolve() if a.base_build else None
    for d in (work, out):
        for root in (ROOT, lift, dist) + tuple(x for x in (overlay, base_build) if x):
            if d == root or root in d.parents:
                sys.exit(f'{d} must be outside the repository, the lift, the base dist folder and the folders it was built from.')
    if out.exists() and any(out.iterdir()):
        sys.exit(f'{out} is not empty.')
    sys.path.insert(0, str(HERE))
    import recompile  # noqa: E402  (its helpers; importing it runs nothing but definitions)
    k32 = recompile.ctypes.windll.kernel32
    k32.GetCurrentProcess.restype = recompile.wintypes.HANDLE
    k32.SetPriorityClass(recompile.wintypes.HANDLE(k32.GetCurrentProcess()), 0x4000)   # below normal, inherited

    build = json.loads((lift / 'build.json').read_text())
    cflags = json.loads((base_build / 'build.json').read_text())['cflags'] if base_build else build['cflags']
    wanted = {}
    for item in a.rva.replace(' ', ',').split(','):
        if not item:
            continue
        stem, _, rva = item.rpartition(':')
        if stem and stem not in build['images']:
            sys.exit(f'{stem} is not an image of the lift.')
        wanted.setdefault(int(rva, 16), set()).add(stem or None)

    def source(stem, name):
        over = overlay / stem / name if overlay else None
        return over if over and over.exists() else lift / stem / name

    def base_objects(stem):
        for folder in (base_build, overlay):
            if folder and (folder / stem / 'objects.txt').exists():
                return [Path(l) for l in (folder / stem / 'objects.txt').read_text().splitlines() if l.strip()]
        return [source(stem, c.name).with_suffix('.o')
                for c in sorted((lift / stem).glob('tu_*.c')) + [lift / stem / 'table.c', lift / stem / 'rt_unit.c']]

    # Step 1: the units.
    t0 = time.perf_counter()
    found = {}                                   # (stem, unit name) -> [rva]
    for stem in sorted(build['images']):
        rvas = [r for r, stems in wanted.items() if None in stems or stem in stems]
        if not rvas:
            continue
        pattern = re.compile(rb'^void f_(%s)\(Cpu \*c\) \{ ' % b'|'.join(b'%x' % r for r in rvas), re.M)
        for c in sorted((lift / stem).glob('tu_*.c')):
            for m in pattern.finditer(source(stem, c.name).read_bytes()):
                found.setdefault((stem, c.name), []).append(int(m.group(1), 16))
    for rva, stems in wanted.items():
        where = [k for k, v in found.items() if rva in v and (None in stems or k[0] in stems)]
        if len(where) != 1:
            sys.exit(f'f_{rva:x}: defined in {len(where)} units ({", ".join("/".join(w) for w in where) or "none"}); '
                     'name the image as <image>:<rva>.' if where else f'f_{rva:x} is defined in no unit.')
    note(f'{lift} ({dist}) with an entry probe in ' + ', '.join(f'f_{r:x}' for r in sorted(wanted))
         + (f'; units of {overlay}' if overlay else '') + (f'; objects and flags of {base_build}' if base_build else ''))
    head_rev = recompile.subprocess.run(['git', '-C', str(ROOT), 'rev-parse', 'HEAD'], capture_output=True, text=True).stdout.strip()
    block = block_text()
    note(f'repository at {head_rev}; RT_PROBE block {recompile.hashlib.sha256(block.encode()).hexdigest()[:16]}')
    note('compile flags: ' + ' '.join(cflags + ['-DRT_PROBE']))
    for (stem, name), rvas in sorted(found.items()):
        note(f'step 1: {stem}/{name} defines ' + ', '.join(f'f_{r:x}' for r in rvas) + f' ({time.perf_counter() - t0:.0f} s)')

    rt = lift / 'rt' / 'librt.dylib'
    if not recompile.same(rt, dist / 'librt.dylib'):
        sys.exit("The base dist folder's librt.dylib is not the lift's.")
    work.mkdir(parents=True, exist_ok=True)

    def link(stem, objects, folder, tag):
        folder.mkdir(parents=True, exist_ok=True)
        system = recompile.undefined(objects) - recompile.defined(rt) - recompile.defined(*objects)
        import link_stubs
        tbds = link_stubs.write_tbds(folder / 'stubs', link_stubs.classify(system))
        lst = folder / 'objects.txt'
        lst.write_text('\n'.join(str(o) for o in objects) + '\n')
        lib = folder / f'lib{stem}.dylib'
        recompile.log(f'{tag} link {stem}')
        recompile.must([recompile.LLD] + recompile.LINK + ['-install_name', f'@rpath/lib{stem}.dylib', '-o', lib,
                                                            '-filelist', lst, rt] + tbds)
        return lib

    stems = sorted({s for s, _ in found})
    objects = {s: base_objects(s) for s in stems}

    # Step 2: control.
    for stem in stems:
        lib = link(stem, objects[stem], work / 'control' / stem, 'control')
        if not recompile.same(lib, dist / lib.name):
            sys.exit(f"step 2: the base's objects, linked here, are not {dist / lib.name}.")
        note(f"step 2: the base's objects, linked here, give {lib.name} byte for byte ({recompile.sha(lib)[:16]})")
        lib.unlink()

    # Steps 3 and 4: the probed units.
    ok = True
    for (stem, name), rvas in sorted(found.items()):
        base_o = next((o for o in objects[stem] if o.name == Path(name).with_suffix('.o').name), None)
        if base_o is None:
            sys.exit(f'step 3: no object of {name} among the base objects of {stem}.')
        (work / stem).mkdir(parents=True, exist_ok=True)
        src = work / stem / name
        src.write_bytes(probed_source(source(stem, name).read_bytes(), rvas, block))
        new_o = src.with_suffix('.o')
        recompile.log(f'compile {stem}/{name}')
        rc, wall, cpu, text = recompile.run([recompile.CLANG] + cflags + ['-DRT_PROBE', '-I', lift / stem, '-c', src, '-o', new_o])
        if rc != 0:
            sys.exit(f'step 3: {src} failed to compile:\n{text}')
        note(f'step 3: {stem}/{name} compiled ({cpu:.0f} CPU s, {wall:.0f} s; code {recompile.text_size(base_o)} -> '
             f'{recompile.text_size(new_o)} bytes)')
        differ, only, funcs = changed_functions(base_o, new_o)
        listed = {f'_f_{r:x}' for r in rvas}
        own = {n for n in only if n.startswith('_rt_probe')}
        stray = (differ - listed) | (only - own)
        calls = {n for n in listed if calls_probe(funcs.get(n, []))}
        note(f'step 4: {stem}/{name}: {len(funcs)} functions; changed {sorted(differ)}; added {sorted(own)}; '
             f'calling rt_probe_hit {sorted(calls)}')
        if stray or calls != listed:
            ok = False
            note(f'step 4: FAILED: other functions changed {sorted(stray)}, or a listed one does not call the probe '
                 f'{sorted(listed - calls)}')
        objects[stem] = [new_o if o == base_o else o for o in objects[stem]]
    if not ok:
        sys.exit('step 4 failed.')

    # Step 5: link and fill the dist folder.
    out.mkdir(parents=True, exist_ok=True)
    libs = {f'lib{s}.dylib': link(s, objects[s], work / s, 'new') for s in stems}
    note()
    note(f'step 5: {out}')
    for f in sorted(dist.iterdir()):
        dst = out / f.name
        shutil.copyfile(libs.get(f.name, f), dst)
        note(f'{f.name:44} {f.stat().st_size:12} {dst.stat().st_size:12}  {recompile.sha(f)[:32]} / {recompile.sha(dst)[:32]}'
             + ('  same' if recompile.same(f, dst) else ''))
    (work / 'report.txt').write_text('\n'.join(REPORT) + '\n')
    recompile.log(f'done; the report is {work / "report.txt"}')


if __name__ == '__main__':
    main()
