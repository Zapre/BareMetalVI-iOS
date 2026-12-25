/* gc_check.c: the arm64 code of a finished library around the title's collector, with a made-up heap (gc_check.py).
 *
 *   gc_check <image.exe> <library> <cases> <seed> <old|new>
 *
 * Run as they are, out of the library: the title's list of callbacks (f_138bfe0, which holds the new array in r12 over an
 * allocation), its allocation wrapper f_7cd470, the store into an array f_53c7f30, the function in which a thread writes
 * itself down (f_3e1b0d0 with f_3e1b1d0 and what gc_patch.h adds), the collector's search for roots f_845e20 and the pin
 * queue under it. Everything below them is a model here: the allocator, setjmp, the locks, the lists of the old space.
 *
 * A collection is: the threads write themselves down, f_845e20 fills the pin queue, and then every object of the young
 * space that no word of the queue points into is copied, the references in the heap follow it, and its old place is
 * cleared. That is what the title does behind f_845e20 (f_846130 and the copy). So a pointer the search did not see is a
 * pointer to cleared memory, and the title's code goes on with it.
 *
 * There is one real thread. The threads of a case take turns, each with its own Cpu, thread block, guest and host stack. */
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "rt.h"
#define G(va) (IMG + ((va) - 0x140000000ull))
#define M64(p) (*(u64 *)(p))
#define M32(p) (*(u32 *)(p))
u8 *IMG, *DL;
u64 a64_n[6];
Cpu *a64_cpu;
void rt_trap(const char *why) { printf("trap %s\n", why); exit(3); }
void rt_dispatch(Cpu *c, u64 to) { printf("dispatch to %llx\n", to - (u64)IMG); exit(3); }
void a64_divide(void) { printf("a division\n"); exit(3); }
void a64_stop(const char *why) { printf("the arm64 code stopped: %s\n", why); fflush(stdout); exit(3); }
void a64_enter(u64 sp);
u64 a64_sp(void);
void a64_set(u64 sp);
void a64_get(void *), a64_put(const void *);
u64 *a64_x(void);
u64 *a64_d(int);
void m_f_138bfe0(Cpu *), m_f_3e1b0d0(Cpu *), m_f_845e20(Cpu *);

static u64 guard_word = 0x5ca1ab1e0badc0deull, seed;
static u32 rnd(void) { seed = seed * 6364136223846793005ull + 1442695040888963407ull; return (u32)(seed >> 33); }
static int fails, checks;
#define CHECK(x, ...) do { checks++; if (!(x)) { if (fails++ < 12) { printf("  FAIL line %d: ", __LINE__); printf(__VA_ARGS__); printf("\n"); } } } while (0)

/* ---- the heap ---- */
#define YOUNG 0x200000
#define OLD 0x400000
static u8 *young, *old, *heap, *classes, *tables;
static u64 young_at, old_at;
typedef struct { u64 at, size; } Obj;
static Obj objs[4096];
static int nobjs, collections, moved, kept_in_place, collect_at, allocs;
static u8 ctx[0x100];

/* ---- threads ---- */
#define GUEST 0x40000
#define HOST 0x100000
typedef struct { Cpu c; u8 *teb, *tls, *guest, *host; u64 sp; u8 a64[0x600]; } Thread;
static Thread T[4], *cur;
u64 gc_self(void) { return 0x7000 + (u64)(cur - T); }
u64 gc_top(u64 t) { return (u64)T[t - 0x7000].host + HOST; }
static u64 size_said = HOST;
u64 gc_size(u64 t) { return size_said; }

static void leave(Cpu *c, u64 r) {
  for (int i = 0; i < 12; i++) if (i != 3 && i != 4 && i != 5 && i != 6 && i != 7) c->r[i] = 0xbad0000000000000ull + i;
  for (int i = 0; i < 6; i++) memset(&c->x[i], 0xb0 + i, 16);
  c->r[0] = r; c->r[4] += 8;
}
static void call(void (*f)(Cpu *), Cpu *c, u64 a, u64 b, u64 d, u64 e) {
  c->r[1] = a; c->r[2] = b; c->r[8] = d; c->r[9] = e; c->r[4] -= 8; M64(c->r[4]) = 0x140001000ull; f(c);
}
static void to_thread(Thread *t) { a64_get(cur->a64); cur = t; a64_put(cur->a64); }

