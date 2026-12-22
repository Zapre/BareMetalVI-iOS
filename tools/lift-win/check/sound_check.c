/* sound_check.c: the title's mixer functions before and after sound_patch.py, on this PC. sound_check.py takes their
 * lifted C from two unit folders (b_* before, a_* after), builds this file around them and runs it.
 *
 *   sound_check <image.exe> <cases> <seed> [time]
 *
 * Each case fills an arena with a function's inputs, runs both sides from the same bytes, one after the other, and
 * compares the whole arena, the title's globals the functions use, the results in rax and xmm0 and the registers a call
 * must keep. A word that differs counts as wrong unless both are NaN; those are counted by themselves. Kinds of input:
 * sound (sines and noise, filters as a mixer has them), loud (the size of 16 bit samples), faint (down to denormals and
 * zeros of both signs) and wild (any bits, infinities and NaN in some places). Half the cases run with denormals flushed.
 * time: how long one call takes on this PC, before and after. */
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <math.h>
#include <immintrin.h>
#include "rt.h"

u8 *IMG;
#define G(va) ((u64)(IMG + ((va) - IMAGE_BASE)))
static u64 rng, checks, wrong, nans, total_wrong, total_checks, total_nans;
static double largest;
static u64 rnd(void) { rng ^= rng << 13; rng ^= rng >> 7; rng ^= rng << 17; return rng * 0x2545f4914f6cdd1dull >> 11; }
static u32 below(u32 n) { return (u32)(rnd() % n); }
static float unit(void) { return (float)(rnd() & 0xffffff) / 16777216.0f; }
void rt_trap(const char *why) { printf("trap: %s\n", why); fflush(stdout); ExitProcess(3); }
void rt_de(Cpu *c, u64 ip, int overflow) { rt_trap("division"); ExitProcess(3); }
void rt_dispatch(Cpu *c, u64 to) { rt_trap("a call by address"); }

static u8 *arena, *kept, *result, *stack;
#define ARENA_SZ 0x80000u
#define STACK_SZ 0x20000u
#define SCRATCH 0x149aeb500ull      /* the globals f_4dcd260 leaves its places in */
static u32 used, globals_kept[128], globals_result[128];
static u64 room(u32 bytes) { u64 at = (u64)(arena + used); used += (bytes + 63) & ~63u; if (used > ARENA_SZ) rt_trap("arena"); return at; }
#define F32(a) (*(float *)(a))
#define P8(a) (*(u8 *)(a))
#define P16(a) (*(u16 *)(a))
#define P32(a) (*(u32 *)(a))
#define P64(a) (*(u64 *)(a))

static void leave(Cpu *c, u64 rax) { c->r[0] = rax; c->r[4] += 8; }
static u64 work_buffer;
void f_5f40580(Cpu *c) { memset((void *)c->r[1], (int)c->r[2], c->r[8]); leave(c, c->r[1]); }
void f_5f408a0(Cpu *c) { float v = log10f(c->x[0].f[0]); memset(&c->x[0], 0, 16); c->x[0].f[0] = v; leave(c, 0); }
void f_4acf6e0(Cpu *c) { leave(c, 0); }
void f_4e59e00(Cpu *c) { leave(c, 7); }
void f_4e59e70(Cpu *c) { leave(c, 0); }
void f_4d9f6a0(Cpu *c) { leave(c, work_buffer); }
#include "functions.h"

