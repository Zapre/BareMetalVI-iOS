/* baremetal-recomp runtime: the contract between lifted code and the host.
 * Guest pointers are host pointers. The image is mapped at `IMG` (host) with
 * relocations already applied, so guest address == IMG + rva. */
#include <stddef.h>
#include <stdint.h>
#include <string.h>
#include <stdlib.h>
#include <stdio.h>
#include <math.h>
#include <setjmp.h>
typedef uint8_t u8; typedef uint16_t u16; typedef uint32_t u32; typedef uint64_t u64;
typedef int8_t s8; typedef int16_t s16; typedef int32_t s32; typedef int64_t s64;
#if defined(__clang__)
/* The lanes are clang vector types, not arrays. A union of arrays is no vector to the compiler: it splits every
 * xmm local into two or three integers, and on arm64 each value then travels through general registers between two
 * statements (docs/recompiler.md, "The xmm type"). Same 16 bytes, same alignment (8), so `Cpu` keeps its layout and a
 * unit built with either form works with the same runtime. A lane still reads and writes as `x.f[k]`; only its
 * address cannot be taken. */
#define RT_V16 __attribute__((vector_size(16), aligned(8)))
typedef u8 rt_xb RT_V16; typedef u16 rt_xw RT_V16; typedef u32 rt_xd RT_V16; typedef u64 rt_xq RT_V16;
typedef float rt_xf RT_V16; typedef double rt_xg RT_V16;
typedef s8 rt_xsb RT_V16; typedef s16 rt_xsw RT_V16; typedef s32 rt_xsd RT_V16; typedef s64 rt_xsq RT_V16;
typedef union { rt_xf f; rt_xd d; rt_xq q; rt_xg g; rt_xb b; rt_xw w; rt_xsb sb; rt_xsw sw; rt_xsd sd; rt_xsq sq; } X128;
#else
typedef union { u8 b[16]; u16 w[8]; u32 d[4]; u64 q[2]; float f[4]; double g[2]; s8 sb[16]; s16 sw[8]; s32 sd[4]; s64 sq[2]; } X128;
#endif
/* The Microsoft record layout (the differential tests on a PC) ignores the lowered alignment; Cpu is the same there. */
#if !defined(_MSC_VER)
_Static_assert(_Alignof(X128) == 8, "X128 is part of the Cpu layout");
#endif
/* A helper that runs only when a float result is NaN. It keeps every register of its caller (preserve_all), so the
 * hot path around the call neither saves nor moves anything for it. */
#if defined(__clang__) && defined(__aarch64__)
#define RT_COLD __attribute__((noinline, cold, preserve_all))
#else
#define RT_COLD __attribute__((noinline, cold))
#endif
#define RT_INL static inline __attribute__((always_inline))
#ifdef __aarch64__
#include <arm_neon.h>
#endif

/* Lazy EFLAGS. FK_RAW holds explicit bits in `c`: CF=1 ZF=2 SF=4 OF=8 PF=16. */
enum { FK_RAW, FK_ADD, FK_ADC, FK_SUB, FK_SBB, FK_LOGIC, FK_INC, FK_DEC };
typedef struct { u8 k, sz; u64 a, b, r, c; } Fl;

/* Architectural state shared across lifted function boundaries. */
/* x = low 128 bits of ymm0..15, xh = high 128 bits. Win64 treats the upper halves as volatile, but vectorcall can pass ymm. */
typedef struct {
  u64 r[16]; X128 x[16]; X128 xh[16];
  /* What `gs:` addresses: the thread's TEB. The lifter reads `c->gs_base + offset` for a gs: access, so the TEB
   * travels with the Cpu (an arm64 process has no free segment register). Set once per guest thread, never spilled. */
  u64 gs_base;
  /* The guest address of the last instruction that may fault, in functions with landing pads (RT_MARK in the lifter). */
  u64 rip;
} Cpu;
_Static_assert(sizeof(Cpu) == 656 && offsetof(Cpu, xh) == 0x180 && offsetof(Cpu, gs_base) == 0x280, "Cpu crosses the dylibs");

/* The host address of RVA 0. rt_unit.c defines it and rt_image_add sets it once, before any lifted code of the image
 * runs. -DRT_IMG_CONST (lifted units only, not rt_unit.c) declares it as the constant it is from then on: one load
 * per function instead of one after every store and call, and no trip through the dylib's symbol table. */
#ifdef RT_IMG_CONST
extern u8 *const IMG __attribute__((visibility("hidden")));
#else
extern u8 *IMG;
#endif
#define H(va) ((u8 *)(IMG + ((va) - IMAGE_BASE)))

/* ---- Host runtime (rt_host.c) ---- */
typedef void (*RtFn)(Cpu *);
/* rt_dispatch resolves a guest address to lifted code (hash over the generated rt_table), to an import
 * thunk (an IAT slot value from rt_import_bind), or to rt_unresolved, which logs the address and hands it
 * to the pluggable fallback (interpreter, JIT helper) or aborts. */
void rt_dispatch(Cpu *c, u64 target);
void rt_unresolved(Cpu *c, u64 target);
void rt_trap(const char *why);
typedef void (*RtFallback)(Cpu *c, u64 target);
void rt_set_fallback(RtFallback f);
u64 rt_unresolved_count(void); /* distinct unresolved targets seen so far */
/* Maps the table over an image already placed at `img` (size bytes): builds the lookup hash. */
void rt_init(u8 *img, u64 size);

/* Imports. A lifted call through an IAT slot lands in rt_dispatch with the slot's value, which is the thunk
 * address rt_import_bind returned. The host function is called directly: arguments are taken from the Cpu by the
 * Windows x64 rules (rcx rdx r8 r9 / xmm0-3 by position, then the stack after the return address and 32 bytes of
 * shadow space) and passed by the native (AAPCS64) rules, so it can be a plain C or Rust `extern "C"` function.
 * At most 16 integer and 8 floating-point arguments (those past the eighth integer go on the native stack as
 * 64-bit slots, so the function must declare them 64-bit). `raw`, if set, is called with the Cpu instead. */
enum { RT_RET_I64, RT_RET_I32, RT_RET_F64, RT_RET_F32, RT_RET_VOID };
typedef struct {
  const char *name;
  void *fn;           /* typed host function */
  RtFn raw;           /* or: void f(Cpu *) */
  u8 argc;
  u16 fmask, smask;   /* bit i: argument i is a double / a float */
  u8 ret;
  u16 bmask, hmask;   /* bit i: integer argument i is 8 / 16 bits wide (the rest of its register is undefined) */
} RtImport;
u64 rt_import_bind(const RtImport *imp);
const char *rt_import_name(u64 thunk);
/* The name of the import this thread's lifted code is inside (for a raw handler shared by several), or null. */
const char *rt_current_import(void);

/* Callbacks (host to guest). Sets up a Cpu from Windows x64 arguments (bit i of fmask: argument i is a double,
 * given as its bit pattern), runs the guest function at `target` on the thread's guest stack (below the
 * innermost running lifted frame if called from an import) and returns rax; xmm0's low qword goes to *xmm0. */
u64 rt_call_guest(u64 target, const u64 *args, u32 n, u32 fmask, u64 *xmm0);
/* Exceptions (docs/recompiler.md, "Exceptions"). A lifted function with landing pads (an `__except` target) is a
 * wrapper that records a frame (rt_frame_enter) and `_setjmp`s, around the body `fb_<rva>(c, resume)`. To resume at a
 * pad the host calls rt_resume with the unwound registers: it finds the frame, loads the registers into its Cpu, sets
 * rt_resume_va and longjmps; the wrapper then runs the body again with resume set, which jumps to the pad. */