/* ---- what one search must find: every word a thread could hold a pointer in ---- */
static u64 *oracle; static int noracle;
static int in_young(u64 v) { v &= ~7ull; return v >= (u64)young && v < (u64)young + YOUNG; }
static u64 maybe[4096]; static int nmaybe;            /* of a frame that is over: written over before the search or not */
static void see(u64 v) { if (in_young(v)) oracle[noracle++] = v & ~7ull; }
static int cmp(const void *a, const void *b) { u64 x = *(u64 *)a, y = *(u64 *)b; return x < y ? -1 : x > y; }
static int sorted(u64 *a, int n) { qsort(a, n, 8, cmp); int k = 0; for (int i = 0; i < n; i++) if (!i || a[i] != a[k - 1]) a[k++] = a[i]; return k; }

/* ---- models ---- */
static struct { u64 heap, from, to, ctx; } marks[64]; static int nmarks, others;
void f_2219560(Cpu *c) { M64(c->r[1]) = (u64)cur->guest + GUEST; M64(c->r[2]) = (u64)cur->guest; leave(c, 0); }
void f_5f404c0(Cpu *c) { for (int i = 0; i < 16; i++) M64(c->r[1] + 8 * i) = c->r[i]; memcpy((void *)(c->r[1] + 0x80), &c->x[6], 0x80 - 0x20); leave(c, 0); }
void f_3e1e060(Cpu *c) { if (nmarks < 64) { marks[nmarks].heap = c->r[1]; marks[nmarks].from = c->r[2]; marks[nmarks].to = c->r[8]; marks[nmarks++].ctx = c->r[9]; } leave(c, 1); }
void f_3e1e3a0(Cpu *c) { others++; leave(c, 1); }
void f_3e1ef60(Cpu *c) { leave(c, 1); }
void f_3e1f540(Cpu *c) { leave(c, 1); }
void f_5232960(Cpu *c) { u64 v = M64(c->r[1]) * 0x9e3779b97f4a7c15ull; leave(c, v >> 40); }
void f_4fc9930(Cpu *c) { M64(c->r[1]) = 0; leave(c, 1); }
void f_4fd9d80(Cpu *c) { leave(c, 1); }
void f_4d9c140(Cpu *c) { u64 r = (u64)malloc(c->r[2]); leave(c, r); }
void f_4d9c130(Cpu *c) { free((void *)c->r[1]); leave(c, 1); }
void f_5f40560(Cpu *c) { u64 to = c->r[1]; memmove((void *)to, (void *)c->r[2], c->r[8]); leave(c, to); }
void f_5f40570(Cpu *c) { f_5f40560(c); }
void f_53c7fe0(Cpu *c) { a64_stop("an element with references inside"); }
void f_54fd2c0(Cpu *c) { M64(c->r[2]) = 0; M64(c->r[8]) = 0; leave(c, 1); }
void f_5171ec0(Cpu *c) { leave(c, 7); }
void f_5171ef0(Cpu *c) { leave(c, 1); }

static u64 give(u64 size) { u64 at = (u64)young + young_at; young_at += size; objs[nobjs].at = at; objs[nobjs++].size = size; memset((void *)at, 0, size); return at; }
static int mode, busy, planted_depth;
static u64 last_n, last_rest, last_end;
static u64 host_slots;                                /* the library's rt_gc_host, 0 without it */
#define HOST_SLOT 0x10018ull
static void write_down(Cpu *c) { call(m_f_3e1b0d0, c, (u64)heap, 0, 0, 0); }

