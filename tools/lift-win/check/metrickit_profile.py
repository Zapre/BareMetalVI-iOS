r"""Where the phone's CPU time goes, from the MetricKit CPU reports the app uploads beside its logs.

    python tools/lift-win/check/metrickit_profile.py <dirs> <report.json> [<report.json> ...] [--pcs]
    python tools/lift-win/check/metrickit_profile.py --self-test

A `metrickit-diagnostics-*.json` that holds `cpuExceptionDiagnostics` carries a sampled call tree of the whole
process (iOS writes one when the app used 90 s of CPU within a few minutes). Each frame names its binary by UUID
and an offset into its __TEXT segment. This script finds the binary by UUID among the Mach-O files in `<dirs>`
(`;`-separated folders: a dist folder of the lift, and a folder with the app's `BareMetal` executable taken from
the .ipa of the same build) and names each frame after the nearest symbol before it: a lifted function `_f_<rva>`,
a runtime function, or a host Rust function. Frames of binaries it cannot find keep `<name>+<offset>`.

Printed: the report's CPU and wall time; samples by binary; self samples by function (the leaf frames); inclusive
samples (a function counted once per sample however often it recurs); the callers of the top functions. With
`--pcs` (needs llvm-objdump: LIFT_LLVM or BAREMETAL_IOS_LLVM), each leaf sample in a lifted image is also
classed by the instruction at the sampled pc and the one before it: a barrier (`dmb`), an atomic, an acquire or
release access (`ldapr`, `stlr`), a plain load or store (with its base register), `yield`, or other. That says how
much of the lifted code's time is memory ordering and how much is register traffic.

Nothing from a game is written by this script; its output names addresses and counts. Keep it outside the repo
like the reports themselves.
"""
import bisect, collections, json, os, re, struct, subprocess, sys, tempfile
from pathlib import Path

LC_SEGMENT_64, LC_SYMTAB, LC_UUID = 0x19, 0x2, 0x1b
MH_MAGIC_64 = 0xfeedfacf


def load_commands(path):
    with open(path, 'rb') as f:
        hdr = f.read(32)
        if len(hdr) < 32 or struct.unpack_from('<I', hdr)[0] != MH_MAGIC_64:
            return None
        ncmds, sizecmds = struct.unpack_from('<II', hdr, 16)
        cmds = f.read(sizecmds)
    off, out = 0, []
    for _ in range(ncmds):
        cmd, size = struct.unpack_from('<II', cmds, off)
        out.append((cmd, cmds[off:off + size]))
        off += size
    return out


def macho_uuid(path):
    for cmd, body in load_commands(path) or []:
        if cmd == LC_UUID:
            u = body[8:24].hex().upper()
            return f'{u[:8]}-{u[8:12]}-{u[12:16]}-{u[16:20]}-{u[20:]}'
    return None


def macho_syms(path):
    """(offset from the start of __TEXT, name) of every defined symbol in section 1 (__text), sorted."""
    text_vm, symtab = 0, None
    for cmd, body in load_commands(path) or []:
        if cmd == LC_SEGMENT_64 and body[8:24].rstrip(b'\0') == b'__TEXT':
            text_vm = struct.unpack_from('<Q', body, 24)[0]
        elif cmd == LC_SYMTAB:
            symtab = struct.unpack_from('<IIII', body, 8)
    if not symtab:
        return []
    symoff, nsyms, stroff, strsize = symtab
    with open(path, 'rb') as f:
        f.seek(symoff); sy = f.read(nsyms * 16)
        f.seek(stroff); st = f.read(strsize)
    out = []
    for i in range(nsyms):
        strx, ntype, sect, _desc, val = struct.unpack_from('<IBBHQ', sy, i * 16)
        if ntype & 0xe0 or (ntype & 0x0e) != 0x0e or sect != 1:
            continue
        out.append((val - text_vm, st[strx:st.index(b'\0', strx)].decode('latin1')))
    out.sort()
    return out


class Symbols:
    def __init__(self, dirs):
        self.by_uuid, self.cache = {}, {}
        for d in dirs:
            for fn in sorted(os.listdir(d)):
                p = os.path.join(d, fn)
                if os.path.isfile(p) and (fn.endswith('.dylib') or '.' not in fn):
                    u = macho_uuid(p)
                    if u:
                        self.by_uuid.setdefault(u, (fn, p))

    def frame(self, fr):
        """(binary, function name, path or None, offset) of a MetricKit frame."""
        off = fr.get('offsetIntoBinaryTextSegment', 0)
        known = self.by_uuid.get(fr.get('binaryUUID'))
        if not known:
            b = fr.get('binaryName') or '?'
            return b, f'{b}+{off:#x}', None, off
        b, p = known
        if p not in self.cache:
            self.cache[p] = macho_syms(p)
        s = self.cache[p]
        i = bisect.bisect_right(s, (off, '\uffff')) - 1
        return b, (f'{b}:{s[i][1]}' if i >= 0 else f'{b}+{off:#x}'), p, off