typedef struct RtFrame {
  jmp_buf jb; struct RtFrame *prev; Cpu *c; u64 entry_rsp; Cpu *cur; const void *cur_imp; const void *cb;
} RtFrame;
extern __thread u64 rt_resume_va;
void rt_frame_enter(RtFrame *fr, Cpu *c);
void rt_frame_leave(RtFrame *fr);
/* Continues at the landing pad `rip` of the innermost frame whose entry rsp is above gpr[4], with the registers of
 * a Windows CONTEXT (rax rcx rdx rbx rsp rbp rsi rdi r8..r15; xmm0..15). Does not return. */
void rt_resume(const u64 *gpr, const X128 *xmm, u64 rip, u64 ret) __attribute__((noreturn));
/* `rip` is a landing pad or resume point inside the frame's function (the wrapper runs the body again with `resume`
 * set), or the start of a function: then the frame's function "calls" it, with `ret` as the return address, on the
 * frame's stack as the registers leave it (what RtlUnwindEx to a TargetIp that is a function does). */
extern __thread u64 rt_resume_ret_va;
extern __thread int rt_resume_call;
void rt_resume_enter(Cpu *c) __attribute__((noreturn));
/* An integer divide error (#DE) in lifted code: the registers are spilled and `ip` is the guest address of the
 * instruction. Raises EXCEPTION_INT_DIVIDE_BY_ZERO (or EXCEPTION_INT_OVERFLOW when the divisor was not zero) through the
 * fault hook; without a hook it traps. A handler that continues execution re-runs the instruction. */
void rt_de(Cpu *c, u64 ip, int overflow) __attribute__((noreturn));
#define RT_DE(ip, ovf) do { SPILL(); rt_de(c, (ip) - IMAGE_BASE + (u64)IMG, (ovf)); } while (0)
/* The guest frame that called a host function which called back into the guest (rt_call_guest): an unwind that
 * reaches the callback's bottom (a zero return address at `slot`) continues in the frame that made the host call,
 * with the registers it had then. Fills `regs` and the return address and stack pointer after that call; 0 if the
 * callback was not made from guest code. */
int rt_callback_context(u64 slot, Cpu *regs, u64 *rip, u64 *rsp);
/* A fault in lifted code: what the signal handler saw, and the thread's Cpu (the state at its last spill). */
typedef struct { u32 signo, code, esr; u64 pc, addr; Cpu *run; } RtFault;
typedef void (*RtFaultHook)(const RtFault *);
/* Installs the signal handlers; the hook runs on the faulting thread, on its stack below the fault, and must not
 * return (it dispatches the exception and ends in rt_resume, or aborts). */
void rt_fault_install(RtFaultHook hook);
/* Per-thread guest state: the TEB `gs:` addresses and the guest stack [lo, hi). A thread that never calls this
 * gets a zeroed TEB and a 1 MiB stack on first use. */
void rt_thread_init(u8 *gs_base, u8 *stack_lo, u8 *stack_hi);

/* Thread-local accesses (the guest stack, the TEB) and the building blocks of the ordered ones: plain. */
static inline u8 ld8(const u8 *p) { return *p; }
static inline void st8(u8 *p, u64 v) { *p = (u8)v; }
static inline u16 ld16(const u8 *p) { u16 v; memcpy(&v, p, 2); return v; }
static inline u32 ld32(const u8 *p) { u32 v; memcpy(&v, p, 4); return v; }
static inline u64 ld64(const u8 *p) { u64 v; memcpy(&v, p, 8); return v; }
static inline void st16(u8 *p, u64 v) { u16 t = (u16)v; memcpy(p, &t, 2); }
static inline void st32(u8 *p, u64 v) { u32 t = (u32)v; memcpy(p, &t, 4); }
static inline void st64(u8 *p, u64 v) { memcpy(p, &v, 8); }
static inline X128 ld128(const u8 *p) { X128 v; memcpy(&v, p, 16); return v; }
static inline void st128(u8 *p, X128 v) { memcpy(p, &v, 16); }
static inline float ldf(const u8 *p) { float v; memcpy(&v, p, 4); return v; }
static inline double ldg(const u8 *p) { double v; memcpy(&v, p, 8); return v; }
static inline void stf(u8 *p, float v) { memcpy(p, &v, 4); }
static inline void stg(u8 *p, double v) { memcpy(p, &v, 8); }

/* Memory ordering (docs/recompiler.md, "Memory ordering"). The lifter emits `sld*`/`sst*` (shared) for every access
 * that is not provably thread-local (anything not based on rsp or gs:), and the plain `ld*`/`st*` above for the rest.
 *   default:      shared accesses are plain: ARM's weak model, fastest, wrong for lock-free code that relies on TSO.
 *   -DRT_TSO:     shared loads are acquire (LDAR/LDAPR) and shared stores release (STLR), which gives x86's
 *                 load-load, load-store and store-store ordering; a store may still pass a later load, as on x86.
 *   -DRT_TSO_ALL: every access, stack included (to measure what the thread-local test saves).
 * Misaligned accesses cannot be LDAR/STLR (alignment fault); they take a plain access plus a barrier. */
#if defined(RT_TSO) || defined(RT_TSO_ALL)
/* The barrier in front of a store that cannot be STLR. x86 asks for earlier loads and stores before a store; every
 * earlier shared load is an acquire (LDAPR, or a plain load with `dmb ishld` behind it) and every locked instruction
 * has acquire semantics, so only the store-store order is missing: `dmb ishst`, not the full `dmb ish` that a
 * release fence becomes. */
#if defined(__aarch64__)
#define RT_ORD_LD() __asm__ volatile("dmb ishld" ::: "memory")
#define RT_ORD_ST() __asm__ volatile("dmb ishst" ::: "memory")
#else
#define RT_ORD_LD() __atomic_thread_fence(__ATOMIC_ACQUIRE)
#define RT_ORD_ST() __atomic_thread_fence(__ATOMIC_RELEASE)
#endif
#define RT_ORD(T, N, BITS) \
  static inline T o_ld##BITS(const u8 *p) { \
    if (__builtin_expect(((uintptr_t)p & (N - 1)) == 0, 1)) return __atomic_load_n((const T *)p, __ATOMIC_ACQUIRE); \
    T v; memcpy(&v, p, N); __atomic_thread_fence(__ATOMIC_ACQUIRE); return v; } \
  static inline void o_st##BITS(u8 *p, u64 v) { \
    T t = (T)v; \
    if (__builtin_expect(((uintptr_t)p & (N - 1)) == 0, 1)) { __atomic_store_n((T *)p, t, __ATOMIC_RELEASE); return; } \
    RT_ORD_ST(); memcpy(p, &t, N); }