/* The search, called on thread t: mode 0 a young collection, 1 a whole one, 2 a young one while the old space is marked. */
static void search(Thread *t, int how) {
  *(u32 *)(heap + 0x1944) = 0; memset(heap + 0x1940 + 0x38, 0, 0x2000);
  heap[0xc8] = how == 2; nmarks = 0;
  Cpu *c = &t->c;
  c->r[4] -= 0x40; M64(c->r[4] + 0x20) = how == 1;
  call(m_f_845e20, c, (u64)heap, (u64)young, (u64)young + YOUNG, (u64)ctx);
  c->r[4] += 0x40;
}
static int in_queue(u64 lo, u64 hi) {
  u64 *q = *(u64 **)(heap + 0x1948); int n = M32(heap + 0x1944), r = 0;
  for (int i = 0; i < n; i++) r += q[i] >= lo && q[i] < hi;
  return r;
}
static void move_all(void) {
  static Obj now[4096]; int n = 0; static u64 from[4096], to[4096]; int k = 0;
  for (int i = 0; i < nobjs; i++) {
    if (objs[i].at < (u64)young || objs[i].at >= (u64)young + YOUNG || in_queue(objs[i].at, objs[i].at + objs[i].size)) { kept_in_place += objs[i].at >= (u64)young && objs[i].at < (u64)young + YOUNG; now[n++] = objs[i]; continue; }
    u64 at = (u64)old + old_at; old_at += objs[i].size;
    memcpy((void *)at, (void *)objs[i].at, objs[i].size);
    from[k] = objs[i].at; to[k++] = at; moved++;
    now[n].at = at; now[n++].size = objs[i].size;
  }
  for (int i = 0; i < n; i++) for (u64 p = now[i].at + 0x10; p < now[i].at + now[i].size; p += 8) for (int j = 0; j < k; j++) if (M64(p) == from[j]) M64(p) = to[j];
  for (int i = 0; i < nobjs; i++) for (int j = 0; j < k; j++) if (objs[i].at == from[j]) memset((void *)from[j], 0, objs[i].size);
  memcpy(objs, now, n * sizeof *now); nobjs = n;
}
/* As a function between the title's caller and the collector does: the preserved host registers go to the host stack and
 * hold something else afterwards. */
static u64 pushed[18]; static u64 pushed_sp;
static void push_host(void) {
  u64 *x = a64_x(); pushed_sp = a64_sp(); u64 sp = pushed_sp - 0xa0 - 16 * (rnd() % 32);
  for (int i = 0; i < 10; i++) pushed[i] = x[19 + i];
  for (int i = 0; i < 8; i++) pushed[10 + i] = *a64_d(8 + i);
  if (!(rnd() & 3)) return;
  memcpy((void *)(pushed_sp - 0x90), pushed, sizeof pushed);
  for (int i = 0; i < 10; i++) x[19 + i] = rnd();
  for (int i = 0; i < 8; i++) *a64_d(8 + i) = rnd();
  a64_set(sp);
}
static void pop_host(void) {
  u64 *x = a64_x(); a64_set(pushed_sp);
  for (int i = 0; i < 10; i++) x[19 + i] = pushed[i];
  for (int i = 0; i < 8; i++) *a64_d(8 + i) = pushed[10 + i];
}
static int other_collects;
static void collect(Cpu *c) {
  Thread *me = cur;
  push_host();
  write_down(c);
  collections++;
  if (other_collects) {
    to_thread(&T[1]);
    search(&T[1], 0);
    to_thread(me);
  } else {
    me->c = *c; search(me, 0);
  }
  pop_host();
  move_all();
  G(0x1498c1da0ull)[M32(me->tls + 0xf60) * 0x120 + 0x110] = 0;
}
void f_5369240(Cpu *c) {
  Cpu *k = c; u64 keep[16]; memcpy(keep, c->r, sizeof keep);
  if (allocs++ == collect_at) { if (k != &cur->c) collect(k); else { Cpu was = *c; collect(c); *c = was; } }
  u64 at = give(0x38); M64(at) = keep[1];
  leave(c, at);
}
void f_aeb590(Cpu *c) {
  u32 n = (u32)c->r[1]; Cpu was = *c;
  if (allocs++ == collect_at) { collect(c); *c = was; }
  u64 at = give(0x28 + 8 * n);
  M64(at) = (u64)classes + 0x400; M32(at + 8) = n; M32(at + 0x10) = 8; M32(at + 0x14) = 0; M64(at + 0x20) = (u64)classes + 0x800;
  leave(c, at);
}

