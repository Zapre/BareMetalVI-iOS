/* VEX/AVX helpers. Every helper works on one 128-bit half (X128); a 256-bit
 * instruction applies it to the low and the high half, except the cross-lane
 * ones, which take and return Y. The name is `h_` plus the lower-case mnemonic.
 * Semantics follow the Intel SDM; they are checked against Rosetta 2 by tests/diff.rs. */
typedef struct { X128 l, h; } Y;
#define LP(n) for (int k = 0; k < (n); k++)
/* With -DRT_NEON_HELPERS (on by default in lift-all.sh; BAREMETAL_LIFT_NEON_HELPERS=0 disables it) on arm64,
 * the helpers that have a NEON fast path at the end of this file keep their scalar body as <name>_scalar:
 * the fast path falls back to it and the exactness tests compare the two. Without the define the names, and
 * the code, stay scalar. */
#if defined(RT_NEON_HELPERS) && defined(__aarch64__)
#define RT_NH(n) n##_scalar
#else
#define RT_NH(n) n
#endif
/* The float helpers in vector form (rcpps, sqrtps, the horizontal ones, conversions, sign masks) near the end of this
 * file; -DRT_SCALAR_FLOAT_HELPERS keeps the scalar bodies. tests/vec_float.rs compares the two bit for bit. */
#if defined(__clang__) && !defined(RT_SCALAR_FLOAT_HELPERS)
#define RT_FVEC 1
#define RT_FV(n) n##_scalar
#else
#define RT_FV(n) n
#endif
/* The float fast paths that check the x86 NaN rule late (the "late-check float fast paths" block at the end of
 * this file): written in clang's generic vector types, so they exist with -DRT_NEON_HELPERS on every target. */
#if defined(RT_NEON_HELPERS) && defined(__clang__)
#define RT_NL(n) n##_scalar
#else
#define RT_NL(n) n
#endif
/* With clang (unless -DRT_SCALAR_INT_HELPERS), the integer helpers listed in the block "integer helpers in
 * clang's vector types" near the end of this file are written with clang's target-independent vector types and
 * builtins: NEON on arm64 and SSE on x86-64 from the same source, where the scalar loops compiled to 27-110
 * arm64 instructions each. Their scalar bodies stay as <name>_scalar; tests/vec_generic.rs compares the two
 * bit for bit, and the differential tests compare the lifted helpers with the x86 CPU. */
#if defined(__clang__) && !defined(RT_SCALAR_INT_HELPERS)
#define RT_GVEC 1
#define RT_GV(n) n##_scalar
#else
#define RT_GV(n) n
#endif

#if defined(__clang__)
typedef float rt_v4f __attribute__((vector_size(16)));
typedef double rt_v2d __attribute__((vector_size(16)));
typedef s32 rt_v4i __attribute__((vector_size(16)));
typedef s64 rt_v2i __attribute__((vector_size(16)));
/* Is a lane NaN (of one vector, or of either of two)? fmaxv and fmax give NaN when an operand is NaN, so on arm64
 * this is fmaxv, fcmp and the branch, half of what a compare mask and its reduction take. Not under FPCR.AH
 * (-DRT_FPCR_AH), which gives them x86's rule: the second operand. */
#if defined(__aarch64__) && !defined(RT_FPCR_AH)
RT_INL int nl_nanf(rt_v4f r) { float m = vmaxvq_f32((float32x4_t)r); return m != m; }
RT_INL int nl_nand(rt_v2d r) { double m = vmaxvq_f64((float64x2_t)r); return m != m; }
RT_INL int nl_nanf2(rt_v4f r, rt_v4f s) { float m = vmaxvq_f32(vmaxq_f32((float32x4_t)r, (float32x4_t)s)); return m != m; }
RT_INL int nl_nand2(rt_v2d r, rt_v2d s) { double m = vmaxvq_f64(vmaxq_f64((float64x2_t)r, (float64x2_t)s)); return m != m; }
#else
RT_INL int nl_nanf(rt_v4f r) { rt_v4i m = r != r; return __builtin_reduce_or(m) != 0; }
RT_INL int nl_nand(rt_v2d r) { rt_v2i m = r != r; return __builtin_reduce_or(m) != 0; }
RT_INL int nl_nanf2(rt_v4f r, rt_v4f s) { rt_v4i m = (r != r) | (s != s); return __builtin_reduce_or(m) != 0; }
RT_INL int nl_nand2(rt_v2d r, rt_v2d s) { rt_v2i m = (r != r) | (s != s); return __builtin_reduce_or(m) != 0; }
#endif
#endif

static inline X128 xz(void) { X128 r; r.q[0] = 0; r.q[1] = 0; return r; }
static inline X128 ldx8(const u8 *p) { X128 r = xz(); r.b[0] = *p; return r; }
static inline X128 ldx16(const u8 *p) { X128 r = xz(); r.w[0] = ld16(p); return r; }
static inline X128 ldx32(const u8 *p) { X128 r = xz(); r.d[0] = ld32(p); return r; }
static inline X128 ldx64(const u8 *p) { X128 r = xz(); r.q[0] = ld64(p); return r; }

