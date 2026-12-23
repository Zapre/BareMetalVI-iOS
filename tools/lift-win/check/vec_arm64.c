/* The integer helpers of rt_vec.h as the phone runs them: their arm64 machine code, translated by a64_to_c.py, against
 * this PC's own SSE instructions. vec_arm64.py builds and runs it.
 *
 *   -DLIB   the helpers, one function each, compiled for the phone
 *   else    the program that calls the translated functions and the instructions with the same inputs
 *
 * vpmaddubsw is tried with every input a result word depends on (two bytes of each operand, 2^32 cases), the packs with
 * every word in every lane, the shifts with every count that matters, all of them with edge values and random bits. */
#define TWO(X) \
  X(vpaddb, _mm_add_epi8) X(vpaddw, _mm_add_epi16) X(vpaddd, _mm_add_epi32) X(vpsubb, _mm_sub_epi8) X(vpsubw, _mm_sub_epi16) \
  X(vpaddsb, _mm_adds_epi8) X(vpaddsw, _mm_adds_epi16) X(vpaddusb, _mm_adds_epu8) X(vpaddusw, _mm_adds_epu16) \
  X(vpsubsb, _mm_subs_epi8) X(vpsubsw, _mm_subs_epi16) X(vpsubusb, _mm_subs_epu8) X(vpsubusw, _mm_subs_epu16) \
  X(vpmullw, _mm_mullo_epi16) X(vpmulhw, _mm_mulhi_epi16) X(vpmulhuw, _mm_mulhi_epu16) X(vpmulhrsw, _mm_mulhrs_epi16) \
  X(vpmaddubsw, _mm_maddubs_epi16) X(vpavgb, _mm_avg_epu8) X(vpavgw, _mm_avg_epu16) \
  X(vpminsb, _mm_min_epi8) X(vpminsw, _mm_min_epi16) X(vpminub, _mm_min_epu8) X(vpminuw, _mm_min_epu16) \
  X(vpmaxsb, _mm_max_epi8) X(vpmaxsw, _mm_max_epi16) X(vpmaxub, _mm_max_epu8) X(vpmaxuw, _mm_max_epu16) \
  X(vpcmpeqb, _mm_cmpeq_epi8) X(vpcmpeqw, _mm_cmpeq_epi16) X(vpcmpeqd, _mm_cmpeq_epi32) \
  X(vpcmpgtb, _mm_cmpgt_epi8) X(vpcmpgtw, _mm_cmpgt_epi16) X(vpcmpgtd, _mm_cmpgt_epi32) \
  X(vpacksswb, _mm_packs_epi16) X(vpackuswb, _mm_packus_epi16) X(vpackssdw, _mm_packs_epi32) X(vpshufb, _mm_shuffle_epi8) \
  X(vpunpcklbw, _mm_unpacklo_epi8) X(vpunpckhbw, _mm_unpackhi_epi8) X(vpunpcklwd, _mm_unpacklo_epi16) \
  X(vpunpckhwd, _mm_unpackhi_epi16) X(vpunpckldq, _mm_unpacklo_epi32) X(vpunpcklqdq, _mm_unpacklo_epi64) \
  X(vpand, _mm_and_si128) X(vpandn, _mm_andnot_si128) X(vpor, _mm_or_si128) X(vpxor, _mm_xor_si128)
#define SHIFTS(X) \
  X(vpsllw, _mm_sll_epi16) X(vpsrlw, _mm_srl_epi16) X(vpsraw, _mm_sra_epi16) X(vpslld, _mm_sll_epi32) X(vpsrad, _mm_sra_epi32) \
  X(vpsllq, _mm_sll_epi64)

#ifdef LIB
#define IMAGE_BASE 0x140000000ull
#include "rt.h"
#define F(nm, ins) __attribute__((visibility("default"), noinline)) void v_##nm(const X128 *a, const X128 *b, X128 *r) { *r = h_##nm(*a, *b); }
TWO(F) SHIFTS(F)
#else
#include "a64.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <tmmintrin.h>
#include <smmintrin.h>
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
typedef void (*Fn)(A64 *);
static __declspec(thread) A64 *cpu;
static Fn find(const char *n) { for (unsigned i = 0; i < a64_nfns; i++) if (!strcmp(a64_fns[i].name, n)) return (Fn)a64_fns[i].fn; printf("no %s\n", n); exit(2); }
static __m128i arm(Fn f, __m128i a, __m128i b) {
  __declspec(align(16)) __m128i m[3]; m[0] = a; m[1] = b;
  cpu->x[0] = (u64)&m[0]; cpu->x[1] = (u64)&m[1]; cpu->x[2] = (u64)&m[2]; f(cpu); return m[2];
}
static volatile LONG64 fails, cases;
static void same(const char *n, __m128i x, __m128i y, __m128i a, __m128i b) {
  if (_mm_movemask_epi8(_mm_cmpeq_epi8(x, y)) == 0xffff) return;
  if (InterlockedIncrement64(&fails) < 20) { u64 q[8]; _mm_storeu_si128((void *)q, a); _mm_storeu_si128((void *)(q + 2), b); _mm_storeu_si128((void *)(q + 4), x); _mm_storeu_si128((void *)(q + 6), y);
    printf("MISMATCH %s a %016llx%016llx b %016llx%016llx arm64 %016llx%016llx cpu %016llx%016llx\n", n, q[1], q[0], q[3], q[2], q[5], q[4], q[7], q[6]); }
}
static void setup(void) { cpu = calloc(1, sizeof *cpu + 64); u8 *s = VirtualAlloc(0, 1 << 20, 0x3000, 4); cpu->sp = (u64)s + (1 << 20) - 256; }
static void load(const char *path) {
  FILE *f = fopen(path, "rb"); if (!f) exit(2);
  u64 top = 0; for (const A64Seg *g = a64_segs; g->size; g++) if (g->va + g->size > top) top = g->va + g->size;
  if (!VirtualAlloc((void *)a64_base, top, 0x3000, 4)) { printf("address\n"); exit(2); }
  for (const A64Seg *g = a64_segs; g->size; g++) { fseek(f, (long)g->file, 0); fread((void *)(a64_base + g->va), 1, g->filesize, f); }
  fclose(f);
}
void a64_unknown(A64 *s, u64 at, const char *w) { printf("not translated: %s\n", w); exit(2); }
void a64_brk(A64 *s) { printf("brk\n"); exit(2); }

