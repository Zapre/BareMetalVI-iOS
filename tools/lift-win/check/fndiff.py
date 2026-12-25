r"""Differential test of single lifted functions against the original x86-64 code, on this PC (x86-64 Windows).

    python tools/lift-win/check/fndiff.py <lift dir> <work dir> <function> [<function> ...]
                                          [--stem game_scarlett_master] [--cases 400] [--seed 1] [--timeout 300]
                                          [--define RT_TSO --define RT_LOCK_FENCE] [--include <header>]

A <function> is `<rva hex>` or `<rva hex>@<global rva hex>:<len hex>,...`: global ranges of the image the cases
fill with random words besides the arguments (a function that starts from a global structure).

For each function:
1. Its direct-call closure is taken from the lift's units (the bodies of the function and of every function it
   calls directly, transitively) into one file, with a dispatch table of just those, so an indirect call to one of
   them dispatches and any other target, or an import, comes back as "call <address>" from the runtime's fallback.
2. fndiff_driver.c is built twice: as the original (it calls the image's x86 code at its address) and lifted
   (-DLIFTED, the closure, the runtime from crates/baremetal-recomp/src with tests/win-compat), with the lift's own
   rt.h and the given defines (the build flags the phone build used, e.g. RT_TSO and RT_LOCK_FENCE).
3. Both run the same cases (fndiff_driver.c says what a case is) on the image laid out at its preferred base, and
   their lines are compared. A line that differs is a case where the lifted code did something the x86 code did
   not: a lift bug, unless it is one of the known differences listed in the report (a call the original made into
   code outside the closure, which the lifted build reports as a call; reads of the process's own TEB/TLS).

Nothing of the image is written into the repository; the work folder holds the image and the closure's C.
"""
import argparse, hashlib, os, re, shutil, struct, subprocess, sys, time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
RECOMP = ROOT / 'crates' / 'baremetal-recomp'
CLANG = os.environ.get('BAREMETAL_TEST_CLANG') or os.path.join(os.environ.get('BAREMETAL_IOS_LLVM', r'C:\Program Files\LLVM\bin'), 'clang.exe')
DEF = re.compile(r'^(?:__attribute__\(\(noinline\)\) )?(?:static )?void f_([0-9a-f]+)\(Cpu \*c\) \{')
CALL = re.compile(r'\bf_([0-9a-f]+)\(c\)')


def flat_image(exe: Path, out: Path, iat_out: Path):
    """The image laid out by RVA as the loader maps it (no relocation), and its IAT slots' RVAs."""
    d = exe.read_bytes()
    pe = struct.unpack_from('<I', d, 0x3c)[0]
    nsec, optsz = struct.unpack_from('<H', d, pe + 6)[0], struct.unpack_from('<H', d, pe + 20)[0]
    opt = pe + 24
    if struct.unpack_from('<H', d, opt)[0] != 0x20b:
        sys.exit('not a PE32+ image')
    size, hdrs = struct.unpack_from('<II', d, opt + 56)
    img = bytearray(size)
    img[:hdrs] = d[:hdrs]
    secs = []
    for i in range(nsec):
        s = opt + optsz + 40 * i
        vsize, va, rawsize, raw = struct.unpack_from('<IIII', d, s + 8)
        n = min(rawsize, max(vsize, rawsize))
        img[va:va + n] = d[raw:raw + n]
        secs.append((va, vsize))
    out.write_bytes(img)
    imp_rva = struct.unpack_from('<I', img, opt + 112 + 8)[0]
    slots = []
    at = imp_rva
    while imp_rva:
        oft, _, _, name, ft = struct.unpack_from('<IIIII', img, at)
        if not (oft or name or ft):
            break
        src = oft or ft
        k = 0
        while struct.unpack_from('<Q', img, src + 8 * k)[0]:
            slots.append(ft + 8 * k)
            k += 1
        at += 20
    iat_out.write_text(''.join(f'{s:x}\n' for s in slots))
    return size, len(slots)


def index_bodies(stem_dir: Path):
    body = {}
    for f in sorted(stem_dir.glob('tu_*.c')):
        cur, lines = None, []
        for line in open(f, encoding='utf-8', errors='replace'):
            m = DEF.match(line)
            if m:
                if cur is not None:
                    body[cur] = ''.join(lines)
                cur, lines = m.group(1), [line]
            elif cur is not None:
                lines.append(line)
        if cur is not None:
            body[cur] = ''.join(lines)
    return body


