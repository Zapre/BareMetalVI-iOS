/* Test-only: the 128-bit division helpers clang calls for `unsigned __int128` / and % (lifted `div` and
 * `idiv`). compiler-rt has them; the MSVC runtime this host links does not. See README.md. */
typedef unsigned __int128 u128;
typedef __int128 s128;

static u128 udivmod(u128 n, u128 d, u128 *rem) {
  if ((n >> 64) == 0 && (d >> 64) == 0) {
    unsigned long long a = (unsigned long long)n, b = (unsigned long long)d;
    *rem = a % b;
    return a / b;
  }
  u128 q = 0, r = 0;
  for (int i = 127; i >= 0; i--) {
    r = (r << 1) | ((n >> i) & 1);
    if (r >= d) { r -= d; q |= (u128)1 << i; }
  }
  *rem = r;
  return q;
}
u128 __udivti3(u128 n, u128 d) { u128 r; return udivmod(n, d, &r); }
u128 __umodti3(u128 n, u128 d) { u128 r; udivmod(n, d, &r); return r; }
s128 __divti3(s128 n, s128 d) {
  int neg = (n < 0) != (d < 0);
  u128 r, q = udivmod(n < 0 ? -(u128)n : (u128)n, d < 0 ? -(u128)d : (u128)d, &r);
  return neg ? -(s128)q : (s128)q;
}
s128 __modti3(s128 n, s128 d) {
  u128 r;
  udivmod(n < 0 ? -(u128)n : (u128)n, d < 0 ? -(u128)d : (u128)d, &r);
  return n < 0 ? -(s128)r : (s128)r;
}