/* ---- floating point, lane-wise ---- */
#define FB(nm, op) \
  static inline X128 RT_NL(h_v##nm##ps)(X128 a, X128 b) { X128 r; LP(4) r.f[k] = nanfix_f(a.f[k] op b.f[k], a.f[k], b.f[k]); return r; } \
  static inline X128 RT_NL(h_v##nm##pd)(X128 a, X128 b) { X128 r; LP(2) r.g[k] = nanfix_d(a.g[k] op b.g[k], a.g[k], b.g[k]); return r; } \
  static inline X128 h_v##nm##ss(X128 a, X128 b) { a.f[0] = nanfix_f(a.f[0] op b.f[0], a.f[0], b.f[0]); return a; } \
  static inline X128 h_v##nm##sd(X128 a, X128 b) { a.g[0] = nanfix_d(a.g[0] op b.g[0], a.g[0], b.g[0]); return a; }
FB(add, +) FB(sub, -) FB(mul, *) FB(div, /)
/* x86 min/max return the second operand when either is NaN or both are equal. */
#define FM(nm, op) \
  static inline X128 h_v##nm##ps(X128 a, X128 b) { X128 r; LP(4) r.f[k] = a.f[k] op b.f[k] ? a.f[k] : b.f[k]; return r; } \
  static inline X128 h_v##nm##pd(X128 a, X128 b) { X128 r; LP(2) r.g[k] = a.g[k] op b.g[k] ? a.g[k] : b.g[k]; return r; } \
  static inline X128 h_v##nm##ss(X128 a, X128 b) { a.f[0] = a.f[0] op b.f[0] ? a.f[0] : b.f[0]; return a; } \
  static inline X128 h_v##nm##sd(X128 a, X128 b) { a.g[0] = a.g[0] op b.g[0] ? a.g[0] : b.g[0]; return a; }
FM(min, <) FM(max, >)

static inline X128 RT_FV(h_vsqrtps)(X128 a) { X128 r; LP(4) r.f[k] = nanfix_f(sqrtf(a.f[k]), a.f[k], a.f[k]); return r; }
static inline X128 RT_FV(h_vsqrtpd)(X128 a) { X128 r; LP(2) r.g[k] = nanfix_d(sqrt(a.g[k]), a.g[k], a.g[k]); return r; }
static inline X128 h_vsqrtss(X128 a, X128 b) { a.f[0] = nanfix_f(sqrtf(b.f[0]), b.f[0], b.f[0]); return a; }
static inline X128 h_vsqrtsd(X128 a, X128 b) { a.g[0] = nanfix_d(sqrt(b.g[0]), b.g[0], b.g[0]); return a; }

/* rcpps / rsqrtps: Intel's 12-bit approximations, reproduced from their observable table
 * (index = top 11 / 10 mantissa bits, midpoint, round to nearest on a 2^-13 grid). */
static inline u32 rcp_bits(u32 x) {
  u32 sgn = x & 0x80000000u, e = (x >> 23) & 0xff, m = x & 0x7fffff;
  if (e == 255) return m ? x | 0x400000u : sgn;                 /* NaN stays, inf -> 0 */
  if (e == 0) return sgn | 0x7f800000u;                          /* zero and denormals -> inf */
  if (e >= 253) return sgn;                                      /* result would be denormal */
  u32 i = m >> 12;
  u32 v = (u32)__builtin_roundeven(8192.0 / (1.0 + ((double)i + 0.5) / 2048.0));
  return sgn | ((253 - e) << 23) | ((v - 4096) << 11);
}
static inline u32 rsqrt_bits(u32 x) {
  u32 sgn = x & 0x80000000u, e = (x >> 23) & 0xff, m = x & 0x7fffff;
  if (e == 255) return m ? x | 0x400000u : (sgn ? 0xffc00000u : 0);
  if (e == 0) return sgn | 0x7f800000u;
  if (sgn) return 0xffc00000u;
  u32 i = m >> 13;
  double xo = 1.0 + ((double)i + 0.5) / 1024.0;
  if (e & 1) { u32 v = (u32)__builtin_roundeven(8192.0 / sqrt(xo)); return ((126 + (127 - e) / 2) << 23) | ((v - 4096) << 11); }
  u32 v = (u32)__builtin_roundeven(4096.0 * 1.4142135623730951 / sqrt(xo));
  return ((127 + (126 - (s32)e) / 2) << 23) | ((v - 4096) << 11);
}
static inline X128 RT_FV(h_vrcpps)(X128 a) { X128 r; LP(4) r.d[k] = rcp_bits(a.d[k]); return r; }
static inline X128 RT_FV(h_vrsqrtps)(X128 a) { X128 r; LP(4) r.d[k] = rsqrt_bits(a.d[k]); return r; }
static inline X128 RT_FV(h_vrcpss)(X128 a, X128 b) { a.d[0] = rcp_bits(b.d[0]); return a; }
static inline X128 RT_FV(h_vrsqrtss)(X128 a, X128 b) { a.d[0] = rsqrt_bits(b.d[0]); return a; }

static inline double rnd_d(double x, int m) {
  switch ((m & 4) ? 0 : (m & 3)) {
  case 0: return __builtin_roundeven(x);
  case 1: return __builtin_floor(x);
  case 2: return __builtin_ceil(x);
  default: return __builtin_trunc(x);
  }
}
static inline float rnd_f(float x, int m) {
  switch ((m & 4) ? 0 : (m & 3)) {
  case 0: return __builtin_roundevenf(x);
  case 1: return __builtin_floorf(x);
  case 2: return __builtin_ceilf(x);
  default: return __builtin_truncf(x);
  }
}
static inline X128 h_vroundps(X128 a, int m) { X128 r; LP(4) r.f[k] = rnd_f(a.f[k], m); return r; }
static inline X128 h_vroundpd(X128 a, int m) { X128 r; LP(2) r.g[k] = rnd_d(a.g[k], m); return r; }
static inline X128 h_vroundss(X128 a, X128 b, int m) { a.f[0] = rnd_f(b.f[0], m); return a; }
static inline X128 h_vroundsd(X128 a, X128 b, int m) { a.g[0] = rnd_d(b.g[0], m); return a; }

static inline X128 RT_NL(h_vhaddps)(X128 a, X128 b) { X128 r; r.f[0] = nanfix_f(a.f[0] + a.f[1], a.f[0], a.f[1]); r.f[1] = nanfix_f(a.f[2] + a.f[3], a.f[2], a.f[3]); r.f[2] = nanfix_f(b.f[0] + b.f[1], b.f[0], b.f[1]); r.f[3] = nanfix_f(b.f[2] + b.f[3], b.f[2], b.f[3]); return r; }
static inline X128 RT_FV(h_vhsubps)(X128 a, X128 b) { X128 r; r.f[0] = nanfix_f(a.f[0] - a.f[1], a.f[0], a.f[1]); r.f[1] = nanfix_f(a.f[2] - a.f[3], a.f[2], a.f[3]); r.f[2] = nanfix_f(b.f[0] - b.f[1], b.f[0], b.f[1]); r.f[3] = nanfix_f(b.f[2] - b.f[3], b.f[2], b.f[3]); return r; }
static inline X128 RT_FV(h_vhaddpd)(X128 a, X128 b) { X128 r; r.g[0] = nanfix_d(a.g[0] + a.g[1], a.g[0], a.g[1]); r.g[1] = nanfix_d(b.g[0] + b.g[1], b.g[0], b.g[1]); return r; }
static inline X128 RT_FV(h_vhsubpd)(X128 a, X128 b) { X128 r; r.g[0] = nanfix_d(a.g[0] - a.g[1], a.g[0], a.g[1]); r.g[1] = nanfix_d(b.g[0] - b.g[1], b.g[0], b.g[1]); return r; }
static inline X128 RT_FV(h_vaddsubps)(X128 a, X128 b) { X128 r; LP(4) r.f[k] = (k & 1) ? nanfix_f(a.f[k] + b.f[k], a.f[k], b.f[k]) : nanfix_f(a.f[k] - b.f[k], a.f[k], b.f[k]); return r; }
static inline X128 RT_FV(h_vaddsubpd)(X128 a, X128 b) { X128 r; LP(2) r.g[k] = (k & 1) ? nanfix_d(a.g[k] + b.g[k], a.g[k], b.g[k]) : nanfix_d(a.g[k] - b.g[k], a.g[k], b.g[k]); return r; }

/* Compare predicates 0..31 (quiet/signalling variants behave the same without exceptions). */
static inline int cmp_pred(double a, double b, int p) {
  int un = a != a || b != b;
  switch (p & 15) {
  case 0: return !un && a == b;
  case 1: return !un && a < b;
  case 2: return !un && a <= b;
  case 3: return un;
  case 4: return un || a != b;
  case 5: return un || !(a < b);
  case 6: return un || !(a <= b);
  case 7: return !un;
  case 8: return un || a == b;
  case 9: return un || !(a >= b);
  case 10: return un || !(a > b);
  case 11: return 0;
  case 12: return !un && a != b;
  case 13: return !un && a >= b;
  case 14: return !un && a > b;
  default: return 1;
  }
}
static inline X128 RT_NH(h_vcmpps)(X128 a, X128 b, int p) { X128 r; LP(4) r.d[k] = cmp_pred(a.f[k], b.f[k], p) ? ~0u : 0; return r; }
static inline X128 h_vcmppd(X128 a, X128 b, int p) { X128 r; LP(2) r.q[k] = cmp_pred(a.g[k], b.g[k], p) ? ~0ull : 0; return r; }
static inline X128 h_vcmpss(X128 a, X128 b, int p) { a.d[0] = cmp_pred(a.f[0], b.f[0], p) ? ~0u : 0; return a; }
static inline X128 h_vcmpsd(X128 a, X128 b, int p) { a.q[0] = cmp_pred(a.g[0], b.g[0], p) ? ~0ull : 0; return a; }

/* ---- bitwise ---- */
#define BW(nm, e) static inline X128 h_##nm(X128 a, X128 b) { X128 r; LP(2) r.q[k] = (e); return r; }
BW(vxorps, a.q[k] ^ b.q[k]) BW(vxorpd, a.q[k] ^ b.q[k]) BW(vpxor, a.q[k] ^ b.q[k])
BW(vandps, a.q[k] & b.q[k]) BW(vandpd, a.q[k] & b.q[k]) BW(vpand, a.q[k] & b.q[k])
BW(vorps, a.q[k] | b.q[k]) BW(vorpd, a.q[k] | b.q[k]) BW(vpor, a.q[k] | b.q[k])
BW(vandnps, ~a.q[k] & b.q[k]) BW(vandnpd, ~a.q[k] & b.q[k]) BW(vpandn, ~a.q[k] & b.q[k])

/* ---- integer lane-wise ---- */
static inline int sat_s8(int v) { return v < -128 ? -128 : v > 127 ? 127 : v; }
static inline int sat_u8(int v) { return v < 0 ? 0 : v > 255 ? 255 : v; }
static inline int sat_s16(s64 v) { return v < -32768 ? -32768 : v > 32767 ? 32767 : (int)v; }
static inline int sat_u16(s64 v) { return v < 0 ? 0 : v > 65535 ? 65535 : (int)v; }
#define LB(nm, N, e) static inline X128 h_##nm(X128 a, X128 b) { X128 r; LP(N) { e; } return r; }
#define LBG(nm, N, e) static inline X128 RT_GV(h_##nm)(X128 a, X128 b) { X128 r; LP(N) { e; } return r; }
LB(vpminsq, 2, r.sq[k] = a.sq[k] < b.sq[k] ? a.sq[k] : b.sq[k]) LB(vpminuq, 2, r.q[k] = a.q[k] < b.q[k] ? a.q[k] : b.q[k])
LB(vpmaxsq, 2, r.sq[k] = a.sq[k] > b.sq[k] ? a.sq[k] : b.sq[k]) LB(vpmaxuq, 2, r.q[k] = a.q[k] > b.q[k] ? a.q[k] : b.q[k])
LBG(vpaddb, 16, r.b[k] = a.b[k] + b.b[k]) LBG(vpaddw, 8, r.w[k] = a.w[k] + b.w[k])
LB(vpaddd, 4, r.d[k] = a.d[k] + b.d[k]) LB(vpaddq, 2, r.q[k] = a.q[k] + b.q[k])
LBG(vpsubb, 16, r.b[k] = a.b[k] - b.b[k]) LBG(vpsubw, 8, r.w[k] = a.w[k] - b.w[k])
LB(vpsubd, 4, r.d[k] = a.d[k] - b.d[k]) LB(vpsubq, 2, r.q[k] = a.q[k] - b.q[k])
LBG(vpaddsb, 16, r.sb[k] = sat_s8(a.sb[k] + b.sb[k])) LBG(vpaddsw, 8, r.sw[k] = sat_s16(a.sw[k] + b.sw[k]))
LBG(vpaddusb, 16, r.b[k] = sat_u8(a.b[k] + b.b[k])) LBG(vpaddusw, 8, r.w[k] = sat_u16(a.w[k] + b.w[k]))
LBG(vpsubsb, 16, r.sb[k] = sat_s8(a.sb[k] - b.sb[k])) LBG(vpsubsw, 8, r.sw[k] = sat_s16(a.sw[k] - b.sw[k]))
LBG(vpsubusb, 16, r.b[k] = sat_u8(a.b[k] - b.b[k])) LBG(vpsubusw, 8, r.w[k] = sat_u16(a.w[k] - b.w[k]))
LBG(vpmullw, 8, r.w[k] = a.w[k] * b.w[k]) LB(vpmulld, 4, r.d[k] = a.d[k] * b.d[k])
LBG(vpmulhw, 8, r.sw[k] = (s16)(((s32)a.sw[k] * b.sw[k]) >> 16)) LBG(vpmulhuw, 8, r.w[k] = (u16)(((u32)a.w[k] * b.w[k]) >> 16))
LBG(vpmulhrsw, 8, r.sw[k] = (s16)((((s32)a.sw[k] * b.sw[k] >> 14) + 1) >> 1))
LB(vpmuludq, 2, r.q[k] = (u64)a.d[2 * k] * b.d[2 * k]) LB(vpmuldq, 2, r.sq[k] = (s64)a.sd[2 * k] * b.sd[2 * k])
LB(vpmaddwd, 4, r.d[k] = (u32)(a.sw[2 * k] * b.sw[2 * k]) + (u32)(a.sw[2 * k + 1] * b.sw[2 * k + 1]))
LBG(vpmaddubsw, 8, r.sw[k] = sat_s16(a.b[2 * k] * b.sb[2 * k] + a.b[2 * k + 1] * b.sb[2 * k + 1]))
LBG(vpavgb, 16, r.b[k] = (a.b[k] + b.b[k] + 1) >> 1) LBG(vpavgw, 8, r.w[k] = (a.w[k] + b.w[k] + 1) >> 1)
LBG(vpminsb, 16, r.sb[k] = a.sb[k] < b.sb[k] ? a.sb[k] : b.sb[k]) LBG(vpminsw, 8, r.sw[k] = a.sw[k] < b.sw[k] ? a.sw[k] : b.sw[k])
LB(vpminsd, 4, r.sd[k] = a.sd[k] < b.sd[k] ? a.sd[k] : b.sd[k]) LBG(vpminub, 16, r.b[k] = a.b[k] < b.b[k] ? a.b[k] : b.b[k])
LBG(vpminuw, 8, r.w[k] = a.w[k] < b.w[k] ? a.w[k] : b.w[k]) LB(vpminud, 4, r.d[k] = a.d[k] < b.d[k] ? a.d[k] : b.d[k])
LBG(vpmaxsb, 16, r.sb[k] = a.sb[k] > b.sb[k] ? a.sb[k] : b.sb[k]) LBG(vpmaxsw, 8, r.sw[k] = a.sw[k] > b.sw[k] ? a.sw[k] : b.sw[k])
LB(vpmaxsd, 4, r.sd[k] = a.sd[k] > b.sd[k] ? a.sd[k] : b.sd[k]) LBG(vpmaxub, 16, r.b[k] = a.b[k] > b.b[k] ? a.b[k] : b.b[k])
LBG(vpmaxuw, 8, r.w[k] = a.w[k] > b.w[k] ? a.w[k] : b.w[k]) LB(vpmaxud, 4, r.d[k] = a.d[k] > b.d[k] ? a.d[k] : b.d[k])
LBG(vpcmpeqb, 16, r.b[k] = a.b[k] == b.b[k] ? 0xff : 0) LBG(vpcmpeqw, 8, r.w[k] = a.w[k] == b.w[k] ? 0xffff : 0)
LB(vpcmpeqd, 4, r.d[k] = a.d[k] == b.d[k] ? ~0u : 0) LB(vpcmpeqq, 2, r.q[k] = a.q[k] == b.q[k] ? ~0ull : 0)
LBG(vpcmpgtb, 16, r.b[k] = a.sb[k] > b.sb[k] ? 0xff : 0) LBG(vpcmpgtw, 8, r.w[k] = a.sw[k] > b.sw[k] ? 0xffff : 0)
LB(vpcmpgtd, 4, r.d[k] = a.sd[k] > b.sd[k] ? ~0u : 0) LB(vpcmpgtq, 2, r.q[k] = a.sq[k] > b.sq[k] ? ~0ull : 0)
LB(vpsignb, 16, r.sb[k] = b.sb[k] < 0 ? -a.sb[k] : b.sb[k] == 0 ? 0 : a.sb[k])
LB(vpsignw, 8, r.sw[k] = b.sw[k] < 0 ? -a.sw[k] : b.sw[k] == 0 ? 0 : a.sw[k])
LB(vpsignd, 4, r.sd[k] = b.sd[k] < 0 ? (s32)(0u - a.d[k]) : b.sd[k] == 0 ? 0 : a.sd[k])
static inline X128 h_vpabsb(X128 a) { X128 r; LP(16) r.b[k] = a.sb[k] < 0 ? -a.sb[k] : a.sb[k]; return r; }
static inline X128 h_vpabsw(X128 a) { X128 r; LP(8) r.w[k] = a.sw[k] < 0 ? -a.sw[k] : a.sw[k]; return r; }
static inline X128 h_vpabsd(X128 a) { X128 r; LP(4) r.d[k] = a.sd[k] < 0 ? 0u - a.d[k] : a.d[k]; return r; }
static inline X128 h_vpsadbw(X128 a, X128 b) {
  X128 r; LP(2) { u32 s = 0; for (int j = 0; j < 8; j++) { int d = (int)a.b[8 * k + j] - (int)b.b[8 * k + j]; s += d < 0 ? -d : d; } r.q[k] = s; }
  return r;
}
/* Horizontal integer add/sub within each 128-bit lane. */
static inline X128 h_vphaddw(X128 a, X128 b) { X128 r; LP(4) { r.w[k] = a.w[2 * k] + a.w[2 * k + 1]; r.w[k + 4] = b.w[2 * k] + b.w[2 * k + 1]; } return r; }
static inline X128 h_vphaddd(X128 a, X128 b) { X128 r; LP(2) { r.d[k] = a.d[2 * k] + a.d[2 * k + 1]; r.d[k + 2] = b.d[2 * k] + b.d[2 * k + 1]; } return r; }
static inline X128 h_vphsubw(X128 a, X128 b) { X128 r; LP(4) { r.w[k] = a.w[2 * k] - a.w[2 * k + 1]; r.w[k + 4] = b.w[2 * k] - b.w[2 * k + 1]; } return r; }
static inline X128 h_vphsubd(X128 a, X128 b) { X128 r; LP(2) { r.d[k] = a.d[2 * k] - a.d[2 * k + 1]; r.d[k + 2] = b.d[2 * k] - b.d[2 * k + 1]; } return r; }
static inline X128 h_vphaddsw(X128 a, X128 b) { X128 r; LP(4) { r.sw[k] = sat_s16(a.sw[2 * k] + a.sw[2 * k + 1]); r.sw[k + 4] = sat_s16(b.sw[2 * k] + b.sw[2 * k + 1]); } return r; }
static inline X128 h_vphsubsw(X128 a, X128 b) { X128 r; LP(4) { r.sw[k] = sat_s16(a.sw[2 * k] - a.sw[2 * k + 1]); r.sw[k + 4] = sat_s16(b.sw[2 * k] - b.sw[2 * k + 1]); } return r; }

/* Packs. */
static inline X128 RT_GV(h_vpacksswb)(X128 a, X128 b) { X128 r; LP(8) { r.sb[k] = sat_s8(a.sw[k]); r.sb[k + 8] = sat_s8(b.sw[k]); } return r; }
static inline X128 RT_GV(h_vpackuswb)(X128 a, X128 b) { X128 r; LP(8) { r.b[k] = sat_u8(a.sw[k]); r.b[k + 8] = sat_u8(b.sw[k]); } return r; }
static inline X128 RT_NH(h_vpackssdw)(X128 a, X128 b) { X128 r; LP(4) { r.sw[k] = sat_s16(a.sd[k]); r.sw[k + 4] = sat_s16(b.sd[k]); } return r; }
static inline X128 h_vpackusdw(X128 a, X128 b) { X128 r; LP(4) { r.w[k] = sat_u16(a.sd[k]); r.w[k + 4] = sat_u16(b.sd[k]); } return r; }

/* Shifts: the count is the low qword of `cnt` (immediates are passed as a qword). */
#define SHF(nm, L, W, N, e) static inline X128 h_##nm(X128 a, X128 cnt) { X128 r; u64 c = cnt.q[0]; LP(N) { e; } return r; }
#define SHFG(nm, L, W, N, e) static inline X128 RT_GV(h_##nm)(X128 a, X128 cnt) { X128 r; u64 c = cnt.q[0]; LP(N) { e; } return r; }
SHFG(vpsllw, w, 16, 8, r.w[k] = c > 15 ? 0 : (u16)(a.w[k] << c)) SHFG(vpsrlw, w, 16, 8, r.w[k] = c > 15 ? 0 : a.w[k] >> c)
SHFG(vpsraw, w, 16, 8, r.sw[k] = a.sw[k] >> (c > 15 ? 15 : c))
SHF(vpslld, d, 32, 4, r.d[k] = c > 31 ? 0 : a.d[k] << c) SHF(vpsrld, d, 32, 4, r.d[k] = c > 31 ? 0 : a.d[k] >> c)
SHF(vpsrad, d, 32, 4, r.sd[k] = a.sd[k] >> (c > 31 ? 31 : c))
SHF(vpsllq, q, 64, 2, r.q[k] = c > 63 ? 0 : a.q[k] << c) SHF(vpsrlq, q, 64, 2, r.q[k] = c > 63 ? 0 : a.q[k] >> c)
static inline X128 h_vpslldq(X128 a, X128 cnt) { X128 r; u64 n = cnt.q[0] > 16 ? 16 : cnt.q[0]; LP(16) r.b[k] = k >= (int)n ? a.b[k - n] : 0; return r; }
static inline X128 h_vpsrldq(X128 a, X128 cnt) { X128 r; u64 n = cnt.q[0] > 16 ? 16 : cnt.q[0]; LP(16) r.b[k] = k + (int)n < 16 ? a.b[k + n] : 0; return r; }
/* Per-lane variable shifts (AVX2). */
LB(vpsllvd, 4, r.d[k] = b.d[k] > 31 ? 0 : a.d[k] << b.d[k]) LB(vpsrlvd, 4, r.d[k] = b.d[k] > 31 ? 0 : a.d[k] >> b.d[k])
LB(vpsravd, 4, r.sd[k] = a.sd[k] >> (b.d[k] > 31 ? 31 : b.d[k]))
LB(vpsllvq, 2, r.q[k] = b.q[k] > 63 ? 0 : a.q[k] << b.q[k]) LB(vpsrlvq, 2, r.q[k] = b.q[k] > 63 ? 0 : a.q[k] >> b.q[k])

/* ---- shuffles, within a 128-bit lane ---- */
static inline X128 h_vshufps(X128 a, X128 b, int m) { X128 r; r.f[0] = a.f[m & 3]; r.f[1] = a.f[(m >> 2) & 3]; r.f[2] = b.f[(m >> 4) & 3]; r.f[3] = b.f[(m >> 6) & 3]; return r; }
static inline X128 h_vshufpd(X128 a, X128 b, int m) { X128 r; r.g[0] = a.g[m & 1]; r.g[1] = b.g[(m >> 1) & 1]; return r; }
static inline X128 h_vunpcklps(X128 a, X128 b) { X128 r; r.f[0] = a.f[0]; r.f[1] = b.f[0]; r.f[2] = a.f[1]; r.f[3] = b.f[1]; return r; }
static inline X128 h_vunpckhps(X128 a, X128 b) { X128 r; r.f[0] = a.f[2]; r.f[1] = b.f[2]; r.f[2] = a.f[3]; r.f[3] = b.f[3]; return r; }
static inline X128 h_vunpcklpd(X128 a, X128 b) { X128 r; r.q[0] = a.q[0]; r.q[1] = b.q[0]; return r; }
static inline X128 h_vunpckhpd(X128 a, X128 b) { X128 r; r.q[0] = a.q[1]; r.q[1] = b.q[1]; return r; }
#define UNP(nm, L, N, off) static inline X128 h_##nm(X128 a, X128 b) { X128 r; LP(N / 2) { r.L[2 * k] = a.L[off + k]; r.L[2 * k + 1] = b.L[off + k]; } return r; }
#define UNPG(nm, L, N, off) static inline X128 RT_GV(h_##nm)(X128 a, X128 b) { X128 r; LP(N / 2) { r.L[2 * k] = a.L[off + k]; r.L[2 * k + 1] = b.L[off + k]; } return r; }
UNPG(vpunpcklbw, b, 16, 0) UNPG(vpunpckhbw, b, 16, 8) UNPG(vpunpcklwd, w, 8, 0) UNPG(vpunpckhwd, w, 8, 4)
UNP(vpunpckldq, d, 4, 0) UNP(vpunpckhdq, d, 4, 2) UNP(vpunpcklqdq, q, 2, 0) UNP(vpunpckhqdq, q, 2, 1)
static inline X128 h_vpshufd(X128 a, int m) { X128 r; LP(4) r.d[k] = a.d[(m >> (2 * k)) & 3]; return r; }
static inline X128 h_vpshufhw(X128 a, int m) { X128 r = a; LP(4) r.w[4 + k] = a.w[4 + ((m >> (2 * k)) & 3)]; return r; }
static inline X128 h_vpshuflw(X128 a, int m) { X128 r = a; LP(4) r.w[k] = a.w[(m >> (2 * k)) & 3]; return r; }
static inline X128 RT_NH(h_vpshufb)(X128 a, X128 b) { X128 r; LP(16) r.b[k] = (b.b[k] & 0x80) ? 0 : a.b[b.b[k] & 15]; return r; }
static inline X128 h_vpalignr(X128 a, X128 b, int n) {
  X128 r; u8 t[32]; memcpy(t, &b, 16); memcpy(t + 16, &a, 16);
  LP(16) r.b[k] = (k + n) < 32 ? t[k + n] : 0;
  return r;
}
static inline X128 h_vpermilps(X128 a, int m) { X128 r; LP(4) r.d[k] = a.d[(m >> (2 * k)) & 3]; return r; }
static inline X128 h_vpermilpsv(X128 a, X128 c) { X128 r; LP(4) r.d[k] = a.d[c.d[k] & 3]; return r; }
static inline X128 h_vpermilpd(X128 a, int m) { X128 r; LP(2) r.q[k] = a.q[(m >> k) & 1]; return r; }
static inline X128 h_vpermilpdv(X128 a, X128 c) { X128 r; LP(2) r.q[k] = a.q[(c.q[k] >> 1) & 1]; return r; }
static inline X128 h_vmovshdup(X128 a) { X128 r; r.f[0] = a.f[1]; r.f[1] = a.f[1]; r.f[2] = a.f[3]; r.f[3] = a.f[3]; return r; }
static inline X128 h_vmovsldup(X128 a) { X128 r; r.f[0] = a.f[0]; r.f[1] = a.f[0]; r.f[2] = a.f[2]; r.f[3] = a.f[2]; return r; }
static inline X128 h_vmovddup(X128 a) { X128 r; r.q[0] = a.q[0]; r.q[1] = a.q[0]; return r; }
static inline X128 h_vmovlhps(X128 a, X128 b) { X128 r; r.q[0] = a.q[0]; r.q[1] = b.q[0]; return r; }
static inline X128 h_vmovhlps(X128 a, X128 b) { X128 r; r.q[0] = b.q[1]; r.q[1] = a.q[1]; return r; }
/* b is the source (register, or a qword loaded into lane 0). */
static inline X128 h_vmovlps(X128 a, X128 b) { a.q[0] = b.q[0]; return a; }
static inline X128 h_vmovhps(X128 a, X128 b) { a.q[1] = b.q[0]; return a; }
static inline X128 h_vinsertps(X128 a, X128 b, int m) {
  X128 r = a; u32 v = b.d[(m >> 6) & 3]; r.d[(m >> 4) & 3] = v;
  LP(4) if ((m >> k) & 1) r.d[k] = 0;
  return r;
}
/* Blends: imm selects b per lane; the mask forms use the sign bit. */
static inline X128 h_vblendps(X128 a, X128 b, int m) { X128 r; LP(4) r.d[k] = ((m >> k) & 1) ? b.d[k] : a.d[k]; return r; }
static inline X128 h_vblendpd(X128 a, X128 b, int m) { X128 r; LP(2) r.q[k] = ((m >> k) & 1) ? b.q[k] : a.q[k]; return r; }
static inline X128 h_vpblendw(X128 a, X128 b, int m) { X128 r; LP(8) r.w[k] = ((m >> k) & 1) ? b.w[k] : a.w[k]; return r; }
static inline X128 RT_NH(h_vblendvps)(X128 a, X128 b, X128 m) { X128 r; LP(4) r.d[k] = (m.d[k] >> 31) ? b.d[k] : a.d[k]; return r; }
static inline X128 h_vblendvpd(X128 a, X128 b, X128 m) { X128 r; LP(2) r.q[k] = (m.q[k] >> 63) ? b.q[k] : a.q[k]; return r; }
static inline X128 h_vpblendvb(X128 a, X128 b, X128 m) { X128 r; LP(16) r.b[k] = (m.b[k] >> 7) ? b.b[k] : a.b[k]; return r; }

/* ---- element moves, widening and narrowing ---- */
/* Widening moves read 128-bit source elements starting at `off`. */
#define PMV(nm, S, T, N, ST) static inline X128 h_##nm(X128 a, int off) { X128 r; LP(N) r.T[k] = (ST)a.S[off + k]; return r; }
PMV(vpmovsxbw, sb, sw, 8, s16) PMV(vpmovsxbd, sb, sd, 4, s32) PMV(vpmovsxbq, sb, sq, 2, s64)
PMV(vpmovsxwd, sw, sd, 4, s32) PMV(vpmovsxwq, sw, sq, 2, s64) PMV(vpmovsxdq, sd, sq, 2, s64)
PMV(vpmovzxbw, b, w, 8, u16) PMV(vpmovzxbd, b, d, 4, u32) PMV(vpmovzxbq, b, q, 2, u64)
PMV(vpmovzxwd, w, d, 4, u32) PMV(vpmovzxwq, w, q, 2, u64) PMV(vpmovzxdq, d, q, 2, u64)

static inline u32 RT_FV(mskps)(X128 a) { return (a.d[0] >> 31) | (a.d[1] >> 31) << 1 | (a.d[2] >> 31) << 2 | (a.d[3] >> 31) << 3; }
static inline u32 mskpd(X128 a) { return (u32)(a.q[0] >> 63) | (u32)(a.q[1] >> 63) << 1; }
static inline u32 RT_FV(mskb)(X128 a) { u32 m = 0; LP(16) m |= (u32)(a.b[k] >> 7) << k; return m; }

/* Conversions. */
static inline s32 cvt32(double v) { v = __builtin_roundeven(v); return (v != v || v >= 2147483648.0 || v < -2147483648.0) ? INT32_MIN : (s32)v; }
static inline s64 cvt64(double v) { v = __builtin_roundeven(v); return (v != v || v >= 9223372036854775808.0 || v < -9223372036854775808.0) ? INT64_MIN : (s64)v; }
static inline X128 h_vcvtdq2ps(X128 a) { X128 r; LP(4) r.f[k] = (float)a.sd[k]; return r; }
static inline X128 RT_FV(h_vcvttps2dq)(X128 a) { X128 r; LP(4) r.sd[k] = cvtt32((double)a.f[k]); return r; }
static inline X128 RT_FV(h_vcvtps2dq)(X128 a) { X128 r; LP(4) r.sd[k] = cvt32((double)a.f[k]); return r; }
/* Narrowing pd conversions: two doubles per call, results in lanes 0..1 (upper lanes zero). */
static inline X128 h_vcvtpd2ps(X128 a) { X128 r = xz(); LP(2) r.f[k] = (float)a.g[k]; return r; }
static inline X128 h_vcvttpd2dq(X128 a) { X128 r = xz(); LP(2) r.sd[k] = cvtt32(a.g[k]); return r; }
static inline X128 h_vcvtpd2dq(X128 a) { X128 r = xz(); LP(2) r.sd[k] = cvt32(a.g[k]); return r; }
/* Widening: `off` selects which two source elements. */
static inline X128 h_vcvtps2pd(X128 a, int off) { X128 r; LP(2) r.g[k] = (double)a.f[off + k]; return r; }
static inline X128 h_vcvtdq2pd(X128 a, int off) { X128 r; LP(2) r.g[k] = (double)a.sd[off + k]; return r; }
static inline X128 h_vcvtph2ps(X128 a, int off) { X128 r; LP(4) { u16 h = a.w[off + k]; _Float16 t; memcpy(&t, &h, 2); r.f[k] = (float)t; } return r; }
/* float -> half bits. mode: 0 nearest-even, 1 down, 2 up, 3 toward zero. */
static inline u16 f2h(float f, int mode) {
  _Float16 t = (_Float16)f; u16 h; memcpy(&h, &t, 2);
  if (mode == 0 || f != f || f - f != 0) return h; /* nearest-even, NaN, infinity */
  float hf = (float)t;
  if (hf == f) return h;
  int up = mode == 2 || (mode == 3 && f < 0), down = mode == 1 || (mode == 3 && f > 0);
  if (up && hf < f) h = (h & 0x8000) ? (h == 0x8000 ? 0x0001 : h - 1) : h + 1;
  else if (down && hf > f) h = (h & 0x8000) ? h + 1 : (h == 0 ? 0x8001 : h - 1);
  return h;
}
/* Narrowing to half: four floats to the low four halves (upper zero). */
static inline X128 RT_NH(h_vcvtps2ph)(X128 a, int imm) { X128 r = xz(); int mode = (imm & 4) ? 0 : (imm & 3); LP(4) r.w[k] = f2h(a.f[k], mode); return r; }

static inline X128 h_bcb(X128 s) { X128 r; LP(16) r.b[k] = s.b[0]; return r; }
static inline X128 h_bcw(X128 s) { X128 r; LP(8) r.w[k] = s.w[0]; return r; }
static inline X128 h_bcd(X128 s) { X128 r; LP(4) r.d[k] = s.d[0]; return r; }
static inline X128 h_bcq(X128 s) { X128 r; LP(2) r.q[k] = s.q[0]; return r; }
/* vptest / vtestps / vtestpd: ZF and CF from (a & b) and (~a & b), restricted to the bits of `m`. */
static inline u64 h_pt_and(X128 a, X128 b, u64 m) { return ((a.q[0] & b.q[0]) | (a.q[1] & b.q[1])) & m; }
static inline u64 h_pt_andn(X128 a, X128 b, u64 m) { return ((~a.q[0] & b.q[0]) | (~a.q[1] & b.q[1])) & m; }
static inline void fl_set_test(Fl *f, int zf, int cf) { f->k = FK_RAW; f->c = (u64)cf | (u64)zf << 1; }

/* ---- cross-lane (256-bit) ---- */
static inline X128 y_sel(Y a, Y b, int s) { switch (s & 3) { case 0: return a.l; case 1: return a.h; case 2: return b.l; default: return b.h; } }
static inline Y h_vperm2f128(Y a, Y b, int m) { Y r; r.l = (m & 8) ? xz() : y_sel(a, b, m); r.h = (m & 0x80) ? xz() : y_sel(a, b, m >> 4); return r; }
static inline Y h_vpermq(Y a, int m) {
  u64 q[4] = { a.l.q[0], a.l.q[1], a.h.q[0], a.h.q[1] }; Y r;
  r.l.q[0] = q[m & 3]; r.l.q[1] = q[(m >> 2) & 3]; r.h.q[0] = q[(m >> 4) & 3]; r.h.q[1] = q[(m >> 6) & 3];
  return r;
}
/* vpermd/vpermps: idx first, then the table. */
static inline Y h_vpermd(Y idx, Y t) {
  u32 d[8]; memcpy(d, &t.l, 16); memcpy(d + 4, &t.h, 16); Y r;
  LP(4) { r.l.d[k] = d[idx.l.d[k] & 7]; r.h.d[k] = d[idx.h.d[k] & 7]; }
  return r;
}

/* Masked moves: lanes whose mask sign bit is clear are neither read nor written. */
/* A loop's masks are all set except in its last round, and then the move is an ordinary 128-bit one. The barriers are
 * those of the other 128-bit accesses. */
static inline int rt_all_neg(X128 m, int q) {
#if defined(__aarch64__)
  if (!q) return vmaxvq_s32((int32x4_t)m.sd) < 0;
#endif
  return q ? ((m.q[0] & m.q[1]) >> 63) != 0 : (m.q[0] & m.q[1] & 0x8000000080000000ull) == 0x8000000080000000ull;
}
static inline X128 h_maskld_d(const u8 *p, X128 m) {
  X128 r;
  if (__builtin_expect(rt_all_neg(m, 0), 1)) r = ld128(p);
  else LP(4) r.d[k] = (m.d[k] >> 31) ? ld32(p + 4 * k) : 0;
  RT_ORD_LD(); return r;
}
static inline X128 h_maskld_q(const u8 *p, X128 m) {
  X128 r;
  if (__builtin_expect(rt_all_neg(m, 1), 1)) r = ld128(p);
  else LP(2) r.q[k] = (m.q[k] >> 63) ? ld64(p + 8 * k) : 0;
  RT_ORD_LD(); return r;
}
static inline void h_maskst_d(u8 *p, X128 m, X128 v) {
  RT_ORD_ST();
  if (__builtin_expect(rt_all_neg(m, 0), 1)) { st128(p, v); return; }
  LP(4) if (m.d[k] >> 31) st32(p + 4 * k, v.d[k]);
}
static inline void h_maskst_q(u8 *p, X128 m, X128 v) {
  RT_ORD_ST();
  if (__builtin_expect(rt_all_neg(m, 1), 1)) { st128(p, v); return; }
  LP(2) if (m.q[k] >> 63) st64(p + 8 * k, v.q[k]);
}

/* ---- FMA: a*b + c with one rounding. `ng` negates the product, `sc` the addend. ---- */
/* The x86 default NaN (negative) when the result is NaN and no input was. */
static inline float nan3f(float r, float a, float b, float c) {
  if (__builtin_expect(r == r, 1)) return r;  /* the fix-up below changes only a NaN result */
  u32 br, ba, bb, bc; memcpy(&br, &r, 4); memcpy(&ba, &a, 4); memcpy(&bb, &b, 4); memcpy(&bc, &c, 4);
  if ((br << 1) > 0xFF000000u && (ba << 1) <= 0xFF000000u && (bb << 1) <= 0xFF000000u && (bc << 1) <= 0xFF000000u) br = 0xFFC00000u;
  memcpy(&r, &br, 4); return r;
}
static inline double nan3d(double r, double a, double b, double c) {
  if (__builtin_expect(r == r, 1)) return r;
  u64 br, ba, bb, bc; memcpy(&br, &r, 8); memcpy(&ba, &a, 8); memcpy(&bb, &b, 8); memcpy(&bc, &c, 8);
  if ((br << 1) > 0xFFE0000000000000ull && (ba << 1) <= 0xFFE0000000000000ull && (bb << 1) <= 0xFFE0000000000000ull && (bc << 1) <= 0xFFE0000000000000ull) br = 0xFFF8000000000000ull;
  memcpy(&r, &br, 8); return r;
}
/* A NaN operand passes through unchanged (negation applies only to the arithmetic). */
static inline float fma1f(float a, float b, float c, int ng, int sc) {
  if (a != a) return a;
  if (b != b) return b;
  if (c != c) return c;
  return nan3f(fmaf(ng ? -a : a, b, sc ? -c : c), a, b, c);
}
static inline double fma1d(double a, double b, double c, int ng, int sc) {
  if (a != a) return a;
  if (b != b) return b;
  if (c != c) return c;
  return nan3d(fma(ng ? -a : a, b, sc ? -c : c), a, b, c);
}
static inline X128 RT_NL(h_fma_ps)(X128 a, X128 b, X128 c, int ng, int sc) { X128 r; LP(4) r.f[k] = fma1f(a.f[k], b.f[k], c.f[k], ng, sc); return r; }
static inline X128 RT_NL(h_fma_pd)(X128 a, X128 b, X128 c, int ng, int sc) { X128 r; LP(2) r.g[k] = fma1d(a.g[k], b.g[k], c.g[k], ng, sc); return r; }
/* Scalar: lane 0 from the operation, the rest from `d` (the destination register). */
static inline X128 RT_NL(h_fma_ss)(X128 d, X128 a, X128 b, X128 c, int ng, int sc) { d.f[0] = fma1f(a.f[0], b.f[0], c.f[0], ng, sc); return d; }
static inline X128 RT_NL(h_fma_sd)(X128 d, X128 a, X128 b, X128 c, int ng, int sc) { d.g[0] = fma1d(a.g[0], b.g[0], c.g[0], ng, sc); return d; }
/* fmaddsub (sub = 1: even lanes subtract c) and fmsubadd (sub = 0: even lanes add). */
static inline X128 h_fmas_ps(X128 a, X128 b, X128 c, int sub) { X128 r; LP(4) r.f[k] = fma1f(a.f[k], b.f[k], c.f[k], 0, (k & 1) != sub); return r; }
static inline X128 h_fmas_pd(X128 a, X128 b, X128 c, int sub) { X128 r; LP(2) r.g[k] = fma1d(a.g[k], b.g[k], c.g[k], 0, (k & 1) != sub); return r; }

/* ---- AES-NI, PCLMULQDQ, phminposuw, SSE4a ----
 * On arm64 AES and carry-less multiply are the ARM crypto extensions (the `aes` feature covers
 * PMULL.64). x86 AESENC is ShiftRows/SubBytes/MixColumns then xor key; ARM AESE xors the key first
 * and has no MixColumns, so a zero key and an explicit xor give the x86 order. */
#ifdef __aarch64__
#define CRY __attribute__((target("aes")))
static inline uint8x16_t x2v(X128 x) { uint8x16_t v; memcpy(&v, &x, 16); return v; }
static inline X128 v2x(uint8x16_t v) { X128 r; memcpy(&r, &v, 16); return r; }
CRY static inline X128 h_vaesenc(X128 s, X128 k) { return v2x(veorq_u8(vaesmcq_u8(vaeseq_u8(x2v(s), vdupq_n_u8(0))), x2v(k))); }
CRY static inline X128 h_vaesenclast(X128 s, X128 k) { return v2x(veorq_u8(vaeseq_u8(x2v(s), vdupq_n_u8(0)), x2v(k))); }
CRY static inline X128 h_vaesdec(X128 s, X128 k) { return v2x(veorq_u8(vaesimcq_u8(vaesdq_u8(x2v(s), vdupq_n_u8(0))), x2v(k))); }
CRY static inline X128 h_vaesdeclast(X128 s, X128 k) { return v2x(veorq_u8(vaesdq_u8(x2v(s), vdupq_n_u8(0)), x2v(k))); }
CRY static inline X128 h_vaesimc(X128 s) { return v2x(vaesimcq_u8(x2v(s))); }
/* SubWord through AESE: with the same word in all four columns ShiftRows changes nothing. */
CRY static inline u32 aes_subword(u32 w) {
  uint8x16_t v = vaeseq_u8(vreinterpretq_u8_u32(vdupq_n_u32(w)), vdupq_n_u8(0));
  return vgetq_lane_u32(vreinterpretq_u32_u8(v), 0);
}
CRY static inline X128 h_vaeskeygenassist(X128 a, int rcon) {
  u32 x1 = aes_subword(a.d[1]), x3 = aes_subword(a.d[3]);
  X128 r; r.d[0] = x1; r.d[1] = (x1 >> 8 | x1 << 24) ^ (u32)rcon; r.d[2] = x3; r.d[3] = (x3 >> 8 | x3 << 24) ^ (u32)rcon;
  return r;
}
CRY static inline X128 h_vpclmulqdq(X128 a, X128 b, int m) {
  poly128_t p = vmull_p64((poly64_t)a.q[m & 1], (poly64_t)b.q[(m >> 4) & 1]);
  X128 r; memcpy(&r, &p, 16); return r;
}
#elif defined(__x86_64__)
/* An x86-64 build of lifted code (the differential tests on a PC: tests/win-compat/README.md) uses the
 * instructions themselves. No shipped build takes this branch. */
#include <immintrin.h>
#define CRY __attribute__((target("aes,pclmul,sse4.1")))
CRY static inline __m128i x2v(X128 x) { return _mm_loadu_si128((const __m128i *)&x); }
CRY static inline X128 v2x(__m128i v) { X128 r; _mm_storeu_si128((__m128i *)&r, v); return r; }
CRY static inline X128 h_vaesenc(X128 s, X128 k) { return v2x(_mm_aesenc_si128(x2v(s), x2v(k))); }
CRY static inline X128 h_vaesenclast(X128 s, X128 k) { return v2x(_mm_aesenclast_si128(x2v(s), x2v(k))); }
CRY static inline X128 h_vaesdec(X128 s, X128 k) { return v2x(_mm_aesdec_si128(x2v(s), x2v(k))); }
CRY static inline X128 h_vaesdeclast(X128 s, X128 k) { return v2x(_mm_aesdeclast_si128(x2v(s), x2v(k))); }
CRY static inline X128 h_vaesimc(X128 s) { return v2x(_mm_aesimc_si128(x2v(s))); }
/* aeskeygenassist with rcon 0 leaves SubWord(dword 1) in dword 0. */
CRY static inline u32 aes_subword(u32 w) {
  X128 r = v2x(_mm_aeskeygenassist_si128(_mm_set_epi32(0, 0, (int)w, 0), 0));
  return r.d[0];
}
CRY static inline X128 h_vaeskeygenassist(X128 a, int rcon) {
  u32 x1 = aes_subword(a.d[1]), x3 = aes_subword(a.d[3]);
  X128 r; r.d[0] = x1; r.d[1] = (x1 >> 8 | x1 << 24) ^ (u32)rcon; r.d[2] = x3; r.d[3] = (x3 >> 8 | x3 << 24) ^ (u32)rcon;
  return r;
}
CRY static inline X128 h_vpclmulqdq(X128 a, X128 b, int m) {
  __m128i x = _mm_set_epi64x(0, (long long)a.q[m & 1]), y = _mm_set_epi64x(0, (long long)b.q[(m >> 4) & 1]);
  return v2x(_mm_clmulepi64_si128(x, y, 0));
}
#endif
/* Smallest of the eight words: value in word 0, its (first) index in word 1, the rest zero. */
static inline X128 h_vphminposuw(X128 a) { X128 r = xz(); int best = 0; LP(8) if (a.w[k] < a.w[best]) best = k; r.w[0] = a.w[best]; r.w[1] = (u16)best; return r; }
/* SSE4a: bit-field insert/extract on the low qword; length 0 means 64, the high qword is left alone. */
static inline u64 fld_mask(unsigned len) { return len == 0 || len >= 64 ? ~0ull : (1ull << len) - 1; }
static inline X128 h_insertq(X128 d, X128 s, unsigned len, unsigned idx) {
  len &= 63; idx &= 63; u64 m = fld_mask(len) << idx; d.q[0] = (d.q[0] & ~m) | ((s.q[0] << idx) & m); return d;
}
static inline X128 h_extrq(X128 d, unsigned len, unsigned idx) { len &= 63; idx &= 63; d.q[0] = (d.q[0] >> idx) & fld_mask(len); return d; }

/* -DRT_TSO_ALL: thread-local accesses are ordered too. Defined last so the ordered helpers above still use the plain ones. */
#ifdef RT_TSO_ALL
#define ld8 o_ld8
#define st8 o_st8
#define ld16 o_ld16
#define ld32 o_ld32
#define ld64 o_ld64
#define st16 o_st16
#define st32 o_st32
#define st64 o_st64
#define ld128 o_ld128
#define st128 o_st128
#define ldf o_ldf
#define ldg o_ldg
#define stf o_stf
#define stg o_stg
#define ldx8 o_ldx8
#define ldx16 o_ldx16
#define ldx32 o_ldx32
#define ldx64 o_ldx64
#endif

/* dpps: products selected by imm[7:4], summed as (p0 + p1) + (p2 + p3), copied to the lanes imm[3:0] selects. */
static inline X128 RT_FV(h_vdpps)(X128 a, X128 b, int imm) {
  float p[4]; X128 r;
  for (int k = 0; k < 4; k++) p[k] = (imm >> (4 + k) & 1) ? nanfix_f(a.f[k] * b.f[k], a.f[k], b.f[k]) : 0.0f;
  float s0 = nanfix_f(p[0] + p[1], p[0], p[1]), s1 = nanfix_f(p[2] + p[3], p[2], p[3]);
  float s = nanfix_f(s0 + s1, s0, s1);
  LP(4) r.f[k] = (imm >> k & 1) ? s : 0.0f;
  return r;
}
static inline X128 h_dppd(X128 a, X128 b, int imm) {
  double p0 = (imm >> 4 & 1) ? a.g[0] * b.g[0] : 0.0, p1 = (imm >> 5 & 1) ? a.g[1] * b.g[1] : 0.0, s = p0 + p1; X128 r;
  LP(2) r.g[k] = (imm >> k & 1) ? s : 0.0;
  return r;
}
#define h_vdppd h_dppd

/* CRC32C (the SSE4.2 crc32 instruction): `bytes` low bytes of v into crc. */
static inline u32 h_crc32c(u32 crc, u64 v, int bytes) {
  for (int k = 0; k < bytes; k++) {
    crc ^= (u32)(v >> (8 * k)) & 0xff;
    for (int b = 0; b < 8; b++) crc = (crc >> 1) ^ (0x82F63B78u & -(crc & 1));
  }
  return crc;
}

/* SSE4.2 pcmpistri/pcmpestri/pcmpistrm/pcmpestrm (SDM 4.1.x): la/lb are the explicit lengths, INT64_MIN for implicit
 * (up to the first zero element). Sets ZF/SF/CF/OF in f, the expanded or bit mask in *mk, returns the index. */
static inline u32 h_pcmpstr(X128 a, X128 b, long long la, long long lb, int imm, Fl *f, X128 *mk) {
  int n = (imm & 1) ? 8 : 16, sgn = (imm >> 1) & 1, agg = (imm >> 2) & 3;
  s64 ea[16], eb[16];
  for (int k = 0; k < n; k++) {
    if (n == 16) { ea[k] = sgn ? (s64)a.sb[k] : (s64)a.b[k]; eb[k] = sgn ? (s64)b.sb[k] : (s64)b.b[k]; }
    else { ea[k] = sgn ? (s64)a.sw[k] : (s64)a.w[k]; eb[k] = sgn ? (s64)b.sw[k] : (s64)b.w[k]; }
  }
  if (la == (-0x7fffffffffffffffll - 1)) { la = 0; while (la < n && (n == 16 ? a.b[la] : a.w[la])) la++; }
  else { if (la < 0) la = -la; if (la > n) la = n; }
  if (lb == (-0x7fffffffffffffffll - 1)) { lb = 0; while (lb < n && (n == 16 ? b.b[lb] : b.w[lb])) lb++; }
  else { if (lb < 0) lb = -lb; if (lb > n) lb = n; }
  unsigned res = 0;
  for (int j = 0; j < n; j++) {
    int bit = 0, bv = j < lb;
    switch (agg) {
    case 0: for (int i = 0; i < la && bv; i++) bit |= ea[i] == eb[j]; break;
    case 1: for (int i = 0; i + 1 < la && bv; i += 2) bit |= eb[j] >= ea[i] && eb[j] <= ea[i + 1]; break;
    case 2: bit = j < la && bv ? ea[j] == eb[j] : (j >= la && !bv); break;
    default: {
      bit = 1;
      for (int k = 0; j + k < n; k++) {
        int av = k < la, bvv = j + k < lb, eq;
        if (!av) eq = 1; else if (!bvv) eq = 0; else eq = ea[k] == eb[j + k];
        bit &= eq;
      }
    }
    }
    res |= (unsigned)bit << j;
  }
  unsigned full = (1u << n) - 1, valid = (1u << lb) - 1;
  switch ((imm >> 4) & 3) { case 1: res = ~res & full; break; case 3: res = (res ^ valid) & full; break; default: break; }
  f->k = FK_RAW;
  f->c = (u64)(res != 0) | (u64)(lb < n) << 1 | (u64)(la < n) << 2 | (u64)(res & 1) << 3;
  if (imm & 0x40) {
    mk->q[0] = mk->q[1] = 0;
    for (int j = 0; j < n; j++) if (res >> j & 1) { if (n == 16) mk->b[j] = 0xff; else mk->w[j] = 0xffff; }
  } else { mk->q[0] = res; mk->q[1] = 0; }
  if (!res) return n;
  return (imm & 0x40) ? 31 - __builtin_clz(res) : __builtin_ctz(res);
}

/* ---- integer helpers in clang's vector types (see RT_GV at the top) ----
 * Each gives the bits of its scalar helper (<name>_scalar) for every input: element arithmetic is done on
 * unsigned elements where it wraps, saturation and min/max with clang's elementwise builtins, widening products in
 * 32-bit lanes (16-bit for vpmaddubsw, whose products fit), narrowing by clamping first. */
#ifdef RT_GVEC
typedef u8 gv_u8 __attribute__((ext_vector_type(16)));
typedef s8 gv_s8 __attribute__((ext_vector_type(16)));
typedef u16 gv_u16 __attribute__((ext_vector_type(8)));
typedef s16 gv_s16 __attribute__((ext_vector_type(8)));
typedef u16 gv_u16x16 __attribute__((ext_vector_type(16)));
typedef s16 gv_s16x16 __attribute__((ext_vector_type(16)));
typedef u32 gv_u32x8 __attribute__((ext_vector_type(8)));
typedef s32 gv_s32x8 __attribute__((ext_vector_type(8)));
typedef u8 gv_u8x8 __attribute__((ext_vector_type(8)));
typedef s8 gv_s8x8 __attribute__((ext_vector_type(8)));
#define GV_IO(T, nm) \
  static inline __attribute__((always_inline)) T gv_in_##nm(X128 x) { T v; memcpy(&v, &x, 16); return v; } \
  static inline __attribute__((always_inline)) X128 gv_out_##nm(T v) { X128 r; memcpy(&r, &v, 16); return r; }
GV_IO(gv_u8, u8) GV_IO(gv_s8, s8) GV_IO(gv_u16, u16) GV_IO(gv_s16, s16)
#define GVI static inline __attribute__((always_inline))
/* r = a OP b on one element type. */
#define GV2(nm, T, e) GVI X128 h_##nm(X128 x, X128 y) { gv_##T a = gv_in_##T(x), b = gv_in_##T(y); return gv_out_##T(e); }
GV2(vpaddb, u8, a + b) GV2(vpaddw, u16, a + b) GV2(vpsubb, u8, a - b) GV2(vpsubw, u16, a - b)
GV2(vpaddsb, s8, __builtin_elementwise_add_sat(a, b)) GV2(vpaddsw, s16, __builtin_elementwise_add_sat(a, b))
GV2(vpaddusb, u8, __builtin_elementwise_add_sat(a, b)) GV2(vpaddusw, u16, __builtin_elementwise_add_sat(a, b))
GV2(vpsubsb, s8, __builtin_elementwise_sub_sat(a, b)) GV2(vpsubsw, s16, __builtin_elementwise_sub_sat(a, b))
GV2(vpsubusb, u8, __builtin_elementwise_sub_sat(a, b)) GV2(vpsubusw, u16, __builtin_elementwise_sub_sat(a, b))
GV2(vpmullw, u16, a * b)
GV2(vpminsb, s8, __builtin_elementwise_min(a, b)) GV2(vpminsw, s16, __builtin_elementwise_min(a, b))
GV2(vpminub, u8, __builtin_elementwise_min(a, b)) GV2(vpminuw, u16, __builtin_elementwise_min(a, b))
GV2(vpmaxsb, s8, __builtin_elementwise_max(a, b)) GV2(vpmaxsw, s16, __builtin_elementwise_max(a, b))
GV2(vpmaxub, u8, __builtin_elementwise_max(a, b)) GV2(vpmaxuw, u16, __builtin_elementwise_max(a, b))
/* Compares give -1 (all bits) or 0 in a signed element of the same width. */
GV2(vpcmpeqb, u8, (gv_u8)(a == b)) GV2(vpcmpeqw, u16, (gv_u16)(a == b))
GVI X128 h_vpcmpgtb(X128 x, X128 y) { gv_s8 a = gv_in_s8(x), b = gv_in_s8(y); return gv_out_s8((gv_s8)(a > b)); }
GVI X128 h_vpcmpgtw(X128 x, X128 y) { gv_s16 a = gv_in_s16(x), b = gv_in_s16(y); return gv_out_s16((gv_s16)(a > b)); }
/* High halves of 16 x 16 products, and the rounded scaled form; the 32-bit products cannot overflow. */
GVI X128 h_vpmulhw(X128 x, X128 y) {
  gv_s32x8 p = __builtin_convertvector(gv_in_s16(x), gv_s32x8) * __builtin_convertvector(gv_in_s16(y), gv_s32x8);
  return gv_out_u16(__builtin_convertvector((gv_u32x8)(p >> 16), gv_u16));
}
GVI X128 h_vpmulhuw(X128 x, X128 y) {
  gv_u32x8 p = __builtin_convertvector(gv_in_u16(x), gv_u32x8) * __builtin_convertvector(gv_in_u16(y), gv_u32x8);
  return gv_out_u16(__builtin_convertvector(p >> 16, gv_u16));
}
GVI X128 h_vpmulhrsw(X128 x, X128 y) {
  gv_s32x8 p = __builtin_convertvector(gv_in_s16(x), gv_s32x8) * __builtin_convertvector(gv_in_s16(y), gv_s32x8);
  return gv_out_u16(__builtin_convertvector((gv_u32x8)(((p >> 14) + 1) >> 1), gv_u16));
}
/* Unsigned bytes times signed bytes: each product fits 16 bits, so the pair sum saturates as the scalar's. The even and
 * the odd bytes are taken inside each word, so nothing has to be sorted afterwards, and what is done to `y` alone (a
 * table of filter taps as a rule) leaves a loop it does not change in. */
GVI X128 h_vpmaddubsw(X128 x, X128 y) {
  gv_u16 a = gv_in_u16(x), b = gv_in_u16(y);
  gv_s16 ev = (gv_s16)(a & (gv_u16)(0xff)) * ((gv_s16)(b << (gv_u16)(8)) >> (gv_s16)(8));
  gv_s16 od = (gv_s16)(a >> (gv_u16)(8)) * ((gv_s16)b >> (gv_s16)(8));
  return gv_out_s16(__builtin_elementwise_add_sat(ev, od));
}
GVI X128 h_vpavgb(X128 x, X128 y) {
  gv_u16x16 s = __builtin_convertvector(gv_in_u8(x), gv_u16x16) + __builtin_convertvector(gv_in_u8(y), gv_u16x16);
  return gv_out_u8(__builtin_convertvector((s + 1) >> 1, gv_u8));
}
GVI X128 h_vpavgw(X128 x, X128 y) {
  gv_u32x8 s = __builtin_convertvector(gv_in_u16(x), gv_u32x8) + __builtin_convertvector(gv_in_u16(y), gv_u32x8);
  return gv_out_u16(__builtin_convertvector((s + 1) >> 1, gv_u16));
}
/* Packs: clamp to the narrow type's range, then narrow; a's half first. */
#if defined(__aarch64__)
/* The saturating narrows are these two instructions each; from the clamp clang makes five. */
GVI X128 h_vpacksswb(X128 x, X128 y) {
  return gv_out_s8((gv_s8)vqmovn_high_s16(vqmovn_s16((int16x8_t)gv_in_s16(x)), (int16x8_t)gv_in_s16(y)));
}
GVI X128 h_vpackuswb(X128 x, X128 y) {
  return gv_out_u8((gv_u8)vqmovun_high_s16(vqmovun_s16((int16x8_t)gv_in_s16(x)), (int16x8_t)gv_in_s16(y)));
}
#else
GVI X128 h_vpacksswb(X128 x, X128 y) {
  gv_s16 lo = (gv_s16)(-128), hi = (gv_s16)(127);
  gv_s8x8 a = __builtin_convertvector(__builtin_elementwise_min(__builtin_elementwise_max(gv_in_s16(x), lo), hi), gv_s8x8);
  gv_s8x8 b = __builtin_convertvector(__builtin_elementwise_min(__builtin_elementwise_max(gv_in_s16(y), lo), hi), gv_s8x8);
  return gv_out_s8(__builtin_shufflevector(a, b, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15));
}
GVI X128 h_vpackuswb(X128 x, X128 y) {
  gv_s16 lo = (gv_s16)(0), hi = (gv_s16)(255);
  gv_u8x8 a = __builtin_convertvector(__builtin_elementwise_min(__builtin_elementwise_max(gv_in_s16(x), lo), hi), gv_u8x8);
  gv_u8x8 b = __builtin_convertvector(__builtin_elementwise_min(__builtin_elementwise_max(gv_in_s16(y), lo), hi), gv_u8x8);
  return gv_out_u8(__builtin_shufflevector(a, b, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15));
}
#endif
/* Interleaves of the low or high halves. */
GV2(vpunpcklbw, u8, __builtin_shufflevector(a, b, 0, 16, 1, 17, 2, 18, 3, 19, 4, 20, 5, 21, 6, 22, 7, 23))
GV2(vpunpckhbw, u8, __builtin_shufflevector(a, b, 8, 24, 9, 25, 10, 26, 11, 27, 12, 28, 13, 29, 14, 30, 15, 31))
GV2(vpunpcklwd, u16, __builtin_shufflevector(a, b, 0, 8, 1, 9, 2, 10, 3, 11))
GV2(vpunpckhwd, u16, __builtin_shufflevector(a, b, 4, 12, 5, 13, 6, 14, 7, 15))
/* Word shifts by the low qword of cnt: a count past 15 gives 0 (logical) or the sign (arithmetic). */
GVI X128 h_vpsllw(X128 x, X128 cnt) { u64 c = cnt.q[0]; return c > 15 ? xz() : gv_out_u16(gv_in_u16(x) << (u16)c); }
GVI X128 h_vpsrlw(X128 x, X128 cnt) { u64 c = cnt.q[0]; return c > 15 ? xz() : gv_out_u16(gv_in_u16(x) >> (u16)c); }
GVI X128 h_vpsraw(X128 x, X128 cnt) { u64 c = cnt.q[0]; return gv_out_s16(gv_in_s16(x) >> (s16)(c > 15 ? 15 : c)); }
#undef GV2
#undef GVI
#endif

/* ---- arm64 NEON fast paths: -DRT_NEON_HELPERS (on by default; BAREMETAL_LIFT_NEON_HELPERS=0 disables) ----
 * Each fast path gives the same bits as its scalar helper (<name>_scalar above) for every input, under the
 * same FPCR (rounding mode, flush-to-zero and default-NaN apply to scalar and vector instructions alike).
 * Float arithmetic takes the vector path only when no input lane is NaN: then the only NaN a lane can
 * produce is an invalid operation, which becomes the x86 default NaN as the scalar fix-up does. A NaN
 * input goes to the scalar helper, which keeps the x86 NaN choice. tests/neon_helpers.rs compares each
 * pair bit for bit. The fast paths are always inlined; the scalar fallbacks stay out of line.
 * rcpps/rsqrtps have a vector formula instead, for every clang target (RT_FVEC, at the end). */
#if defined(RT_NEON_HELPERS) && defined(__aarch64__)
#define RT_NHI static inline __attribute__((always_inline))
#define RT_NHS static __attribute__((noinline, cold))
RT_NHI float32x4_t nh_x2f(X128 x) { float32x4_t v; memcpy(&v, &x, 16); return v; }
RT_NHI float64x2_t nh_x2g(X128 x) { float64x2_t v; memcpy(&v, &x, 16); return v; }
RT_NHI uint32x4_t nh_x2u(X128 x) { uint32x4_t v; memcpy(&v, &x, 16); return v; }
RT_NHI X128 nh_f2x(float32x4_t v) { X128 r; memcpy(&r, &v, 16); return r; }
RT_NHI X128 nh_g2x(float64x2_t v) { X128 r; memcpy(&r, &v, 16); return r; }
RT_NHI X128 nh_u2x(uint32x4_t v) { X128 r; memcpy(&r, &v, 16); return r; }
/* All lanes ordered (no NaN): one fcmeq per input, then one reduction. */
RT_NHI int nh_ord2f(float32x4_t a, float32x4_t b) { return vminvq_u32(vandq_u32(vceqq_f32(a, a), vceqq_f32(b, b))) != 0; }
RT_NHI int nh_ord3f(float32x4_t a, float32x4_t b, float32x4_t c) {
  return vminvq_u32(vandq_u32(vandq_u32(vceqq_f32(a, a), vceqq_f32(b, b)), vceqq_f32(c, c))) != 0;
}
RT_NHI int nh_ord3g(float64x2_t a, float64x2_t b, float64x2_t c) {
  uint64x2_t m = vandq_u64(vandq_u64(vceqq_f64(a, a), vceqq_f64(b, b)), vceqq_f64(c, c));
  return vminvq_u32(vreinterpretq_u32_u64(m)) != 0;
}
/* A NaN result (from ordered inputs) becomes the x86 default NaN. Done on the bits, as in nanfix_f. */
RT_NHI float32x4_t nh_xnanf(float32x4_t r) {
  uint32x4_t un = vmvnq_u32(vceqq_f32(r, r));
  return vreinterpretq_f32_u32(vbslq_u32(un, vdupq_n_u32(0xFFC00000u), vreinterpretq_u32_f32(r)));
}
RT_NHI float64x2_t nh_xnang(float64x2_t r) {
  uint64x2_t un = vreinterpretq_u64_u32(vmvnq_u32(vreinterpretq_u32_u64(vceqq_f64(r, r))));
  return vreinterpretq_f64_u64(vbslq_u64(un, vdupq_n_u64(0xFFF8000000000000ull), vreinterpretq_u64_f64(r)));
}

/* FMA and add/sub/mul/div/hadd: the late-check block below (RT_NL). */
#if 0
RT_NHS X128 nh_fma_ps_slow(X128 a, X128 b, X128 c, int ng, int sc) { return h_fma_ps_scalar(a, b, c, ng, sc); }
RT_NHS X128 nh_fma_pd_slow(X128 a, X128 b, X128 c, int ng, int sc) { return h_fma_pd_scalar(a, b, c, ng, sc); }
RT_NHS X128 nh_fma_ss_slow(X128 d, X128 a, X128 b, X128 c, int ng, int sc) { return h_fma_ss_scalar(d, a, b, c, ng, sc); }
RT_NHS X128 nh_fma_sd_slow(X128 d, X128 a, X128 b, X128 c, int ng, int sc) { return h_fma_sd_scalar(d, a, b, c, ng, sc); }
RT_NHI X128 h_fma_ps(X128 a, X128 b, X128 c, int ng, int sc) {
  float32x4_t va = nh_x2f(a), vb = nh_x2f(b), vc = nh_x2f(c);
  if (__builtin_expect(!nh_ord3f(va, vb, vc), 0)) return nh_fma_ps_slow(a, b, c, ng, sc);
  if (ng) va = vnegq_f32(va);
  if (sc) vc = vnegq_f32(vc);
  return nh_f2x(nh_xnanf(vfmaq_f32(vc, va, vb)));
}
RT_NHI X128 h_fma_pd(X128 a, X128 b, X128 c, int ng, int sc) {
  float64x2_t va = nh_x2g(a), vb = nh_x2g(b), vc = nh_x2g(c);
  if (__builtin_expect(!nh_ord3g(va, vb, vc), 0)) return nh_fma_pd_slow(a, b, c, ng, sc);
  if (ng) va = vnegq_f64(va);
  if (sc) vc = vnegq_f64(vc);
  return nh_g2x(nh_xnang(vfmaq_f64(vc, va, vb)));
}
/* Scalar forms: lane 0 only, so only lane 0 of the inputs is checked; the other lanes come from d. */
RT_NHI X128 h_fma_ss(X128 d, X128 a, X128 b, X128 c, int ng, int sc) {
  float32x4_t va = vdupq_n_f32(a.f[0]), vb = vdupq_n_f32(b.f[0]), vc = vdupq_n_f32(c.f[0]);
  if (__builtin_expect(!nh_ord3f(va, vb, vc), 0)) return nh_fma_ss_slow(d, a, b, c, ng, sc);
  if (ng) va = vnegq_f32(va);
  if (sc) vc = vnegq_f32(vc);
  d.f[0] = vgetq_lane_f32(nh_xnanf(vfmaq_f32(vc, va, vb)), 0);
  return d;
}
RT_NHI X128 h_fma_sd(X128 d, X128 a, X128 b, X128 c, int ng, int sc) {
  float64x2_t va = vdupq_n_f64(a.g[0]), vb = vdupq_n_f64(b.g[0]), vc = vdupq_n_f64(c.g[0]);
  if (__builtin_expect(!nh_ord3g(va, vb, vc), 0)) return nh_fma_sd_slow(d, a, b, c, ng, sc);
  if (ng) va = vnegq_f64(va);
  if (sc) vc = vnegq_f64(vc);
  d.g[0] = vgetq_lane_f64(nh_xnang(vfmaq_f64(vc, va, vb)), 0);
  return d;
}

/* add/sub/mul/div ps and haddps: the vector operation when both inputs are ordered. */
#define NH_FB(nm, vop) \
  RT_NHS X128 nh_v##nm##ps_slow(X128 a, X128 b) { return h_v##nm##ps_scalar(a, b); } \
  RT_NHI X128 h_v##nm##ps(X128 a, X128 b) { \
    float32x4_t va = nh_x2f(a), vb = nh_x2f(b); \
    if (__builtin_expect(!nh_ord2f(va, vb), 0)) return nh_v##nm##ps_slow(a, b); \
    return nh_f2x(nh_xnanf(vop(va, vb))); \
  }
NH_FB(add, vaddq_f32) NH_FB(sub, vsubq_f32) NH_FB(mul, vmulq_f32) NH_FB(div, vdivq_f32) NH_FB(hadd, vpaddq_f32)
#endif

/* cmpps: ordered compares are false for NaN lanes, as the C comparisons in cmp_pred. */
RT_NHI X128 h_vcmpps(X128 a, X128 b, int p) {
  float32x4_t va = nh_x2f(a), vb = nh_x2f(b);
  uint32x4_t ord = vandq_u32(vceqq_f32(va, va), vceqq_f32(vb, vb)), eq = vceqq_f32(va, vb), r;
  switch (p & 15) {
  case 0: r = eq; break;
  case 1: r = vcltq_f32(va, vb); break;
  case 2: r = vcleq_f32(va, vb); break;
  case 3: r = vmvnq_u32(ord); break;
  case 4: r = vmvnq_u32(eq); break;
  case 5: r = vmvnq_u32(vcltq_f32(va, vb)); break;
  case 6: r = vmvnq_u32(vcleq_f32(va, vb)); break;
  case 7: r = ord; break;
  case 8: r = vorrq_u32(vmvnq_u32(ord), eq); break;
  case 9: r = vmvnq_u32(vcgeq_f32(va, vb)); break;
  case 10: r = vmvnq_u32(vcgtq_f32(va, vb)); break;
  case 11: r = vdupq_n_u32(0); break;
  case 12: r = vbicq_u32(ord, eq); break;
  case 13: r = vcgeq_f32(va, vb); break;
  case 14: r = vcgtq_f32(va, vb); break;
  default: r = vdupq_n_u32(~0u); break;
  }
  return nh_u2x(r);
}

/* pshufb: an index with bit 7 set is out of tbl's range and gives 0; otherwise its low 4 bits pick the byte. */
RT_NHI X128 h_vpshufb(X128 a, X128 b) { return v2x(vqtbl1q_u8(x2v(a), vandq_u8(x2v(b), vdupq_n_u8(0x8F)))); }
RT_NHI X128 h_vblendvps(X128 a, X128 b, X128 m) {
  uint32x4_t s = vreinterpretq_u32_s32(vshrq_n_s32(vreinterpretq_s32_u32(nh_x2u(m)), 31));
  return nh_u2x(vbslq_u32(s, nh_x2u(b), nh_x2u(a)));
}
RT_NHI X128 h_vpackssdw(X128 a, X128 b) {
  int16x8_t r = vcombine_s16(vqmovn_s32(vreinterpretq_s32_u32(nh_x2u(a))), vqmovn_s32(vreinterpretq_s32_u32(nh_x2u(b))));
  X128 x; memcpy(&x, &r, 16); return x;
}
/* cvtps2ph in the current rounding mode (imm bit 2) or nearest-even: fcvtn rounds as the scalar fcvt does. */
RT_NHS X128 nh_vcvtps2ph_slow(X128 a, int imm) { return h_vcvtps2ph_scalar(a, imm); }
RT_NHI X128 h_vcvtps2ph(X128 a, int imm) {
  if (((imm & 4) ? 0 : (imm & 3)) != 0) return nh_vcvtps2ph_slow(a, imm);
  float16x4_t h = vcvt_f16_f32(nh_x2f(a));
  X128 r = xz(); memcpy(&r, &h, 8); return r;
}

#endif

/* ---- late-check float fast paths: -DRT_NEON_HELPERS with clang, on every target (option A of the DSP study) ----
 * The operation runs on the vector (or float) registers; only when a result lane is NaN does the scalar helper
 * (<name>_scalar), or for the packed forms its rule on whole vectors, give the result again with the x86 NaN rule. A result with no NaN lane came from
 * inputs with no NaN lane (each of these operations gives NaN for a NaN input), and then the scalar helper gives
 * the same bits: the same IEEE operation, under the same rounding and flush modes. So the result is the scalar
 * helper's, bit for bit, and the check is one compare and a predicted branch off the dependency chain. */
#if defined(RT_NEON_HELPERS) && defined(__clang__)
#define RT_NLI static inline __attribute__((always_inline))
#define RT_NLS static RT_COLD
RT_NLI rt_v4f nl_x2f(X128 x) { rt_v4f v; memcpy(&v, &x, 16); return v; }
RT_NLI rt_v2d nl_x2d(X128 x) { rt_v2d v; memcpy(&v, &x, 16); return v; }
RT_NLI X128 nl_f2x(rt_v4f v) { X128 r; memcpy(&r, &v, 16); return r; }
RT_NLI X128 nl_d2x(rt_v2d v) { X128 r; memcpy(&r, &v, 16); return r; }
/* The x86 NaN rule on whole vectors, for the cold paths. The title's vectors often carry a NaN in a lane it does not
 * use (0xffffffff in w), so these run every frame. The result's NaN lanes are, in this order: the first operand that is
 * a NaN (quieted; a fused multiply-add takes it as it is, as fma1f), or the default NaN with the sign set. */
#ifndef RT_FPCR_AH
typedef u32 nl_u __attribute__((vector_size(16)));
typedef u64 nl_q __attribute__((vector_size(16)));
#define NL_SEL(m, x, y) (((m) & (x)) | (~(m) & (y)))
RT_NLI X128 nl_fix2f(rt_v4f r, X128 a, X128 b) {
  rt_v4f va = nl_x2f(a), vb = nl_x2f(b);
  nl_u ma = (nl_u)(va != va), mb = (nl_u)(vb != vb), mr = (nl_u)(r != r), q = (nl_u){0x400000u, 0x400000u, 0x400000u, 0x400000u};
  nl_u u = NL_SEL(mr, ((nl_u){0xFFC00000u, 0xFFC00000u, 0xFFC00000u, 0xFFC00000u}), (nl_u)r);
  u = NL_SEL(mb, (nl_u)vb | q, u); u = NL_SEL(ma, (nl_u)va | q, u);
  return nl_f2x((rt_v4f)u);
}
RT_NLI X128 nl_fix2d(rt_v2d r, X128 a, X128 b) {
  rt_v2d va = nl_x2d(a), vb = nl_x2d(b);
  nl_q ma = (nl_q)(va != va), mb = (nl_q)(vb != vb), mr = (nl_q)(r != r), q = (nl_q){0x8000000000000ull, 0x8000000000000ull};
  nl_q u = NL_SEL(mr, ((nl_q){0xFFF8000000000000ull, 0xFFF8000000000000ull}), (nl_q)r);
  u = NL_SEL(mb, (nl_q)vb | q, u); u = NL_SEL(ma, (nl_q)va | q, u);
  return nl_d2x((rt_v2d)u);
}
RT_NLI X128 nl_fix3f(rt_v4f r, X128 a, X128 b, X128 c) {
  rt_v4f va = nl_x2f(a), vb = nl_x2f(b), vc = nl_x2f(c);
  nl_u ma = (nl_u)(va != va), mb = (nl_u)(vb != vb), mc = (nl_u)(vc != vc), mr = (nl_u)(r != r);
  nl_u u = NL_SEL(mr, ((nl_u){0xFFC00000u, 0xFFC00000u, 0xFFC00000u, 0xFFC00000u}), (nl_u)r);
  u = NL_SEL(mc, (nl_u)vc, u); u = NL_SEL(mb, (nl_u)vb, u); u = NL_SEL(ma, (nl_u)va, u);
  return nl_f2x((rt_v4f)u);
}
RT_NLI X128 nl_fix3d(rt_v2d r, X128 a, X128 b, X128 c) {
  rt_v2d va = nl_x2d(a), vb = nl_x2d(b), vc = nl_x2d(c);
  nl_q ma = (nl_q)(va != va), mb = (nl_q)(vb != vb), mc = (nl_q)(vc != vc), mr = (nl_q)(r != r);
  nl_q u = NL_SEL(mr, ((nl_q){0xFFF8000000000000ull, 0xFFF8000000000000ull}), (nl_q)r);
  u = NL_SEL(mc, (nl_q)vc, u); u = NL_SEL(mb, (nl_q)vb, u); u = NL_SEL(ma, (nl_q)va, u);
  return nl_d2x((rt_v2d)u);
}
#define NL_FIX2(ty, nm, r, a, b) nl_fix2##ty(r, a, b)
#define NL_FIX3(ty, nm, r, a, b, c, ng, sc) nl_fix3##ty(r, a, b, c)
#else
#define NL_FIX2(ty, nm, r, a, b) h_##nm##_scalar(a, b)
#define NL_FIX3(ty, nm, r, a, b, c, ng, sc) h_##nm##_scalar(a, b, c, ng, sc)
#endif
#define NL_FB(nm, op) \
  RT_NLS X128 nl_v##nm##ps_slow(X128 a, X128 b) { return NL_FIX2(f, v##nm##ps, nl_x2f(a) op nl_x2f(b), a, b); } \
  RT_NLS X128 nl_v##nm##pd_slow(X128 a, X128 b) { return NL_FIX2(d, v##nm##pd, nl_x2d(a) op nl_x2d(b), a, b); } \
  RT_NLI X128 h_v##nm##ps(X128 a, X128 b) { \
    rt_v4f r = nl_x2f(a) op nl_x2f(b); \
    if (__builtin_expect(nl_nanf(r), 0)) return nl_v##nm##ps_slow(a, b); \
    return nl_f2x(r); \
  } \
  RT_NLI X128 h_v##nm##pd(X128 a, X128 b) { \
    rt_v2d r = nl_x2d(a) op nl_x2d(b); \
    if (__builtin_expect(nl_nand(r), 0)) return nl_v##nm##pd_slow(a, b); \
    return nl_d2x(r); \
  } \
  /* The two halves of a 256-bit instruction under one check (tighten.py). */ \
  RT_NLI Y y_v##nm##ps(X128 a, X128 b, X128 ah, X128 bh) { \
    rt_v4f r = nl_x2f(a) op nl_x2f(b), s = nl_x2f(ah) op nl_x2f(bh); Y y; \
    if (__builtin_expect(nl_nanf2(r, s), 0)) { y.l = nl_v##nm##ps_slow(a, b); y.h = nl_v##nm##ps_slow(ah, bh); return y; } \
    y.l = nl_f2x(r); y.h = nl_f2x(s); return y; \
  } \
  RT_NLI Y y_v##nm##pd(X128 a, X128 b, X128 ah, X128 bh) { \
    rt_v2d r = nl_x2d(a) op nl_x2d(b), s = nl_x2d(ah) op nl_x2d(bh); Y y; \
    if (__builtin_expect(nl_nand2(r, s), 0)) { y.l = nl_v##nm##pd_slow(a, b); y.h = nl_v##nm##pd_slow(ah, bh); return y; } \
    y.l = nl_d2x(r); y.h = nl_d2x(s); return y; \
  }