/* ---- setting up ---- */
static int map_image(const char *path) {
  FILE *f = fopen(path, "rb"); if (!f) { perror(path); return 0; }
  _fseeki64(f, 0, SEEK_END); size_t len = (size_t)_ftelli64(f); _fseeki64(f, 0, SEEK_SET);
  u8 *file = malloc(len); if (!file || fread(file, 1, len, f) != len) return 0; fclose(f);
  u32 pe = M32(file + 0x3c), size = M32(file + pe + 24 + 56); u32 n = *(u16 *)(file + pe + 6), opt = *(u16 *)(file + pe + 20);
  IMG = VirtualAlloc(0, size, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE); if (!IMG) return 0;
  for (u32 i = 0; i < n; i++) {
    u8 *s = file + pe + 24 + opt + 40 * i; if (!memcmp(s, ".text", 5)) continue;
    u32 room = M32(s + 8), at = M32(s + 12), held = M32(s + 16), from = M32(s + 20);
    memcpy(IMG + at, file + from, held < room ? held : room);
  }
  free(file); return 1;
}
/* Above 4 GiB, as every address on the phone: there the young space of the crash was at 0x7da4800000. */
static u8 *room(size_t n) { static u64 at = 0x7da4800000ull; u8 *p = VirtualAlloc((void *)at, n, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE); if (!p) { printf("no memory\n"); exit(2); } at += n + 0xfffff & ~0xfffffull; return p; }
#define SLOT(i) G(0x1498c1da0ull + 0x120ull * (i))
#define COUNT (*(u32 *)G(0x1498c41a0ull))
static void begin(void) {
  nmaybe = 0;
  memset(G(0x1498c1da0ull), 0, 0x120 * 32); COUNT = 0;
  memset(young, 0, young_at); young_at = old_at = 0; nobjs = 0; allocs = 0; collect_at = -1; size_said = HOST;
  M64(G(0x14abce178ull)) = (u64)young; M64(G(0x14abce1e8ull)) = ~0ull; M64(G(0x1498c6f20ull)) = (u64)classes;
  *(u16 *)(classes + 0x800 + 0x70) = 8; classes[0x800 + 0x6c] = 1;
  for (int i = 0; i < 4; i++) {
    Thread *t = &T[i];
    memset(t->guest + GUEST - 0x2000, 0, 0x2000); memset(t->host + HOST - 0x4000, 0, 0x4000);
    M64(t->teb + 0x58) = (u64)(t->teb + 0x100); M64(t->teb + 0x100) = (u64)t->tls;
    memset(t->tls, 0, 0x2000); M32(t->tls + 0xf60) = -1; M32(t->tls + 0x1270 + 4 * 3) = 1; M32(t->tls + 0x1460 + 4 * 3) = 1;
    for (int k = 0; k < 16; k++) { t->c.r[k] = 0x1111111111111111ull * (u64)(k + 1); memset(&t->c.x[k], 0x40 + k, 16); memset(&t->c.xh[k], 0, 16); }
    t->c.gs_base = (u64)t->teb; t->c.r[4] = (u64)t->guest + GUEST - 0x400;
    cur = t; a64_enter((u64)t->host + HOST - 0x1000); a64_get(t->a64);
  }
  cur = &T[0]; a64_put(cur->a64);
  M32(heap + 0x3988) = 3; M32(heap + 0x39b8) = 0; M32(heap + 0x39ac) = 0;
}

