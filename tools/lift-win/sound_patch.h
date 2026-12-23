/* Cheaper forms for the title's sound mixer. sound_patch.py puts this text behind #include "rt.h" of the lifted units
 * that hold the mixer's inner loops. Numbers are field offsets and guest addresses of the known build.
 *
 * The mixer turns out a block of 256 samples 187.5 times a second whatever the frame rate, and takes about half a core
 * for it. Two kinds of change, both without a change in what is computed:
 *
 *  1. sf_*: inside the functions the tool lists, the helpers for float arithmetic leave out the test for a NaN result
 *     and the memory accesses are plain. The operations, their order and their rounding stay, so every result that is
 *     a number has the same bits. A result that is no number is still none; only its sign and payload can differ.
 *     These functions hold no lock and no flag another thread waits for. SF_OUT stands in front of every call and
 *     return in them; what it is needed for is below.
 *  2. SN_*: the smallest and hottest loops written out by hand, operation for operation in the title's order.
 *
 * check/sound_check.py compares both with the unchanged functions.
 *
 * Why plain accesses are allowed: NOT because one thread owns the data. Two threads mix in turn, and the filter
 * states, reverb lines, meters and bus buffers go from one to the other between blocks. The sound output thread
 * (f_43ae230) offers a block as a job and then tries to take it back; the audio worker (f_537f810) mixes it if it was
 * first; the output thread mixes it itself (f_6d8da0, the same code) if it was, or if the job before is still queued.
 * So a block is mixed by one thread at a time, and what orders the two is outside the changed functions:
 *   worker to output: the worker ends with a release store (job + 0x7c) and a sequentially consistent addition
 *     (job + 0x80); the output thread reads the one or the other with an acquire load before it goes on.
 *   output to worker: the job is published by a release store (0x9ae9a04), a sequentially consistent addition
 *     (0x9ae9a08) and the title's queue, and the worker takes it by a sequentially consistent exchange (job + 0x78).
 * All plain accesses of a block lie between the taking and the giving away, so the next thread sees every one.
 * sound_patch.py stops if these places are not in their ordered forms. The plain forms must not be used in code
 * that runs outside of a taken block, nor in the hand-over itself.
 *
 * SF_OUT (dmb ishld) keeps the loads of a changed function before all later accesses of its thread. It does not order
 * the plain stores: those come before every later shared store because each of them is a release store or has a
 * dmb ishst in front, in every lift of this kind. A lift with plain shared stores must not get this patch. */
#ifndef RT_INL
#define RT_INL static inline __attribute__((always_inline))
#endif
#if defined(__aarch64__)
#define SF_OUT() __asm__ volatile("dmb ishld" ::: "memory")
#else
#define SF_OUT() __atomic_thread_fence(__ATOMIC_ACQUIRE)
#endif
typedef float sf_v4 __attribute__((vector_size(16)));
RT_INL sf_v4 sf_v(X128 x) { sf_v4 v; __builtin_memcpy(&v, &x, 16); return v; }
RT_INL X128 sf_x(sf_v4 v) { X128 r; __builtin_memcpy(&r, &v, 16); return r; }
RT_INL sf_v4 sf_get(const void *p) { sf_v4 v; __builtin_memcpy(&v, p, 16); return v; }
RT_INL void sf_put(void *p, sf_v4 v) { __builtin_memcpy(p, &v, 16); }
RT_INL float sf_getf(const void *p) { float v; __builtin_memcpy(&v, p, 4); return v; }
RT_INL void sf_putf(void *p, float v) { __builtin_memcpy(p, &v, 4); }
RT_INL sf_v4 sf_mad(sf_v4 a, sf_v4 b, sf_v4 c) { return __builtin_elementwise_fma(a, b, c); }
#define SF_SPLAT(v, i) __builtin_shufflevector(v, v, i, i, i, i)

#ifdef SF_FORMS
/* Plain accesses. Functions of their own, because -DRT_TSO_ALL gives ld* and st* another meaning. */
#define SF_ACC(T, BITS) \
  RT_INL T sf_ld##BITS(const u8 *p) { T v; __builtin_memcpy(&v, p, sizeof v); return v; } \
  RT_INL void sf_st##BITS(u8 *p, u64 v) { T t = (T)v; __builtin_memcpy(p, &t, sizeof t); }