NL_FB(add, +) NL_FB(sub, -) NL_FB(mul, *) NL_FB(div, /)
RT_NLS X128 nl_vhaddps_slow(X128 a, X128 b) { return h_vhaddps_scalar(a, b); }
RT_NLI X128 h_vhaddps(X128 a, X128 b) {
  rt_v4f va = nl_x2f(a), vb = nl_x2f(b);
  rt_v4f r = __builtin_shufflevector(va, vb, 0, 2, 4, 6) + __builtin_shufflevector(va, vb, 1, 3, 5, 7);
  if (__builtin_expect(nl_nanf(r), 0)) return nl_vhaddps_slow(a, b);
  return nl_f2x(r);
}
/* FMA: fma(ng ? -a : a, b, sc ? -c : c) with one rounding, as fmaf/fma in the scalar helper. */
RT_NLS X128 nl_fma_ps_slow(X128 a, X128 b, X128 c, int ng, int sc) {
  return NL_FIX3(f, fma_ps, __builtin_elementwise_fma(ng ? -nl_x2f(a) : nl_x2f(a), nl_x2f(b), sc ? -nl_x2f(c) : nl_x2f(c)), a, b, c, ng, sc);
}
RT_NLS X128 nl_fma_pd_slow(X128 a, X128 b, X128 c, int ng, int sc) {
  return NL_FIX3(d, fma_pd, __builtin_elementwise_fma(ng ? -nl_x2d(a) : nl_x2d(a), nl_x2d(b), sc ? -nl_x2d(c) : nl_x2d(c)), a, b, c, ng, sc);
}
RT_NLS X128 nl_fma_ss_slow(X128 d, X128 a, X128 b, X128 c, int ng, int sc) { return h_fma_ss_scalar(d, a, b, c, ng, sc); }
RT_NLS X128 nl_fma_sd_slow(X128 d, X128 a, X128 b, X128 c, int ng, int sc) { return h_fma_sd_scalar(d, a, b, c, ng, sc); }
RT_NLI X128 h_fma_ps(X128 a, X128 b, X128 c, int ng, int sc) {
  rt_v4f va = nl_x2f(a), vb = nl_x2f(b), vc = nl_x2f(c);
  rt_v4f r = __builtin_elementwise_fma(ng ? -va : va, vb, sc ? -vc : vc);
  if (__builtin_expect(nl_nanf(r), 0)) return nl_fma_ps_slow(a, b, c, ng, sc);
  return nl_f2x(r);
}
RT_NLI X128 h_fma_pd(X128 a, X128 b, X128 c, int ng, int sc) {
  rt_v2d va = nl_x2d(a), vb = nl_x2d(b), vc = nl_x2d(c);
  rt_v2d r = __builtin_elementwise_fma(ng ? -va : va, vb, sc ? -vc : vc);
  if (__builtin_expect(nl_nand(r), 0)) return nl_fma_pd_slow(a, b, c, ng, sc);
  return nl_d2x(r);
}
RT_NLI Y y_fma_ps(X128 a, X128 b, X128 c, int ng, int sc, X128 ah, X128 bh, X128 ch, int ngh, int sch) {
  rt_v4f va = nl_x2f(a), vb = nl_x2f(b), vc = nl_x2f(c), wa = nl_x2f(ah), wb = nl_x2f(bh), wc = nl_x2f(ch); Y y;
  rt_v4f r = __builtin_elementwise_fma(ng ? -va : va, vb, sc ? -vc : vc);
  rt_v4f s = __builtin_elementwise_fma(ngh ? -wa : wa, wb, sch ? -wc : wc);
  if (__builtin_expect(nl_nanf2(r, s), 0)) { y.l = nl_fma_ps_slow(a, b, c, ng, sc); y.h = nl_fma_ps_slow(ah, bh, ch, ngh, sch); return y; }
  y.l = nl_f2x(r); y.h = nl_f2x(s); return y;
}
RT_NLI Y y_fma_pd(X128 a, X128 b, X128 c, int ng, int sc, X128 ah, X128 bh, X128 ch, int ngh, int sch) {
  rt_v2d va = nl_x2d(a), vb = nl_x2d(b), vc = nl_x2d(c), wa = nl_x2d(ah), wb = nl_x2d(bh), wc = nl_x2d(ch); Y y;
  rt_v2d r = __builtin_elementwise_fma(ng ? -va : va, vb, sc ? -vc : vc);
  rt_v2d s = __builtin_elementwise_fma(ngh ? -wa : wa, wb, sch ? -wc : wc);
  if (__builtin_expect(nl_nand2(r, s), 0)) { y.l = nl_fma_pd_slow(a, b, c, ng, sc); y.h = nl_fma_pd_slow(ah, bh, ch, ngh, sch); return y; }
  y.l = nl_d2x(r); y.h = nl_d2x(s); return y;
}
/* Scalar forms: lane 0 from the operation, the other lanes from d. */
RT_NLI X128 h_fma_ss(X128 d, X128 a, X128 b, X128 c, int ng, int sc) {
  float r = __builtin_fmaf(ng ? -a.f[0] : a.f[0], b.f[0], sc ? -c.f[0] : c.f[0]);
  if (__builtin_expect(r != r, 0)) return nl_fma_ss_slow(d, a, b, c, ng, sc);
  d.f[0] = r;
  return d;
}
RT_NLI X128 h_fma_sd(X128 d, X128 a, X128 b, X128 c, int ng, int sc) {
  double r = __builtin_fma(ng ? -a.g[0] : a.g[0], b.g[0], sc ? -c.g[0] : c.g[0]);
  if (__builtin_expect(r != r, 0)) return nl_fma_sd_slow(d, a, b, c, ng, sc);
  d.g[0] = r;
  return d;
}
#endif

