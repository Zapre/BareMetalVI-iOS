/* Runs one lifted DLL of a video decoder on this PC, on real clips, and prints a hash of every decoded picture.
 *
 *   dll_run <the x86-64 dll> <file> <start> <end> <frames> [goto=N] [threads=N] [copy=N] [dylib=<path>] [mem=1] [prof=1]
 *
 * One source, three programs (README.md has the build lines):
 *   -DORIG   the DLL's own x86-64 code
 *   -DLIFT   its lifted C, compiled for this PC with the rt.h it is given (tu_*.c and table.c)
 *   -DARM    the arm64 machine code of the finished dylib, by way of a64_to_c.py
 * All three map the DLL at its preferred base, fill its import table with the same Windows functions and make the same
 * calls, so their lines can be compared. Memory comes from an arena at a fixed address and the clocks are counters: on one
 * thread every byte the decoder writes is then the same in all three (mem=1 hashes it). */
#define _CRT_SECURE_NO_WARNINGS
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#ifdef ARM
#include "a64.h"
#endif
#ifndef ORIG
#ifdef ARM
typedef union { u8 b[16]; u32 d[4]; u64 q[2]; double g[2]; float f[4]; } RtX;
typedef struct { u64 r[16]; RtX x[16], xh[16]; u64 gs_base, rip; } Cpu;
#else
#define IMAGE_BASE 0x180000000ull
#include "rt.h"
#endif
#else
#include <stdint.h>
typedef uint8_t u8; typedef uint16_t u16; typedef uint32_t u32; typedef uint64_t u64; typedef int32_t s32; typedef int64_t s64;
#endif
#define WIN32_LEAN_AND_MEAN
#include <windows.h>

#define ARENA 0x5000000000ull
#define ARENA_SIZE (1ull << 30)
#define CALLS 0x4f00000000ull
static u8 *image; static u32 image_size;
static volatile LONG64 arena_at = 4096; static volatile LONG64 ticks;
static int threads;
static void die(const char *w) { printf("STOP %s\n", w); fflush(stdout); TerminateProcess(GetCurrentProcess(), 3); }

/* ---- the machine that runs the DLL's code ---- */
typedef u64 (*Fn12)(u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64);
#ifdef ORIG
static u64 guest(u64 at, int n, const u64 *a) { u64 b[12] = {0}; memcpy(b, a, 8 * n); return ((Fn12)at)(b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11]); }
#else
typedef void (*Lifted)(Cpu *);
static Lifted lifted[0x44000];
static __declspec(thread) u8 *stack_at;
#ifdef ARM
static __declspec(thread) A64 *arm;
#endif
static void enter(Cpu *c, u32 rva) {
#ifdef ARM
  arm->x[0] = (u64)c; ((void (*)(A64 *))lifted[rva])(arm);
#else
  lifted[rva](c);
#endif
}
static void dispatch(Cpu *c, u64 t) {
  u64 rva = t - (u64)image;
  if (rva < image_size) { if (!lifted[rva]) { printf("no lifted function at %llx\n", (unsigned long long)rva); die("dispatch"); } enter(c, (u32)rva); return; }
  u64 *sp = (u64 *)c->r[4]; u8 *keep = stack_at; stack_at = (u8 *)(c->r[4] - 0x100);
  c->r[0] = ((Fn12)t)(c->r[1], c->r[2], c->r[8], c->r[9], sp[5], sp[6], sp[7], sp[8], sp[9], sp[10], sp[11], sp[12]);
  stack_at = keep; c->r[4] += 8;
}
static u64 guest(u64 at, int n, const u64 *a) {
  static const int reg[4] = { 1, 2, 8, 9 };
  if (!stack_at) { u8 *s = VirtualAlloc(0, 4 << 20, 0x3000, 4); stack_at = s + (4 << 20) - 0x1000; }
#ifdef ARM
  A64 *old = arm, here; memset(&here, 0, sizeof here); arm = &here;
  here.sp = old ? old->sp - 0x1000 : (u64)VirtualAlloc(0, 4 << 20, 0x3000, 4) + (4 << 20) - 0x1000;
#endif
  Cpu c; memset(&c, 0, sizeof c); c.gs_base = (u64)NtCurrentTeb();
  u8 *keep = stack_at; u64 *sp = (u64 *)(((u64)stack_at - 0x400) & ~15ull) - 1;
  sp[0] = 0; for (int i = 0; i < n; i++) if (i < 4) c.r[reg[i]] = a[i]; else sp[1 + i] = a[i];
  c.r[4] = (u64)sp; dispatch(&c, at); stack_at = keep;
#ifdef ARM
  arm = old;
#endif
  return c.r[0];
}
#endif
#define G(at, ...) guest(at, sizeof((u64[]){ __VA_ARGS__ }) / 8, (u64[]){ __VA_ARGS__ })