static int kind;                    /* 0 sound, 1 loud, 2 faint, 3 wild */
static float phase, step, level;
static float value(void) {
  float v = level * (sinf(phase) + 0.2f * (unit() - 0.5f));
  phase += step;
  if (kind == 1) v *= 32768.0f;
  if (kind == 2) { u32 r = below(8); v = r == 0 ? 0.0f : r == 1 ? -0.0f : v * (r < 5 ? 1e-38f : 1e-30f) * (r == 2 ? 0.001f : 1.0f); }
  if (kind == 3) {
    u32 r = below(64), b = (u32)rnd() * 0x9e3779b1u ^ (u32)(rnd() >> 9);
    if (r == 0) v = INFINITY;
    else if (r == 1) memcpy(&v, &(u32){0x7fc00000u | (b & 0x3fffff) | b << 31}, 4);
    else if (r < 24) { b &= 0xbfffffff; memcpy(&v, &b, 4); }
  }
  return v;
}
static void fill(u64 at, u32 floats) { step = 0.001f + unit(); phase = unit() * 6; level = below(4) ? unit() : 1.0f; for (u32 i = 0; i < floats; i++) F32(at + 4 * i) = value(); }
static void splats(u64 at, u32 n) { for (u32 i = 0; i < n; i++) { float v = value(); for (int j = 0; j < 4; j++) F32(at + 16 * i + 4 * j) = v; } }
static void factors(u64 at, u32 floats, float size) { for (u32 i = 0; i < floats; i++) F32(at + 4 * i) = (unit() * 2 - 1) * size; }
/* b0 b1 b2 a1 a2 of a filter as a mixer has them: low, high or band pass at any frequency and width. */
static void filter(float *k) {
  double w = 3.14159 * (0.0005 + 0.98 * unit() * unit()), q = 0.1 + 8 * unit() * unit(), al = sin(w) / (2 * q), co = cos(w), a0 = 1 + al;
  int t = below(3);
  double b0 = t == 0 ? (1 - co) / 2 : t == 1 ? (1 + co) / 2 : al, b1 = t == 0 ? 1 - co : t == 1 ? -(1 + co) : 0, b2 = t == 2 ? -al : b0;
  k[0] = (float)(b0 / a0); k[1] = (float)(b1 / a0); k[2] = (float)(b2 / a0); k[3] = (float)(-2 * co / a0); k[4] = (float)((1 - al) / a0);
  if (kind == 3 && !below(4)) for (int i = 0; i < 5; i++) k[i] = value();
  if (!below(8)) { k[0] = 1; k[1] = k[2] = k[3] = k[4] = 0; }
}

static u32 halves;                  /* the arena's place of eight 16 bit floats, 0 for none */
typedef void (*Fn)(Cpu *);
static Cpu start;
static u64 stack_arg(int i) { return start.r[4] + 0x28 + 8 * i; }
static void begin(void) {
  used = halves = 0;
  for (int i = 0; i < 16; i++) { start.r[i] = rnd() << 20 ^ rnd(); start.x[i].q[0] = rnd() << 11; start.x[i].q[1] = rnd() << 11; start.xh[i].q[0] = 0; start.xh[i].q[1] = 0; }
  start.r[4] = (u64)(stack + STACK_SZ - 0x1000 + 8);           /* as a call leaves it: 8 past a multiple of 16 */
}
static void xarg(int i, float v) { start.x[i].q[0] = start.x[i].q[1] = 0; start.x[i].f[0] = v; }
static void xarg4(int i, float v) { for (int j = 0; j < 4; j++) start.x[i].f[j] = v; }