/* The pair names without the late-check block: the two halves one after the other. */
#if !(defined(RT_NEON_HELPERS) && defined(__clang__))
#define RT_YP(op) static inline Y y_##op(X128 a, X128 b, X128 ah, X128 bh) { Y y; y.l = h_##op(a, b); y.h = h_##op(ah, bh); return y; }
RT_YP(vaddps) RT_YP(vsubps) RT_YP(vmulps) RT_YP(vdivps) RT_YP(vaddpd) RT_YP(vsubpd) RT_YP(vmulpd) RT_YP(vdivpd)
#define RT_YF(op) static inline Y y_##op(X128 a, X128 b, X128 c, int ng, int sc, X128 ah, X128 bh, X128 ch, int ngh, int sch) { \
  Y y; y.l = h_##op(a, b, c, ng, sc); y.h = h_##op(ah, bh, ch, ngh, sch); return y; }
RT_YF(fma_ps) RT_YF(fma_pd)
#endif

/* ---- float helpers in vector form (see RT_FV at the top) ----
 * Each gives the bits of its scalar helper (<name>_scalar) for every input; tests/vec_float.rs checks them, rcpps and
 * rsqrtps over all 2^32 inputs. The arithmetic ones compute the whole vector and leave it to the scalar helper when a
 * result lane is NaN, as the late-check block above. */