RT_ORD(u16, 2, 16) RT_ORD(u32, 4, 32) RT_ORD(u64, 8, 64)
static inline u8 o_ld8(const u8 *p) { return __atomic_load_n(p, __ATOMIC_ACQUIRE); }
static inline void o_st8(u8 *p, u64 v) { __atomic_store_n(p, (u8)v, __ATOMIC_RELEASE); }
/* 128-bit accesses have no LDAR/STLR: a barrier around the plain access. */
static inline X128 o_ld128(const u8 *p) { X128 v = ld128(p); __atomic_thread_fence(__ATOMIC_ACQUIRE); return v; }
static inline void o_st128(u8 *p, X128 v) { RT_ORD_ST(); st128(p, v); }
static inline float o_ldf(const u8 *p) { u32 v = o_ld32(p); float f; memcpy(&f, &v, 4); return f; }
static inline double o_ldg(const u8 *p) { u64 v = o_ld64(p); double f; memcpy(&f, &v, 8); return f; }
static inline void o_stf(u8 *p, float f) { u32 v; memcpy(&v, &f, 4); o_st32(p, v); }
static inline void o_stg(u8 *p, double f) { u64 v; memcpy(&v, &f, 8); o_st64(p, v); }
static inline X128 o_ldx8(const u8 *p) { X128 r; r.q[0] = r.q[1] = 0; r.b[0] = o_ld8(p); return r; }
static inline X128 o_ldx16(const u8 *p) { X128 r; r.q[0] = r.q[1] = 0; r.w[0] = o_ld16(p); return r; }
static inline X128 o_ldx32(const u8 *p) { X128 r; r.q[0] = r.q[1] = 0; r.d[0] = o_ld32(p); return r; }
static inline X128 o_ldx64(const u8 *p) { X128 r; r.q[0] = o_ld64(p); r.q[1] = 0; return r; }
#define sld8 o_ld8
#define sst8 o_st8
#define sld16 o_ld16
#define sld32 o_ld32
#define sld64 o_ld64
#define sst16 o_st16
#define sst32 o_st32
#define sst64 o_st64
#define sld128 o_ld128
#define sst128 o_st128
/* BAREMETAL_LIFT_TSO=relaxed (#745): the lifter makes a 128-bit access plain and puts a barrier only where x86
 * ordering needs one (crates/baremetal-recomp/src/tso_relaxed.rs). */
#define rld128 ld128
#define rst128 st128
#if defined(__aarch64__)
#define RT_FENCE_LD() __asm__ volatile("dmb ishld" ::: "memory")
#define RT_FENCE_ST() __asm__ volatile("dmb ishst" ::: "memory")
#else
#define RT_FENCE_LD() __atomic_thread_fence(__ATOMIC_SEQ_CST)
#define RT_FENCE_ST() __atomic_thread_fence(__ATOMIC_SEQ_CST)
#endif
#define sldf o_ldf
#define sldg o_ldg
#define sstf o_stf
#define sstg o_stg
#define sldx8 o_ldx8
#define sldx16 o_ldx16
#define sldx32 o_ldx32
#define sldx64 o_ldx64
#else
#define RT_ORD_LD() __asm__ volatile("" ::: "memory")
#define RT_ORD_ST() __asm__ volatile("" ::: "memory")
#define sld8 ld8
#define sst8 st8
#define sld16 ld16
#define sld32 ld32
#define sld64 ld64
#define sst16 st16
#define sst32 st32
#define sst64 st64
#define sld128 ld128
#define sst128 st128
#define rld128 ld128
#define rst128 st128
#define RT_FENCE_LD() __asm__ volatile("" ::: "memory")
#define RT_FENCE_ST() __asm__ volatile("" ::: "memory")
#define sldf ldf
#define sldg ldg
#define sstf stf
#define sstg stg
#define sldx8 ldx8
#define sldx16 ldx16
#define sldx32 ldx32
#define sldx64 ldx64
#endif

/* Access forms for what is known about one access. tools/lift-win/tighten.py writes them into a finished lift in the
 * place of `ld*`, `st*`, `sld*` and `sst*`; the lifter itself does not emit them. Each gives x86's order for its case
 * without the parts that case does not need:
 *   k_ld*        data of the image that is never written after loading (.rdata): a plain load.
 *   a_ld*, a_st* shared, and the address is a multiple of the size: LDAPR/STLR without the alignment test.
 *   t_ld*, t_st* the thread's own stack or TEB at a multiple of the size (rsp is a multiple of 8 at all times):
 *                plain, and under -DRT_TSO_ALL a_ld*, a_st*.
 *   p_ld*, p_st* the slot of a push, a pop, a return address or a register a function saves at its entry and
 *                restores before it returns. No other thread knows it: plain in every build. ps_*: the same, reached
 *                through a copy of rsp.
 *   y_ld128, y_st128 the first half of a 256-bit load and the second half of a 256-bit store. One barrier does for
 *                the pair: x86 gives no order between the halves of an access wider than 16 bytes, and the other
 *                half's barrier stands on the right side of both. yt_*: the same on the stack.
 * They are functions, defined before -DRT_TSO_ALL renames the plain accesses. */
RT_INL u8 k_ld8(const u8 *p) { return *p; }
RT_INL u16 k_ld16(const u8 *p) { return ld16(p); }
RT_INL u32 k_ld32(const u8 *p) { return ld32(p); }
RT_INL u64 k_ld64(const u8 *p) { return ld64(p); }
RT_INL X128 k_ld128(const u8 *p) { return ld128(p); }
RT_INL X128 k_ldx8(const u8 *p) { X128 r; r.q[0] = r.q[1] = 0; r.b[0] = *p; return r; }
RT_INL X128 k_ldx16(const u8 *p) { X128 r; r.q[0] = r.q[1] = 0; r.w[0] = ld16(p); return r; }
RT_INL X128 k_ldx32(const u8 *p) { X128 r; r.q[0] = r.q[1] = 0; r.d[0] = ld32(p); return r; }
RT_INL X128 k_ldx64(const u8 *p) { X128 r; r.q[1] = 0; r.q[0] = ld64(p); return r; }
RT_INL u64 p_ld64(const u8 *p) { return ld64(p); }
RT_INL void p_st64(u8 *p, u64 v) { st64(p, v); }
RT_INL X128 p_ld128(const u8 *p) { return ld128(p); }
RT_INL void p_st128(u8 *p, X128 v) { st128(p, v); }
RT_INL u64 ps_ld64(const u8 *p) { return ld64(p); }
RT_INL void ps_st64(u8 *p, u64 v) { st64(p, v); }
RT_INL X128 ps_ld128(const u8 *p) { return ld128(p); }
RT_INL void ps_st128(u8 *p, X128 v) { st128(p, v); }
RT_INL X128 y_ld128(const u8 *p) { return ld128(p); }
RT_INL void y_st128(u8 *p, X128 v) { st128(p, v); }
RT_INL X128 yt_ld128(const u8 *p) { return ld128(p); }
RT_INL void yt_st128(u8 *p, X128 v) { st128(p, v); }
/*   n_ld*, n_st* no order at all, for a function on one of tighten.py's lists: its stack is seen by no other thread, or
 *                all it touches is data that threads hand over with an ordered access elsewhere. nt_*, ns_*, na_* are
 *                the same; the letter says which form stood there. */
