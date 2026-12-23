/* fndiff_driver.c: one function of a lifted image, run as the original x86-64 code (built without LIFTED) or as
 * its lifted C (built with -DLIFTED, the function's direct-call closure and the runtime), on identical generated
 * inputs, on this PC. tools/lift-win/check/fndiff.py builds both and compares their output line by line.
 *
 *   driver <image.bin> <iat.txt> <rva hex> <cases> <seed> <timeout ms> [<global rva hex>:<len hex> ...]
 *
 * image.bin is the image laid out by RVA (headers and sections, as the loader maps it, no relocation: it is mapped
 * at its preferred base). iat.txt lists the IAT slots' RVAs; each slot gets a distinct address that is not mapped,
 * so a call through it faults (original) or reaches the runtime's fallback (lifted) at the same address.
 *
 * Per case: an arena of 4 MiB at a fixed address is filled with structured random words (mostly pointers into the
 * arena, small numbers, zero), the given global ranges of the image likewise, and the four argument registers
 * get arena pointers or small numbers. The function runs on a zeroed stack. One line per case says how it ended
 * (returned with rax, faulted with the code, access and address, called an address outside the lifted set or the
 * image, trapped, ran past the timeout) and the pages of the image and the arena whose contents it changed, each
 * with a hash of its bytes. Identical lines: identical behaviour. */
#define NOMINMAX
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include "rt.h"

#define IMAGE_BASE_VA 0x140000000ull
#define ARENA 0x10000000ull
#ifndef ARENA_SZ
#define ARENA_SZ (4ull << 20)
#endif
#define FAKE_IMPORTS 0x3000000000ull

#ifndef LIFTED
u8 *IMG;
#endif

static u64 rng;
static int numbers; /* FNDIFF_NUMBERS set: memory holds ordinary floats only, so that no NaN comes in from outside */
static u64 rnd(void) { rng ^= rng << 13; rng ^= rng >> 7; rng ^= rng << 17; return rng; }

/* A word as the arena holds them: pointers into the arena, small numbers, zero, pairs of small dwords, any 64
 * bits, and words related to one just before them (equal, one more or less, 0x800 more, one more in the high
 * dword): the relations structures check (a sequence word equal to a position plus one, a count equal to a
 * limit), which unrelated random words almost never meet. `prev` points at the words generated so far. */
static u64 word_at(const u64 *prev, u64 n) {
  if (numbers) { /* two ordinary finite floats: 2^-20 to 2^20, either sign */
    u64 w = rnd(), e = rnd();
    return (w & 0x807FFFFF807FFFFFull) | (107 + e % 40) << 23 | (107 + (e >> 32) % 40) << 55;
  }
  u64 k = rnd() % 100;
  if (k < 25 && n > 0) {
    u64 w = prev[n - 1 - rnd() % (n < 32 ? n : 32)];
    static const u64 delta[] = { 0, 1, (u64)-1, 0x800, 1ull << 32, 2 };
    return w + delta[rnd() % 6];
  }
  if (k < 50) return ARENA + (rnd() % (ARENA_SZ / 8)) * 8;
  if (k < 65) return rnd() % 8;
  if (k < 77) return 0;
  if (k < 90) return (rnd() % 4) << 32 | (rnd() % 4);
  return rnd();
}
static u64 word(void) { return word_at(0, 0); }
static u64 arg(void) {
  u64 k = rnd() % 10;
  if (k < 8) return ARENA + (rnd() % (ARENA_SZ / 16)) * 16;
  if (k < 9) return rnd() % 16;
  return 0;
}

/* How a case ended. */
enum { END_RET, END_FAULT, END_CALL, END_TRAP, END_TIMEOUT };
static volatile int end_kind;
static volatile u64 end_a, end_b, end_c;
static volatile LONG running, case_no;
/* The main thread's registers just before the call: every way out of a case (a fault, a call outside, a trap, the
 * timeout) resumes there with all of them as they were, the callee-saved ones included. */
static CONTEXT resume_ctx;
static volatile int resumed;
static HANDLE main_thread;
static DWORD timeout_ms;

static void redirect(CONTEXT *ctx) {
  resumed = 1;
  *ctx = resume_ctx;
}