#ifdef RT_FVEC
typedef rt_v4f fv_f; typedef rt_v2d fv_g; typedef rt_v4i fv_s;
typedef u32 fv_u __attribute__((vector_size(16)));
typedef u64 fv_q __attribute__((vector_size(16)));
RT_INL X128 fv_xf(fv_f v) { X128 r; r.f = v; return r; }
RT_INL X128 fv_xg(fv_g v) { X128 r; r.g = v; return r; }
RT_INL X128 fv_xu(fv_u v) { X128 r; r.d = v; return r; }
#define FV1(v) ((fv_u){ (v), (v), (v), (v) })
#define FVF(v) ((fv_f){ (v), (v), (v), (v) })
RT_INL fv_u fv_sel(fv_u m, fv_u a, fv_u b) { return (m & a) | (~m & b); }

/* To the nearest integer, half away from zero. */
RT_INL fv_u fv_rna(fv_f v) {
#if defined(__aarch64__)
  return (fv_u)vcvtaq_s32_f32((float32x4_t)v);
#else
  return (fv_u)__builtin_convertvector(__builtin_elementwise_round(v), fv_s);
#endif
}
/* rcpps: y = 1.0 .. 2.0 is the midpoint of the interval of x's top 11 mantissa bits, and the table's value is
 * round(8192 / y) in 4096..8191. Single precision gives the right integer for all 2048 indices with the numerator one
 * step below 8192 and halves rounded away from zero (8192 itself is wrong for one index). */
