r"""Bench kit for lift options: small self-contained images of lifted title code, one per option set, that
the app's Checks stage (and this PC) can run to compare speed and to check results.

Each variant is a few units of the main executable's lift (the same functions in every variant), built
as a single image with the runtime inside it (rt_host.c without RT_MULTI), so variants with different
runtime headers can sit in one process: `libbench_<variant>.dylib` exports rt_init, rt_call_guest,
rt_thread_init, bench_call, bench_cases, bench_n, bench_image_size. The cases are functions the lifter's C shows to be self-contained:
no indirect call, no write to a global, no gs:, no loop, no division, direct calls only to other such
functions.
`lift_bench.rs` runs each case on a block of scratch memory and hashes the result.

    python make_bench.py select                 pick the candidate functions (from the default lift's C)
    python make_bench.py ref                    build bench_ref_<variant>.dll for x86-64 Windows (the PC's check)
    python make_bench.py expect RECORD.txt      keep the cases with one result at every placement; write expected hashes
    python make_bench.py ios                    build libbench_<variant>.dylib for arm64 iOS into <work>\dist

Inputs: BENCH_LIFTS\<lift>\ (lift-split outputs of each option set, made by the options lifter),
each with its own rt.h and rt_host.c. Everything written is game-derived and stays under
BENCH_WORK; both default to folders under lift-bench\ in the current folder, which must not be the repository.
"""
import json, os, re, subprocess, sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
LLVM = Path(os.environ.get('LIFT_LLVM') or os.environ.get('BAREMETAL_IOS_LLVM', r'C:\Program Files\LLVM\bin'))
CLANG, LLD, NM = LLVM / 'clang.exe', LLVM / 'ld64.lld.exe', LLVM / 'llvm-nm.exe'
OPT = Path(os.environ.get('BENCH_LIFTS', 'lift-bench/opt'))
WORK = Path(os.environ.get('BENCH_WORK', 'lift-bench/work'))
WINCOMPAT = ROOT / 'crates' / 'baremetal-recomp' / 'tests' / 'win-compat'
UNITS = os.environ.get('BENCH_UNITS', 'tu_00050,tu_00100,tu_00200,tu_00250').split(',')
IOS = ['--target=arm64-apple-ios17.0', '-O2', '-ffp-contract=off', '-mllvm', '-disable-machine-sink', '-mllvm', '-enable-misched=false',
       '-w', '-isysroot', str(ROOT / 'tools' / 'ios' / 'sysroot'), '-DRT_NEON_HELPERS']
# name: (lift folder under OPT, extra clang flags for iOS)
VARIANTS = {
    'base':       ('base',    ['-mcpu=apple-m1', '-DRT_TSO']),            # what the phone runs today
    'abi':        ('abi',     ['-mcpu=apple-m1', '-DRT_TSO']),
    'write':      ('write',   ['-mcpu=apple-m1', '-DRT_TSO']),
    'abi_write':  ('aw',      ['-mcpu=apple-m1', '-DRT_TSO']),            # ABI_SPILL and WRITE_SPILL
    'all':        ('all',     ['-mcpu=apple-m1', '-DRT_TSO']),            # those two and TSO=relaxed
    'all_ah':     ('all',     ['-mcpu=apple-m1', '-DRT_TSO', '-DRT_FPCR_AH']),   # needs FEAT_AFP
    # clang's machine scheduler and machine sinking left on (the build line turns them off for compile time)
    'all_sched':  ('all',     ['-mcpu=apple-m1', '-DRT_TSO', 'SCHED']),
    'plain':      ('base',    ['-mcpu=apple-m1']),                         # no ordering at all: the bound, not an option
}
FUNC = re.compile(r'^(?:__attribute__\(\(noinline\)\) )?void (f_[0-9a-f]+)\(Cpu \*c\) \{', re.M)
ANY_F = re.compile(r'\b(fb?_[0-9a-f]+)\b')
CALL = re.compile(r'\b(f_[0-9a-f]+)\(c\)')
PUSH = re.compile(r'st64\(\(u8\*\)r4, \(u64\)H\(0x[0-9a-f]+ull\)\);')
LABEL = re.compile(r'^(L_[0-9a-f]+):;', re.M)
GOTO = re.compile(r'goto (L_[0-9a-f]+);')
BAD = ['rt_dispatch', 'gs_base', 'RT_DE', 'rt_cpuid', 'rt_xgetbv', 'rt_rdtsc', 'RtFrame', 'switch (', 'rt_import', '_setjmp']
GLOBAL_STORE = re.compile(r's?st\w*\(H\(')     # a store to one of the image's globals