static int nan16(u32 a) { return (a & 0x7fff) > 0x7c00; }
static int same_words(const char *name, const u32 *a, const u32 *b, u32 n) {
  int ok = 1;
  for (u32 i = 0; i < n; i++) if (a[i] != b[i]) {
    if ((a[i] << 1) > 0xff000000u && (b[i] << 1) > 0xff000000u) { nans++; continue; }
    if (halves && a == (u32 *)result && i - halves / 4 < 4 && ((a[i] ^ b[i]) << 16 == 0 || (nan16(a[i]) && nan16(b[i]))) &&
        ((a[i] ^ b[i]) >> 16 == 0 || (nan16(a[i] >> 16) && nan16(b[i] >> 16)))) { nans++; continue; }
    float x, y; memcpy(&x, a + i, 4); memcpy(&y, b + i, 4);
    double d = fabs((double)x - y); if (d > largest) largest = d;
    if (ok && wrong < 8) printf("  %s: word %u of %u is %08x, was %08x (%g, %g) kind %d\n", name, i, n, b[i], a[i], y, x, kind);
    ok = 0;
  }
  return ok;
}
static u32 mxcsr;
static void run(Fn f, Cpu *c) { *c = start; u32 old = _mm_getcsr(); _mm_setcsr(mxcsr); f(c); _mm_setcsr(old); }
static int returns_rax, returns_x0;
static void compare(const char *name, Fn before, Fn after) {
  static Cpu one, two;
  u8 *args = stack + STACK_SZ - 0x1000;
  static u8 args_kept[0x1000];
  mxcsr = 0x1f80 | (below(2) ? 0x8040 : 0);
  memcpy(kept, arena, used); memcpy(args_kept, args, 0x1000); memcpy(globals_kept, (void *)G(SCRATCH), sizeof globals_kept);
  run(before, &one);
  memcpy(result, arena, used); memcpy(globals_result, (void *)G(SCRATCH), sizeof globals_kept);
  memcpy(arena, kept, used); memcpy(args, args_kept, 0x1000); memcpy((void *)G(SCRATCH), globals_kept, sizeof globals_kept);
  run(after, &two);
  int ok = same_words(name, (u32 *)result, (u32 *)arena, used / 4) & same_words(name, globals_result, (u32 *)G(SCRATCH), 128);
  if (returns_rax && one.r[0] != two.r[0]) ok = 0;
  if (returns_x0) ok &= same_words(name, (u32 *)&one.x[0], (u32 *)&two.x[0], 1);
  static const int keep[] = {3, 4, 5, 6, 7, 12, 13, 14, 15};
  for (int i = 0; i < 9; i++) if (one.r[keep[i]] != two.r[keep[i]] || (keep[i] != 4 && two.r[keep[i]] != start.r[keep[i]])) { ok = 0; if (wrong < 8) printf("  %s: register %d\n", name, keep[i]); }
  for (int i = 6; i < 16; i++) if (memcmp(&two.x[i], &start.x[i], 16)) { ok = 0; if (wrong < 8) printf("  %s: xmm%d\n", name, i); }
  checks++;
  wrong += !ok;
}

