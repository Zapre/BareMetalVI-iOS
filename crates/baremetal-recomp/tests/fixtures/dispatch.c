/* rt_dispatch (rt_host.c) over every address of two images, against the plain meaning of their tables: the first entry of
 * an rva is called, anything else goes to the fallback, an import to its handler with the return address popped. */
#include "rt.h"
#include <stdio.h>
#include <string.h>

#define SIZE 0x10000u
#define N 6000
static u8 mem[3 * SIZE];
static int called; static u64 fell; static long fails;
#define F(k) static void fn_##k(Cpu *c) { called = 0x##k; c->r[0]++; }
#define F16(h) F(h##0) F(h##1) F(h##2) F(h##3) F(h##4) F(h##5) F(h##6) F(h##7) F(h##8) F(h##9) F(h##a) F(h##b) F(h##c) F(h##d) F(h##e) F(h##f)
F16(1) F16(2) F16(3) F16(4)
#define P(k) fn_##k,
#define P16(h) P(h##0) P(h##1) P(h##2) P(h##3) P(h##4) P(h##5) P(h##6) P(h##7) P(h##8) P(h##9) P(h##a) P(h##b) P(h##c) P(h##d) P(h##e) P(h##f)
static const RtFn fns[64] = { P16(1) P16(2) P16(3) P16(4) };
/* rt_init's own tables are not const here: they are filled before it reads them. */
RtEntry tab_a[N], tab_b[N];
unsigned n_a, n_b; u8 *img_b;
static int first_a[SIZE], first_b[SIZE];
static u32 seed = 7;
static u32 rnd(void) { seed ^= seed << 13; seed ^= seed >> 17; seed ^= seed << 5; return seed; }

static unsigned fill(RtEntry *t, int *first) {
  unsigned n = 0;
  for (u32 r = 0; r < SIZE && n + 2 < N; r++) {
    first[r] = 0;
    if (r % 0x1000 > 40 && rnd() % 16) continue;        /* runs of neighbours, then scattered ones */
    unsigned k = rnd() % 64;
    t[n++] = (RtEntry){ r, fns[k], 0 }; first[r] = 0x10 + (int)k;
    if (rnd() % 8 == 0) t[n++] = (RtEntry){ r, fns[(k + 1) % 64], 1 };  /* a landing pad at a function's start */
  }
  return n;
}
static void fell_back(Cpu *c, u64 t) { (void)c; fell = t; }
static void import(Cpu *c) { called = -5; c->r[0]++; }

static void look(u64 t, int want) {
  Cpu c; memset(&c, 0, sizeof c);
  u64 stack[2] = { 0, 0 };
  c.r[4] = (u64)stack; called = 0; fell = 0;
  rt_dispatch(&c, t);
  int ok = want ? called == want && !fell && c.r[0] == 1 && c.r[4] == (u64)stack + (want < 0 ? 8 : 0) : !called && fell == t && !c.r[0];
  if (!ok && fails++ < 10) printf("target %#llx: called %#x, fell back to %#llx, expected %#x\n", (unsigned long long)t, called, (unsigned long long)fell, want);
}

int main(void) {
  n_a = fill(tab_a, first_a); n_b = fill(tab_b, first_b);
  u8 *a = mem, *b = mem + 2 * SIZE, *ia, *ib;
  RtUnit ua = { &ia, tab_a, &n_a }, ub = { &ib, tab_b, &n_b };
  rt_set_fallback(fell_back);
  rt_image_add(a, SIZE, &ua); rt_image_add(b, SIZE, &ub);
  RtImport imp = { .name = "import", .raw = import };
  u64 at = rt_import_bind(&imp);
  long n = 0;
  for (u32 r = 0; r < SIZE; r++) { look((u64)a + r, first_a[r]); look((u64)b + r, first_b[r]); n += 2; }
  for (u32 r = 0; r < SIZE; r += 97) { look((u64)a + SIZE + r, 0); n++; }                      /* between the images */
  look(at, -5); look(at + 16, 0); look(0, 0); look(~0ull, 0); look((u64)a - 1, 0); look((u64)b + SIZE, 0);
  if (ia != a || ib != b) { printf("image bases not set\n"); fails++; }
  printf("%u and %u entries, %ld addresses\nfailures %ld\n", n_a, n_b, n + 6, fails);
  return fails != 0;
}