def split_functions(src):
    starts = [(m.start(), m.group(1)) for m in FUNC.finditer(src)]
    out = {}
    for i, (s, name) in enumerate(starts):
        e = starts[i + 1][0] if i + 1 < len(starts) else len(src)
        # a landing-pad body (`static void fb_...`) that follows belongs to another function
        k = src.find('\nstatic void fb_', s, e)
        out[name] = src[s:e if k < 0 else k]
    return out


def select():
    funcs = {}
    for u in UNITS:
        funcs.update(split_functions((OPT / 'base' / f'{u}.c').read_text()))
    ok = {}
    for name, body in funcs.items():
        text = PUSH.sub('', body)                      # the return address a call pushes is not a global access
        # Reads of the image's constants are fine (the stand-in image is zeroed, the same everywhere); writes to
        # its globals and locked operations on them would carry state from one call to the next.
        if any(b in text for b in BAD) or GLOBAL_STORE.search(text) or ('__atomic_' in text and 'H(' in text):
            continue
        labels = {m.group(1): m.start() for m in LABEL.finditer(body)}
        if any(labels.get(g.group(1), 1 << 60) < g.start() for g in GOTO.finditer(body)):
            continue                                    # a jump back: a loop
        ok[name] = set(CALL.findall(body)) - {name}
    changed = True
    while changed:                                      # callees must be cases themselves
        changed = False
        for name in list(ok):
            if not ok[name] <= ok.keys():
                del ok[name]; changed = True
    trivial = [n for n in ok if re.sub(r'\s+', ' ', funcs[n]).startswith(f'void {n}(Cpu *c) {{ FUNC_PROLOGUE(); r4 += 8; SPILL(); return;')]
    cases = sorted(ok, key=lambda n: int(n[2:], 16))
    if not trivial:                                     # no empty function among them: the shortest case stands in
        trivial = sorted((n for n in cases if not ok[n]), key=lambda n: len(funcs[n]))
    WORK.mkdir(parents=True, exist_ok=True)
    info = dict(units=UNITS, functions=len(funcs), cases=cases, baseline=trivial[:1],
                with_calls=sum(1 for n in cases if ok[n]), lines={n: funcs[n].count('\n') for n in cases})
    (WORK / 'select.json').write_text(json.dumps(info))
    print(f'{len(funcs)} functions in {len(UNITS)} units; {len(cases)} candidate cases ({info["with_calls"]} with direct calls), '
          f'baseline {trivial[:1]}, {sum(info["lines"].values())} lines of lifted C in them')


GUARD = r"""
/* One call of a case with faults caught: a case that faults or traps on this machine's placement of the guest
 * memory is reported (the signal's number in *fault), and the runtime's thread state is put back as it was. The
 * handlers are in place only for the length of the call; a fault of another thread meanwhile goes to the handler
 * that was there. On Windows the PC's recorder runs the cases in child processes instead. */
#ifdef _WIN32
__attribute__((visibility("default"))) u64 bench_call(u64 target, const u64 *args, u32 n, u32 fmask, u64 *xmm0, int *fault) {
  *fault = 0;
  return rt_call_guest(target, args, n, fmask, xmm0);
}
#else
static __thread sigjmp_buf bench_jb;
static __thread volatile int bench_armed;
static struct sigaction bench_old[32];
static const int bench_sigs[] = { SIGSEGV, SIGBUS, SIGILL, SIGFPE, SIGTRAP, SIGABRT };
static void bench_fault(int sig, siginfo_t *si, void *uc) {
  (void)si; (void)uc;
  if (bench_armed) { bench_armed = 0; siglongjmp(bench_jb, sig); }
  sigaction(sig, &bench_old[sig], 0); /* not a case of this thread: the instruction runs again under the old handler */
}
__attribute__((visibility("default"))) u64 bench_call(u64 target, const u64 *args, u32 n, u32 fmask, u64 *xmm0, int *fault) {
  struct sigaction sa;
  memset(&sa, 0, sizeof sa);
  sa.sa_sigaction = bench_fault;
  sa.sa_flags = SA_SIGINFO;
  sigemptyset(&sa.sa_mask);
  for (unsigned i = 0; i < sizeof bench_sigs / sizeof *bench_sigs; i++) sigaction(bench_sigs[i], &sa, &bench_old[bench_sigs[i]]);
  RtCb *cb = rt_cb_top; Cpu *cur = rt_cur, *run = rt_run; RtFrame *frames = rt_frames;
#ifdef RT_FPCR_AH
  u64 fpcr = rt_fpcr();
#endif
  volatile u64 r = 0;
  int sig = sigsetjmp(bench_jb, 1);
  if (!sig) {
    bench_armed = 1;
    r = rt_call_guest(target, args, n, fmask, xmm0);
    bench_armed = 0;
  } else {
    rt_cb_top = cb; rt_cur = cur; rt_run = run; rt_frames = frames;
#ifdef RT_FPCR_AH
    rt_set_fpcr(fpcr);
#endif
  }
  *fault = sig;
  for (unsigned i = 0; i < sizeof bench_sigs / sizeof *bench_sigs; i++) sigaction(bench_sigs[i], &bench_old[bench_sigs[i]], 0);
  return r;
}
#endif
"""