RT_INL void n_st8(u8 *p, u64 v) { *p = (u8)v; }
RT_INL void n_st16(u8 *p, u64 v) { st16(p, v); }
RT_INL void n_st32(u8 *p, u64 v) { st32(p, v); }
RT_INL void n_st64(u8 *p, u64 v) { st64(p, v); }
RT_INL void n_st128(u8 *p, X128 v) { st128(p, v); }
#define n_ld8 k_ld8
#define n_ld16 k_ld16
#define n_ld32 k_ld32
#define n_ld64 k_ld64
#define n_ld128 k_ld128
#define n_ldx8 k_ldx8
#define n_ldx16 k_ldx16
#define n_ldx32 k_ldx32
#define n_ldx64 k_ldx64
#define nt_ld16 n_ld16
#define nt_ld32 n_ld32
#define nt_ld64 n_ld64
#define nt_ldx16 n_ldx16
#define nt_ldx32 n_ldx32
#define nt_ldx64 n_ldx64
#define nt_st16 n_st16
#define nt_st32 n_st32
#define nt_st64 n_st64
#define na_ld16 n_ld16
#define na_ld32 n_ld32
#define na_ld64 n_ld64
#define na_ldx16 n_ldx16
#define na_ldx32 n_ldx32
#define na_ldx64 n_ldx64
#define na_st16 n_st16
#define na_st32 n_st32
#define na_st64 n_st64
#define ns_ld8 n_ld8
#define ns_ld16 n_ld16
#define ns_ld32 n_ld32
#define ns_ld64 n_ld64
#define ns_ld128 n_ld128
#define ns_ldx8 n_ldx8
#define ns_ldx16 n_ldx16
#define ns_ldx32 n_ldx32
#define ns_ldx64 n_ldx64
#define ns_st8 n_st8
#define ns_st16 n_st16
#define ns_st32 n_st32
#define ns_st64 n_st64
#define ns_st128 n_st128
/* A block copy the lifter wrote with plain loads (rep movs, a masked load) is ordered before what follows. */
#if defined(RT_TSO) || defined(RT_TSO_ALL)
#define RT_BLOCK_LOADED() RT_ORD_LD()
#define RT_ACC(T, BITS) \
  RT_INL T a_ld##BITS(const u8 *p) { return __atomic_load_n((const T *)p, __ATOMIC_ACQUIRE); } \
  RT_INL void a_st##BITS(u8 *p, u64 v) { __atomic_store_n((T *)p, (T)v, __ATOMIC_RELEASE); }
#else
#define RT_BLOCK_LOADED() ((void)0)
#define RT_ACC(T, BITS) \
  RT_INL T a_ld##BITS(const u8 *p) { return ld##BITS(p); } \
  RT_INL void a_st##BITS(u8 *p, u64 v) { st##BITS(p, v); }
#endif
RT_ACC(u16, 16) RT_ACC(u32, 32) RT_ACC(u64, 64)
RT_INL X128 a_ldx16(const u8 *p) { X128 r; r.q[0] = r.q[1] = 0; r.w[0] = a_ld16(p); return r; }
RT_INL X128 a_ldx32(const u8 *p) { X128 r; r.q[0] = r.q[1] = 0; r.d[0] = a_ld32(p); return r; }
RT_INL X128 a_ldx64(const u8 *p) { X128 r; r.q[1] = 0; r.q[0] = a_ld64(p); return r; }
#ifdef RT_TSO_ALL
#define RT_ACT(BITS, T) \
  RT_INL T t_ld##BITS(const u8 *p) { return a_ld##BITS(p); } \
  RT_INL void t_st##BITS(u8 *p, u64 v) { a_st##BITS(p, v); }
RT_INL X128 t_ldx16(const u8 *p) { return a_ldx16(p); }
RT_INL X128 t_ldx32(const u8 *p) { return a_ldx32(p); }
RT_INL X128 t_ldx64(const u8 *p) { return a_ldx64(p); }
#else
#define RT_ACT(BITS, T) \
  RT_INL T t_ld##BITS(const u8 *p) { return ld##BITS(p); } \
  RT_INL void t_st##BITS(u8 *p, u64 v) { st##BITS(p, v); }
RT_INL X128 t_ldx16(const u8 *p) { return k_ldx16(p); }
RT_INL X128 t_ldx32(const u8 *p) { return k_ldx32(p); }
RT_INL X128 t_ldx64(const u8 *p) { return k_ldx64(p); }
#endif
RT_ACT(16, u16) RT_ACT(32, u32) RT_ACT(64, u64)
/* Registers a return does not store. RT_XHR: the upper half of ymm6-15, which the Windows ABI leaves undefined.
 * RT_KEPT: a register the function saved at its entry and restored; its place in the Cpu still holds that value. */
#define RT_XHR(n) ((void)0)
#define RT_KEPT(kind, n) ((void)0)

/* RT_LOCK_FENCE begin */
/* On x86 a locked instruction, and xchg with memory, is a full barrier: no later load of the thread passes its
 * store, also when a compare-exchange fails. The lifter writes them as sequentially consistent builtins, and
 * with LSE each is one arm64 instruction with acquire and release semantics (casal, swpal, ldaddal, ...). The
 * architecture orders that instruction's write before every later access of the thread; a compare-exchange
 * that fails writes nothing and is an acquire load only.
 *   -DRT_LOCK_FENCE: a full barrier (dmb ish) after every one of them, failed compare-exchanges included.
 * A build flag, not a lift option: the macros wrap the builtins the lifter emits, so no unit is lifted again.
 * tools/lift-win/recompile.py builds a lift this way and passes this block to lifts made before it existed. */
#if defined(RT_LOCK_FENCE) && !defined(RT_LOCKED)
#define RT_LOCKED(e) __extension__({ __typeof__(e) rt_locked_ = (e); __atomic_thread_fence(__ATOMIC_SEQ_CST); rt_locked_; })
#define __atomic_fetch_add(...) RT_LOCKED(__atomic_fetch_add(__VA_ARGS__))
#define __atomic_fetch_sub(...) RT_LOCKED(__atomic_fetch_sub(__VA_ARGS__))
#define __atomic_fetch_and(...) RT_LOCKED(__atomic_fetch_and(__VA_ARGS__))
#define __atomic_fetch_or(...) RT_LOCKED(__atomic_fetch_or(__VA_ARGS__))
#define __atomic_fetch_xor(...) RT_LOCKED(__atomic_fetch_xor(__VA_ARGS__))
#define __atomic_exchange_n(...) RT_LOCKED(__atomic_exchange_n(__VA_ARGS__))
#define __atomic_compare_exchange_n(...) RT_LOCKED(__atomic_compare_exchange_n(__VA_ARGS__))
#endif
/* RT_LOCK_FENCE end */

#define MASK(n) ((n) == 64 ? ~0ull : ((1ull << (n)) - 1))
static inline u64 sx(u64 v, int bits) { return (u64)((s64)(v << (64 - bits)) >> (64 - bits)); }

/* Always inlined: the kind is a constant at nearly every use, and inlined the switch below is one compare. Left to the
 * compiler's judgement, large functions called these out of line and kept the whole Fl in memory for it. */