RT_INL X128 h_vrcpps(X128 a) {
  fv_u x = a.d, t = x & FV1(0x7fffffffu);
  fv_f y = (fv_f)((x & FV1(0x7ff000u)) | FV1(0x3f800800u));
  fv_u r = (FV1(252u << 23) - (x & FV1(0x7f800000u))) + (fv_rna((fv_f)FV1(0x45ffffffu) / y) << 11);
  r &= (fv_u)(t < FV1(253u << 23));                                /* the result would be denormal, or 1/inf: 0 */
  r = fv_sel((fv_u)(t < FV1(1u << 23)), FV1(0x7f800000u), r) | (x & FV1(0x80000000u)); /* zero and denormals: inf */
  return fv_xu(fv_sel((fv_u)(t > FV1(0x7f800000u)), x | FV1(0x400000u), r));
}
/* rsqrtps: the same with the top 10 mantissa bits and y scaled to 1.0 .. 4.0 by the exponent's parity: the value is
 * round(8192 / sqrt(y)), right for all 2048 cases, and the exponent (378 - e) / 2 + 1. */
RT_INL X128 h_vrsqrtps(X128 a) {
  fv_u x = a.d, t = x & FV1(0x7fffffffu);
  fv_f y = (fv_f)(((x & FV1(0xffe000u)) ^ FV1(0x800000u)) + FV1(0x3f801000u));
  fv_u r = (((FV1(378u << 23) - (x & FV1(0x7f800000u))) >> 1) & FV1(0x7f800000u)) +
           (fv_rna(FVF(8192.0f) / __builtin_elementwise_sqrt(y)) << 11);
  r &= ~(fv_u)(t == FV1(0x7f800000u));                             /* 1/sqrt(inf): 0 */
  r = fv_sel((fv_u)((fv_s)x < 0), FV1(0xffc00000u), r);            /* negative, -inf included: the default NaN */
  r = fv_sel((fv_u)(t < FV1(1u << 23)), (x & FV1(0x80000000u)) | FV1(0x7f800000u), r); /* zero and denormals: inf */
  return fv_xu(fv_sel((fv_u)(t > FV1(0x7f800000u)), x | FV1(0x400000u), r));
}
RT_INL X128 h_vrcpss(X128 a, X128 b) { a.d[0] = h_vrcpps(b).d[0]; return a; }
RT_INL X128 h_vrsqrtss(X128 a, X128 b) { a.d[0] = h_vrsqrtps(b).d[0]; return a; }

