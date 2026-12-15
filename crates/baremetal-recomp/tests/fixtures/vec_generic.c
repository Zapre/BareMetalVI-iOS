/* Exactness check for the integer helpers rt_vec.h writes in clang's vector types (RT_GV): each must give the
 * same bits as its scalar helper (<name>_scalar) for every input. Inputs: lanes from edge values of each width
 * (0, 1, -1, the signed and unsigned limits and their neighbours), random bits, and for the shifts every count
 * from 0 to 70 and some large ones. Prints one line per helper with its case count; a mismatch prints the inputs
 * and the run exits 1. Built for the host by tests/vec_generic.rs (x86-64 SSE on a PC, arm64 NEON on a Mac). */
#define IMAGE_BASE 0x140000000ull
#include "rt.h"
#include <stdio.h>
#include <stdlib.h>

#ifndef RT_GVEC
#error "the vector-type integer helpers are off (RT_SCALAR_INT_HELPERS, or not clang)"
#endif

static u64 rng = 0x2545F4914F6CDD1Dull;
static u64 next64(void) { rng ^= rng << 13; rng ^= rng >> 7; rng ^= rng << 17; return rng; }

static const u8 edge8[] = {0x00, 0x01, 0x02, 0x7e, 0x7f, 0x80, 0x81, 0xfe, 0xff, 0x40, 0xc0, 0x10};
static const u16 edge16[] = {0x0000, 0x0001, 0x0002, 0x7ffe, 0x7fff, 0x8000, 0x8001, 0xfffe, 0xffff,
                             0x00ff, 0x0100, 0xff00, 0xff80, 0x007f, 0x0080, 0x4000, 0xc000, 0x3fff};

/* One vector: all lanes random bits, all lanes edge bytes, all lanes edge words, or a mix. */
static X128 vec(void) {
  X128 r;
  r.q[0] = next64(); r.q[1] = next64();
  switch (next64() % 5) {
  case 0: break;
  case 1: for (int k = 0; k < 16; k++) r.b[k] = edge8[next64() % sizeof edge8]; break;
  case 2: for (int k = 0; k < 8; k++) r.w[k] = edge16[next64() % (sizeof edge16 / 2)]; break;
  default:
    for (int k = 0; k < 8; k++)
      if (next64() & 1) r.w[k] = edge16[next64() % (sizeof edge16 / 2)];
    break;
  }
  return r;
}

static long fails;
static void check(const char *name, X128 fast, X128 slow, X128 a, X128 b) {
  if (fast.q[0] == slow.q[0] && fast.q[1] == slow.q[1]) return;
  if (fails++ < 20)
    printf("MISMATCH %s a=%016llx%016llx b=%016llx%016llx vector=%016llx%016llx scalar=%016llx%016llx\n", name,
           (unsigned long long)a.q[1], (unsigned long long)a.q[0], (unsigned long long)b.q[1], (unsigned long long)b.q[0],
           (unsigned long long)fast.q[1], (unsigned long long)fast.q[0], (unsigned long long)slow.q[1],
           (unsigned long long)slow.q[0]);
}

#define TWO(X)                                                                                                         \
  X(vpaddb) X(vpaddw) X(vpsubb) X(vpsubw) X(vpaddsb) X(vpaddsw) X(vpaddusb) X(vpaddusw) X(vpsubsb) X(vpsubsw)         \
  X(vpsubusb) X(vpsubusw) X(vpmullw) X(vpmulhw) X(vpmulhuw) X(vpmulhrsw) X(vpmaddubsw) X(vpavgb) X(vpavgw)             \
  X(vpminsb) X(vpminsw) X(vpminub) X(vpminuw) X(vpmaxsb) X(vpmaxsw) X(vpmaxub) X(vpmaxuw) X(vpcmpeqb) X(vpcmpeqw)     \
  X(vpcmpgtb) X(vpcmpgtw) X(vpacksswb) X(vpackuswb) X(vpunpcklbw) X(vpunpckhbw) X(vpunpcklwd) X(vpunpckhwd)
#define SHIFTS(X) X(vpsllw) X(vpsrlw) X(vpsraw)

int main(int argc, char **argv) {
  long n = argc > 1 ? atol(argv[1]) : 100000;
  long cases = 0;
  /* Every pair of equal-lane edge words and edge bytes, then random vectors. */
  for (unsigned i = 0; i < sizeof edge16 / 2; i++)
    for (unsigned j = 0; j < sizeof edge16 / 2; j++) {
      X128 a, b;
      for (int k = 0; k < 8; k++) { a.w[k] = edge16[i]; b.w[k] = edge16[(j + k) % (sizeof edge16 / 2)]; }
#define C2(nm) check(#nm, h_##nm(a, b), h_##nm##_scalar(a, b), a, b);
      TWO(C2)
      cases++;
    }
  for (unsigned i = 0; i < sizeof edge8; i++)
    for (unsigned j = 0; j < sizeof edge8; j++) {
      X128 a, b;
      for (int k = 0; k < 16; k++) { a.b[k] = edge8[i]; b.b[k] = edge8[(j + k) % sizeof edge8]; }
      TWO(C2)
      cases++;
    }
  for (long t = 0; t < n; t++) {
    X128 a = vec(), b = vec();
    TWO(C2)
    cases++;
  }
  static const u64 big[] = {0x7fffffffffffffffull, 0x8000000000000000ull, 0xffffffffffffffffull, 0x100000000ull,
                            0x10000ull, 0x100000010ull};
  long shifts = 0;
  for (long t = 0; t < n / 10 + 1; t++) {
    X128 a = vec();
    for (u64 c = 0; c < 80 + sizeof big / sizeof big[0]; c++) {
      X128 cnt; cnt.q[0] = c < 80 ? c : big[c - 80]; cnt.q[1] = next64();
#define CS(nm) check(#nm, h_##nm(a, cnt), h_##nm##_scalar(a, cnt), a, cnt);
      SHIFTS(CS)
      shifts++;
    }
  }
  printf("two-operand helpers: 37, %ld cases each\n", cases);
  printf("word shifts: 3, %ld cases each\n", shifts);
  printf("mismatches %ld\n", fails);
  return fails ? 1 : 0;
}