def table(variant, expected):
    """bench_table.c for a variant: the image's dispatch table over the units' functions, a trapping stub for every
    function the units call that is not in them, and the case list."""
    d = OPT / VARIANTS[variant][0]
    defined, used = [], set()
    for u in UNITS:
        src = (d / f'{u}.c').read_text()
        defined += FUNC.findall(src)
        used |= set(ANY_F.findall(src))
    static_fb = set()
    for u in UNITS:
        static_fb |= set(re.findall(r'^static void (fb_[0-9a-f]+)\(', (d / f'{u}.c').read_text(), re.M))
    missing = sorted(used - set(defined) - static_fb)
    info = json.loads((WORK / 'select.json').read_text())
    cases = [c for c in info['cases'] if expected is None or c in expected]
    out = ['/* GENERATED by tools/lift-win/bench/make_bench.py. Game-derived (function addresses): never commit. */',
           '#define IMAGE_BASE 0x140000000ull',
           '#include "rt_host.c" /* the lift\'s own runtime, in this unit: bench_call puts its thread state back after a fault */']
    out += [f'void {f}(Cpu *c);' for f in defined]
    for f in missing:
        sig = '(Cpu *c, int resume)' if f.startswith('fb_') else '(Cpu *c)'
        out.append(f'void {f}{sig} {{ rt_trap("bench: {f} is outside the bench image"); }}')
    out.append('const RtEntry rt_table[] = {')
    out += [f'  {{ 0x{f[2:]}, {f}, 0 }},' for f in sorted(defined, key=lambda n: int(n[2:], 16))]
    # the image's identity as the lifter wrote it beside its own table; its second field is SizeOfImage
    image_id = re.search(r'^const RtImageId rt_image_id = \{ *(\w+), *(\w+), *(\w+) *\};', (d / 'table.c').read_text(), re.M)
    out += ['};', f'const unsigned rt_table_n = {len(defined)};', image_id.group(0),
            f'__attribute__((visibility("default"))) const u64 bench_image_size = {image_id.group(2)};',
            '/* The cases: function RVA, flags (1 = the empty function used as the call baseline), expected hash (0 = none). */',
            'typedef struct { u32 rva, flags; u64 expected; } BenchCase;',
            '__attribute__((visibility("default"))) const BenchCase bench_cases[] = {']
    base = set(info['baseline'])
    out += [f'  {{ 0x{c[2:]}, {1 if c in base else 0}, 0x{(expected or {}).get(c, 0):016x}ull }},' for c in cases]
    out += ['};', f'__attribute__((visibility("default"))) const unsigned bench_n = {len(cases)};', GUARD]
    return '\n'.join(out)


def run(cmd):
    p = subprocess.run([str(c) for c in cmd], capture_output=True, text=True)
    if p.returncode:
        sys.exit(f'FAILED: {" ".join(str(c) for c in cmd)}\n{(p.stdout + p.stderr)[-3000:]}')


YIELD = '__asm__ volatile("yield" ::: "memory");'


def compile_all(srcs, flags, out):
    """One object per source, a few at a time; a source newer than its object is compiled again."""
    def one(s):
        o = out / (s.stem + '.o')
        if not o.exists() or o.stat().st_mtime < s.stat().st_mtime or s.name == 'bench_table.c':
            run([CLANG] + flags + ['-c', s, '-o', o])
        return o
    with ThreadPoolExecutor(int(os.environ.get('BENCH_JOBS', '4'))) as ex:
        return list(ex.map(one, srcs))


def sources(variant, expected, out):
    out.mkdir(parents=True, exist_ok=True)
    d = OPT / VARIANTS[variant][0]
    (out / 'bench_table.c').write_text(table(variant, expected))
    return [d / f'{u}.c' for u in UNITS] + [out / 'bench_table.c'], d      # bench_table.c includes the lift's rt_host.c