/* The arithmetic helpers: name, arguments, the vector result, the NaN test. */
#define FV_OP(nm, PAR, ARG, T, out, nan, e) \
  static RT_COLD X128 fv_##nm##_slow PAR { return h_##nm##_scalar ARG; } \
  RT_INL X128 h_##nm PAR { T r = (e); if (__builtin_expect(nan(r), 0)) return fv_##nm##_slow ARG; return out(r); }
FV_OP(vsqrtps, (X128 a), (a), fv_f, fv_xf, nl_nanf, __builtin_elementwise_sqrt((fv_f)a.f))
FV_OP(vsqrtpd, (X128 a), (a), fv_g, fv_xg, nl_nand, __builtin_elementwise_sqrt((fv_g)a.g))
#define FV_EVENF ((fv_u){ 0x80000000u, 0, 0x80000000u, 0 })
#define FV_EVENG ((fv_q){ 0x8000000000000000ull, 0 })
/* a - b in the even lanes, a + b in the odd ones: a - b is a + (-b), with the sign bit flipped. */
FV_OP(vaddsubps, (X128 a, X128 b), (a, b), fv_f, fv_xf, nl_nanf, (fv_f)a.f + (fv_f)((fv_u)b.d ^ FV_EVENF))
FV_OP(vaddsubpd, (X128 a, X128 b), (a, b), fv_g, fv_xg, nl_nand, (fv_g)a.g + (fv_g)((fv_q)b.q ^ FV_EVENG))
FV_OP(vhsubps, (X128 a, X128 b), (a, b), fv_f, fv_xf, nl_nanf,
      __builtin_shufflevector((fv_f)a.f, (fv_f)b.f, 0, 2, 4, 6) - __builtin_shufflevector((fv_f)a.f, (fv_f)b.f, 1, 3, 5, 7))
