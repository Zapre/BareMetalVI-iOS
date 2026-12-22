/* Exactness check for the float helpers rt_vec.h writes in vector form (RT_FV) and for the late-check ones (RT_NL):
 * each must give the same bits as its scalar helper (<name>_scalar) for every input. rcpps and rsqrtps are compared
 * over all 2^32 inputs (first argument "all"), or over every sign, exponent and table index with the interval's ends.
 * The others take lanes from edge values (zeros, denormals, limits, infinities, quiet and signalling NaNs of both
 * signs, the integer limits and their neighbours) and random bits. The 256-bit pair helpers (y_*) are compared with
 * the two halves, the masked moves with memory where only the selected lanes may be touched, and the barrier-free
 * access forms with the plain accesses. Prints one line; a mismatch prints the inputs and the run exits 1. Built for
 * the host by tests/vec_float.rs (x86-64 on a PC, arm64 on a Mac). */
#define IMAGE_BASE 0x140000000ull
#include "rt.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#ifndef RT_FVEC
#error "the vector-form float helpers are off (RT_SCALAR_FLOAT_HELPERS, or not clang)"
#endif

static u64 rng = 0x2545F4914F6CDD1Dull;
static u64 next64(void) { rng ^= rng << 13; rng ^= rng >> 7; rng ^= rng << 17; return rng; }

static const u32 edge32[] = {
    0x00000000u, 0x80000000u, 0x00000001u, 0x80000001u, 0x007fffffu, 0x807fffffu, 0x00800000u, 0x80800000u, 0x3f800000u,
    0xbf800000u, 0x7f7fffffu, 0xff7fffffu, 0x7f800000u, 0xff800000u, 0x7fc00000u, 0xffc00000u, 0x7f800001u, 0xff800001u,
    0x7fa00000u, 0x7fffffffu, 0xffc00001u, 0x3f000000u, 0xbf000000u, 0x4b000000u, 0x33800000u, 0x4effffffu, 0x4f000000u,
    0xcf000000u, 0xcf000001u, 0x4f800000u, 0x5f000000u, 0xdf000000u, 0x3fc00000u, 0x40200000u, 0xbfc00000u, 0x7e800000u,
    0x7e7fffffu, 0x7effffffu};
static const u64 edge64[] = {
    0, 0x8000000000000000ull, 1, 0x8000000000000001ull, 0x000fffffffffffffull, 0x0010000000000000ull, 0x3ff0000000000000ull,
    0xbff0000000000000ull, 0x7fefffffffffffffull, 0xffefffffffffffffull, 0x7ff0000000000000ull, 0xfff0000000000000ull,
    0x7ff8000000000000ull, 0xfff8000000000000ull, 0x7ff0000000000001ull, 0xfff0000000000001ull, 0x7ff4000000000000ull,
    0x7fffffffffffffffull, 0xfff8000000000001ull, 0x3fe0000000000000ull, 0x41dfffffffc00000ull, 0x41e0000000000000ull,
    0xc1e0000000000000ull, 0xc1e0000000200000ull, 0xc1e00000001fffffull, 0x43e0000000000000ull, 0xc3e0000000000000ull,
    0x43dfffffffffffffull, 0xc3e0000000000001ull};
#define N(a) (sizeof(a) / sizeof(a)[0])

static u32 lane_f(void) {
  u64 r = next64();
  switch (r & 7) {
  case 0: case 1: return edge32[(r >> 8) % N(edge32)];
  case 2: return (u32)(r >> 16) & 0x807fffffu;
  case 3: return (u32)(r >> 16);
  default: return (0x3c000000u + (u32)((r >> 20) % 0x08000000u)) | (u32)(r >> 63) << 31;
  }
}
static u64 lane_d(void) {
  u64 r = next64();
  switch (r & 7) {
  case 0: case 1: return edge64[(r >> 8) % N(edge64)];
  case 2: return next64() & 0x800fffffffffffffull;
  case 3: return next64();
  default: return (0x3800000000000000ull + (next64() % 0x0100000000000000ull)) | (r & 0x8000000000000000ull);
  }
}
/* Mostly vectors without a NaN, so that the fast paths and the slow ones both run. */
static X128 vf(void) {
  X128 x; int plain = next64() & 1;
  for (int k = 0; k < 4; k++) {
    u32 v = lane_f();
    if (plain) while ((v << 1) > 0xff000000u) v = lane_f();
    x.d[k] = v;
  }
  return x;
}
static X128 vd(void) {
  X128 x; int plain = next64() & 1;
  for (int k = 0; k < 2; k++) {
    u64 v = lane_d();
    if (plain) while ((v << 1) > 0xffe0000000000000ull) v = lane_d();
    x.q[k] = v;
  }
  return x;
}