RT_INL int fl_cf(const Fl *f) {
  switch (f->k) {
  case FK_ADD: return f->r < f->a;
  case FK_ADC: return f->c ? f->r <= f->a : f->r < f->a;
  case FK_SUB: return f->a < f->b;
  case FK_SBB: return f->c ? f->a <= f->b : f->a < f->b;
  case FK_LOGIC: return 0;
  default: return f->c & 1; /* RAW, INC, DEC keep CF in c */
  }
}
RT_INL int fl_zf(const Fl *f) { return f->k == FK_RAW ? (f->c >> 1) & 1 : f->r == 0; }
RT_INL int fl_sf(const Fl *f) { return f->k == FK_RAW ? (f->c >> 2) & 1 : (f->r >> (f->sz - 1)) & 1; }
RT_INL int fl_pf(const Fl *f) { return f->k == FK_RAW ? (f->c >> 4) & 1 : !__builtin_parityll(f->r & 0xff); }
RT_INL int fl_of(const Fl *f) {
  int s = f->sz - 1;
  switch (f->k) {
  case FK_ADD: case FK_ADC: return (((f->a ^ f->r) & (f->b ^ f->r)) >> s) & 1;
  case FK_SUB: case FK_SBB: return (((f->a ^ f->b) & (f->a ^ f->r)) >> s) & 1;
  case FK_INC: return f->r == (1ull << s);
  case FK_DEC: return f->r == (1ull << s) - 1;
  case FK_LOGIC: return 0;
  default: return (f->c >> 3) & 1;
  }
}
/* Explicit-flag state from a result and chosen CF/OF. */
RT_INL void fl_set_raw(Fl *f, int sz, u64 r, int cf, int of) {
  r &= MASK(sz);
  f->k = FK_RAW; f->sz = sz;
  f->c = (u64)cf | (r == 0) << 1 | (u64)((r >> (sz - 1)) & 1) << 2 | (u64)of << 3 | (u64)!__builtin_parityll(r & 0xff) << 4;
}
/* Rotates leave ZF/SF/PF alone. */
RT_INL void fl_set_cfof(Fl *f, int cf, int of) {
  u64 keep = (u64)fl_zf(f) << 1 | (u64)fl_sf(f) << 2 | (u64)fl_pf(f) << 4;
  f->k = FK_RAW; f->c = keep | (u64)cf | (u64)of << 3;
}
RT_INL void fl_set_ucomi(Fl *f, double a, double b) {
  int un = a != a || b != b;
  int cf = un || a < b, zf = un || a == b, pf = un;
  f->k = FK_RAW; f->c = (u64)cf | (u64)zf << 1 | (u64)pf << 4;
}

/* Update one flag, keep the rest. */
RT_INL void fl_set_flag(Fl *f, int bit, int v) {
  u64 c = (u64)fl_cf(f) | (u64)fl_zf(f) << 1 | (u64)fl_sf(f) << 2 | (u64)fl_of(f) << 3 | (u64)fl_pf(f) << 4;
  c = (c & ~(1ull << bit)) | (u64)(v != 0) << bit;
  f->k = FK_RAW; f->c = c;
}
#define fl_set_cf(f, v) fl_set_flag(f, 0, v)
#define fl_set_zf(f, v) fl_set_flag(f, 1, v)
#define fl_set_of(f, v) fl_set_flag(f, 3, v)
/* RFLAGS image (AF not modelled, IF set as in user mode) and back. */
static inline u64 fl_pack(const Fl *f) {
  return (u64)fl_cf(f) | 2 | (u64)fl_pf(f) << 2 | (u64)fl_zf(f) << 6 | (u64)fl_sf(f) << 7 | 0x200 | (u64)fl_of(f) << 11;
}
static inline void fl_unpack(Fl *f, u64 v) {
  f->k = FK_RAW; f->c = (v & 1) | (v >> 6 & 1) << 1 | (v >> 7 & 1) << 2 | (v >> 11 & 1) << 3 | (v >> 2 & 1) << 4;
}
static inline u64 pdep64(u64 src, u64 m) { u64 r = 0; for (u64 b = 1; m; b <<= 1) { u64 low = m & -m; if (src & b) r |= low; m &= m - 1; } return r; }
static inline u64 pext64(u64 src, u64 m) { u64 r = 0; for (u64 b = 1; m; b <<= 1) { u64 low = m & -m; if (src & low) r |= b; m &= m - 1; } return r; }
/* Host services for instructions the lifted code cannot do itself. */
void rt_cpuid(u32 leaf, u32 sub, u32 *a, u32 *b, u32 *c, u32 *d);
u64 rt_xgetbv(u32 index);
u64 rt_rdtsc(void);

/* x86 returns the negative "real indefinite" QNaN for invalid operations; ARM returns a positive one. */
/* Done on the bit patterns: LLVM treats every NaN as equivalent and would delete a float-typed fix-up.
 * -DRT_FPCR_AH (BAREMETAL_LIFT_FPCR_AH=1, #745): the runtime sets FPCR.AH (FEAT_AFP) while lifted code runs, so the
 * hardware gives the negative default NaN; only the first-operand NaN check below stays (one compare, cold branch).
 * -DRT_FPCR_AH_CHECK (=check) keeps them and reports a result they would change: lifted code that ran without AH. */
#ifdef RT_FPCR_AH
#define RT_FPCR_AH_BIT 2ull
static inline u64 rt_fpcr(void) { u64 v; __asm__ volatile("mrs %0, fpcr" : "=r"(v)); return v; }
static inline void rt_set_fpcr(u64 v) { __asm__ volatile("msr fpcr, %0" :: "r"(v) : "memory"); }
#endif
/* With AH the hardware propagates the first NaN operand of the instruction, but the compiler may commute an add or a
 * multiply. x86 returns the first source operand, quieted, when it is a NaN: rt_nan_first restores that order. */
#ifdef RT_FPCR_AH
static inline double rt_nan_first_d(double r, double a) {
  u64 br, ba; memcpy(&br, &r, 8); memcpy(&ba, &a, 8);
  if (__builtin_expect((ba << 1) > 0xFFE0000000000000ull, 0)) br = ba | 0x0008000000000000ull;
  memcpy(&r, &br, 8); return r;
}
static inline float rt_nan_first_f(float r, float a) {
  u32 br, ba; memcpy(&br, &r, 4); memcpy(&ba, &a, 4);
  if (__builtin_expect((ba << 1) > 0xFF000000u, 0)) br = ba | 0x00400000u;
  memcpy(&r, &br, 4); return r;
}
#endif
#if defined(RT_FPCR_AH) && !defined(RT_FPCR_AH_CHECK)
static inline double nanfix_d(double r, double a, double b) { (void)b; return rt_nan_first_d(r, a); }
static inline float nanfix_f(float r, float a, float b) { (void)b; return rt_nan_first_f(r, a); }
#else
#ifdef RT_FPCR_AH_CHECK
void rt_nanfix_mismatch(u64 got, u64 want);
#define RT_NANFIX(br, want) do { if ((br) != (want)) rt_nanfix_mismatch((br), (want)); (br) = (want); } while (0)
#else
#define RT_NANFIX(br, want) ((br) = (want))
#endif
#ifndef RT_FPCR_AH_CHECK
static RT_COLD double nanfix_d_nan(double r, double a, double b);
/* Late check: the fix-up below changes only a NaN result, so any other result goes back at once and the bit
 * logic runs on a cold branch. The value stays in its float register: no moves through general registers on the
 * operation's dependency chain. */