#if defined(LIFT) || defined(ARM)
static void cpuid_(u32 leaf, u32 sub, u32 *a, u32 *b, u32 *c, u32 *d) {     /* rt_host.c's: what the phone's code is told */
  *a = *b = *c = *d = 0;
  switch (leaf) {
  case 0: *a = 0x10; *b = 0x68747541; *d = 0x69746e65; *c = 0x444d4163; break;
  case 1: *a = 0x00870F10; *b = 16u << 16 | 8u << 8; *c = 0x7ED8320B; *d = 0x178BFBFF; break;
  case 7: if (!sub) *b = 0x219C05A9; break;
  case 0x80000000: *a = 0x8000001F; break;
  default: break;
  }
}
#endif
#ifdef LIFT
u8 *IMG;
void rt_dispatch(Cpu *c, u64 t) { dispatch(c, t); }
void rt_trap(const char *w) { die(w); }
void rt_cpuid(u32 l, u32 s, u32 *a, u32 *b, u32 *c, u32 *d) { cpuid_(l, s, a, b, c, d); }
u64 rt_xgetbv(u32 i) { return i ? 0 : 7; }
u64 rt_rdtsc(void) { return InterlockedIncrement64(&ticks); }
void rt_de(Cpu *c, u64 ip, int o) { die("divide"); for (;;); }
void rt_resume(const u64 *g, const X128 *x, u64 rip, u64 ret) { die("resume"); for (;;); }
void rt_resume_enter(Cpu *c) { die("resume"); for (;;); }
void rt_frame_enter(RtFrame *f, Cpu *c) {}
void rt_frame_leave(RtFrame *f) {}
__thread u64 rt_resume_va, rt_resume_ret_va; __thread int rt_resume_call;
#endif
#ifdef ARM
void a64_unknown(A64 *s, u64 at, const char *w) { printf("%llx: ", (unsigned long long)at); die(w); for (;;); }
void a64_brk(A64 *s) { die("brk"); for (;;); }
void x_rt_dispatch(A64 *s) { dispatch((Cpu *)s->x[0], s->x[1]); }
void x_rt_trap(A64 *s) { die((const char *)s->x[0]); }
void x_rt_cpuid(A64 *s) { cpuid_((u32)s->x[0], (u32)s->x[1], (u32 *)s->x[2], (u32 *)s->x[3], (u32 *)s->x[4], (u32 *)s->x[5]); }
void x_rt_xgetbv(A64 *s) { s->x[0] = s->x[0] ? 0 : 7; }
void x_rt_rdtsc(A64 *s) { s->x[0] = InterlockedIncrement64(&ticks); }
void x_rt_de(A64 *s) { die("divide"); }
void x_rt_resume(A64 *s) { die("resume"); }
void x_rt_resume_enter(A64 *s) { die("resume"); }
void x_rt_frame_enter(A64 *s) {}
void x_rt_frame_leave(A64 *s) {}
void x__setjmp(A64 *s) { s->x[0] = 0; }
void x_setjmp(A64 *s) { s->x[0] = 0; }
void x___stack_chk_fail(A64 *s) { die("stack check"); }
void x_stack_chk_fail(A64 *s) { die("stack check"); }
void x_memcpy(A64 *s) { memcpy((void *)s->x[0], (void *)s->x[1], s->x[2]); }
void x_memset(A64 *s) { memset((void *)s->x[0], (int)s->x[1], s->x[2]); }
void x_bzero(A64 *s) { memset((void *)s->x[0], 0, s->x[1]); }
static void load_dylib(const char *path) {
  FILE *f = fopen(path, "rb"); if (!f) die("dylib");
  u64 top = 0; for (const A64Seg *g = a64_segs; g->size; g++) if (g->va + g->size > top) top = g->va + g->size;
  if (!VirtualAlloc((void *)a64_base, top, 0x3000, 4)) die("dylib address");
  for (const A64Seg *g = a64_segs; g->size; g++) { fseek(f, (long)g->file, 0); fread((void *)(a64_base + g->va), 1, g->filesize, f); }
  fclose(f); static u64 guard = 0x5bd1e995; for (const u64 *g = a64_guard; *g; g++) *(u64 **)(a64_base + *g) = &guard;
}
#endif