SF_ACC(u8, 8) SF_ACC(u16, 16) SF_ACC(u32, 32) SF_ACC(u64, 64)
RT_INL X128 sf_ld128(const u8 *p) { X128 v; __builtin_memcpy(&v, p, 16); return v; }
RT_INL void sf_st128(u8 *p, X128 v) { __builtin_memcpy(p, &v, 16); }
RT_INL X128 sf_ldx32(const u8 *p) { X128 r; r.q[0] = r.q[1] = 0; r.d[0] = sf_ld32(p); return r; }
RT_INL X128 sf_ldx64(const u8 *p) { X128 r; r.q[1] = 0; r.q[0] = sf_ld64(p); return r; }

#define SF_BIN(nm, op) \
  RT_INL X128 sf_h_v##nm##ps(X128 a, X128 b) { return sf_x(sf_v(a) op sf_v(b)); } \
  RT_INL Y sf_y_v##nm##ps(X128 a, X128 b, X128 ah, X128 bh) { Y y; y.l = sf_x(sf_v(a) op sf_v(b)); y.h = sf_x(sf_v(ah) op sf_v(bh)); return y; } \
  RT_INL X128 sf_h_v##nm##ss(X128 a, X128 b) { sf_v4 v = sf_v(a); v[0] = v[0] op sf_v(b)[0]; return sf_x(v); }
SF_BIN(add, +) SF_BIN(sub, -) SF_BIN(mul, *)
RT_INL X128 sf_h_fma_ps(X128 a, X128 b, X128 c, int ng, int sc) {
  sf_v4 va = sf_v(a), vc = sf_v(c);
  return sf_x(sf_mad(ng ? -va : va, sf_v(b), sc ? -vc : vc));
}
RT_INL Y sf_y_fma_ps(X128 a, X128 b, X128 c, int ng, int sc, X128 ah, X128 bh, X128 ch, int ngh, int sch) {
  Y y; y.l = sf_h_fma_ps(a, b, c, ng, sc); y.h = sf_h_fma_ps(ah, bh, ch, ngh, sch); return y;
}
RT_INL X128 sf_h_fma_ss(X128 d, X128 a, X128 b, X128 c, int ng, int sc) {
  float va = sf_v(a)[0], vc = sf_v(c)[0];
  sf_v4 v = sf_v(d); v[0] = __builtin_fmaf(ng ? -va : va, sf_v(b)[0], sc ? -vc : vc);
  return sf_x(v);
}
RT_INL X128 sf_h_vhaddps(X128 a, X128 b) {
  sf_v4 va = sf_v(a), vb = sf_v(b);
  return sf_x(__builtin_shufflevector(va, vb, 0, 2, 4, 6) + __builtin_shufflevector(va, vb, 1, 3, 5, 7));
}
#endif

#ifdef SF_FILTER_UNIT
/* f_4d9f6c0: a buffer of 256 samples set to 0. The title's own fence behind it stays. Written as stores, since a lifted
 * image imports no memset. */
RT_INL void sn_clear(u8 *p) {
  const sf_v4 z = {0};
  for (int i = 0; i < 1024; i += 64) {
    sf_put(p + i, z); sf_put(p + i + 16, z); sf_put(p + i + 32, z); sf_put(p + i + 48, z);
    __asm__ volatile("" ::: "memory");
  }
}
#define SN_CLEAR() { sn_clear((u8 *)r1); __atomic_thread_fence(__ATOMIC_SEQ_CST); \
  c->x[0].q[0] = c->x[0].q[1] = 0; c->r[4] = r4 + 8; return; }

/* f_4dccdd0: two equal second order filters, one behind the other, over 256 samples; s: the four words of state. */
static __attribute__((noinline)) void sn_two_filters(u8 *p, u8 *s, float b0, float b1, float b2, float a1, float a2) {
  float s0 = sf_getf(s), s1 = sf_getf(s + 4), t0 = sf_getf(s + 8), t1 = sf_getf(s + 12);
  for (int i = 0; i < 256; i++) {
    float x = sf_getf(p + 4 * i);
    float y = __builtin_fmaf(x, b0, s0);
    float z = __builtin_fmaf(y, b0, t0);
    s0 = __builtin_fmaf(-y, a1, __builtin_fmaf(x, b1, s1));
    s1 = __builtin_fmaf(b2, x, -(y * a2));
    t0 = __builtin_fmaf(-z, a1, __builtin_fmaf(y, b1, t1));
    t1 = __builtin_fmaf(b2, y, -(z * a2));
    sf_putf(p + 4 * i, z);
  }
  sf_putf(s, s0); sf_putf(s + 4, s1); sf_putf(s + 8, t0); sf_putf(s + 12, t1);
}
/* Behind the four registers' arguments the stack holds the last two factors and the state's address. */
#define SN_TWO_FILTERS() { u8 *s = (u8 *)sf_get64((u8 *)(r4 + 56)); \
  sn_two_filters((u8 *)r1, s, x1.f[0], x2.f[0], x3.f[0], sf_getf((u8 *)(r4 + 40)), sf_getf((u8 *)(r4 + 48))); \
  SF_OUT(); c->r[4] = r4 + 8; return; }