static inline double nanfix_d(double r, double a, double b) {
  if (__builtin_expect(r == r, 1)) return r;
  return nanfix_d_nan(r, a, b);
}
static RT_COLD double nanfix_d_nan(double r, double a, double b) {
  /* x86 (SSE/AVX): a NaN source gives the first source's NaN, quieted, whatever the other is. The hardware and the
   * compiler's operand order decide that otherwise (an add or multiply may be emitted commuted), so it is done here. */
  { u64 qa, qb; memcpy(&qa, &a, 8); memcpy(&qb, &b, 8);
    if ((qa << 1) > 0xFFE0000000000000ull) { qa |= 0x0008000000000000ull; memcpy(&r, &qa, 8); return r; }
    if ((qb << 1) > 0xFFE0000000000000ull) { qb |= 0x0008000000000000ull; memcpy(&r, &qb, 8); return r; } }
#else
static inline double nanfix_d(double r, double a, double b) {
#endif
  u64 br, ba, bb; memcpy(&br, &r, 8); memcpy(&ba, &a, 8); memcpy(&bb, &b, 8);
  if ((br << 1) > 0xFFE0000000000000ull && (ba << 1) <= 0xFFE0000000000000ull && (bb << 1) <= 0xFFE0000000000000ull) RT_NANFIX(br, 0xFFF8000000000000ull);
  memcpy(&r, &br, 8);
#ifdef RT_FPCR_AH_CHECK
  r = rt_nan_first_d(r, a);
#endif
  return r;
}
#ifndef RT_FPCR_AH_CHECK
static RT_COLD float nanfix_f_nan(float r, float a, float b);
static inline float nanfix_f(float r, float a, float b) {
  if (__builtin_expect(r == r, 1)) return r;
  return nanfix_f_nan(r, a, b);
}
static RT_COLD float nanfix_f_nan(float r, float a, float b) {
  { u32 qa, qb; memcpy(&qa, &a, 4); memcpy(&qb, &b, 4);
    if ((qa << 1) > 0xFF000000u) { qa |= 0x00400000u; memcpy(&r, &qa, 4); return r; }
    if ((qb << 1) > 0xFF000000u) { qb |= 0x00400000u; memcpy(&r, &qb, 4); return r; } }
#else
static inline float nanfix_f(float r, float a, float b) {
#endif
  u32 br, ba, bb; memcpy(&br, &r, 4); memcpy(&ba, &a, 4); memcpy(&bb, &b, 4);
  if ((br << 1) > 0xFF000000u && (ba << 1) <= 0xFF000000u && (bb << 1) <= 0xFF000000u) RT_NANFIX(br, 0xFFC00000u);
  memcpy(&r, &br, 4);
#ifdef RT_FPCR_AH_CHECK
  r = rt_nan_first_f(r, a);
#endif
  return r;
}
#endif

/* Out of range and NaN give the "integer indefinite" value. On arm64 fcvtzs saturates and gives 0 for a NaN, so a
 * 64-bit conversion that fits in 32 bits is the 32-bit result, and what is left is one compare for the NaN. */
#if defined(__aarch64__)
static inline s64 cvtt64(double v) { s64 r = vcvtd_s64_f64(v); return v < 9223372036854775808.0 ? r : INT64_MIN; }
static inline s32 cvtt32(double v) { s64 r = vcvtd_s64_f64(v); return (r == (s32)r) & (v == v) ? (s32)r : INT32_MIN; }
#else
static inline s64 cvtt64(double v) { return (v != v || v >= 9223372036854775808.0 || v < -9223372036854775808.0) ? INT64_MIN : (s64)v; }
static inline s32 cvtt32(double v) { return (v != v || v >= 2147483648.0 || v <= -2147483649.0) ? INT32_MIN : (s32)v; }
#endif

#define SPILL() do { c->r[0]=r0;c->r[1]=r1;c->r[2]=r2;c->r[3]=r3;c->r[4]=r4;c->r[5]=r5;c->r[6]=r6;c->r[7]=r7; \
  c->r[8]=r8;c->r[9]=r9;c->r[10]=r10;c->r[11]=r11;c->r[12]=r12;c->r[13]=r13;c->r[14]=r14;c->r[15]=r15; \
  c->x[0]=x0;c->x[1]=x1;c->x[2]=x2;c->x[3]=x3;c->x[4]=x4;c->x[5]=x5;c->x[6]=x6;c->x[7]=x7; \
  c->x[8]=x8;c->x[9]=x9;c->x[10]=x10;c->x[11]=x11;c->x[12]=x12;c->x[13]=x13;c->x[14]=x14;c->x[15]=x15; } while (0)
#define RELOAD() do { r0=c->r[0];r1=c->r[1];r2=c->r[2];r3=c->r[3];r4=c->r[4];r5=c->r[5];r6=c->r[6];r7=c->r[7]; \
  r8=c->r[8];r9=c->r[9];r10=c->r[10];r11=c->r[11];r12=c->r[12];r13=c->r[13];r14=c->r[14];r15=c->r[15]; \
  x0=c->x[0];x1=c->x[1];x2=c->x[2];x3=c->x[3];x4=c->x[4];x5=c->x[5];x6=c->x[6];x7=c->x[7]; \
  x8=c->x[8];x9=c->x[9];x10=c->x[10];x11=c->x[11];x12=c->x[12];x13=c->x[13];x14=c->x[14];x15=c->x[15]; } while (0)
/* Functions that touch ymm/VEX carry the upper halves too. */
#define SPILLY() do { SPILL(); \
  c->xh[0]=xh0;c->xh[1]=xh1;c->xh[2]=xh2;c->xh[3]=xh3;c->xh[4]=xh4;c->xh[5]=xh5;c->xh[6]=xh6;c->xh[7]=xh7; \
  c->xh[8]=xh8;c->xh[9]=xh9;c->xh[10]=xh10;c->xh[11]=xh11;c->xh[12]=xh12;c->xh[13]=xh13;c->xh[14]=xh14;c->xh[15]=xh15; } while (0)
#define RELOADY() do { RELOAD(); \
  xh0=c->xh[0];xh1=c->xh[1];xh2=c->xh[2];xh3=c->xh[3];xh4=c->xh[4];xh5=c->xh[5];xh6=c->xh[6];xh7=c->xh[7]; \
  xh8=c->xh[8];xh9=c->xh[9];xh10=c->xh[10];xh11=c->xh[11];xh12=c->xh[12];xh13=c->xh[13];xh14=c->xh[14];xh15=c->xh[15]; } while (0)
/* BAREMETAL_LIFT_ABI_SPILL (#745, saved_regs.rs): at a call, only what the Windows x64 ABI lets the callee read (rax,
 * rcx, rdx, rsp, rbp, r8-r11, xmm0-5; rbp for the unwinder's frame pointer), and back only what it may change. The
 * caller keeps rbx, rsi, rdi, r12-r15 and xmm6-15 in its locals; the ymm upper halves are all volatile. */
#define SPILL_CALL() do { c->r[0]=r0;c->r[1]=r1;c->r[2]=r2;c->r[4]=r4;c->r[5]=r5;c->r[8]=r8;c->r[9]=r9;c->r[10]=r10;c->r[11]=r11; \
  c->x[0]=x0;c->x[1]=x1;c->x[2]=x2;c->x[3]=x3;c->x[4]=x4;c->x[5]=x5; } while (0)
#define RELOAD_CALL() do { r0=c->r[0];r1=c->r[1];r2=c->r[2];r4=c->r[4];r8=c->r[8];r9=c->r[9];r10=c->r[10];r11=c->r[11]; \
  x0=c->x[0];x1=c->x[1];x2=c->x[2];x3=c->x[3];x4=c->x[4];x5=c->x[5]; } while (0)
#define SPILLY_CALL() do { SPILL_CALL(); \
  c->xh[0]=xh0;c->xh[1]=xh1;c->xh[2]=xh2;c->xh[3]=xh3;c->xh[4]=xh4;c->xh[5]=xh5; } while (0)
#define RELOADY_CALL() do { RELOAD_CALL(); \
  xh0=c->xh[0];xh1=c->xh[1];xh2=c->xh[2];xh3=c->xh[3];xh4=c->xh[4];xh5=c->xh[5]; } while (0)
/* BAREMETAL_LIFT_WRITE_SPILL=check (#745, write_spill.rs): a register the function never writes still equals its slot at a
 * spill; this compares, reports a difference (reg 0-15 r, 16-31 x, 32-47 xh) and stores the register as SPILL does. */