/* ---- the crash: the title's own list of callbacks ---- */
static u64 fault_at;
static int seen(EXCEPTION_POINTERS *e) { fault_at = e->ExceptionRecord->ExceptionInformation[1]; return EXCEPTION_EXECUTE_HANDLER; }
static int faults, wrong, right, at_6c;
static void add_callback(int have, int when) {
  begin(); collect_at = when;
  u64 a = give(0x38), b = give(0x38), arr = give(0x28 + 8 * (have ? have : 1));
  /* the two operands are referenced from elsewhere in the title: an old object, not a stack */
  M64(a) = M64(b) = (u64)classes; M32(a + 0x30) = M32(b + 0x30) = 5; M64(b + 0x18) = 0x7001; M64(b + 0x20) = 0x7002; M64(b + 0x28) = 0x7003;
  M64(a + 0x18) = 0x6001;
  if (have) {
    M64(arr) = (u64)classes + 0x400; M32(arr + 8) = have; M32(arr + 0x10) = 8; M64(arr + 0x20) = (u64)classes + 0x800; M64(a + 0x10) = arr;
    for (int i = 0; i < have; i++) { u64 e = (u64)classes + 0x1000 + 0x40 * i; M64(e + 0x18) = 0x8000 + i; M64(arr + 0x28 + 8 * i) = e; }
  }
  young_at += 8 * (rnd() % 64);
  Thread *t = &T[0]; Cpu was = t->c;
  other_collects = rnd() & 1;
  fault_at = 0;
  int bad = 0;
  __try { call(m_f_138bfe0, &t->c, a, b, 0, 0); } __except (seen(GetExceptionInformation())) { bad = 1; }
  if (bad) { faults++; at_6c += fault_at == 0x6c; cur = &T[0]; return; }
  u64 r = t->c.r[0], list = 0; int n = have ? have : 1, ok = 0;
  for (int i = 0; i < nobjs; i++) ok |= objs[i].at == r;
  if (ok) { list = M64(r + 0x10); ok = 0; for (int i = 0; i < nobjs; i++) ok |= objs[i].at == list; }
  if (ok) {
    ok = M32(list + 8) == (u32)n + 1;
    /* one callback, or none in a list, is copied into a new object: it is told by what it holds */
    for (int i = 0; i < n; i++) { u64 e = M64(list + 0x28 + 8 * i); int own = e >= (u64)classes + 0x1000 && e < (u64)classes + 0x1200;
      for (int j = 0; j < nobjs; j++) own |= objs[j].at == e;
      ok &= own && M64(e + 0x18) == (have ? 0x8000 + i : 0x6001); }
    u64 last = M64(list + 0x28 + 8 * n), ref = 0;
    /* an element is the callback's object, by value (8 bytes): a reference that the collection must have followed */
    for (int i = 0; i < nobjs; i++) ref |= objs[i].at == last;
    ok &= !!ref && M64(last + 0x18) == 0x7001 && M64(last + 0x28) == 0x7003;
  }
  CHECK(t->c.r[4] == was.r[4] && t->c.r[3] == was.r[3] && t->c.r[7] == was.r[7], "the registers a call keeps");
  if (ok) right++; else wrong++;
}

/* ---- the search against every word a thread holds ---- */
static u64 word(void) {
  u64 in = (u64)young + rnd() % YOUNG;
  switch (rnd() % 10) {
    case 0: return rnd() % 1000; case 1: return 0ull - rnd(); case 2: return in | 0xffff000000000000ull; case 3: return (u64)old + rnd() % OLD;
    case 4: return (u64)young - 8; case 5: return (u64)young + YOUNG; case 6: return in & 0xffffffff; case 7: return in | 1ull << 47;
    default: return in;
  }
}
static int lost_words, extra_words, ncases, whole_calls;
static void check_search(Thread **who, int n, int is_new, const char *what) {
  int how = mode;
  u64 *q = *(u64 **)(heap + 0x1948); int nq = M32(heap + 0x1944);
  static u64 *a; if (!a) a = malloc(8 * 400000);
  memcpy(a, q, 8 * nq); nq = sorted(a, nq); noracle = sorted(oracle, noracle);
  int i = 0, j = 0, lost = 0, extra = 0;
  while (i < nq || j < noracle) {
    if (j == noracle || (i < nq && a[i] < oracle[j])) { int m = 0; for (int k = 0; k < nmaybe; k++) m |= maybe[k] == a[i]; extra += !m; i++; } else if (i == nq || a[i] > oracle[j]) { lost++; j++; } else { i++; j++; }
  }
  lost_words += lost; extra_words += extra; ncases++;
  CHECK(!extra, "%s: %d words in the queue that no thread holds", what, extra);
  if (is_new) CHECK(!lost, "%s: %d of %d words a thread holds are not in the queue", what, lost, noracle);
  /* the old space: each thread's stack and registers once, and with the change what it kept, all with the same heap and list */
  int per = !how ? 0 : 2, more = 0;
  for (int k = 0; is_new && how && k < n; k++) {
    u64 h = host_slots + HOST_SLOT * M32(who[k]->tls + 0xf60);
    more += (M64(h) > 0) + (M64(h + 8) < M64(h + 16));
  }
  CHECK(nmarks == per * n + more, "%s: %d searches for the old space, not %d + %d", what, nmarks, per * n, more);
  for (int k = 0; k < nmarks; k++) CHECK(marks[k].heap == (u64)heap + 0x17d8 && marks[k].ctx == (u64)ctx && marks[k].from < marks[k].to, "%s: arguments of the search for the old space", what);
  whole_calls += nmarks;
}
/* Fills a thread's host stack from `depth` bytes below its top with `dense` words in 100 that may be pointers, and its
 * registers; then the thread writes itself down. What it holds goes to the oracle. */