def closure(body, name):
    seen, todo = set(), [name]
    while todo:
        n = todo.pop()
        if n in seen or n not in body:
            continue
        seen.add(n)
        todo.extend(set(CALL.findall(body[n])) - seen)
    return seen


def norm(line):
    """A case's line as compared: a fault without its access kind. An x86 read-modify-write instruction (add to
    memory, inc, a locked op) faults as a write; its lifted C loads first and faults as a read, at the same address."""
    p = line.split(' ')
    if len(p) > 3 and p[1] == 'fault':
        del p[3]
        # A call to a non-canonical address faults on x86 with address -1; the lifted runtime reports the call.
        # A load through a non-canonical pointer is a general-protection fault, which Windows reports as an access
        # violation at -1 or, for some instructions, with access 3 at 0: both are the same.
        if p[3] in ('ffffffffffffffff',) or (p[3] == '0' and line.split(' ')[3] == '3'):
            p[1:4] = ['call', 'noncanonical']
    elif len(p) > 2 and p[1] == 'call' and int(p[2], 16) >= 1 << 47:
        p[2] = 'noncanonical'
    return ' '.join(p)


def run(cmd, **kw):
    p = subprocess.run([str(c) for c in cmd], capture_output=True, text=True, **kw)
    if p.returncode:
        sys.exit(f'FAILED: {" ".join(map(str, cmd))}\n{p.stdout[-3000:]}{p.stderr[-3000:]}')
    return p.stdout


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument('lift')
    ap.add_argument('work')
    ap.add_argument('functions', nargs='+')
    ap.add_argument('--stem', default='game_scarlett_master')
    ap.add_argument('--cases', type=int, default=400)
    ap.add_argument('--seed', type=int, default=1)
    ap.add_argument('--timeout', type=int, default=300, help='ms a case may run')
    ap.add_argument('--define', action='append', default=[])
    ap.add_argument('--include', action='append', default=[], help='a header -include\'d by the lifted units')
    ap.add_argument('--show', type=int, default=5, help='differing cases shown per function')
    a = ap.parse_args()
    lift, work = Path(a.lift), Path(a.work)
    stem = lift / a.stem
    work.mkdir(parents=True, exist_ok=True)
    exe = lift / 'input' / f'{a.stem}.exe'
    image, iat = work / 'image.bin', work / 'iat.txt'
    if not image.exists():
        size, slots = flat_image(exe, image, iat)
        print(f'image: {exe} laid out by RVA, {size >> 20} MiB, {slots} IAT slots')
    rtdir = work / 'rt'
    rtdir.mkdir(exist_ok=True)
    for h in (RECOMP / 'src').glob('*.h'):
        shutil.copyfile(h, rtdir / h.name)
    shutil.copyfile(RECOMP / 'src' / 'rt_host.c', rtdir / 'rt_host.c')
    compat = RECOMP / 'tests' / 'win-compat'
    base = ['--target=x86_64-pc-windows-msvc', '-w', '-D_CRT_SECURE_NO_WARNINGS', '-isystem', compat]
    lifted_flags = base + ['-O2', '-ffp-contract=off', '-mcx16', '-msse4.1', '-mf16c', '-DLIFTED'] + [f'-D{d}' for d in a.define]
    for h in a.include:
        lifted_flags += ['-include', h]
    rt_obj = rtdir / 'rt_host.obj'
    if not rt_obj.exists():
        run([CLANG] + base + ['-O2', '-mcx16', '-msse4.1', '-mf16c', '-DLIFTED', '-Drt_trap=rt_trap_host', '-I', rtdir, '-c', rtdir / 'rt_host.c', '-o', rt_obj])
        run([CLANG] + base + ['-O2', '-c', compat / 'win_compat.c', '-o', rtdir / 'win_compat.obj'])
    table_id = [l for l in open(stem / 'table.c', encoding='utf-8') if l.startswith('const RtImageId rt_image_id')]
    t0 = time.time()
    body = index_bodies(stem)
    print(f'{len(body)} lifted functions indexed in {time.time() - t0:.0f} s')
    driver = Path(__file__).with_name('fndiff_driver.c')
    summary = []
    for spec in a.functions:
        rva_s, _, glob = spec.partition('@')
        name = f'{int(rva_s, 16):x}'
        globs = [g for g in glob.split(',') if g]
        fd = work / f'f_{name}'
        fd.mkdir(exist_ok=True)
        shutil.copyfile(stem / 'rt.h', fd / 'rt.h')
        fns = closure(body, name)
        if name not in fns:
            summary.append(f'f_{name}: not a lifted function in {stem}')
            continue
        protos = ''.join(f'void f_{n}(Cpu *c);\n' for n in sorted(fns))
        # The arm64 spin hint the lifter writes for `pause`, as this PC's own.
        text = ''.join(body[n] for n in sorted(fns)).replace('__asm__ volatile("yield" ::: "memory");', '__asm__ volatile("pause" ::: "memory");')
        (fd / 'fns.c').write_text('#define IMAGE_BASE 0x140000000ull\n#include "rt.h"\n' + protos + text)
        entries = ''.join(f'  {{ 0x{n}, f_{n}, 0 }},\n' for n in sorted(fns, key=lambda n: int(n, 16)))
        (fd / 'table.c').write_text('#define IMAGE_BASE 0x140000000ull\n#include "rt.h"\n' + protos
                                    + f'const RtEntry rt_table[] = {{\n{entries}}};\nconst unsigned rt_table_n = {len(fns)};\n'
                                    + ''.join(table_id))
        orig, lifted = fd / 'orig.exe', fd / 'lifted.exe'
        run([CLANG] + base + ['-O1', '-I', fd, driver, '-o', orig])
        objs = []
        for src in ('fns.c', 'table.c'):
            o = fd / src.replace('.c', '.obj')
            run([CLANG] + lifted_flags + ['-I', fd, '-c', fd / src, '-o', o])
            objs.append(o)
        o = fd / 'driver.obj'
        run([CLANG] + lifted_flags + ['-I', fd, '-c', driver, '-o', o])
        run([CLANG, '--target=x86_64-pc-windows-msvc', o] + objs + [rt_obj, rtdir / 'win_compat.obj', '-o', lifted])
        args = [image, iat, name, a.cases, a.seed, a.timeout] + globs
        t1 = time.time()
        out_o = run([orig] + args).splitlines()
        again_o = run([orig] + args).splitlines()
        t2 = time.time()
        out_l = run([lifted] + args).splitlines()
        again_l = run([lifted] + args).splitlines()
        t3 = time.time()
        # A case whose two runs of one build differ depends on more than its inputs: memory outside the arena and
        # the image (an address the process happens to have mapped or not), or timing. It is left out.
        unstable = {i for i, (x, y) in enumerate(zip(out_o, again_o)) if norm(x) != norm(y)}
        unstable |= {i for i, (x, y) in enumerate(zip(out_l, again_l)) if norm(x) != norm(y)}
        (fd / 'orig.txt').write_text('\n'.join(out_o) + '\n')
        (fd / 'lifted.txt').write_text('\n'.join(out_l) + '\n')
        kinds = {}
        for line in out_o:
            k = line.split(' ', 2)[1]
            kinds[k] = kinds.get(k, 0) + 1
        diff = [(x, y) for i, (x, y) in enumerate(zip(out_o, out_l)) if i not in unstable and norm(x) != norm(y)]
        if len(out_o) != len(out_l):
            diff.append((f'{len(out_o)} lines', f'{len(out_l)} lines'))
        # A call the original made into the image outside the closure runs on there; the lifted build stops.
        outside = [d for d in diff if d[1].split(' ', 2)[1] == 'call' and 0x140000000 <= int(d[1].split()[2], 16) < 0x150000000]
        # A fault at an address outside the arena and the image (and not -1): memory the process happens to have
        # mapped or not there (its heap, its own image), which differs between the two programs.
        def stray(line):
            q = line.split(' ')
            if len(q) > 4 and q[1] == 'fault':
                at = int(q[4], 16)
                return at != (1 << 64) - 1 and not (0x10000000 <= at < 0x10400000 or 0x140000000 <= at < 0x150000000)
            return False
        env = [d for d in diff if d not in outside and (stray(d[0]) or stray(d[1]))]
        real = [d for d in diff if d not in outside and d not in env]
        line = (f'f_{name}: closure {len(fns)} functions; {len(out_o)} cases {kinds}, {len(unstable)} unstable; differ {len(diff)} '
                f'({len(outside)} where the lifted build left the closure, {len(env)} faults outside the arena and the image, {len(real)} other); '
                f'original {t2 - t1:.1f} s, lifted {t3 - t2:.1f} s')
        summary.append(line)
        print(line)
        for x, y in real[:a.show]:
            print('   original:', x[:400])
            print('   lifted:  ', y[:400])
    print('\n'.join(['', 'summary:'] + summary))


if __name__ == '__main__':
    main()