void rt_write_spill_mismatch(const char *fn, int reg);
#define RT_WS_CHECK(reg, slot, v) do { if (memcmp(&(slot), &(v), sizeof (v))) rt_write_spill_mismatch(__func__, (reg)); (slot) = (v); } while (0)
#define FUNC_PROLOGUE_Y() FUNC_PROLOGUE(); \
  X128 xh0=c->xh[0],xh1=c->xh[1],xh2=c->xh[2],xh3=c->xh[3],xh4=c->xh[4],xh5=c->xh[5],xh6=c->xh[6],xh7=c->xh[7], \
       xh8=c->xh[8],xh9=c->xh[9],xh10=c->xh[10],xh11=c->xh[11],xh12=c->xh[12],xh13=c->xh[13],xh14=c->xh[14],xh15=c->xh[15]
#define FUNC_PROLOGUE() \
  u64 r0=c->r[0],r1=c->r[1],r2=c->r[2],r3=c->r[3],r4=c->r[4],r5=c->r[5],r6=c->r[6],r7=c->r[7], \
      r8=c->r[8],r9=c->r[9],r10=c->r[10],r11=c->r[11],r12=c->r[12],r13=c->r[13],r14=c->r[14],r15=c->r[15]; \
  X128 x0=c->x[0],x1=c->x[1],x2=c->x[2],x3=c->x[3],x4=c->x[4],x5=c->x[5],x6=c->x[6],x7=c->x[7], \
       x8=c->x[8],x9=c->x[9],x10=c->x[10],x11=c->x[11],x12=c->x[12],x13=c->x[13],x14=c->x[14],x15=c->x[15]; \
  Fl F = {0}; (void)F

/* RT_PROBE begin */
/* An entry probe for a few lifted functions: their guest registers, and memory reached from them, written to stderr
 * (the run log). A build flag, not a lift option: tools/lift-win/probe.py compiles only the units that define the
 * listed functions again, with -DRT_PROBE, this block after `#include "rt.h"`, and RT_PROBE_ENTRY(rva) first in
 * each listed function (before its prologue). Every other function's code is unchanged.
 *   BAREMETAL_PROBE=<item>,<item>,...   unset: nothing is logged
 *     <rva>                     the guest registers at entry of f_<rva>, and [rsp] (the return address)
 *     <rva>:<expr>[:<len>]      also <len> bytes (default 8) at <expr>
 *     <expr> = <reg> then any of +<n>, -<n>, * (read the qword at the address so far: a pointer to follow)
 *     e.g. 7645f0:rcx+0x340:0x18,7645f0:rcx+0x350*:0x40   (the fields, then 0x40 bytes of the pointee)
 *   BAREMETAL_PROBE_HITS=<n>            hits logged per function (default 8)
 *   BAREMETAL_PROBE_WHEN=unreadable     log only the hits where an item's address cannot be read (a null pointer
 *                                       followed is logged as null and does not count): a function entered often,
 *                                       caught at the call that would fault
 * Memory is read through the kernel (mach_vm_read_overwrite), so an unmapped address is logged, not faulted on. */
#if defined(RT_PROBE) && !defined(RT_PROBE_DEFINED)
#define RT_PROBE_DEFINED 1
#if defined(__APPLE__)
extern unsigned int mach_task_self_;
extern int mach_vm_read_overwrite(unsigned int task, u64 address, u64 size, u64 data, u64 *outsize);
static int rt_probe_read(u64 a, void *buf, u64 n) {
  u64 got = 0;
  return a && mach_vm_read_overwrite(mach_task_self_, a, n, (u64)(uintptr_t)buf, &got) == 0 && got == n;
}
#elif defined(_WIN32)
__declspec(dllimport) void *__stdcall GetCurrentProcess(void);
__declspec(dllimport) int __stdcall ReadProcessMemory(void *, const void *, void *, size_t, size_t *);
static int rt_probe_read(u64 a, void *buf, u64 n) {
  size_t got = 0;
  return a && ReadProcessMemory(GetCurrentProcess(), (const void *)(uintptr_t)a, buf, (size_t)n, &got) && got == n;
}
#else
static int rt_probe_read(u64 a, void *buf, u64 n) { if (!a) return 0; memcpy(buf, (const void *)(uintptr_t)a, n); return 1; }
#endif
enum { RT_PROBE_ITEMS = 32, RT_PROBE_OPS = 8, RT_PROBE_LEN = 0x100 };
typedef struct { u64 rva; int reg; int nops; u32 len; s64 op[RT_PROBE_OPS]; char text[64]; } RtProbeItem;
static RtProbeItem rt_probe_item[RT_PROBE_ITEMS];
static int rt_probe_items, rt_probe_state;   /* state: 0 not read, 1 being read, 2 read */
static u32 rt_probe_limit = 8;
static int rt_probe_when_bad;                 /* BAREMETAL_PROBE_WHEN=unreadable */
static const char *const rt_probe_regs[16] = {"rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi",
                                              "r8", "r9", "r10", "r11", "r12", "r13", "r14", "r15"};