def reports(paths):
    for j in paths:
        try:
            d = json.load(open(j, encoding='utf-8'))
        except (OSError, ValueError) as e:
            print(f'skipped {j}: {e}')
            continue
        for c in d.get('cpuExceptionDiagnostics', []):
            yield j, c


def profile(sym, paths):
    p = dict(self=collections.Counter(), incl=collections.Counter(), binary=collections.Counter(),
             edges=collections.Counter(), leaves=collections.Counter(), total=0, meta=[])

    def walk(fr, stack):
        b, nm, path, off = sym.frame(fr)
        kids = fr.get('subFrames', [])
        n = fr.get('sampleCount', 0)
        s = n - sum(k.get('sampleCount', 0) for k in kids)
        if s > 0:
            p['self'][nm] += s; p['binary'][b] += s; p['total'] += s
            if path:
                p['leaves'][(path, off)] += s
        if nm not in stack:
            p['incl'][nm] += n
        if stack:
            p['edges'][(stack[-1], nm)] += n
        for k in kids:
            walk(k, stack + [nm])

    for j, c in reports(paths):
        m = c.get('diagnosticMetaData', {})
        p['meta'].append((j, m.get('appBuildVersion'), m.get('totalCPUTime'), m.get('totalSampledTime')))
        for cs in c.get('callStackTree', {}).get('callStacks', []):
            for fr in cs.get('callStackRootFrames', []):
                walk(fr, [])
    return p


CLASSES = [('barrier', ('dmb', 'dsb')), ('atomic', ('ldadd', 'cas', 'swp', 'ldset', 'ldclr', 'ldeor')),
           ('acquire/release', ('ldapr', 'ldapur', 'stlr', 'stlur', 'ldar')), ('yield', ('yield',))]
LINE = re.compile(r'^\s*[0-9a-f]+:\s+(.*)$')


def objdump():
    llvm = Path(os.environ.get('LIFT_LLVM') or os.environ.get('BAREMETAL_IOS_LLVM', r'C:\Program Files\LLVM\bin'))
    return str(llvm / 'llvm-objdump.exe') if (llvm / 'llvm-objdump.exe').exists() else str(llvm / 'llvm-objdump')


def instructions(path, off, before=4):
    r = subprocess.run([objdump(), '-d', '--no-show-raw-insn', f'--start-address={off - 4 * before}',
                        f'--stop-address={off + 4}', path], capture_output=True, text=True).stdout
    return [m.group(1).split(';')[0].strip() for m in map(LINE.match, r.splitlines()) if m]


def classify(ins):
    """The class of a sample from the instruction at the pc and the one before it (a stalled instruction is often
    reported at the next pc)."""
    pc = ins[-1].split() if ins else ['?']
    prev = ins[-2].split() if len(ins) > 1 else ['?']
    for name, keys in CLASSES:
        if pc[0].startswith(keys) or prev[0].startswith(keys):
            return name, None
    for i in (ins[-1:] + ins[-2:-1]):
        m = re.match(r'(ld|st)\w*\s+[^\[]*\[(\w+)', i)
        if m:
            return ('plain load' if m.group(1) == 'ld' else 'plain store'), m.group(2)
    return 'other', None


def pcs(p, lifted=lambda path: 'librt' not in os.path.basename(path)):
    cls, base, total = collections.Counter(), collections.Counter(), 0
    for (path, off), n in p['leaves'].items():
        if not lifted(path):
            continue
        k, reg = classify(instructions(path, off))
        cls[k] += n; total += n
        if reg:
            base[reg] += n
    return cls, base, total


def show(p, top=40):
    for j, b, cpu, wall in p['meta']:
        print(f'report {os.path.basename(j)}: build {b}, CPU {cpu} in {wall}')
    t = p['total'] or 1
    print(f'samples {p["total"]}')
    print('== by binary (self)')
    for k, n in p['binary'].most_common(20):
        print(f'{n:7d} {100 * n / t:5.1f}% {k}')
    print('== by function (self)')
    for k, n in p['self'].most_common(top):
        print(f'{n:7d} {100 * n / t:5.1f}% {k}')
    print('== by function (inclusive)')
    for k, n in p['incl'].most_common(top):
        print(f'{n:7d} {100 * n / t:5.1f}% {k}')
    print('== callers of the top functions (self)')
    for k, _ in p['self'].most_common(12):
        cs = sorted(((n, a) for (a, b), n in p['edges'].items() if b == k), reverse=True)[:5]
        print(f'{k} <- ' + ', '.join(f'{a} {n}' for n, a in cs))


