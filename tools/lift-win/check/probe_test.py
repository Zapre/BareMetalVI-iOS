r"""Self-test of tools/lift-win/probe.py and the RT_PROBE block of rt.h, on a unit written here (nothing from a game).

    python tools/lift-win/check/probe_test.py [<work dir>]

 1. The unit (three functions) and its probed text, with f_1000 listed, compiled for the phone with the lift's
    flags: only f_1000 may change (and must call rt_probe_hit); the probe's own functions are added.
 2. The probed unit and a driver compiled for this PC and run with BAREMETAL_PROBE set: the registers, [rsp] as an
    image address, a field, a pointer followed to its pointee, a null pointer, the hit limit, an item that cannot
    be read, a function not named; with BAREMETAL_PROBE_WHEN=unreadable only the calls with an unmapped pointer
    (logged, not faulted on); and with BAREMETAL_PROBE unset, no output.
Exit code 1 on any failure. Needs clang (D:\port\ios\toolchain\bin or LIFT_LLVM) and the MSVC linker.
"""
import os, re, subprocess, sys, tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent.parent
sys.path.insert(0, str(HERE.parent))
sys.path.insert(0, str(HERE))
import probe  # noqa: E402
import recompile  # noqa: E402

RT = ROOT / 'crates' / 'baremetal-recomp' / 'src'
WIN_COMPAT = ROOT / 'crates' / 'baremetal-recomp' / 'tests' / 'win-compat'
PHONE = ['--target=arm64-apple-ios17.0', '-O2', '-ffp-contract=off', '-mcpu=apple-m1', '-mllvm', '-disable-machine-sink',
         '-mllvm', '-enable-misched=false', '-DRT_TSO', '-w', '-isysroot', str(ROOT / 'tools' / 'ios' / 'sysroot'),
         '-DRT_NEON_HELPERS']

UNIT = r'''#define IMAGE_BASE 0x140000000ull
#include "rt.h"
void f_1000(Cpu *c);
void f_2000(Cpu *c);
void f_3000(Cpu *c) { FUNC_PROLOGUE();
r0 = sld64((u8*)(r1 + (u64)(s64)8ll));
r0 = r0 + r2;
r4 += 8; SPILL(); return;
rt_trap("fell off end of function"); }
void f_1000(Cpu *c) { FUNC_PROLOGUE();
r0 = sld64((u8*)(r1 + (u64)(s64)16ll));
{ r4 -= 8; st64((u8*)r4, (u64)H(0x140001010ull)); SPILL(); f_3000(c); RELOAD(); }
r4 += 8; SPILL(); return;
rt_trap("fell off end of function"); }
void f_2000(Cpu *c) { FUNC_PROLOGUE();
r0 = r1 ^ r2;
r4 += 8; SPILL(); return;
rt_trap("fell off end of function"); }
'''

DRIVER = r'''#define IMAGE_BASE 0x140000000ull
#include "rt.h"
u8 *IMG;
void rt_trap(const char *why) { fprintf(stderr, "trap %s\n", why); exit(3); }
void f_1000(Cpu *c);
void f_2000(Cpu *c);
static u8 image[0x2000];
int main(void) {
  static u64 pointee[8] = {0x1122334455667788ull, 0, 0, 0, 0, 0, 0, 0x0000000000020001ull};
  static u64 object[0x80];
  static u64 stack[64];
  IMG = image;
  object[0x340 / 8] = 0xaaaa; object[0x348 / 8] = (u64)(uintptr_t)pointee;
  Cpu *c = calloc(1, sizeof *c);
  for (int i = 0; i < 4; i++) {
    for (int r = 0; r < 16; r++) c->r[r] = 0x100 + r;
    c->r[1] = (u64)(uintptr_t)object;
    object[0x350 / 8] = i < 2 ? 0 : 0xffff00;   /* null twice, then a bad pointer */
    c->r[4] = (u64)(uintptr_t)&stack[32];
    stack[32] = (u64)(uintptr_t)(image + 0x1234);
    f_1000(c);
    f_2000(c);
  }
  printf("done %llx\n", (unsigned long long)c->r[0]);
  return 0;
}
'''


