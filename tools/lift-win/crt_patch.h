/* crt_patch.py: memcpy (memmove) and memset of the C runtime DLL, as native code in the lifted unit.
 *
 * What a caller may use of a call is kept: the bytes, rax = the destination, rsp past the return address. The other
 * registers these two functions change are volatile in the Windows ABI, and the lifted form spends most of a short call
 * on loading and storing them. The code stays in this library, never a call to the system's memcpy: a fault in it must
 * come from lifted code, or the host does not give it to the title.
 *
 * Order, as other threads see it: every load and store here comes after the stores and loads before the call and before
 * those after it, as before. A copy or fill of less than 16 bytes keeps the ordered forms. Inside a longer one the
 * stores are not ordered among each other. x86 does not promise that either for this function: from 8 KB (memcpy) and
 * 128 bytes (memset) on it uses `rep movsb` and `rep stosb` on a CPU that has them fast, and those do not order. */
typedef u8 crt_v __attribute__((vector_size(16), aligned(1)));
#define CRT_FN static inline __attribute__((always_inline))
CRT_FN crt_v crt_ld(const u8 *p) { return *(const crt_v *)p; }
CRT_FN void crt_st(u8 *p, crt_v v) { *(crt_v *)p = v; }

__attribute__((noinline, no_builtin)) void CRT_COPY(Cpu *c) {
  u8 *d = (u8 *)c->r[1];
  const u8 *s = (const u8 *)c->r[2];
  u64 n = c->r[8];
  c->r[0] = (u64)d;
  c->r[4] += 8;
  if (n < 16) {
    if (n >= 8) { u64 a = sld64(s), b = sld64(s + n - 8); sst64(d, a); sst64(d + n - 8, b); }
    else if (n >= 4) { u32 a = sld32(s), b = sld32(s + n - 4); sst32(d, a); sst32(d + n - 4, b); }
    else if (n >= 2) { u16 a = sld16(s), b = sld16(s + n - 2); sst16(d, a); sst16(d + n - 2, b); }
    else if (n) { u8 a = sld8(s); sst8(d, a); }
    return;
  }
  if (n <= 32) {
    crt_v a = crt_ld(s), b = crt_ld(s + n - 16);
    RT_ORD_LD(); RT_ORD_ST();
    crt_st(d, a); crt_st(d + n - 16, b);
    return;
  }
  if (n <= 64) {
    crt_v a = crt_ld(s), b = crt_ld(s + 16), e = crt_ld(s + n - 32), f = crt_ld(s + n - 16);
    RT_ORD_LD(); RT_ORD_ST();
    crt_st(d, a); crt_st(d + 16, b); crt_st(d + n - 32, e); crt_st(d + n - 16, f);
    return;
  }
  RT_ORD_ST();
  if ((u64)d - (u64)s >= n) {
    /* Upwards: right when the destination starts below the source or behind its end. The last 64 bytes are read first,
     * since the loop may write over them. */
    const u8 *z = s + n - 64;
    crt_v a = crt_ld(z), b = crt_ld(z + 16), e = crt_ld(z + 32), f = crt_ld(z + 48);
    u8 *last = d + n - 64;
    for (; d < last; d += 64, s += 64) {
      crt_v g = crt_ld(s), h = crt_ld(s + 16), i = crt_ld(s + 32), j = crt_ld(s + 48);
      crt_st(d, g); crt_st(d + 16, h); crt_st(d + 32, i); crt_st(d + 48, j);
    }
    crt_st(last, a); crt_st(last + 16, b); crt_st(last + 32, e); crt_st(last + 48, f);
  } else {
    crt_v a = crt_ld(s), b = crt_ld(s + 16), e = crt_ld(s + 32), f = crt_ld(s + 48);
    u8 *to = d + n;
    const u8 *from = s + n;
    for (; to > d + 64; to -= 64, from -= 64) {
      crt_v g = crt_ld(from - 16), h = crt_ld(from - 32), i = crt_ld(from - 48), j = crt_ld(from - 64);
      crt_st(to - 16, g); crt_st(to - 32, h); crt_st(to - 48, i); crt_st(to - 64, j);
    }
    crt_st(d, a); crt_st(d + 16, b); crt_st(d + 32, e); crt_st(d + 48, f);
  }
  RT_ORD_LD();
}

__attribute__((noinline, no_builtin)) void CRT_FILL(Cpu *c) {
  u8 *d = (u8 *)c->r[1];
  u64 n = c->r[8], w = (u8)c->r[2] * 0x0101010101010101ull;
  c->r[0] = (u64)d;
  c->r[4] += 8;
  if (n < 16) {
    if (n >= 8) { sst64(d, w); sst64(d + n - 8, w); }
    else if (n >= 4) { sst32(d, (u32)w); sst32(d + n - 4, (u32)w); }
    else if (n >= 2) { sst16(d, (u16)w); sst16(d + n - 2, (u16)w); }
    else if (n) sst8(d, (u8)w);
    return;
  }
  crt_v v = (crt_v)((u64 __attribute__((vector_size(16)))){ w, w });
  RT_ORD_ST();
  u8 *z = d + n;
  if (n > 64) {
    crt_st(d, v);
    d = (u8 *)(((u64)d + 16) & ~15ull);
    for (; z - d > 64; d += 64) { crt_st(d, v); crt_st(d + 16, v); crt_st(d + 32, v); crt_st(d + 48, v); }
    crt_st(z - 64, v); crt_st(z - 48, v); crt_st(z - 32, v);
  } else if (n > 32) {
    crt_st(d, v); crt_st(d + 16, v); crt_st(z - 32, v);
  } else {
    crt_st(d, v);
  }
  crt_st(z - 16, v);
}