static long fails;
static void check(const char *name, X128 fast, X128 slow, X128 a, X128 b, X128 c) {
  if (fast.q[0] == slow.q[0] && fast.q[1] == slow.q[1]) return;
  if (fails++ < 20)
    printf("MISMATCH %s a=%016llx%016llx b=%016llx%016llx c=%016llx%016llx vector=%016llx%016llx scalar=%016llx%016llx\n",
           name, (unsigned long long)a.q[1], (unsigned long long)a.q[0], (unsigned long long)b.q[1],
           (unsigned long long)b.q[0], (unsigned long long)c.q[1], (unsigned long long)c.q[0],
           (unsigned long long)fast.q[1], (unsigned long long)fast.q[0], (unsigned long long)slow.q[1],
           (unsigned long long)slow.q[0]);
}
static void check32(const char *name, u32 fast, u32 slow, X128 a) {
  X128 f = xz(), s = xz(); f.d[0] = fast; s.d[0] = slow; check(name, f, s, a, xz(), xz());
}

/* rcpps and rsqrtps of four inputs, against the bit formulas. */
static void approx4(X128 x) {
  X128 p, q;
  for (int k = 0; k < 4; k++) { p.d[k] = rcp_bits(x.d[k]); q.d[k] = rsqrt_bits(x.d[k]); }
  check("vrcpps", h_vrcpps(x), p, x, xz(), xz());
  check("vrsqrtps", h_vrsqrtps(x), q, x, xz(), xz());
}