static LONG CALLBACK on_fault(EXCEPTION_POINTERS *e) {
  if (!running) return EXCEPTION_CONTINUE_SEARCH;
  EXCEPTION_RECORD *r = e->ExceptionRecord;
  u64 rw = r->NumberParameters > 0 ? r->ExceptionInformation[0] : 0, at = r->NumberParameters > 1 ? r->ExceptionInformation[1] : 0;
  if (r->ExceptionCode == EXCEPTION_ACCESS_VIOLATION && rw == 8) {
    /* Executing an address with no code: a call outside, as the lifted fallback reports it. */
    end_kind = END_CALL; end_a = at;
  } else {
    end_kind = END_FAULT; end_a = r->ExceptionCode; end_b = rw; end_c = at;
  }
  running = 0;
  redirect(e->ContextRecord);
  return EXCEPTION_CONTINUE_EXECUTION;
}

static DWORD WINAPI watchdog(void *p) {
  (void)p;
  for (;;) {
    LONG seen = case_no;
    Sleep(timeout_ms);
    if (running && case_no == seen) {
      SuspendThread(main_thread);
      if (running && case_no == seen) {
        end_kind = END_TIMEOUT; running = 0; resumed = 1;
        SetThreadContext(main_thread, &resume_ctx);
      }
      ResumeThread(main_thread);
    }
  }
}

/* The title's TLS: gs:[0x58] (the TEB's ThreadLocalStoragePointer) is the start of the arena in both builds while a
 * case runs, so a TLS read reaches the same generated words. The original's own TEB is changed for the call and
 * put back after it; the lifted build reads a copy of the TEB that has it, and its runtime keeps the real one. */
#define TEB_TLS 0x58
/* The TEB's process and thread ids (ClientId): the two builds are two processes, so both read fixed ones instead. */
#define TEB_PID 0x40
#define TEB_TID 0x48
#define FIXED_PID 0x1f40ull
#define FIXED_TID 0x2a1cull
static u64 real_tls, real_pid, real_tid;
static _Alignas(16) u8 fake_teb[0x2000];

#ifdef LIFTED
static void outside(Cpu *c, u64 target) { (void)c; end_kind = END_CALL; end_a = target; running = 0; resumed = 1; RtlRestoreContext(&resume_ctx, 0); }
/* rt_host.c is built with -Drt_trap=rt_trap_host: lifted code's traps land here. */
void rt_trap(const char *why) { (void)why; end_kind = END_TRAP; running = 0; resumed = 1; RtlRestoreContext(&resume_ctx, 0); }
#ifdef A64RUN
/* a64run.py: the lifted functions are the arm64 code of a dylib, written as C. Both sides of its comparison have the
 * guest stack, the arm64 stack and the dylib at the same addresses, and random values in the registers an x86 caller
 * expects back or leaves undefined, so that a wrong save, restore or spill shows. */