#define RT_PROBE_DEREF ((s64)0x7fffffffffffffffll)   /* an op that reads the qword at the address */
static void rt_probe_parse(const char *s) {
  while (s && *s && rt_probe_items < RT_PROBE_ITEMS) {
    while (*s == ',' || *s == ';' || *s == ' ') s++;
    if (!*s) break;
    RtProbeItem it; memset(&it, 0, sizeof it); it.reg = -1; it.len = 8;
    const char *start = s; char *e;
    it.rva = strtoull(s, &e, 16);
    int ok = e != s;
    s = e;
    if (ok && *s == ':') {
      s++;
      for (int r = 0; r < 16; r++) {
        size_t n = strlen(rt_probe_regs[r]);
        if (!strncmp(s, rt_probe_regs[r], n) && !(s[n] >= '0' && s[n] <= '9')) { it.reg = r; s += n; break; }
      }
      ok = it.reg >= 0;
      while (ok && (*s == '+' || *s == '-' || *s == '*') && it.nops < RT_PROBE_OPS) {
        if (*s == '*') { it.op[it.nops++] = RT_PROBE_DEREF; s++; continue; }
        int neg = *s++ == '-';
        u64 v = strtoull(s, &e, 0);
        ok = e != s; s = e;
        it.op[it.nops++] = neg ? -(s64)v : (s64)v;
      }
      if (ok && *s == ':') {
        u64 v = strtoull(s + 1, &e, 0);
        ok = e != s + 1 && v > 0; s = e;
        it.len = (u32)(v < RT_PROBE_LEN ? v : RT_PROBE_LEN);
      }
    }
    size_t tl = 0;
    while (start + tl < s && tl < sizeof it.text - 1) tl++;
    memcpy(it.text, start, tl);
    if (ok && (!*s || *s == ',' || *s == ';' || *s == ' ')) rt_probe_item[rt_probe_items++] = it;
    else {
      fprintf(stderr, "probe: BAREMETAL_PROBE: cannot read the item at \"%s\"\n", start);
      while (*s && *s != ',' && *s != ';' && *s != ' ') s++;
    }
  }
}
static int rt_probe_ready(void) {
  int s = __atomic_load_n(&rt_probe_state, __ATOMIC_ACQUIRE);
  if (s == 2) return 1;
  if (s != 0 || !__atomic_compare_exchange_n(&rt_probe_state, &s, 1, 0, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE)) return 0;
  rt_probe_parse(getenv("BAREMETAL_PROBE"));
  const char *h = getenv("BAREMETAL_PROBE_HITS");
  if (h && *h) rt_probe_limit = (u32)strtoul(h, 0, 0);
  const char *w = getenv("BAREMETAL_PROBE_WHEN");
  rt_probe_when_bad = w && !strcmp(w, "unreadable");
  if (w && *w && !rt_probe_when_bad) fprintf(stderr, "probe: BAREMETAL_PROBE_WHEN=%s is not known (unreadable)\n", w);
  __atomic_store_n(&rt_probe_state, 2, __ATOMIC_RELEASE);
  return 1;
}
static __attribute__((noinline, cold)) void rt_probe_hit(Cpu *c, u64 rva, u32 *hits) {
  if (!rt_probe_ready()) return;
  int named = 0;
  for (int i = 0; i < rt_probe_items; i++) named |= rt_probe_item[i].rva == rva;
  if (!named) return;
  if (!rt_probe_when_bad && __atomic_load_n(hits, __ATOMIC_RELAXED) >= rt_probe_limit) return;
  /* The items first: with BAREMETAL_PROBE_WHEN=unreadable a hit is logged only when one of them cannot be read. */
  char text[8192]; int k = 0, bad = 0;
#define RT_PROBE_PUT(...) do { if (k < (int)sizeof text) k += snprintf(text + k, sizeof text - k, __VA_ARGS__); } while (0)
  for (int i = 0; i < rt_probe_items; i++) {
    const RtProbeItem *it = &rt_probe_item[i];
    if (it->rva != rva || it->reg < 0) continue;
    RT_PROBE_PUT("probe:   %s", it->text);
    u64 a = c->r[it->reg]; int ok = 1;
    for (int j = 0; j < it->nops && ok; j++) {
      if (it->op[j] != RT_PROBE_DEREF) { a += (u64)it->op[j]; continue; }
      u64 p = 0;
      if (!rt_probe_read(a, &p, 8)) { RT_PROBE_PUT(" = unreadable at %#llx", (unsigned long long)a); ok = 0; bad |= a != 0; }
      else if (!p) { RT_PROBE_PUT(" = null (at %#llx)", (unsigned long long)a); ok = 0; }
      a = p;
    }
    if (ok) {
      u8 buf[RT_PROBE_LEN];
      RT_PROBE_PUT(" at %#llx", (unsigned long long)a);
      if (!rt_probe_read(a, buf, it->len)) { RT_PROBE_PUT(" unreadable"); bad |= a != 0; }
      else if (it->len % 8 == 0)
        for (u32 j = 0; j < it->len; j += 8) { u64 q; memcpy(&q, buf + j, 8); RT_PROBE_PUT(" %#llx", (unsigned long long)q); }
      else
        for (u32 j = 0; j < it->len; j++) RT_PROBE_PUT(" %02x", buf[j]);
    }
    RT_PROBE_PUT("\n");
  }
  if (k >= (int)sizeof text) { text[sizeof text - 2] = '\n'; text[sizeof text - 1] = 0; }
#undef RT_PROBE_PUT
  if (rt_probe_when_bad && !bad) return;
  u32 n = __atomic_fetch_add(hits, 1, __ATOMIC_RELAXED);
  if (n >= rt_probe_limit) return;
  char line[1024]; int m = 0;
#define RT_PROBE_PUT(...) do { if (m < (int)sizeof line) m += snprintf(line + m, sizeof line - m, __VA_ARGS__); } while (0)
  u64 ret = 0;
  RT_PROBE_PUT("probe: f_%llx hit %u of %u%s, cpu %p:", (unsigned long long)rva, n + 1, rt_probe_limit,
               rt_probe_when_bad ? " with an unreadable item" : "", (void *)c);
  for (int r = 0; r < 16; r++) RT_PROBE_PUT(" %s=%#llx", rt_probe_regs[r], (unsigned long long)c->r[r]);
  if (rt_probe_read(c->r[4], &ret, 8)) {
    u64 rel = ret - (u64)(uintptr_t)IMG;
    if (rel < 0x40000000ull) RT_PROBE_PUT(" [rsp]=image+%#llx", (unsigned long long)rel);
    else RT_PROBE_PUT(" [rsp]=%#llx", (unsigned long long)ret);
  } else RT_PROBE_PUT(" [rsp] unreadable");
  RT_PROBE_PUT("\n");
  if (m >= (int)sizeof line) { line[sizeof line - 2] = '\n'; line[sizeof line - 1] = 0; }
#undef RT_PROBE_PUT
  /* One write for the whole hit, so the lines of two threads do not interleave. */
  char all[sizeof line + sizeof text];
  size_t a = strlen(line), b = strlen(text);
  memcpy(all, line, a); memcpy(all + a, text, b + 1);
  fputs(all, stderr);
}
#define RT_PROBE_ENTRY(rva) do { static u32 rt_probe_hits_; rt_probe_hit(c, (rva), &rt_probe_hits_); } while (0)
#endif
/* RT_PROBE end */

/* `pad`: a landing pad of some function (a jump to it resumes in that function's frame), not a function start. */
typedef struct { u32 rva; RtFn fn; u32 pad; } RtEntry;
extern const RtEntry rt_table[];
extern const unsigned rt_table_n;
/* A lifted image built as a dylib of its own (rt_unit.c, beside the generated tables) hands the runtime this: the
 * variable that holds its IMG and its dispatch table. rt_image_add registers it for the image mapped at `base`
 * (size bytes, relocated) and sets its IMG; the runtime then dispatches into every registered image. */
typedef struct { u8 **img; const RtEntry *tab; const unsigned *n; } RtUnit;
void rt_image_add(u8 *base, u64 size, const RtUnit *unit);
/* The build of the image a unit was lifted from (`ImageId` in image.rs: COFF timestamp, SizeOfImage, a hash of the
 * headers). The lifter defines `rt_image_id` beside `rt_table`; the host refuses a unit whose id does not match the
 * headers of the image it is attached to. */
typedef struct { u32 timestamp, size_of_image; u64 header_hash; } RtImageId;
/* The base of the registered image whose lifted code contains the host instruction `pc`, or 0. */
u64 rt_image_of_pc(u64 pc);

/* Calls a lifted function by RVA with the Windows x64 convention (tests, host entry). */
static inline u64 rt_call_win64(u32 rva, u64 a, u64 b, u64 cc, u64 d, double da, double db, double dc, X128 *xmm0) {
  static _Alignas(16) u8 stack[1 << 20];
  Cpu c; memset(&c, 0, sizeof c);
  u64 top = (u64)(stack + sizeof stack) - 0x48; /* rsp = 8 mod 16 at entry, 32 bytes shadow above */
  st64((u8 *)top, 0);
  c.r[4] = top; c.r[1] = a; c.r[2] = b; c.r[8] = cc; c.r[9] = d;
  c.x[0].g[0] = da; c.x[1].g[0] = db; c.x[2].g[0] = dc;
#ifdef RT_FPCR_AH
  u64 fp = rt_fpcr(); rt_set_fpcr(fp | RT_FPCR_AH_BIT);
  rt_dispatch(&c, (u64)(IMG + rva));
  rt_set_fpcr(fp);
#else
  rt_dispatch(&c, (u64)(IMG + rva));
#endif
  if (xmm0) *xmm0 = c.x[0];
  return c.r[0];
}