/* ---- the Windows the DLL sees ---- */
static u64 alloc_(u64 n) {
  n = (n + 0x1fff) & ~0xfffull; u64 at = InterlockedExchangeAdd64(&arena_at, n);
  if (at + n > ARENA_SIZE || !VirtualAlloc((void *)(ARENA + at), n, 0x1000, 4)) die("arena"); return ARENA + at;
}
static u64 xalloc(u64 n, u64 attr) { if (getenv("DLL_RUN_ALLOC")) printf("alloc %llx %llx\n", (unsigned long long)n, (unsigned long long)arena_at); return alloc_(n) & ~0xfull; }
static void xfree(u64 p, u64 attr) {}
static int qpc(u64 *p) { *p = InterlockedIncrement64(&ticks) * 100; return 1; }
static int qpf(u64 *p) { *p = 10000000; return 1; }
static void now(u64 *p) { *p = 133000000000000000ull + InterlockedIncrement64(&ticks); }
/* Each thread has its own number, the same in every run: the DLL's locks know their owner by it, so two threads must never
 * share one, and it is written to memory that mem=1 hashes. */
static __declspec(thread) u32 my_tid; static volatile LONG tids = 77;
static u32 tid(void) { return my_tid ? my_tid : (my_tid = 77); }
static void initterm(u64 *a, u64 *b) { for (; a < b; a++) if (*a) guest(*a, 0, 0); }
static int initterm_e(u64 *a, u64 *b) { for (; a < b; a++) if (*a) { u32 r = (u32)guest(*a, 0, 0); if (r) return r; } return 0; }
static u64 zero(void) { return 0; }
static void raise(u32 code) { if (code != 0x406D1388) die("an exception is raised"); }       /* that one names a thread for a debugger */
typedef struct { u64 fn, arg; u32 id; } Start;
static DWORD WINAPI thread_main(void *p) { Start s = *(Start *)p; free(p); my_tid = s.id; return (DWORD)guest(s.fn, 1, &s.arg); }
static HANDLE mkthread(void *sa, u64 stack, u64 fn, u64 arg, u32 flags, u32 *id) {
  Start *s = malloc(sizeof *s); s->fn = fn; s->arg = arg; u32 own = s->id = InterlockedIncrement(&tids); HANDLE h = CreateThread(0, 8 << 20, thread_main, s, flags & 4, 0); if (id) *id = own; return h;
}
static const struct { const char *n; void *f; } own[] = {
  { "XMemAlloc", xalloc }, { "XMemFree", xfree }, { "QueryPerformanceCounter", qpc }, { "QueryPerformanceFrequency", qpf }, { "GetSystemTimeAsFileTime", now },
  { "GetCurrentThreadId", tid }, { "_initterm", initterm }, { "_initterm_e", initterm_e }, { "CreateThread", mkthread }, { "_initialize_onexit_table", zero },
  { "_configure_narrow_argv", zero }, { "_initialize_narrow_environment", zero }, { "AddVectoredExceptionHandler", zero }, { "SetThreadAffinityMask", zero },
  { "SetThreadIdealProcessorEx", zero }, { "SetThreadPriority", zero }, { "RaiseException", raise }, { "memcpy", memcpy }, { "memmove", memmove }, { "memset", memset },
};
static u64 missing(void) { die("an import that is not served"); return 0; }