/* ---- one maker of inputs for each function ---- */
static void in_clear(void) { u64 b = room(2048); fill(b, 512); start.r[1] = b + 256; }
static void in_filter(void) {
  float k[5]; filter(k);
  u64 b = room(1024), s = room(64);
  fill(b, 256); fill(s, 16);
  start.r[1] = b; xarg(1, k[0]); xarg(2, k[1]); xarg(3, k[2]);
  *(float *)stack_arg(0) = k[3]; *(float *)stack_arg(1) = k[4]; P64(stack_arg(2)) = s;
}
static void in_lowpass(void) { u64 b = room(1024), s = room(16); fill(b, 256); splats(s, 1); start.r[1] = b; xarg(1, unit()); xarg(2, 1 - start.x[1].f[0]); if (kind == 3) xarg(2, value()); start.r[9] = s; }
static void in_delays(void) {
  u64 v = room(0x600), b = room(1024), ring = room(0x2400 + 64);
  fill(b, 256);
  for (u32 i = 0; i < 0x1200; i++) P16(ring + 2 * i) = (u16)rnd();
  for (u32 i = 0x5b0; i < 0x5e0; i += 2) P16(v + i) = below(6) ? below(0x1200) : 0xffff;
  P64(v + 0x5e0) = ring; P32(v + 0x5e8) = below(18) * 0x100;
  start.r[1] = v; start.r[2] = b;
}
static void in_to_buses(void) {
  u32 n = 1 + below(8);
  u64 bus = room(0x6b0), list = room(0x100), from = room(16 * 8), g0 = room(32), g1 = room(32);
  P64(list) = room(64); P64(list + 8) = from;
  for (u32 i = 0; i < 8; i++) {
    u64 a = room(1024), b = room(1024);
    fill(a, 256); fill(b, 256);
    P64(from + 16 * i) = a; P64(bus + 0x670 + 8 * i) = below(12) ? b : 0;
    float x = below(4) ? unit() : below(2) ? 1.0f : 0.0f, y = below(3) ? unit() : below(2) ? x : 0.0f;
    if (kind == 3 && !below(4)) x = value();
    F32(g0 + 4 * i) = x; F32(g1 + 4 * i) = y;
  }
  start.r[1] = n; start.r[2] = bus; start.r[8] = g0; start.r[9] = g1; P64(stack_arg(0)) = list;
}
static u32 meter_size, meter_places;
static void in_meter(void) {
  u32 n = 1 + below(16), planar = below(8) != 0;
  u64 m = room(0xb000), list = room(16 * 8);
  memset((void *)m, 0, 0xb000);
  u32 size = meter_size ? meter_size : 1 + below(563);
  for (u32 ch = 0; ch < 16; ch++) {
    u64 r = m + ch * 0x8d4;
    for (u32 i = 0; i < 563; i++) F32(r + 4 * i) = kind == 3 ? value() : fabsf(value()) * 100;
    P32(r + 0x8cc) = below(size); P32(r + 0x8d0) = size;
    for (int g = 0; g < 2; g++) { u64 f = m + (g ? 0x98a0 : 0x8d90) + ch * 0xb0; splats(f, 2); factors(f + 0x20, 36, 0.9f); }
    u64 b = room(1024); fill(b, 256); P64(list + 8 * ch) = below(12) ? b : 0;
  }
  if (!planar) { u64 b = room(256 * 16 * 4); fill(b, 256 * 16); P64(list) = b; for (int i = 1; i < 16; i++) P64(list + 8 * i) = b + 1024 * i; }
  factors(m + 0x8d40, 16, 2.0f);
  P32(m + 0x9894) = below(16) != 0; P32(m + 0x8d84) = below(16) != 0;
  P32(m + 0xa3a0) = meter_places ? meter_places : below(8) ? 1 + below(size) : below(600);
  start.r[1] = m; start.r[2] = list; start.r[8] = planar ? 1 : 2; start.r[9] = n;
}
static void in_resample(void) {
  u32 n = below(33) * 8; float st = 0.25f + unit() * 3.5f, at = unit();
  u64 from = room(8192), to = room(1024 + 64);
  for (u32 i = 0; i < 4096; i++) P16(from + 2 * i) = (u16)rnd();
  fill(to, 256);
  start.r[1] = n; xarg(1, st); xarg(2, at); start.r[9] = from + 2 * below(8); P64(stack_arg(0)) = to;
}
static void in_reverb1(void) {
  u64 r = room(0x600), bus = room(0x140), glob = G(0x14a923120ull), o = room(64);
  u32 n = 1 + below(2), left = 0;
  memset((void *)r, 0, 0x600); memset((void *)bus, 0, 0x140);
  P64(glob) = o; P64(o + 0x28) = o;
  work_buffer = room(2048); fill(work_buffer, 512);
  P8(r + 0x12) = !below(32); P8(r + 0x10) = (u8)n;
  P64(r + 8) = ~0ull; P64(r + 16) = P64(r + 16) & 0xffffff;
  factors(r + 0x20, 72, 0.35f); factors(r + 0x140, 4, 0.8f);
  if (kind == 3) F32(r + 0x140) = value();
  for (u32 ch = 0; ch < n; ch++) {
    P64(bus + 8 * ch) = room(1024); fill(P64(bus + 8 * ch), 256);
    if (!below(12)) P16(bus + 0x120 + 2 * ch) = 0xffff;
    fill(r + 0x1e0 + 32 * ch, 8);
    u32 sum = 0;
    for (int i = 0; i < 8; i++) { u32 len = P32(G(0x1465f7320ull) + 4 * i); P16(r + 0x4e0 + 16 * ch + 2 * i) = below(len / 8) * 8; sum += len; }
    P64(r + 0x160 + 8 * ch) = room(4 * sum + 64); fill(P64(r + 0x160 + 8 * ch), sum);
    P64(r + 0x3e0 + 8 * ch) = room(4 * 1600); fill(P64(r + 0x3e0 + 8 * ch), 1600);
    static const u32 len[4] = {0x230, 0x1b8, 0x158, 0xe0};
    for (int i = 0; i < 4; i++) P16(r + 0x460 + 8 * ch + 2 * i) = below(len[i] / 8) * 8;
  }
  P8(r + 0x5e4) = below(2);
  start.r[1] = r; start.r[2] = bus;
}
static void line(u64 at) {          /* a delay line of the other reverb: samples, place, size, both in steps of 16 bytes */
  u32 len = 2 + below(60); u64 b = room(16 * len + 64);
  for (u32 i = 0; i < 8 * len + 8; i++) P16(b + 2 * i) = (u16)rnd();
  P64(at) = b; P32(at + 8) = below(len); P32(at + 12) = len;
}
static u64 reverb4(void) {
  u64 r = room(0x7c0);
  factors(r, 0x7c0 / 4, 0.6f);
  if (kind) fill(r + 0x700, 0x24);
  for (int i = 0; i < 19; i++) { factors(r + 0x400 + 32 * i, 4, 0.7f); line(r + 0x410 + 32 * i); }
  for (int i = 0; i < 4; i++) { factors(r + 0x640 + 48 * i, 8, 0.7f); line(r + 0x660 + 48 * i); }
  P8(r + 0x12) = !below(32); P64(r + 0x790) = below(32) != 0;
  return r;
}
static void in_reverb4(void) {
  u64 r = reverb4(), bus = room(0x140);
  memset((void *)bus, 0, 0x140);
  for (int i = 0; i < 4; i++) { P64(bus + 8 * i) = room(1024); fill(P64(bus + 8 * i), 256); }
  if (!below(32)) P16(bus + 0x122) = 0xffff;
  start.r[1] = r; start.r[2] = bus;
}
static void in_follow(void) { u64 b = room(1024), s = room(16); fill(b, 256); splats(s, 1); start.r[1] = b; xarg(1, unit() * 0.5f); xarg(2, unit() * 0.5f); start.r[9] = s; }
static void in_power(void) { u64 b = room(1024), s = room(16); fill(b, 256); factors(s, 4, 4.0f); start.r[1] = b; start.r[2] = s; }
static void in_comb(void) {
  u64 b = room(1024), s = room(16); fill(b, 256); halves = (u32)(s - (u64)arena);
  for (int i = 0; i < 8; i++) P16(s + 2 * i) = kind == 3 ? (u16)rnd() : (u16)(below(0x3c00) | below(2) << 15);
  start.r[1] = b; xarg(1, (unit() * 2 - 1) * 8); xarg(2, unit() * 0.98f); start.r[9] = s;
}
static void in_shape(void) { u64 b = room(1024); fill(b, 256); start.r[1] = b; }
static void in_ramp(void) { u64 b = room(1024), k = room(16), s = room(16); fill(b, 256); splats(k, 1); if (kind < 3) { float v = unit() * 0.4f; for (int i = 0; i < 4; i++) F32(k + 4 * i) = v; } splats(s, 1); start.r[1] = b; start.r[2] = k; start.r[8] = s; }