FV_OP(vhaddpd, (X128 a, X128 b), (a, b), fv_g, fv_xg, nl_nand,
      __builtin_shufflevector((fv_g)a.g, (fv_g)b.g, 0, 2) + __builtin_shufflevector((fv_g)a.g, (fv_g)b.g, 1, 3))
FV_OP(vhsubpd, (X128 a, X128 b), (a, b), fv_g, fv_xg, nl_nand,
      __builtin_shufflevector((fv_g)a.g, (fv_g)b.g, 0, 2) - __builtin_shufflevector((fv_g)a.g, (fv_g)b.g, 1, 3))

/* dpps: a NaN product or partial sum makes the sum NaN, so one check of the sum is enough. */
static RT_COLD X128 fv_vdpps_slow(X128 a, X128 b, int imm) { return h_vdpps_scalar(a, b, imm); }
RT_INL X128 h_vdpps(X128 a, X128 b, int imm) {
  fv_f p = (fv_f)a.f * (fv_f)b.f;
  fv_u m = { imm & 16 ? ~0u : 0, imm & 32 ? ~0u : 0, imm & 64 ? ~0u : 0, imm & 128 ? ~0u : 0 };
  p = (fv_f)((fv_u)p & m);
  float s = (p[0] + p[1]) + (p[2] + p[3]);
  if (__builtin_expect(s != s, 0)) return fv_vdpps_slow(a, b, imm);
  fv_u o = { imm & 1 ? ~0u : 0, imm & 2 ? ~0u : 0, imm & 4 ? ~0u : 0, imm & 8 ? ~0u : 0 };
  return fv_xu((fv_u)FVF(s) & o);
}

/* Float to integer: a lane that is not below 2^31 (NaN included) gives 0x80000000; below -2^31 the conversion itself
 * does. On x86 the compiler's conversion of an out-of-range lane is undefined, so it gets 0 instead there. */
RT_INL X128 fv_cvt(fv_f v) {
  fv_u ok = (fv_u)(v < FVF(2147483648.0f));
#if defined(__aarch64__)
  fv_u r = (fv_u)vcvtq_s32_f32((float32x4_t)v);
#else
  ok &= (fv_u)(v >= FVF(-2147483648.0f));
  fv_u r = (fv_u)__builtin_convertvector((fv_f)((fv_u)v & ok), fv_s);
#endif
  return fv_xu(fv_sel(ok, r, FV1(0x80000000u)));
}
RT_INL X128 h_vcvttps2dq(X128 a) { return fv_cvt((fv_f)a.f); }
RT_INL X128 h_vcvtps2dq(X128 a) { return fv_cvt(__builtin_elementwise_roundeven((fv_f)a.f)); }

/* Sign masks: the sign bits weighted by lane and added up. */
#if defined(__aarch64__)
RT_INL u32 mskps(X128 a) { return vaddvq_u32(vandq_u32((uint32x4_t)((fv_s)a.sd >> 31), (uint32x4_t){ 1, 2, 4, 8 })); }
RT_INL u32 mskb(X128 a) {
  uint8x16_t m = vandq_u8((uint8x16_t)vshrq_n_s8((int8x16_t)a.sb, 7), (uint8x16_t){ 1, 2, 4, 8, 16, 32, 64, 128, 1, 2, 4, 8, 16, 32, 64, 128 });
  return vaddvq_u16((uint16x8_t)vzip1q_u8(m, vextq_u8(m, m, 8)));
}
#else
RT_INL u32 mskps(X128 a) { return mskps_scalar(a); }
RT_INL u32 mskb(X128 a) { return mskb_scalar(a); }
#endif
#endif