def self_test():
    """A dylib of two functions built here (nothing from a game), a report written for it, and the counts."""
    llvm = Path(os.environ.get('LIFT_LLVM') or os.environ.get('BAREMETAL_IOS_LLVM', r'C:\Program Files\LLVM\bin'))
    clang, lld = llvm / 'clang.exe', llvm / 'ld64.lld.exe'
    if not clang.exists():
        clang, lld = llvm / 'clang', llvm / 'ld64.lld'
    bad = 0
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        (tmp / 'u.c').write_text(
            'long f_1000(long *p) { long s = 0; for (int i = 0; i < 64; i++) s += p[i]; return s; }\n'
            'long f_2000(long *p) { __atomic_thread_fence(__ATOMIC_SEQ_CST); return f_1000(p) + *p; }\n')
        subprocess.run([str(clang), '--target=arm64-apple-ios17.0', '-O1', '-fno-unroll-loops', '-c',
                        str(tmp / 'u.c'), '-o', str(tmp / 'u.o')], check=True)
        subprocess.run([str(lld), '-dylib', '-arch', 'arm64', '-platform_version', 'ios', '17.0', '17.0',
                        '-install_name', '@rpath/libtest.dylib', str(tmp / 'u.o'), '-o', str(tmp / 'libtest.dylib')],
                       check=True)
        lib = str(tmp / 'libtest.dylib')
        uuid, syms = macho_uuid(lib), dict((n, o) for o, n in macho_syms(lib))
        if not uuid or '_f_1000' not in syms or '_f_2000' not in syms:
            print(f'FAIL: dylib reading: uuid {uuid}, symbols {sorted(syms)}'); return 1
        f1, f2 = syms['_f_1000'], syms['_f_2000']
        dmb = next(o for o in range(f2, f2 + 64, 4) if any(i.startswith('dmb') for i in instructions(lib, o, 0)))
        ret = next(o for o in range(dmb + 8, f2 + 256, 4) if any(i.startswith('ret') for i in instructions(lib, o, 0)))

        def fr(off, n, kids=(), uuid=uuid, name=None):
            d = {'binaryUUID': uuid, 'offsetIntoBinaryTextSegment': off, 'sampleCount': n, 'subFrames': list(kids)}
            if name:
                d['binaryName'] = name
            return d

        # root (another binary) 10 > f_2000 10 (at its ret) > { f_1000 6 (leaf at f_1000+4), f_2000 again 2 (leaf on the
        # instruction after its dmb) }: f_2000 self 2 + 2.
        tree = fr(0x1234, 10, [fr(ret, 10, [fr(f1 + 4, 6), fr(dmb + 4, 2), ])], uuid='00000000-0000', name='host')
        rep = {'cpuExceptionDiagnostics': [{'diagnosticMetaData': {'appBuildVersion': 't', 'totalCPUTime': '90 sec',
               'totalSampledTime': '100 sec'}, 'callStackTree': {'callStacks': [{'callStackRootFrames': [tree]}]}}]}
        (tmp / 'r.json').write_text(json.dumps(rep))
        p = profile(Symbols([str(tmp)]), [str(tmp / 'r.json')])
        want = {'libtest.dylib:_f_1000': 6, 'libtest.dylib:_f_2000': 4}
        got = {k: p['self'][k] for k in want}
        if got != want or p['total'] != 10 or p['self']['host+0x1234'] != 0:
            print(f'FAIL: self samples {dict(p["self"])}'); bad += 1
        if p['incl']['libtest.dylib:_f_2000'] != 10 or p['incl']['host+0x1234'] != 10:
            print(f'FAIL: inclusive {dict(p["incl"])}'); bad += 1
        if p['edges'][('libtest.dylib:_f_2000', 'libtest.dylib:_f_1000')] != 6:
            print(f'FAIL: edges {dict(p["edges"])}'); bad += 1
        cls, _base, total = pcs(p)
        if total != 10 or cls['barrier'] != 2:
            print(f'FAIL: pc classes {dict(cls)} of {total}'); bad += 1
        if classify(['ldr x8, [x0, #0x8]']) != ('plain load', 'x0') or classify(['stp q0, q1, [sp]']) != ('plain store', 'sp'):
            print('FAIL: classify'); bad += 1
    print('self-test: ' + ('FAILED' if bad else 'ok (dylib symbols and UUID, self, inclusive, callers, pc classes)'))
    return 1 if bad else 0


def main():
    a = sys.argv[1:]
    if a[:1] == ['--self-test']:
        return self_test()
    want_pcs = '--pcs' in a
    a = [x for x in a if x != '--pcs']
    if len(a) < 2:
        print(__doc__); return 2
    p = profile(Symbols(a[0].split(';')), a[1:])
    show(p)
    if want_pcs:
        cls, base, total = pcs(p)
        print(f'== leaf samples in lifted images, by instruction at the pc ({total})')
        for k, n in cls.most_common():
            print(f'{n:7d} {100 * n / (total or 1):5.1f}% {k}')
        print('   plain accesses by base register: ' + ', '.join(f'{r} {n}' for r, n in base.most_common(8)))
    return 0


if __name__ == '__main__':
    sys.exit(main())