static int self;                                      /* the thread collects itself: the frame of f_3e1b0d0 is written over, as on x86 */
static void hold(Thread *t, u64 depth, int dense, int register_it) {
  to_thread(t);
  u64 top = (u64)t->host + HOST, sp = (top - depth) & ~15ull, *x = a64_x();
  a64_set(sp); memset((void *)(sp - 0x800), 0, 0x800);  /* what an earlier case left in the frames below would be found too */
  for (u64 p = sp; p < top; p += 8) M64(p) = (int)(rnd() % 100) < dense ? word() : rnd() & 0xffff;
  for (int i = 19; i < 29; i++) x[i] = word();
  for (int i = 8; i < 16; i++) *a64_d(i) = word();
  t->c.r[4] = (u64)t->guest + GUEST - 0x400 - 8 * (rnd() % 100);
  for (u64 p = t->c.r[4]; p < (u64)t->guest + GUEST; p += 8) M64(p) = rnd() & 1 ? word() : rnd();
  static const u8 kept[] = {3, 5, 6, 7, 12, 13, 14, 15};
  for (int i = 0; i < 8; i++) t->c.r[kept[i]] = word();
  u64 before[32]; memcpy(before, x, 31 * 8); Cpu was = t->c;
  write_down(&t->c);
  for (int i = 19; i < 29; i++) CHECK(x[i] == before[i], "x%d changed", i);
  for (int i = 0; i < 8; i++) CHECK(t->c.r[kept[i]] == was.r[kept[i]], "guest register %d changed", kept[i]);
  if (!register_it) return;
  for (int i = 19; i < 29; i++) see(x[i]);
  for (int i = 8; i < 16; i++) see(*a64_d(i));
  for (u64 p = sp; p < top; p += 8) see(M64(p));
  u8 *s = SLOT(M32(t->tls + 0xf60));
  CHECK(s[0x110] == 1, "the slot is not in use");
  for (u64 p = M64(s + 8); self && p < t->c.r[4]; p += 8) if (in_young(M64(p)) && nmaybe < 4096) maybe[nmaybe++] = M64(p) & ~7ull;
  for (u64 p = self ? t->c.r[4] : M64(s + 8); p < M64(s); p += 8) see(M64(p));
  for (int i = 0; i < 32; i++) see(M64(s + 0x10 + 8 * i));
}