RT_INL u64 sf_get64(const u8 *p) { u64 v; __builtin_memcpy(&v, p, 8); return v; }

/* f_4dcd7d0: one second order filter over 256 samples, four at a time: each output is worked out from the four inputs
 * and the last two inputs and outputs, with a table of factors made from the filter's five. s: the last output, the one
 * before, the last input, the one before. */
static __attribute__((noinline)) void sn_filter4(u8 *p, u8 *s, float b0, float b1, float b2, float a1, float a2) {
  /* The rows of the table: the factor of input 0..3 (counted from the newest), of the two old inputs, of the two old
   * outputs, for output 0..3. */
  const float n1 = -a1, n2 = -a2;
  const float k0[8] = {0, 0, 0, b0, b1, b2, n1, n2}, z1[8] = {0, 0, b0, b1, b2, 0, n2, 0}, z2[8] = {0, b0, b1, b2, 0, 0, 0, 0},
              z3[8] = {b0, b1, b2, 0, 0, 0, 0, 0};
  sf_v4 k[8];
  for (int i = 0; i < 8; i++) {
    float r1 = __builtin_fmaf(k0[i], n1, z1[i]);
    float r2 = __builtin_fmaf(k0[i], n2, __builtin_fmaf(r1, n1, z2[i]));
    float r3 = __builtin_fmaf(r1, n2, __builtin_fmaf(r2, n1, z3[i]));
    k[i] = (sf_v4){k0[i], r1, r2, r3};
  }
  sf_v4 st = sf_get(s), y0 = SF_SPLAT(st, 0), y1 = SF_SPLAT(st, 1), o0 = SF_SPLAT(st, 2), o1 = SF_SPLAT(st, 3);
  for (int i = 0; i < 1024; i += 16) {
    sf_v4 x = sf_get(p + i);
    sf_v4 lo = sf_mad(k[6], y0, o0 * k[4]), hi = sf_mad(k[7], y1, o1 * k[5]);
    o0 = SF_SPLAT(x, 3); o1 = SF_SPLAT(x, 2);
    lo = sf_mad(o0, k[0], lo); hi = sf_mad(o1, k[1], hi);
    lo = sf_mad(k[2], SF_SPLAT(x, 1), lo); hi = sf_mad(k[3], SF_SPLAT(x, 0), hi);
    sf_v4 y = hi + lo;
    sf_put(p + i, y);
    y0 = SF_SPLAT(y, 3); y1 = SF_SPLAT(y, 2);
  }
  sf_put(s, (sf_v4){y0[0], y1[0], o0[0], o1[0]});
}
#define SN_FILTER4() { u8 *s = (u8 *)sf_get64((u8 *)(r4 + 56)); \
  sn_filter4((u8 *)r1, s, x1.f[0], x2.f[0], x3.f[0], sf_getf((u8 *)(r4 + 40)), sf_getf((u8 *)(r4 + 48))); \
  SF_OUT(); c->r[4] = r4 + 8; return; }

/* f_4dcd540, called 22 times by f_4dcd260: where in a ring of samples a delay ends, 0 for none. */
RT_INL void sn_ring_place(Cpu *c) {
  u32 back = (u32)c->r[8], at = 0;
  c->r[4] += 8;
  if (back != 0xffff) {
    at = (u32)c->r[2] - back + 0x1200;
    at -= (u32)(((u64)at * 0x38e38e39ull) >> 42 << 9) * 9;
    c->r[2] = at;
  }
  c->r[0] = back != 0xffff && at < 0x1101 ? c->r[1] + 2ull * at : 0;
}
#endif