int main(int argc, char **argv) {
  long n = argc > 1 && strcmp(argv[1], "all") ? atol(argv[1]) : 200000, approx = 0, cases = 0;
  if (argc > 1 && !strcmp(argv[1], "all")) {
    /* argv[2], argv[3]: this process's share, for runs in parallel. */
    u64 part = argc > 3 ? strtoull(argv[2], 0, 0) : 0, parts = argc > 3 ? strtoull(argv[3], 0, 0) : 1;
    u64 lo = (part << 32) / parts, hi = ((part + 1) << 32) / parts;
    for (u64 v = lo & ~3ull; v < hi; v += 4) {
      X128 x; for (int k = 0; k < 4; k++) x.d[k] = (u32)(v + k);
      approx4(x); approx += 4;
    }
    printf("rcpps, rsqrtps: %ld inputs\nmismatches %ld\n", approx, fails);
    return fails ? 1 : 0;
  }
  /* Every sign and exponent with every index, at both ends of the index's interval and in the middle. */
  for (u32 se = 0; se < 512; se++)
    for (u32 i = 0; i < 2048; i++) {
      X128 x; u32 b = se << 23 | i << 12;
      x.d[0] = b; x.d[1] = b | 1; x.d[2] = b | 0x7ff; x.d[3] = b | 0xfff;
      approx4(x); approx += 4;
    }

  for (long t = 0; t < n; t++) {
    X128 a = vf(), b = vf(), c = vf(), e = vf(), A = vd(), B = vd(), C = vd(), E = vd(), z = xz();
#define F2(nm) check(#nm, h_##nm(a, b), h_##nm##_scalar(a, b), a, b, z);
#define D2(nm) check(#nm, h_##nm(A, B), h_##nm##_scalar(A, B), A, B, z);
    F2(vhsubps) F2(vaddsubps) F2(vrcpss) F2(vrsqrtss) D2(vhaddpd) D2(vhsubpd) D2(vaddsubpd)
    check("vsqrtps", h_vsqrtps(a), h_vsqrtps_scalar(a), a, z, z);
    check("vsqrtpd", h_vsqrtpd(A), h_vsqrtpd_scalar(A), A, z, z);
    check("vcvttps2dq", h_vcvttps2dq(a), h_vcvttps2dq_scalar(a), a, z, z);
    check("vcvtps2dq", h_vcvtps2dq(a), h_vcvtps2dq_scalar(a), a, z, z);
    check32("mskps", mskps(a), mskps_scalar(a), a);
    { X128 r; r.q[0] = next64(); r.q[1] = next64(); check32("mskb", mskb(r), mskb_scalar(r), r); }
    int imm = (int)(next64() & 0xff);
    check("vdpps", h_vdpps(a, b, imm), h_vdpps_scalar(a, b, imm), a, b, z);
    check("vdpps 0xff", h_vdpps(a, b, 0xff), h_vdpps_scalar(a, b, 0xff), a, b, z);
    check("vdpps 0x7f", h_vdpps(a, b, 0x7f), h_vdpps_scalar(a, b, 0x7f), a, b, z);
    check("vdpps 0x71", h_vdpps(a, b, 0x71), h_vdpps_scalar(a, b, 0x71), a, b, z);
    approx4(a);
    /* cvttss2si, cvttsd2si: the same comparisons as the header's portable form. */
    {
      double v = (double)a.f[0], w = A.g[0];
      X128 r = z, s = z;
      r.d[0] = (u32)cvtt32(v); r.d[1] = (u32)cvtt32(w); r.q[1] = (u64)cvtt64(w);
      s.d[0] = (u32)((v != v || v >= 2147483648.0 || v <= -2147483649.0) ? INT32_MIN : (s32)v);
      s.d[1] = (u32)((w != w || w >= 2147483648.0 || w <= -2147483649.0) ? INT32_MIN : (s32)w);
      s.q[1] = (u64)((w != w || w >= 9223372036854775808.0 || w < -9223372036854775808.0) ? INT64_MIN : (s64)w);
      check("cvtt", r, s, a, A, z);
    }
#define P2(nm, w, x, y, v) { Y r = y_##nm(w, x, y, v); check("y_" #nm " low", r.l, h_##nm(w, x), w, x, z); check("y_" #nm " high", r.h, h_##nm(y, v), y, v, z); }
    P2(vaddps, a, b, c, e) P2(vsubps, a, b, c, e) P2(vmulps, a, b, c, e) P2(vdivps, a, b, c, e)
    P2(vaddpd, A, B, C, E) P2(vsubpd, A, B, C, E) P2(vmulpd, A, B, C, E) P2(vdivpd, A, B, C, E)
#ifdef RT_NEON_HELPERS
    F2(vaddps) F2(vsubps) F2(vmulps) F2(vdivps) F2(vhaddps) D2(vaddpd) D2(vsubpd) D2(vmulpd) D2(vdivpd)
#endif
    for (int m = 0; m < 4; m++) {
      Y r = y_fma_ps(a, b, c, m & 1, m >> 1, b, c, e, m & 1, m >> 1);
      check("y_fma_ps low", r.l, h_fma_ps(a, b, c, m & 1, m >> 1), a, b, c);
      check("y_fma_ps high", r.h, h_fma_ps(b, c, e, m & 1, m >> 1), b, c, e);
      r = y_fma_pd(A, B, C, m & 1, m >> 1, B, C, E, m & 1, m >> 1);
      check("y_fma_pd low", r.l, h_fma_pd(A, B, C, m & 1, m >> 1), A, B, C);
      check("y_fma_pd high", r.h, h_fma_pd(B, C, E, m & 1, m >> 1), B, C, E);
#ifdef RT_NEON_HELPERS
      check("fma_ps", h_fma_ps(a, b, c, m & 1, m >> 1), h_fma_ps_scalar(a, b, c, m & 1, m >> 1), a, b, c);
      check("fma_pd", h_fma_pd(A, B, C, m & 1, m >> 1), h_fma_pd_scalar(A, B, C, m & 1, m >> 1), A, B, C);
      check("fma_ss", h_fma_ss(e, a, b, c, m & 1, m >> 1), h_fma_ss_scalar(e, a, b, c, m & 1, m >> 1), a, b, c);
      check("fma_sd", h_fma_sd(E, A, B, C, m & 1, m >> 1), h_fma_sd_scalar(E, A, B, C, m & 1, m >> 1), A, B, C);
#endif
    }
    /* Masked moves: every pattern of the mask's signs, other mask bits random. */
    {
      u8 mem[16], was[16]; X128 mk, r = z, v = vf();
      int pat = (int)(t & 15);
      memcpy(mem, &b, 16); memcpy(was, mem, 16);
      for (int k = 0; k < 4; k++) mk.d[k] = ((u32)next64() >> 1) | (u32)(pat >> k & 1) << 31;
      for (int k = 0; k < 4; k++) r.d[k] = pat >> k & 1 ? b.d[k] : 0;
      check("vmaskmovps load", h_maskld_d(mem, mk), r, b, mk, z);
      h_maskst_d(mem, mk, v);
      for (int k = 0; k < 4; k++) r.d[k] = pat >> k & 1 ? v.d[k] : b.d[k];
      check("vmaskmovps store", ld128(mem), r, b, mk, v);
      memcpy(mem, was, 16);
      for (int k = 0; k < 2; k++) mk.q[k] = (next64() >> 1) | (u64)(pat >> k & 1) << 63;
      for (int k = 0; k < 2; k++) r.q[k] = pat >> k & 1 ? b.q[k] : 0;
      check("vmaskmovpd load", h_maskld_q(mem, mk), r, b, mk, z);
      h_maskst_q(mem, mk, v);
      for (int k = 0; k < 2; k++) r.q[k] = pat >> k & 1 ? v.q[k] : b.q[k];
      check("vmaskmovpd store", ld128(mem), r, b, mk, v);
    }
    /* The access forms move the same bytes as the plain accesses. */
    {
      _Alignas(16) u8 mem[32]; X128 r = z, s = z;
      memcpy(mem, &a, 16); memcpy(mem + 16, &b, 16);
      r.w[0] = a_ld16(mem + 2); r.w[1] = t_ld16(mem + 4); r.w[2] = k_ld16(mem + 6); r.w[3] = k_ld8(mem + 9);
      r.d[2] = a_ld32(mem + 4) ^ t_ld32(mem + 8); r.d[3] = k_ld32(mem + 12);
      s.w[0] = a.w[1]; s.w[1] = a.w[2]; s.w[2] = a.w[3]; s.w[3] = a.b[9]; s.d[2] = a.d[1] ^ a.d[2]; s.d[3] = a.d[3];
      check("aligned loads", r, s, a, b, z);
      r.q[0] = a_ld64(mem + 8); r.q[1] = t_ld64(mem) ^ p_ld64(mem + 8) ^ k_ld64(mem + 16);
      s.q[0] = a.q[1]; s.q[1] = a.q[0] ^ a.q[1] ^ b.q[0];
      check("aligned loads 64", r, s, a, b, z);
#define LX(f, g) check(#f, f(mem + 8), g(mem + 8), a, b, z);
      LX(a_ldx16, ldx16) LX(a_ldx32, ldx32) LX(a_ldx64, ldx64) LX(t_ldx16, ldx16) LX(t_ldx32, ldx32) LX(t_ldx64, ldx64)
      LX(k_ldx8, ldx8) LX(k_ldx16, ldx16) LX(k_ldx32, ldx32) LX(k_ldx64, ldx64) LX(k_ld128, ld128) LX(y_ld128, ld128)
      LX(yt_ld128, ld128)
      a_st16(mem, c.q[0]); t_st16(mem + 2, c.q[0] >> 16); a_st32(mem + 4, c.q[0] >> 32); t_st32(mem + 8, c.q[1]);
      a_st32(mem + 12, c.q[1] >> 32);
      check("aligned stores", ld128(mem), c, c, z, z);
      a_st64(mem, a.q[0]); t_st64(mem + 8, a.q[1]);
      check("aligned stores 64", ld128(mem), a, a, z, z);
      p_st64(mem, b.q[1]); p_st64(mem + 8, b.q[0]); r.q[0] = b.q[1]; r.q[1] = b.q[0];
      check("push slots", ld128(mem), r, b, z, z);
      y_st128(mem, c); check("y_st128", ld128(mem), c, c, z, z);
      yt_st128(mem, e); check("yt_st128", ld128(mem), e, e, z, z);
    }
    cases++;
  }
  printf("rcpps, rsqrtps: %ld inputs; the other helpers: %ld cases each\nmismatches %ld\n", approx, cases, fails);
  return fails ? 1 : 0;
}