def main():
    work = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(tempfile.mkdtemp(prefix='probe-test-'))
    work.mkdir(parents=True, exist_ok=True)
    (work / 'unit.c').write_text(UNIT, newline='\n')
    (work / 'probed.c').write_bytes(probe.probed_source(UNIT.encode(), [0x1000], probe.block_text()))
    (work / 'driver.c').write_text(DRIVER, newline='\n')
    fails = []

    def check(cond, what):
        print(('ok    ' if cond else 'FAIL  ') + what, flush=True)
        if not cond:
            fails.append(what)

    # 1. The phone build: only the listed function changes.
    for name, extra in (('unit', []), ('probed', ['-DRT_PROBE'])):
        recompile.must([recompile.CLANG] + PHONE + extra + ['-I', RT, '-c', work / f'{name}.c', '-o', work / f'{name}.o'])
    differ, only, funcs = probe.changed_functions(work / 'unit.o', work / 'probed.o')
    check(differ == {'_f_1000'}, f'phone: the functions that changed are {sorted(differ)} (f_1000 only)')
    check(bool(only) and all(n.startswith('_rt_probe') for n in only), f'phone: the functions added are {sorted(only)}')
    check(probe.calls_probe(funcs['_f_1000']), 'phone: f_1000 calls rt_probe_hit')
    undef = recompile.undefined([work / 'probed.o'])
    check({'_mach_vm_read_overwrite', '_mach_task_self_', '_getenv'} <= undef,
          'phone: memory is read with mach_vm_read_overwrite, the switch with getenv')

    # 2. This PC: what the probe logs.
    exe = work / 'probe_test.exe'
    recompile.must([recompile.CLANG, '--target=x86_64-pc-windows-msvc', '-O2', '-w', '-D_CRT_SECURE_NO_WARNINGS',
                    '-isystem', WIN_COMPAT, '-I', RT, work / 'driver.c', work / 'probed.c', '-o', exe])
    env = dict(os.environ, BAREMETAL_PROBE='1000:rcx+0x340:0x18, 1000:rcx+0x348*:0x40;1000:rcx+0x350*:0x40,'
                                           '1000:rcx+0x350:3,1000:rbx+zz,2000x', BAREMETAL_PROBE_HITS='2')
    p = subprocess.run([str(exe)], capture_output=True, text=True, env=env)
    err = p.stderr
    (work / 'stderr.txt').write_text(err)
    check(p.returncode == 0 and p.stdout.startswith('done'), f'run: exit {p.returncode}, stdout {p.stdout.strip()!r}')
    heads = re.findall(r'^probe: f_(\w+) hit (\d+) of (\d+), cpu \S+: (.*)$', err, re.M)
    check([(h[0], h[1], h[2]) for h in heads] == [('1000', '1', '2'), ('1000', '2', '2')],
          f'run: two hits of f_1000 logged of four calls, none of f_2000 (got {[(h[0], h[1]) for h in heads]})')
    if heads:
        regs = heads[0][3]
        check(regs.startswith('rax=0x100 ') and ' rdx=0x102 ' in regs and ' r15=0x10f ' in regs, 'run: the registers at entry')
        check(regs.endswith('[rsp]=image+0x1234'), f'run: [rsp] as an image address ({regs[-30:]!r})')
    check(re.search(r'^probe:   1000:rcx\+0x340:0x18 at 0x\w+ 0xaaaa 0x\w+ 0$', err, re.M) is not None,
          'run: the three fields at rcx+0x340')
    check(re.search(r'^probe:   1000:rcx\+0x348\*:0x40 at 0x\w+ 0x1122334455667788 0 0 0 0 0 0 0x20001$', err, re.M)
          is not None, 'run: the pointer at rcx+0x348 followed, 0x40 bytes of its pointee')
    check(re.search(r'^probe:   1000:rcx\+0x350\*:0x40 = null \(at 0x\w+\)$', err, re.M) is not None,
          'run: a null pointer at rcx+0x350 logged as null')
    check(re.search(r'^probe:   1000:rcx\+0x350:3 at 0x\w+ 00 00 00$', err, re.M) is not None,
          'run: a length that is not a multiple of 8 dumps bytes')
    check(err.count('cannot read the item') == 2 and 'rbx+zz' in err and '"2000x' in err,
          'run: the two items that cannot be read are named once each')
    env['BAREMETAL_PROBE_WHEN'] = 'unreadable'
    p = subprocess.run([str(exe)], capture_output=True, text=True, env=env)
    err = p.stderr
    (work / 'stderr-when.txt').write_text(err)
    heads = re.findall(r'^probe: f_(\w+) hit (\d+) of (\d+) with an unreadable item, cpu ', err, re.M)
    check(p.returncode == 0 and heads == [('1000', '1', '2'), ('1000', '2', '2')] and 'null' not in err,
          f'WHEN=unreadable: the two calls with a null pointer not logged, the two with a bad one logged (got {heads})')
    check(re.search(r'^probe:   1000:rcx\+0x350\*:0x40 at 0xffff00 unreadable$', err, re.M) is not None,
          'WHEN=unreadable: the unmapped pointer at rcx+0x350 logged as unreadable, no fault')
    p = subprocess.run([str(exe)], capture_output=True, text=True,
                       env={k: v for k, v in os.environ.items() if not k.startswith('BAREMETAL_PROBE')})
    check(p.returncode == 0 and p.stderr == '', f'run: BAREMETAL_PROBE unset logs nothing ({p.stderr[:80]!r})')
    print(f'{len(fails)} failed; files in {work}')
    sys.exit(1 if fails else 0)


if __name__ == '__main__':
    main()
