/* What a64_to_c.py's output runs on: the register file and the few operations that are more than one C expression. */
#pragma once
#include <math.h>
#include <stdint.h>
#include <string.h>
typedef uint8_t u8; typedef uint16_t u16; typedef uint32_t u32; typedef uint64_t u64;
typedef int8_t s8; typedef int16_t s16; typedef int32_t s32; typedef int64_t s64;
typedef union __attribute__((packed, aligned(1))) { u8 b[16]; u16 h[8]; u32 s[4]; u64 d[2]; float f[4]; double g[2]; } V;
typedef struct { u64 x[32], sp; int nf, zf, cf, vf; V v[32]; void *host; } A64;
typedef struct { u64 n, ish, ishld, ishst, acq, rel; } Count;
typedef struct { const char *name; u64 at; void (*fn)(A64 *); } A64Fn;
typedef struct { u64 va, size, file, filesize; } A64Seg;
extern Count cnt[];
extern const A64Fn a64_fns[];
extern const unsigned a64_nfns;
extern const A64Seg a64_segs[];
extern const u64 a64_base, a64_img, a64_guard[];          /* a64_guard: slots that hold the address of __stack_chk_guard */
__attribute__((noreturn)) void a64_unknown(A64 *s, u64 at, const char *what);
__attribute__((noreturn)) void a64_brk(A64 *s);
#define A64I static inline __attribute__((always_inline, unused))
#define FLAGS(W, U, SH) \
  A64I U adds##W(A64 *s, U a, U b) { U r = a + b; s->nf = r >> SH & 1; s->zf = r == 0; s->cf = r < a; s->vf = (~(a ^ b) & (a ^ r)) >> SH & 1; return r; } \
  A64I U subs##W(A64 *s, U a, U b) { U r = a - b; s->nf = r >> SH & 1; s->zf = r == 0; s->cf = a >= b; s->vf = ((a ^ b) & (a ^ r)) >> SH & 1; return r; } \
  A64I U ror##W(U a, unsigned n) { n &= SH; return n ? a >> n | a << (W - n) : a; }
FLAGS(32, u32, 31) FLAGS(64, u64, 63)
A64I u32 sdiv32(u32 a, u32 b) { return b == 0 ? 0 : b == ~0u ? 0 - a : (u32)((s32)a / (s32)b); }
A64I u64 sdiv64(u64 a, u64 b) { return b == 0 ? 0 : b == ~0ull ? 0 - a : (u64)((s64)a / (s64)b); }
A64I void fcmp(A64 *s, double a, double b) {
  if (a != a || b != b) { s->nf = s->zf = 0; s->cf = s->vf = 1; }
  else { s->nf = a < b; s->zf = a == b; s->cf = a >= b; s->vf = 0; }
}
A64I s64 tos64(double v) { return v != v ? 0 : v >= 9223372036854775808.0 ? INT64_MAX : v < -9223372036854775808.0 ? INT64_MIN : (s64)v; }
A64I s32 tos32(double v) { return v != v ? 0 : v >= 2147483647.0 ? INT32_MAX : v <= -2147483648.0 ? INT32_MIN : (s32)v; }
A64I s64 sat(s64 v, s64 lo, s64 hi) { return v < lo ? lo : v > hi ? hi : v; }
#define sat_s8(v) sat(v, -128, 127)
#define sat_s16(v) sat(v, -32768, 32767)
#define sat_s32(v) sat(v, INT32_MIN, INT32_MAX)
#define sat_u8(v) sat(v, 0, 255)
#define sat_u16(v) sat(v, 0, 65535)
#define sat_u32(v) sat(v, 0, UINT32_MAX)
#define sat_uu8(v) ((v) > 255 ? 255 : (v))
#define sat_uu16(v) ((v) > 65535 ? 65535 : (v))
/* By a signed count: left when positive, right when negative. */
A64I u64 ushl(u64 a, s8 n, int w) { return n >= w || n <= -w ? 0 : n >= 0 ? a << n : a >> -n; }
A64I u64 sshl(s64 a, s8 n, int w) { return n >= w ? 0 : n >= 0 ? (u64)a << n : (u64)(a >> (-n > 63 ? 63 : -n)); }
A64I double nan_fmax(double a, double b) { return a != a ? a : b != b ? b : a > b ? a : b; }
A64I double nan_fmin(double a, double b) { return a != a ? a : b != b ? b : a < b ? a : b; }
