#!/usr/bin/env python3
"""The queue push f_2425d0 with hot_patch.py's wait, run by twelve threads on two cores of this PC.

    python tools/lift-win/check/queue_check.py <unit tu_00004.c with the patch> <work folder> [--fault]

Threads push numbered items at once, and once a round a thread loses its core between taking a slot and publishing it. After each round every item must be in the queue once and the published end must be the taken end. Prints the
CPU time of the same rounds with the title's own loop (BAREMETAL_QUEUE_YIELD=0) and with the wait. --fault leaves the loop out:
the check must fail then. The work folder holds code made from the game: outside the repository."""
import os
import re
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
RECOMP = HERE.parents[2] / 'crates' / 'baremetal-recomp'
MAIN = r'''
#include <windows.h>
#include <stdio.h>
#define THREADS 12
#define EACH 80
#define CAP 1024
#define ROUNDS 10
u8 *IMG; const RtEntry rt_table[1]; const unsigned rt_table_n = 0;
static struct { u64 items; u8 pad[8]; volatile u16 head, taken, published, cap; } q;
static _Alignas(16) u8 slots[CAP * 168 + 16];
static volatile LONG go, done; static HANDLE start[THREADS];
int sched_yield(void) { SwitchToThread(); return 0; }
/* The title's copy of an item with a function of its own. At one in 960 of them the thread loses its core, but could go on at once. */
static u64 copier;
static void copy(Cpu *c) { *(u64 *)c->r[1] = c->r[2]; if ((c->r[2] - 1) % EACH == 40 && (c->r[2] - 1) / EACH == 5) SwitchToThread(); }
static DWORD WINAPI push(void *arg) {
  u64 me = (u64)arg; static __declspec(thread) _Alignas(16) u8 stack[8192];
  for (int round = 0; round < ROUNDS; round++) {
    WaitForSingleObject(start[me], INFINITE);
    for (u64 i = 0; i < EACH; i++) {
      u64 v = 1 + me * EACH + i, item[4] = { v, 0, copier, 0 }; if (i & 1) { item[0] = item[2] = 0; item[1] = v; } Cpu c; memset(&c, 0, sizeof c);
      c.r[4] = (u64)(stack + sizeof stack - 1032) & ~15ull; c.r[4] -= 8; c.r[1] = (u64)&q; c.r[2] = (u64)item;
      f_2425d0(&c);
    }
    InterlockedIncrement(&done);
  }
  return 0;
}
int main(void) {
  static u8 img[4096]; IMG = img;
  RtImport imp = { .name = "copy", .raw = copy }; copier = rt_import_bind(&imp);
  SetProcessAffinityMask(GetCurrentProcess(), 3);
  q.items = (u64)slots; q.cap = CAP;
  HANDLE t[THREADS]; long bad = 0; u16 at = 0;
  for (u64 i = 0; i < THREADS; i++) { start[i] = CreateEventA(0, 0, 0, 0); t[i] = CreateThread(0, 0, push, (void *)i, 0, 0); }
  for (int round = 0; round < ROUNDS; round++) {
    done = 0;
    for (int i = 0; i < THREADS; i++) SetEvent(start[i]);
    while (done != THREADS) Sleep(1);
    u16 end = (at + THREADS * EACH) % CAP; static u8 seen[THREADS * EACH + 1]; memset(seen, 0, sizeof seen);
    if (q.taken != end || q.published != end) bad++;
    for (; at != end; at = (at + 1) % CAP) {
      u64 v = *(u64 *)(((u64)slots + at * 168 + 15) & ~15ull);
      if (v == 0 || v > THREADS * EACH || seen[v]++) bad++;
    }
    q.head = at; if (bad) { q.published = q.taken = at; break; }
  }
  if (bad) { printf("bad %ld\n", bad); fflush(stdout); TerminateProcess(GetCurrentProcess(), 1); }
  WaitForMultipleObjects(THREADS, t, TRUE, INFINITE);
  FILETIME a, b, k, u; GetProcessTimes(GetCurrentProcess(), &a, &b, &k, &u);
  u64 cpu = ((u64)k.dwHighDateTime << 32 | k.dwLowDateTime) + ((u64)u.dwHighDateTime << 32 | u.dwLowDateTime);
  printf("%d pushes, bad %ld, CPU %.0f ms\n", THREADS * EACH * ROUNDS, bad, cpu / 1e4);
  return 0;
}
'''


def main():
    unit, w = Path(sys.argv[1]), Path(sys.argv[2])
    w.mkdir(parents=True, exist_ok=True)
    text = unit.read_text(encoding='latin1')
    head = text[text.index('#include "rt.h"'):]
    head = head[:re.search(r'^void f_', head, re.M).start()]
    m = re.search(r'^__attribute__\(\(noinline\)\) void f_2425d0\(Cpu \*c\) \{.*?^rt_trap\("fell off end of function"\); \}', text, re.M | re.S)
    body = m[0]
    if '--fault' in sys.argv:
        body, k = re.subn(r'if \(!fl_zf\(&F\)\) \{ hp_wait\(hp_n\+\+\); goto L_1402426c3; \}', '', body)
        assert k == 1
    (w / 'queue.c').write_text('#define IMAGE_BASE 0x140000000ull\n' + head + body + MAIN, encoding='latin1')
    src = RECOMP / 'src'
    (w / 'rt.h').write_bytes((src / 'rt.h').read_bytes() + (src / 'rt_vec.h').read_bytes())
    (w / 'rt_host.c').write_bytes((src / 'rt_host.c').read_bytes())
    exe = w / 'queue.exe'
    exe.unlink(missing_ok=True)
    compat = RECOMP / 'tests' / 'win-compat'
    subprocess.run([os.environ.get('BAREMETAL_TEST_CLANG') or os.path.join(os.environ.get('BAREMETAL_IOS_LLVM', r'C:\Program Files\LLVM\bin'), 'clang.exe'), '--target=x86_64-pc-windows-msvc', '-O2',
                    '-ffp-contract=off', '-w', '-mcx16', '-msse4.1', '-mf16c', '-DRT_MULTI', '-D_CRT_SECURE_NO_WARNINGS', '-DRT_TSO', '-isystem', compat,
                    '-I', w, w / 'queue.c', w / 'rt_host.c', compat / 'win_compat.c', '-o', exe], check=True)
    rc = 0
    for on in ('0', '1'):
        try:
            p = subprocess.run([exe], env={**os.environ, 'BAREMETAL_QUEUE_YIELD': on}, capture_output=True, text=True, timeout=60)
        except subprocess.TimeoutExpired:
            print(f'BAREMETAL_QUEUE_YIELD={on}: not done after 60 s')
            rc |= on == '1'
            continue
        print(f'BAREMETAL_QUEUE_YIELD={on}: {p.stdout.strip()} {p.stderr[-300:]}')
        rc |= p.returncode
    return int(bool(rc))


if __name__ == '__main__':
    sys.exit(main())