static u32 at32(const u8 *p) { u32 v; memcpy(&v, p, 4); return v; }
static u64 at64(const u8 *p) { u64 v; memcpy(&v, p, 8); return v; }
static u32 export_(const char *want) {
  u8 *e = image + at32(image + at32(image + 0x3c) + 24 + 112);
  for (u32 i = 0; i < at32(e + 24); i++)
    if (!strcmp((char *)image + at32(image + at32(e + 32) + 4 * i), want)) { u16 o; memcpy(&o, image + at32(e + 36) + 2 * i, 2); return at32(image + at32(e + 28) + 4 * o); }
  printf("%s\n", want); die("no such export"); return 0;
}
static void load_dll(const char *path) {
  FILE *f = fopen(path, "rb"); if (!f) die("dll"); static u8 d[1 << 20]; size_t n = fread(d, 1, sizeof d, f); fclose(f);
  u8 *h = d + at32(d + 0x3c), *o = h + 24; u64 base = at64(o + 24); image_size = at32(o + 56); (void)n;
  image = VirtualAlloc((void *)base, image_size, 0x3000, 0x40); if (!image) die("the preferred base is taken");
  memcpy(image, d, at32(o + 60)); u16 ns, os; memcpy(&ns, h + 6, 2); memcpy(&os, h + 20, 2);
  for (int i = 0; i < ns; i++) { u8 *s = o + os + 40 * i; u32 vs = at32(s + 8), raw = at32(s + 16); memcpy(image + at32(s + 12), d + at32(s + 20), raw < vs ? raw : vs); }
  for (u8 *i = image + at32(o + 112 + 8); at32(i + 12); i += 20) {
    const char *dll = (char *)image + at32(i + 12); HMODULE m = 0; if (strcmp(dll, "xmem.dll") && strcmp(dll, "XAudio2_9.dll")) m = LoadLibraryA(dll);
    for (u8 *a = image + at32(i), *t = image + at32(i + 16); at64(a); a += 8, t += 8) {
      void *p = 0; const char *nm = at64(a) >> 63 ? "#" : (char *)image + (u32)at64(a) + 2;
      for (unsigned k = 0; k < sizeof own / sizeof *own; k++) if (!strcmp(own[k].n, nm)) p = own[k].f;
      if (!p && m && nm[0] != '#') p = (void *)GetProcAddress(m, nm);
      if (!p) p = missing;
      memcpy(t, &p, 8);
    }
  }
}
/* Functions of this program that the DLL keeps pointers to: at the same address in every program. */
static u64 fixed(void *f) { static u8 *p; if (!p) p = VirtualAlloc((void *)CALLS, 4096, 0x3000, 0x40); if (!p) die("calls"); u8 *q = p; memcpy(q, "\xff\x25\0\0\0\0", 6); memcpy(q + 6, &f, 8); p += 16; return (u64)q; }

/* ---- the clip ---- */
static FILE *clip; static u64 lo, hi, pos;
static int rd_open(u64 *u, const char *name, u64 *size) { u[0] = 1; return 1; }
static u64 rd_read(u64 *u, void *dst, u64 n) { if (n > hi - lo - pos) n = hi - lo - pos; _fseeki64(clip, lo + pos, 0); n = fread(dst, 1, n, clip); pos += n; return n; }
static void rd_seek(u64 *u, u64 p) { pos = p; }
static void rd_close(u64 *u) {}

static u64 hash(u64 h, const void *p, u64 n) { const u8 *b = p; for (; n >= 8; n -= 8, b += 8) { h = (h ^ at64(b)) * 0x9E3779B97F4A7C15ull; h ^= h >> 29; } for (; n; n--) h = (h ^ *b++) * 0x100000001b3ull; return h; }