#define STACK_AT 0x20000000ull
#define STACK_SZ (1ull << 20)
#define A64_STACK_AT 0x24000000ull
#define DYLIB_AT 0x400000000ull
#define guest_stack ((u8 *)STACK_AT)
u8 *DL = (u8 *)DYLIB_AT;
u64 a64_n[6];
static u64 a64_total[6];
static char end_why[128];
void a64_enter(u64 sp);
static u64 stack_guard = 0x5ca1ab1e0badc0deull;
enum { END_STOP = 100 };
static Cpu cpu_out;
void a64_stop(const char *why) { snprintf(end_why, sizeof end_why, "%s", why); end_kind = END_STOP; running = 0; resumed = 1; RtlRestoreContext(&resume_ctx, 0); }
void a64_divide(void) { end_kind = END_FAULT; end_a = 0xc0000094; end_b = end_c = 0; running = 0; resumed = 1; RtlRestoreContext(&resume_ctx, 0); }
void a64_outside(u64 rva) { end_kind = END_CALL; end_a = IMAGE_BASE_VA + rva; running = 0; resumed = 1; RtlRestoreContext(&resume_ctx, 0); }
static u64 env64(const char *n) { const char *s = getenv(n); return s ? strtoull(s, 0, 0) : 0; }
static void a64_map(void) {
  HANDLE f = CreateFileA(getenv("A64_DYLIB"), GENERIC_READ, FILE_SHARE_READ, 0, OPEN_EXISTING, 0, 0);
  HANDLE m = CreateFileMappingA(f, 0, PAGE_WRITECOPY, 0, 0, 0);
  /* Its segments have the same offsets in the file as in memory; what the loader would bind is set here. */
  if (MapViewOfFileEx(m, FILE_MAP_COPY, 0, 0, 0, DL) != DL) { fprintf(stderr, "cannot map the dylib\n"); ExitProcess(2); }
  *(u8 **)(DL + env64("A64_IMG")) = IMG;
  if (env64("A64_GUARD")) *(u64 **)(DL + env64("A64_GUARD")) = &stack_guard;
  if (VirtualAlloc((void *)STACK_AT, STACK_SZ, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) != (void *)STACK_AT ||
      VirtualAlloc((void *)A64_STACK_AT, 8 * STACK_SZ, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) != (void *)A64_STACK_AT) {
    fprintf(stderr, "cannot map the stacks\n"); ExitProcess(2);
  }
}
#else
#define STACK_SZ sizeof guest_stack
static _Alignas(16) u8 guest_stack[1 << 20];
#endif
static u64 call(u32 rva, u64 a, u64 b, u64 cc, u64 d) {
  Cpu c; memset(&c, 0, sizeof c);
  memset(guest_stack + STACK_SZ - 0x2000, 0, 0x2000);
  u64 top = (u64)(guest_stack + STACK_SZ) - 0x1048; /* 8 mod 16 at entry, zeroed shadow and stack arguments */
#ifdef A64RUN
  static const u8 kept[] = { 3, 5, 6, 7, 12, 13, 14, 15 };
  for (int i = 0; i < 8; i++) c.r[kept[i]] = rnd();
  for (int i = 6; i < 16; i++) { c.x[i].q[0] = rnd(); c.x[i].q[1] = rnd(); }
  a64_enter(A64_STACK_AT + 8 * STACK_SZ - 0x1000);
  memset(a64_n, 0, sizeof a64_n);
#endif
  c.r[4] = top; c.r[1] = a; c.r[2] = b; c.r[8] = cc; c.r[9] = d;
  memcpy(fake_teb, NtCurrentTeb(), 0x1800);
  *(u64 *)(fake_teb + 0x30) = (u64)fake_teb; /* the TEB's pointer to itself */
  *(u64 *)(fake_teb + TEB_TLS) = ARENA;
  *(u64 *)(fake_teb + TEB_PID) = FIXED_PID;
  *(u64 *)(fake_teb + TEB_TID) = FIXED_TID;
  c.gs_base = (u64)fake_teb;
  rt_dispatch(&c, (u64)(IMG + rva));
#ifdef A64RUN
  cpu_out = c;
  for (int i = 0; i < 6; i++) a64_total[i] += a64_n[i];
#endif
  return c.r[0];
}
#else
/* fn(a, b, c, d) with 0x200 bytes of zeroed stack above the return address and rax 0: stack arguments and a
 * result the function leaves unset read 0, as in the lifted build. rcx = fn, rdx = a, r8 = b, r9 = c, [rsp+0x28] = d. */
__attribute__((naked)) static u64 thunk(u64 fn, u64 a, u64 b, u64 cc, u64 d) {
  __asm__ volatile(
      "push %rbx\n push %rdi\n sub $0x218, %rsp\n"
      "mov %rcx, %rax\n mov %rax, %rbx\n"
      "mov %rsp, %rdi\n mov $0x218, %rcx\n push %rax\n xor %eax, %eax\n"
      "lea 8(%rsp), %rdi\n rep stosb\n pop %rax\n xor %eax, %eax\n"
      "mov %rdx, %rcx\n mov %r8, %rdx\n mov %r9, %r8\n mov 0x250(%rsp), %r9\n"
      "call *%rbx\n"
      "add $0x218, %rsp\n pop %rdi\n pop %rbx\n ret\n");
}
static u64 call(u32 rva, u64 a, u64 b, u64 cc, u64 d) {
  u8 *teb = (u8 *)NtCurrentTeb();
  *(u64 *)(teb + TEB_TLS) = ARENA;
  *(u64 *)(teb + TEB_PID) = FIXED_PID;
  *(u64 *)(teb + TEB_TID) = FIXED_TID;
  return thunk((u64)(IMG + rva), a, b, cc, d);
}
#endif

