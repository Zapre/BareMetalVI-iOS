/* The arm64 machine code of crt_patch.h's memcpy and memset (a64_to_c.py) against this PC's memmove and memset. */
#include <stdio.h>
#include <stdlib.h>
#include "a64.h"
void a64_unknown(A64 *s, u64 at, const char *w) { (void)s; printf("STOP unknown %s at %llx\n", w, (unsigned long long)at); exit(3); }
void a64_brk(A64 *s) { (void)s; printf("STOP brk\n"); exit(3); }
#define AREA 9000
static u8 one[AREA], two[AREA], start[AREA];
typedef struct { u64 r[16]; u8 x[512]; u64 gs_base, rip; } Cpu;
static u64 seed = 88172645463325252ull;
static u64 rnd(void) { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; return seed; }
static long fails, n;
static void run(void (*fn)(A64 *), int fill, u64 d, u64 s, u64 len, u8 v) {
  static _Alignas(16) u8 stack[65536];
  Cpu c, w; A64 a;
  for (int i = 0; i < AREA; i += 8) { u64 r = rnd(); memcpy(start + i, &r, 8); }
  memcpy(one, start, AREA); memcpy(two, start, AREA);
  for (unsigned i = 0; i < sizeof c / 8; i++) ((u64 *)&c)[i] = rnd();
  c.r[1] = (u64)(one + d); c.r[8] = len;
  c.r[2] = fill ? (rnd() & ~0xffull) | v : (u64)(one + s);
  w = c; w.r[0] = c.r[1]; w.r[4] += 8;
  memset(&a, 0, sizeof a);
  a.sp = (u64)(stack + sizeof stack - 256); a.x[0] = (u64)&c;
  fn(&a);
  if (fill) memset(two + d, v, len); else memmove(two + d, two + s, len);
  n++;
  if (memcmp(one, two, AREA) || memcmp(&c, &w, sizeof c))
    if (fails++ < 10) printf("%s dst %llu src %llu len %llu: %s\n", fill ? "memset" : "memcpy", (unsigned long long)d, (unsigned long long)s,
                             (unsigned long long)len, memcmp(&c, &w, sizeof c) ? "registers" : "bytes");
}
int main(void) {
  void (*copy)(A64 *) = 0, (*fill)(A64 *) = 0;
  for (unsigned i = 0; i < a64_nfns; i++) {
    if (!strcmp(a64_fns[i].name + (a64_fns[i].name[0] == 95), "f_12f0")) copy = a64_fns[i].fn;
    if (!strcmp(a64_fns[i].name + (a64_fns[i].name[0] == 95), "f_19a0")) fill = a64_fns[i].fn;
  }
  if (!copy || !fill) { printf("STOP not found\n"); return 3; }
  /* Every length to 400 with every small distance either way, apart, and at every alignment of both. */
  for (u64 len = 0; len <= 400; len++) {
    for (int off = -200; off <= 200; off += len < 140 ? 1 : 3) run(copy, 0, 1000 + off, 1000, len, 0);
    for (int k = 0; k < 256; k += 1 + (len & 3)) run(copy, 0, 4000 + (k & 15), 1000 + (k >> 4), len, 0);
    for (int k = 0; k < 64; k++) run(fill, 1, 1000 + k, 0, len, (u8)rnd());
  }
  for (long t = 0; t < 60000; t++) {
    u64 len = rnd() % 4096, d = rnd() % (AREA - 4096), s = rnd() & 1 ? rnd() % (AREA - 4096) : (d + rnd() % 300) % (AREA - 4096);
    run(copy, 0, d, s, len, 0); run(fill, 1, d, 0, len, (u8)rnd());
  }
  printf("%ld calls\nfailures %ld\n", n, fails);
  return fails != 0;
}