static const struct { const char *name; Fn before, after; void (*in)(void); double calls; } all[] = {
#define FN(n, in) {#n, b_f_##n, a_f_##n, in}
  FN(4d9f6c0, in_clear), FN(4dccdd0, in_filter), FN(4dcd7d0, in_filter), FN(4e5eb50, in_meter), FN(4dcd260, in_delays),
  FN(4dcd580, in_lowpass), FN(4dcdff0, in_to_buses), FN(4fc7ac0, in_resample), FN(5594c50, in_reverb1), FN(5336eb0, in_reverb4),
  FN(55d6820, in_follow), FN(55d6280, in_power), FN(55d7930, in_comb), FN(55d71c0, in_shape), FN(55d7120, in_ramp)};
#define N ((int)(sizeof all / sizeof *all))

static void image(const char *path) {
  HANDLE f = CreateFileA(path, GENERIC_READ, FILE_SHARE_READ, 0, OPEN_EXISTING, 0, 0), m = f == INVALID_HANDLE_VALUE ? 0 : CreateFileMappingA(f, 0, PAGE_READONLY, 0, 0, 0);
  u8 *d = m ? MapViewOfFile(m, FILE_MAP_READ, 0, 0, 0) : 0;
  if (!d) { printf("%s cannot be read\n", path); ExitProcess(2); }
  IMAGE_NT_HEADERS64 *h = (IMAGE_NT_HEADERS64 *)(d + ((IMAGE_DOS_HEADER *)d)->e_lfanew);
  IMAGE_SECTION_HEADER *s = IMAGE_FIRST_SECTION(h);
  IMG = VirtualAlloc(0, h->OptionalHeader.SizeOfImage, MEM_RESERVE, PAGE_READWRITE);
  for (int i = 0; i < h->FileHeader.NumberOfSections; i++) {
    int code = (s[i].Characteristics & IMAGE_SCN_CNT_CODE) != 0;
    if (code) continue;                                        /* only the constants and the globals are read */
    VirtualAlloc(IMG + s[i].VirtualAddress, s[i].Misc.VirtualSize, MEM_COMMIT, PAGE_READWRITE);
    u32 n = s[i].SizeOfRawData < s[i].Misc.VirtualSize ? s[i].SizeOfRawData : s[i].Misc.VirtualSize;
    if (s[i].Misc.VirtualSize < 0x10000000u) memcpy(IMG + s[i].VirtualAddress, d + s[i].PointerToRawData, n);
  }
}
static double clock_of(int i, Fn f) {     /* the best of many short runs, in ns a call */
  LARGE_INTEGER hz, a, b; QueryPerformanceFrequency(&hz);
  double best = 1e30;
  Cpu c;
  u32 old = _mm_getcsr(); _mm_setcsr(0x9fc0);
  for (int r = 0; r < 60; r++) {
    memcpy(arena, kept, used);
    QueryPerformanceCounter(&a);
    for (int k = 0; k < 40; k++) { c = start; f(&c); }
    QueryPerformanceCounter(&b);
    double t = (double)(b.QuadPart - a.QuadPart) / hz.QuadPart / 40 * 1e9;
    if (t < best) best = t;
  }
  _mm_setcsr(old);
  return best;
}