static LONG WINAPI fault(EXCEPTION_POINTERS *e) {
  EXCEPTION_RECORD *r = e->ExceptionRecord; if (r->ExceptionCode < 0x80000000u) return 0;
  printf("fault %lx at %p address %llx image %p program %p\n", r->ExceptionCode, r->ExceptionAddress, (unsigned long long)(r->NumberParameters > 1 ? r->ExceptionInformation[1] : 0), image, GetModuleHandleA(0));
  u64 *sp = (u64 *)e->ContextRecord->Rsp; for (int i = 0; i < 200; i++) if (sp[i] - (u64)image < image_size) printf(" %llx", (unsigned long long)(sp[i] - (u64)image)); die("fault"); return 0;
}

int main(int argc, char **argv) {
  AddVectoredExceptionHandler(1, fault);
  setvbuf(stdout, 0, _IOFBF, 1 << 16); if (argc < 6) die("arguments");
  long go = 0, copy = 8, mem = 0, prof = 0; const char *dylib = 0;
  for (int i = 6; i < argc; i++) {
    if (!strncmp(argv[i], "goto=", 5)) go = atol(argv[i] + 5); else if (!strncmp(argv[i], "threads=", 8)) threads = atoi(argv[i] + 8);
    else if (!strncmp(argv[i], "copy=", 5)) copy = atol(argv[i] + 5); else if (!strncmp(argv[i], "mem=", 4)) mem = atol(argv[i] + 4);
    else if (!strncmp(argv[i], "prof=", 5)) prof = atol(argv[i] + 5); else if (!strncmp(argv[i], "dylib=", 6)) dylib = argv[i] + 6; else die(argv[i]);
  }
  if (!VirtualAlloc((void *)ARENA, ARENA_SIZE, 0x2000, 4)) die("arena address");
  VirtualAlloc((void *)ARENA, 4096, 0x1000, 4);
  load_dll(argv[1]); clip = fopen(argv[2], "rb"); if (!clip) die("clip"); lo = strtoull(argv[3], 0, 0); hi = strtoull(argv[4], 0, 0); u32 limit = atoi(argv[5]);
#ifdef LIFT
  IMG = image; for (unsigned i = 0; i < rt_table_n; i++) lifted[rt_table[i].rva] = rt_table[i].fn;
#endif
#ifdef ARM
  if (!dylib) die("dylib="); load_dylib(dylib); *(u8 **)(a64_base + a64_img) = image;
  for (unsigned i = 0; i < a64_nfns; i++) { unsigned r; char t; if (sscanf(a64_fns[i].name, "_f_%x%c", &r, &t) == 1 && r < image_size) lifted[r] = (Lifted)a64_fns[i].fn; }
#endif
  if (!guest((u64)image + at32(image + at32(image + 0x3c) + 40), 3, (u64[]){ (u64)image, 1, 0 })) die("DllMain");
#define X(n) ((u64)image + export_(n))
  G(X("BinkSetOSFileCallbacks"), fixed(rd_open), fixed(rd_read), fixed(rd_seek), fixed(rd_close));
  G(X("BinkSetSoundTrack"), 0, 0);
  for (int i = 0; i < threads; i++) if (!(u32)G(X("BinkStartAsyncThread"), i, 0)) die("async thread");
  static char name[] = "x"; u64 b = G(X("BinkOpen"), (u64)name, 0);
  if (!b) { printf("not opened: %s\n", (char *)G(X("BinkGetError"), 0)); fflush(stdout); return 1; }
  u32 *w = (u32 *)b, W = w[0], HH = w[1], NF = w[2]; printf("clip %ux%u %u frames\n", W, HH, NF);
  u8 *buf = VirtualAlloc(0, (u64)W * HH * 4 + 65536, 0x3000, 4);
  static u8 info[4096]; G(X("BinkGetFrameBuffersInfo"), b, (u64)info);
  if (prof) { for (int i = 0; i < 64; i++) printf("%08x%c", at32(info + 4 * i), i % 16 == 15 ? '\n' : ' '); }
  u64 track[8] = {0}; u8 *snd[8]; u32 most[8]; int nt = 0;
  for (int i = 0; i < 8; i++) { u32 n = (u32)G(X("BinkGetTrackMaxSize"), b, i); if (!n) break; u64 t = G(X("BinkOpenTrack"), b, i); if (t) { track[nt] = t; most[nt] = n; snd[nt++] = calloc(1, n + 65536); } }
  if (go) G(X("BinkGoto"), b, go < NF ? go : NF, 0);
  LARGE_INTEGER t0, t1, fq; QueryPerformanceFrequency(&fq); double spent = 0; u64 doframe = X("BinkDoFrame"), next = X("BinkNextFrame"), td = X("BinkGetTrackData");
  u32 done = 0, planes = at32(info), yw = at32(info + 4), yh = at32(info + 8), cw = at32(info + 12), ch = at32(info + 16);
  for (; done < limit;) {
    QueryPerformanceCounter(&t0); u64 r;
    if (threads) { u32 m = threads > 1 ? 1 : 0; r = G(X("BinkDoFrameAsync"), b, 0, m); int k = 0; while (!(u32)G(X("BinkDoFrameAsyncWait"), b, 1000)) if (++k > 60) die("the threads do not finish"); r = 0; }
    else r = (u32)G(doframe, b);
    QueryPerformanceCounter(&t1); spent += (double)(t1.QuadPart - t0.QuadPart) / fq.QuadPart; done++;
    u64 h = 1, hs = 1, hc = 0;
    for (u32 f = 0; f < planes && f < 4; f++) for (int p = 0; p < 4; p++) {        /* y, cr, cb, a, h: buffer, allocate, pitch */
      u8 *q = info + 24 + (f * 5 + p) * 16; u8 *px = (u8 *)at64(q); u32 pitch = at32(q + 12), pw = p == 1 || p == 2 ? cw : yw, ph = p == 1 || p == 2 ? ch : yh;
      if (px) for (u32 y = 0; y < ph; y++) h = hash(h, px + (u64)y * pitch, pw);
    }
    for (int j = 0; j < nt; j++) { u32 g = (u32)G(td, track[j], (u64)snd[j], most[j]); hs = hash(hs, snd[j], g); }
    if (copy && done % copy == 1 % copy) { G(X("BinkCopyToBuffer"), b, (u64)buf, W * 4, HH, 0, 0, 3); hc = hash(1, buf, (u64)W * HH * 4); }
    printf("%u %llx %016llx %016llx %016llx", w[3], (unsigned long long)r, (unsigned long long)h, (unsigned long long)hs, (unsigned long long)hc);
    if (mem) printf(" mem %016llx", (unsigned long long)hash(1, (void *)ARENA, arena_at));
    printf("\n"); fflush(stdout); if (w[3] >= NF) break; G(next, b);
  }
  fprintf(stderr, "seconds %.3f frames %u\n", spent, done);
#ifdef ARM
  { Count all = {0}; extern Count cnt[]; for (unsigned i = 0; i < a64_nfns; i++) { all.n += cnt[i].n; all.ish += cnt[i].ish; all.ishld += cnt[i].ishld; all.ishst += cnt[i].ishst; all.acq += cnt[i].acq; all.rel += cnt[i].rel; }
    fprintf(stderr, "total %llu ish %llu ishld %llu ishst %llu acq %llu rel %llu\n", all.n, all.ish, all.ishld, all.ishst, all.acq, all.rel);
    if (prof) for (unsigned i = 0; i < a64_nfns; i++) if (cnt[i].n) fprintf(stderr, "fn %s %llu %llu %llu %llu %llu %llu\n", a64_fns[i].name, cnt[i].n, cnt[i].ish, cnt[i].ishld, cnt[i].ishst, cnt[i].acq, cnt[i].rel); }
#endif
  fflush(stdout); fflush(stderr); TerminateProcess(GetCurrentProcess(), 0); return 0;
}