static u64 fnv(const u8 *p, size_t n) {
  u64 h = 0xcbf29ce484222325ull;
  for (size_t i = 0; i < n; i++) h = (h ^ p[i]) * 0x100000001b3ull;
  return h;
}

/* The pages of [base, base + size) written since the reset whose bytes differ from `before`: appended to `out`
 * as " <address>:<hash>", their count returned; `restore` puts `before` back. */
static int changed(u8 *base, u64 size, const u8 *before, char *out, size_t cap, int restore) {
  static void *pages[1 << 16];
  ULONG_PTR n = sizeof pages / sizeof *pages; DWORD gran;
  if (GetWriteWatch(0, base, size, pages, &n, &gran)) return -1;
  int k = 0;
  for (ULONG_PTR i = 0; i < n; i++) {
    u8 *pg = pages[i]; u64 off = (u64)(pg - base);
    if (memcmp(pg, before + off, gran)) {
      size_t len = strlen(out);
      if (len + 40 < cap) snprintf(out + len, cap - len, " %llx:%016llx", (unsigned long long)(u64)pg, (unsigned long long)fnv(pg, gran));
      k++;
      if (restore) memcpy(pg, before + off, gran);
    }
  }
  return k;
}

int main(int argc, char **argv) {
  numbers = getenv("FNDIFF_NUMBERS") != 0;
  if (argc < 7) { fprintf(stderr, "usage: driver image.bin iat.txt rva cases seed timeout_ms [rva:len ...]\n"); return 2; }
  setvbuf(stdout, 0, _IOFBF, 1 << 16);
  FILE *f = fopen(argv[1], "rb");
  if (!f) { perror(argv[1]); return 2; }
  fseek(f, 0, SEEK_END); u64 size = (u64)ftell(f); fseek(f, 0, SEEK_SET);
  size = (size + 0xffff) & ~0xffffull;
#ifdef LIFTED
  DWORD prot = PAGE_READWRITE;
#else
  DWORD prot = PAGE_EXECUTE_READWRITE;
#endif
  u8 *img = VirtualAlloc((void *)IMAGE_BASE_VA, size, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, prot);
  if (img != (u8 *)IMAGE_BASE_VA) { fprintf(stderr, "cannot map the image at its base\n"); return 2; }
  if (fread(img, 1, size, f) == 0) return 2;
  fclose(f);
  u8 *arena = VirtualAlloc((void *)ARENA, ARENA_SZ, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE);
  if (arena != (u8 *)ARENA) { fprintf(stderr, "cannot map the arena\n"); return 2; }
  IMG = img;
  FILE *t = fopen(argv[2], "r");
  if (!t) { perror(argv[2]); return 2; }
  unsigned slot; int n = 0;
  while (fscanf(t, "%x", &slot) == 1) { *(u64 *)(img + slot) = FAKE_IMPORTS + (u64)n++ * 16; }
  fclose(t);
  u8 *image_before = malloc(size), *arena_before = malloc(ARENA_SZ);
  memcpy(image_before, img, size);
#ifdef LIFTED
#ifdef A64RUN
  a64_map();
#endif
  rt_init(img, size);
  rt_set_fallback(outside);
#endif
  u32 rva = (u32)strtoul(argv[3], 0, 16);
  int cases = atoi(argv[4]);
  u64 seed = strtoull(argv[5], 0, 0);
  timeout_ms = (DWORD)atoi(argv[6]);
  int ng = argc - 7;
  if (ng > 64) ng = 64;
  u32 grva[64]; u32 glen[64]; u8 *gpristine[64];
  for (int i = 0; i < ng; i++) {
    sscanf(argv[7 + i], "%x:%x", &grva[i], &glen[i]);
    gpristine[i] = malloc(glen[i]); memcpy(gpristine[i], img + grva[i], glen[i]);
  }
  DuplicateHandle(GetCurrentProcess(), GetCurrentThread(), GetCurrentProcess(), &main_thread, 0, FALSE, DUPLICATE_SAME_ACCESS);
  AddVectoredExceptionHandler(1, on_fault);
  CreateThread(0, 1 << 16, watchdog, 0, 0, 0);
  static char line[1 << 16];
  for (int k = 0; k < cases; k++) {
    rng = seed ^ (0x9E3779B97F4A7C15ull * (u64)(k + 1));
    for (int i = 0; i < 8; i++) rnd();
    for (u64 i = 0, n = ARENA_SZ / 8; i < n; i++) ((u64 *)arena)[i] = word_at((u64 *)arena, i);
    for (int i = 0; i < ng; i++)
      for (u32 o = 0; o + 8 <= glen[i]; o += 8) *(u64 *)(img + grva[i] + o) = word_at((u64 *)(img + grva[i]), o / 8);
    u64 a = arg(), b = arg(), c = arg(), d = arg();
    memcpy(arena_before, arena, ARENA_SZ);
    /* The globals the case sets are its starting state: compared against it, put back to the image's after. */
    for (int i = 0; i < ng; i++) memcpy(image_before + grva[i], img + grva[i], glen[i]);
    ResetWriteWatch(img, size); ResetWriteWatch(arena, ARENA_SZ);
    volatile u64 ret = 0;
    end_kind = END_RET;
    real_tls = *(u64 *)((u8 *)NtCurrentTeb() + TEB_TLS);
    real_pid = *(u64 *)((u8 *)NtCurrentTeb() + TEB_PID);
    real_tid = *(u64 *)((u8 *)NtCurrentTeb() + TEB_TID);
    InterlockedIncrement(&case_no);
    resumed = 0;
    RtlCaptureContext(&resume_ctx);
    if (!resumed) {
      running = 1;
      ret = call(rva, a, b, c, d);
      running = 0;
      end_a = ret;
    }
    running = 0;
    *(u64 *)((u8 *)NtCurrentTeb() + TEB_TLS) = real_tls;
    *(u64 *)((u8 *)NtCurrentTeb() + TEB_PID) = real_pid;
    *(u64 *)((u8 *)NtCurrentTeb() + TEB_TID) = real_tid;
    line[0] = 0;
    int wi = changed(img, size, image_before, line, sizeof line, 1);
    int wa = changed(arena, ARENA_SZ, arena_before, line, sizeof line, 0);
    for (int i = 0; i < ng; i++) { memcpy(img + grva[i], gpristine[i], glen[i]); memcpy(image_before + grva[i], gpristine[i], glen[i]); }
    switch (end_kind) {
      case END_RET: printf("%d ret %llx", k, (unsigned long long)end_a); break;
      case END_FAULT: printf("%d fault %llx %llx %llx", k, (unsigned long long)end_a, (unsigned long long)end_b, (unsigned long long)end_c); break;
      case END_CALL: printf("%d call %llx", k, (unsigned long long)end_a); break;
      case END_TRAP: printf("%d trap", k); break;
#ifdef A64RUN
      case END_STOP: printf("%d stop %s", k, end_why); break;
#endif
      default: printf("%d timeout", k); break;
    }
    printf(" args %llx %llx %llx %llx changed %d %d%s", (unsigned long long)a, (unsigned long long)b, (unsigned long long)c, (unsigned long long)d, wi, wa, line);
#ifdef A64RUN
    /* The Cpu as a caller finds it: every register but the upper halves of ymm6-15, which the ABI leaves undefined. */
    if (end_kind == END_RET) {
      printf(" cpu");
      for (int i = 0; i < 16; i++) printf(" %llx", (unsigned long long)cpu_out.r[i]);
      for (int i = 0; i < 16; i++) printf(" %llx:%llx", (unsigned long long)cpu_out.x[i].q[0], (unsigned long long)cpu_out.x[i].q[1]);
      for (int i = 0; i < 6; i++) printf(" %llx:%llx", (unsigned long long)cpu_out.xh[i].q[0], (unsigned long long)cpu_out.xh[i].q[1]);
    }
#endif
    printf("\n");
  }
#ifdef A64RUN
  printf("counts");
  for (int i = 0; i < 6; i++) printf(" %llu", (unsigned long long)a64_total[i]);
  printf("\n");
#endif
  fflush(stdout);
  ExitProcess(0);
}