int main(int argc, char **argv) {
  if (argc < 6) { printf("gc_check <image> <library> <cases> <seed> <old|new>\n"); return 2; }
  int cases = atoi(argv[3]), is_new = !strcmp(argv[5], "new"); seed = _strtoui64(argv[4], 0, 10);
  setvbuf(stdout, 0, _IONBF, 0);
  if (!map_image(argv[1])) { printf("the image cannot be mapped\n"); return 2; }
  HANDLE f = CreateFileA(argv[2], GENERIC_READ, FILE_SHARE_READ, 0, OPEN_EXISTING, 0, 0), m = f == INVALID_HANDLE_VALUE ? 0 : CreateFileMappingA(f, 0, PAGE_WRITECOPY, 0, 0, 0);
  DL = m ? MapViewOfFile(m, FILE_MAP_COPY, 0, 0, 0) : 0;
  if (!DL) { printf("the library cannot be mapped\n"); return 2; }
  *(u8 **)(DL + ARM_IMG) = IMG;
  if (ARM_GUARD) *(u64 **)(DL + ARM_GUARD) = &guard_word;
  young = room(YOUNG); old = room(OLD); heap = room(0x8000); classes = room(0x2000); oracle = malloc(8 * 2000000);
  for (int i = 0; i < 4; i++) { T[i].teb = room(0x1000); T[i].tls = room(0x2000); T[i].guest = room(GUEST); T[i].host = room(HOST); }
  if (ARM_HOST) { host_slots = (u64)DL + ARM_HOST; memset((void *)host_slots, 0, HOST_SLOT * 32); }

  /* 1. the crash */
  for (int i = 0; i < cases; i++) add_callback(rnd() % 6, i % 4);
  printf("the list of callbacks, a collection at one of its allocations: %d right, %d wrong, %d faults (%d of them reading 0x6c); %d collections, %d objects moved, %d kept in place\n",
         right, wrong, faults, at_6c, collections, moved, kept_in_place);
  int f1 = faults, w1 = wrong;
  faults = wrong = right = at_6c = 0;
  for (int i = 0; i < 200; i++) add_callback(4, 2);
  printf("  as on the phone (4 callbacks, the collection at the last allocation): %d right, %d wrong, %d faults, %d of them reading 0x6c\n", right, wrong, faults, at_6c);
  if (is_new) CHECK(!f1 && !w1 && !faults && !wrong, "the list of callbacks is not right");
  else CHECK(at_6c == 200, "the old library must fault as on the phone");

  /* 2. up to three parked threads, one more that collects and has written itself down, all three kinds of collection */
  for (int i = 0; i < cases; i++) {
    begin(); mode = i % 3; noracle = 0;
    Thread *who[4]; int n = 1 + rnd() % 3;
    int by_itself = rnd() & 1;                         /* the thread that collects is one of them: its stack is written over below */
    for (int k = 0; k < n; k++) { who[k] = &T[k]; self = by_itself && k == n - 1; hold(&T[k], 0x400 + rnd() % 0x3000, 60, 1); }
    self = 0;
    Thread *t = by_itself ? &T[n - 1] : &T[3];
    to_thread(t);
    search(t, mode); check_search(who, n, is_new, by_itself ? "a thread that collects itself" : "parked threads");
  }
  printf("%d searches: %d words lost, %d too many; %d searches of the old space\n", ncases, lost_words, extra_words, whole_calls);

  if (is_new) {
    /* 3. around the size of the buffer, and far beyond it */
    static const u64 at[] = {8160, 8180, 8191, 8192, 8193, 8200, 9000, 20000, 60000, 120000};
    int over = 0;
    for (int i = 0; i < 30; i++) {
      begin(); mode = i % 3; noracle = 0; Thread *who[1] = {&T[0]};
      hold(&T[0], 8 * at[i % 10], 100, 1);
      u64 n = M64(host_slots), rest = M64(host_slots + 8), end = M64(host_slots + 16);
      CHECK(n <= 8192 && end == (u64)T[0].host + HOST && rest <= end, "the slot's numbers");
      over += rest < end;
      to_thread(&T[3]); search(&T[3], mode); check_search(who, 1, 1, "a full buffer");
    }
    CHECK(over >= 6, "the buffer was never full"); printf("a full buffer: %d of 30 with a rest\n", over);
    /* 4. a thread the title does not ask (its counter is 0), and one past the title's 32 slots: nothing is written */
    u8 *copy = malloc(HOST_SLOT * 32);
    for (int past = 0; past < 2; past++) {
      begin(); memcpy(copy, (void *)host_slots, HOST_SLOT * 32);
      if (past) M32(T[0].tls + 0xf60) = 32; else M32(T[0].tls + 0x1270 + 12) = 0;
      hold(&T[0], 0x1000, 60, 0);
      CHECK(!memcmp(copy, (void *)host_slots, HOST_SLOT * 32), "a thread without a slot wrote into one");
      if (!past) { CHECK(COUNT == 0, "a thread that is not asked took a slot"); mode = 0; noracle = 0; to_thread(&T[3]); search(&T[3], 0); check_search(0, 0, 1, "no thread"); }
    }
    /* 5. all 32 slots of the title, taken by turns */
    begin(); mode = 0; noracle = 0;
    for (int k = 0; k < 32; k++) { M32(T[0].tls + 0xf60) = -1; hold(&T[0], 0x800, 60, 0); CHECK(M32(T[0].tls + 0xf60) == k, "slot %d", k); }
    CHECK(COUNT == 32, "32 slots"); to_thread(&T[3]); search(&T[3], 0); printf("32 slots: %d words in the queue\n", M32(heap + 0x1944));
    int held = 0;
    for (int k = 0; k < 32; k++) { u64 h = host_slots + HOST_SLOT * k; for (u64 i = 0; i < M64(h); i++) { u64 v = M64(h + 0x18 + 8 * i); if (in_young(v)) { held++; CHECK(in_queue(v & ~7ull, (v & ~7ull) + 1), "a word of slot %d", k); } } }
    CHECK(held > 32 * 20, "32 slots hold %d words", held);
    /* 6. nested: a thread that wrote itself down is called into again further down its stack, collects, and collects again */
    for (int i = 0; i < 200; i++) {
      begin(); mode = 0; noracle = 0; Thread *who[1] = {&T[0]};
      self = 1; hold(&T[0], 0x1000, 60, 1); self = 0; int outer = noracle; u64 sp = a64_sp(), r4 = T[0].c.r[4];
      search(&T[0], 0); check_search(who, 1, 1, "nested, the outer one");
      noracle = outer; a64_set(sp - 0x800); T[0].c.r[4] = r4 - 0x600;
      for (u64 p = sp - 0x800; p < sp; p += 8) { M64(p) = word(); see(M64(p)); }
      for (u64 p = r4 - 0x600; p < r4; p += 8) { M64(p) = word(); see(M64(p)); }
      write_down(&T[0].c);
      u8 *s = SLOT(0); for (u64 p = M64(s + 8); p < T[0].c.r[4]; p += 8) maybe[nmaybe++] = M64(p) & ~7ull; for (u64 p = T[0].c.r[4]; p < M64(s); p += 8) see(M64(p)); for (int k = 0; k < 32; k++) see(M64(s + 0x10 + 8 * k));
      search(&T[0], 0);
      check_search(who, 1, 1, "nested, the inner one");
      a64_set(sp); T[0].c.r[4] = r4;
    }
    /* 7. the thread's host stack is gone while its slot still says it is in use */
    for (int i = 0; i < 20; i++) {
      begin(); mode = 0; noracle = 0; Thread *who[1] = {&T[0]};
      hold(&T[0], 0x2000, 60, 1); to_thread(&T[3]);
      DWORD was; VirtualProtect(T[0].host, HOST, PAGE_NOACCESS, &was);
      int bad = 0; __try { search(&T[3], 0); } __except (seen(GetExceptionInformation())) { bad = 1; }
      CHECK(!bad, "the search read the stack of a thread that ended (%llx)", fault_at);
      if (!bad) check_search(who, 1, 1, "a thread that ended");
      VirtualProtect(T[0].host, HOST, PAGE_READWRITE, &was);
    }
    /* 8. a host stack the system does not name (a signal's): the registers are kept, nothing above is read */
    begin(); size_said = 0x100; hold(&T[0], 0x1000, 60, 0);
    CHECK(M64(host_slots) == 18 && M64(host_slots + 8) == M64(host_slots + 16), "another stack: %llu words kept", M64(host_slots));
    size_said = HOST;
    /* what it costs */
    for (int kb = 4; kb <= 64; kb *= 4) {
      begin(); mode = 0; u64 n0 = a64_n[0], l0 = a64_n[2];
      hold(&T[0], kb * 1024, 30, 0); u64 n1 = a64_n[0], l1 = a64_n[2];
      to_thread(&T[3]); search(&T[3], 0);
      printf("cost with %2d KiB of host stack: writing down %llu instructions, %llu loads; the search %llu instructions for %llu words kept\n", kb, n1 - n0, l1 - l0, a64_n[0] - n1, M64(host_slots));
    }
  }
  printf("%s: %d checks, %d failed\n", argv[5], checks, fails);
  return fails != 0;
}