/* Every pair of bytes of `a` with every pair of bytes of `b`: eight of the 2^32 cases to a vector. */
static volatile LONG block;
static DWORD WINAPI madd(void *p) {
  setup(); Fn f = find("_v_vpmaddubsw"); LONG64 n = 0;
  for (LONG hi; (hi = InterlockedIncrement(&block) - 1) < 65536;) {
    __m128i b = _mm_set1_epi16((short)hi);
    for (u32 lo = 0; lo < 65536; lo += 8) {
      __m128i a = _mm_add_epi16(_mm_set1_epi16((short)lo), _mm_set_epi16(7, 6, 5, 4, 3, 2, 1, 0));
      same("vpmaddubsw", arm(f, a, b), _mm_maddubs_epi16(a, b), a, b); n += 8;
    }
  }
  InterlockedAdd64(&cases, n); return 0;
}

static u64 rng = 0x2545F4914F6CDD1Dull;
static u64 next64(void) { rng ^= rng << 13; rng ^= rng >> 7; rng ^= rng << 17; return rng; }
static const u16 edge[] = { 0, 1, 2, 0x7e, 0x7f, 0x80, 0x81, 0xfe, 0xff, 0x100, 0x3fff, 0x4000, 0x7ffe, 0x7fff, 0x8000, 0x8001, 0xc000, 0xff00, 0xff7f, 0xff80, 0xfffe, 0xffff, 0x807f, 0x7f80 };
static __m128i vec(void) {
  u16 w[8]; u64 mode = next64() % 4;
  for (int k = 0; k < 8; k++) { u64 r = next64(); w[k] = mode == 0 || mode == 3 && r & 1 ? (u16)(r >> 8) : edge[(r >> 8) % (sizeof edge / 2)]; }
  return _mm_loadu_si128((void *)w);
}

int main(int argc, char **argv) {
  long n = argc > 2 ? atol(argv[2]) : 200000, full = argc > 3 ? atol(argv[3]) : 1; load(argv[1]); setup();
#define NAMES(nm, ins) static Fn p_##nm; p_##nm = find("_v_" #nm);
  TWO(NAMES) SHIFTS(NAMES)
#define C2(nm, ins) same(#nm, arm(p_##nm, a, b), ins(a, b), a, b);
  long two = 0, sh = 0;
  for (long t = 0; t < n; t++, two++) { __m128i a = vec(), b = vec(); TWO(C2) }
  for (u32 v = 0; v < 65536; v++) for (int k = 0; k < 8; k++) {           /* every word in every lane, for the packs */
    u16 w[8]; __m128i b = vec(); _mm_storeu_si128((void *)w, vec()); w[k] = (u16)v; __m128i a = _mm_loadu_si128((void *)w);
    C2(vpacksswb, _mm_packs_epi16) C2(vpackuswb, _mm_packus_epi16)
    { __m128i t = a; a = b; b = t; C2(vpacksswb, _mm_packs_epi16) C2(vpackuswb, _mm_packus_epi16) }
  }
  for (long t = 0; t < n / 50 + 1; t++) for (u64 c = 0; c < 84; c++, sh++) {
    static const u64 big[] = { 0xffffffffffffffffull, 0x100000000ull, 0x10000ull, 0x8000000000000000ull };
    __m128i a = vec(), b = _mm_set_epi64x(next64(), c < 80 ? c : big[c - 80]); SHIFTS(C2)
  }
  printf("two operands: %ld cases each; shifts: %ld each; packs: every word in every lane\n", two, sh);
  if (full) { HANDLE h[4]; for (int i = 0; i < 4; i++) h[i] = CreateThread(0, 1 << 20, madd, 0, 0, 0); WaitForMultipleObjects(4, h, 1, INFINITE); printf("vpmaddubsw: %lld cases\n", cases); }
  printf("mismatches %lld\n", fails); return fails ? 1 : 0;
}
#endif