def expected_hashes():
    p = WORK / 'expected.json'
    return {k: int(v, 16) for k, v in json.loads(p.read_text()).items()} if p.exists() else None


def ref():
    """x86-64 Windows DLLs of every lift (the option changes the C, not the result): the PC's reference."""
    exp = expected_hashes()
    only = os.environ.get('BENCH_ONLY')
    for lift in sorted({v[0] for v in VARIANTS.values()}):
        if only and lift not in only.split(','):
            continue
        name = next(n for n, v in VARIANTS.items() if v[0] == lift)
        out = WORK / 'ref' / lift
        srcs, d = sources(name, exp, out)
        exports = [x for s in ('rt_init', 'rt_call_guest', 'rt_thread_init', 'bench_call', 'bench_cases,DATA', 'bench_n,DATA', 'bench_image_size,DATA') for x in ('-Xlinker', f'/EXPORT:{s}')]
        x86 = ['--target=x86_64-pc-windows-msvc', '-O2', '-ffp-contract=off', '-w', '-mcx16', '-msse4.1', '-mf16c', '-DRT_TSO',
               '-D_CRT_SECURE_NO_WARNINGS', '-isystem', WINCOMPAT, '-I', d]
        for i, s in enumerate(srcs):                    # the lifter writes `pause` as arm64's `yield`
            text = s.read_text()
            if YIELD in text:
                srcs[i] = out / s.name
                srcs[i].write_text(text.replace(YIELD, '__builtin_ia32_pause();'))
        objs = compile_all(srcs + [WINCOMPAT / 'win_compat.c'], x86, out)
        run([CLANG, '--target=x86_64-pc-windows-msvc', '-shared'] + objs + exports + ['-o', WORK / 'ref' / f'bench_ref_{lift}.dll'])
        print('built', WORK / 'ref' / f'bench_ref_{lift}.dll')


def expect(record):
    """RECORD.txt: lines `rva hash-a hash-b` from `bench_pc record` (runs at different addresses). A case is
    kept when both runs agree; a case the recorder did not finish is dropped."""
    keep = {}
    for line in Path(record).read_text().split('\n'):
        p = line.split()
        if len(p) == 3 and p[1] == p[2]:
            keep[f'f_{int(p[0], 16):x}'] = p[1]
    (WORK / 'expected.json').write_text(json.dumps(keep))
    print(len(keep), 'cases with a stable result')


def ios():
    exp = expected_hashes()
    if not exp:
        sys.exit('no expected hashes yet: run `ref`, the recorder, then `expect`')
    sys.path.insert(0, str(ROOT / 'tools' / 'ios'))
    import link_stubs
    dist = WORK / 'dist'
    dist.mkdir(parents=True, exist_ok=True)
    only = os.environ.get('BENCH_ONLY')
    for name, (lift, flags) in VARIANTS.items():
        if only and name not in only.split(','):
            continue
        out = WORK / 'ios' / name
        srcs, d = sources(name, exp, out)
        common = [f for f in IOS if 'SCHED' not in flags or f not in ('-mllvm', '-disable-machine-sink', '-enable-misched=false')]
        objs = compile_all(srcs, common + [f for f in flags if f != 'SCHED'] + ['-I', d], out)
        und = subprocess.run([str(NM), '-u', '--just-symbol-name'] + [str(o) for o in objs], capture_output=True, text=True).stdout
        dfn = subprocess.run([str(NM), '-g', '--defined-only', '--just-symbol-name'] + [str(o) for o in objs], capture_output=True, text=True).stdout
        syms = {l.strip() for l in und.splitlines() if l.strip() and not l.rstrip().endswith(':')} - \
               {l.strip() for l in dfn.splitlines() if l.strip() and not l.rstrip().endswith(':')}
        stubs = link_stubs.write_tbds(out / 'stubs', link_stubs.classify(syms))
        lib = dist / f'libbench_{name}.dylib'
        run([LLD, '-dylib', '-arch', 'arm64', '-platform_version', 'ios', '17.0', '17.0', '-install_name', f'@rpath/{lib.name}',
             '-o', lib] + objs + stubs)
        print(f'{lib.name}: {lib.stat().st_size / 1e6:.2f} MB')


cmd = sys.argv[1] if len(sys.argv) > 1 else ''
{'select': select, 'ref': ref, 'ios': ios, 'expect': lambda: expect(sys.argv[2])}.get(cmd, lambda: sys.exit(__doc__))()