#ifdef SF_METER_UNIT
/* One step of a loudness meter's filter (f_4e5f640): four samples in, four out, two words of state kept as splats. */
RT_INL sf_v4 sn_meter_filter(const u8 *f, sf_v4 *s0, sf_v4 *s1, sf_v4 x) {
  sf_v4 t = SF_SPLAT(x, 3) * sf_get(f + 0x50);
  t = sf_mad(SF_SPLAT(x, 2), sf_get(f + 0x60), t);
  t = sf_mad(SF_SPLAT(x, 1), sf_get(f + 0x70), t);
  t = sf_mad(SF_SPLAT(x, 0), sf_get(f + 0x80), t);
  t = sf_mad(*s0, sf_get(f + 0x90), t);
  t = sf_mad(*s1, sf_get(f + 0xa0), t);
  sf_v4 y = __builtin_shufflevector(*s0, t, 0, 4, 5, 6) * sf_get(f + 0x30);
  y = sf_mad(__builtin_shufflevector(__builtin_shufflevector(*s1, *s0, 0, 4, 0, 4), t, 0, 1, 4, 5), sf_get(f + 0x40), y);
  y = sf_mad(t, sf_get(f + 0x20), y);
  *s1 = SF_SPLAT(t, 2);
  *s0 = SF_SPLAT(t, 3);
  return y;
}
/* f_4e5eb50's loop over one channel: 256 samples through the two filters of channel ch, the squares added up. */
static __attribute__((noinline)) float sn_meter_block(u8 *m, u64 ch, const u8 *p) {
  u8 *f = m + 0x8d90 + ch * 0xb0, *g = m + 0x98a0 + ch * 0xb0;
  sf_v4 f0 = sf_get(f), f1 = sf_get(f + 16), g0 = sf_get(g), g1 = sf_get(g + 16);
  float sum = 0;
  for (int i = 0; i < 1024; i += 16) {
    sf_v4 y = sn_meter_filter(g, &g0, &g1, sn_meter_filter(f, &f0, &f1, sf_get(p + i)));
    y = y * y;
    sum = ((y[0] + y[1]) + (y[2] + y[3])) + sum;
  }
  sf_put(f, f0); sf_put(f + 16, f1); sf_put(g, g0); sf_put(g + 16, g1);
  return sum;
}
#define SN_METER_BLOCK() { x6.q[0] = x6.q[1] = 0; x6.f[0] = sn_meter_block((u8 *)r12, r3, (u8 *)r6); SF_OUT(); goto L_sn_meter; }
#define SN_METER_NEXT() L_sn_meter:;

/* The mean over the last n blocks: the ring's words from the newest back, 32 at a time into four sums of eight, the rest
 * one by one, as the title adds them. The title divides for each place in the ring; here it is a step and a wrap. */
static __attribute__((noinline)) float sn_meter_sum(const u8 *ring, u32 at, u32 size, u32 n) {
  sf_v4 a[8] = {{0}};
  u32 k = 0;
  at %= size;
  if (n > 31) {
    for (; k < (n & ~31u); k += 32)
      for (int j = 0; j < 8; j++) {
        sf_v4 v;
        for (int l = 0; l < 4; l++) { v[l] = sf_getf(ring + 4 * at); at = at ? at - 1 : size - 1; }
        a[j] = v + a[j];
      }
  }
  sf_v4 lo = a[2] + a[0], hi = a[3] + a[1];
  lo = a[4] + lo; hi = a[5] + hi;
  lo = a[6] + lo; hi = a[7] + hi;
  sf_v4 s = lo + hi;
  float sum = n > 31 ? (s[0] + s[2]) + (s[1] + s[3]) : 0;
  for (; k < n; k++) { sum = sum + sf_getf(ring + 4 * at); at = at ? at - 1 : size - 1; }
  return sum;
}
/* rdi: the channel's ring, r8d: the place after the newest word, r14d: its size. The case of a ring that is not longer
 * than the time measured, or of none, stays with the title. */
#define SN_METER_SUM() { u32 n = sld32((u8 *)(r12 + 41888)), size = (u32)r14, at = (u32)r8; \
  if (n - 1 < size && size <= 563 && at <= size) { \
    sst32((u8 *)(r7 + 2252), at); r9 = n; x0.q[0] = x0.q[1] = 0; x0.f[0] = sn_meter_sum((u8 *)r7, at, size, n); \
    SF_OUT(); goto L_144e5f111; } }
#endif