int main(int argc, char **argv) {
  if (argc < 4) return 2;
  image(argv[1]);
  u64 cases = strtoull(argv[2], 0, 10), seed = strtoull(argv[3], 0, 10);
  arena = VirtualAlloc(0, ARENA_SZ, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE); kept = VirtualAlloc(0, ARENA_SZ, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
  result = VirtualAlloc(0, ARENA_SZ, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE); stack = VirtualAlloc(0, STACK_SZ, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
  if (argc > 4) {
    SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    printf("%-10s %10s %10s\n", "function", "before ns", "after ns");
    for (int i = 0; i < N; i++) {
      double b = 0, a = 0;
      rng = seed * 0x9e3779b97f4a7c15ull + i + 1; kind = 0; meter_size = 563; meter_places = 400;
      for (int k = 0; k < 6; k++) { begin(); all[i].in(); memcpy(kept, arena, used); b += clock_of(i, all[i].before) / 6; a += clock_of(i, all[i].after) / 6; }
      printf("%-10s %10.0f %10.0f  %.2f\n", all[i].name, b, a, b / a);
    }
    return 0;
  }
  for (int i = 0; i < N; i++) {
    u64 n = cases;
    if (all[i].in == in_meter || all[i].in == in_reverb1 || all[i].in == in_reverb4 || all[i].in == in_to_buses) n = n / 8 + 1;
    rng = seed * 0x9e3779b97f4a7c15ull + i + 1; checks = wrong = nans = 0; largest = 0;
    for (u64 k = 0; k < n; k++) { begin(); kind = (int)(k & 3); all[i].in(); compare(all[i].name, all[i].before, all[i].after); }
    printf("%-10s %9llu cases, %llu different, largest difference %g, %llu words NaN on both sides with other bits\n", all[i].name, checks, wrong, largest, nans);
    fflush(stdout);
    total_checks += checks; total_wrong += wrong;
  }
  printf("%llu cases, %llu different\n", total_checks, total_wrong);
  return total_wrong != 0;
}
