/* Roots for the title's garbage collector. gc_patch.py puts this text behind #include "rt.h" of the lifted units that
 * hold the two functions below, and the GC_* lines at its anchors. Numbers are guest addresses.
 *
 * The title's script machine has a collector that moves young objects. Native code may hold a pointer to one across an
 * allocation: a thread that lets the collector run writes down its stack (its rsp and the stack's upper end) and its
 * registers (setjmp) in its slot of GC_SLOT (f_3e1b0d0), and the collector pins every object that any word there points
 * to (f_845e20). On x86 a pointer in a preserved register is in the registers, or on the stack where a callee pushed it.
 *
 * A lift made with BAREMETAL_LIFT_ABI_SPILL does not have it there. A caller keeps its rbx, rsi, rdi and r12-r15 in C
 * locals over a call: in arm64 registers and on the host's stack, which the collector does not know. The callee pushes
 * what the Cpu held before. The object moves, its place is cleared, and the caller goes on with the old address.
 *
 *  1. GC_KEEP: the thread also keeps the words of its own host registers and host stack that can be pointers.
 *  2. GC_SCAN: the collector pins what they point to, by the title's own functions. A word that is no pointer costs what
 *     it costs on the guest's stack: at worst an object stays where it is until the next collection.
 *
 * No thread reads another's host stack, except the part that did not fit into GC_WORDS words. */
#define GC_SLOT H(0x1498c1da0ull)      /* the slots, 0x120 bytes each: end and start of the stack, registers, in use */
#define GC_SLOTS 32
#define GC_WORDS 8192

typedef struct {
  u64 n, rest, end;                    /* words kept; the part of the host stack that is not among them */
  u64 w[GC_WORDS];
} GcHost;
extern __attribute__((visibility("hidden"))) GcHost rt_gc_host[GC_SLOTS];

#ifdef GC_KEEP_UNIT
__attribute__((visibility("hidden"))) GcHost rt_gc_host[GC_SLOTS];
extern void *pthread_self(void);
extern void *pthread_get_stackaddr_np(void *);
extern unsigned long pthread_get_stacksize_np(void *);

static __attribute__((noinline)) void gc_keep(u64 slot) {
  u64 regs[18];                        /* x19-x28 and d8-d15: what a call preserves */
  __asm__ volatile("stp x19, x20, [%0]\n\tstp x21, x22, [%0, #16]\n\tstp x23, x24, [%0, #32]\n\tstp x25, x26, [%0, #48]\n\t"
                   "stp x27, x28, [%0, #64]\n\tstp d8, d9, [%0, #80]\n\tstp d10, d11, [%0, #96]\n\t"
                   "stp d12, d13, [%0, #112]\n\tstp d14, d15, [%0, #128]" : : "r"(regs) : "memory");
  if (slot >= GC_SLOTS) return;        /* the title has no more slots either */
  GcHost *h = &rt_gc_host[slot];
  void *me = pthread_self();
  const volatile u64 *p, *end = pthread_get_stackaddr_np(me);
  __asm__ volatile("mov %0, sp" : "=r"(p));
  if ((u64)end - (u64)p > pthread_get_stacksize_np(me)) p = end;    /* on another stack (a signal's): not to be read upwards */
  u64 n = 0;
  for (int i = 0; p == end && i < 18; i++) h->w[n++] = regs[i];
  for (; p < end && n < GC_WORDS; p++) {
    u64 v = *p;
    if (v >> 32 && !(v >> 47)) h->w[n++] = v;
  }
  h->n = n;
  h->rest = (u64)p;
  h->end = (u64)end;
}
/* Behind the title's setjmp, in front of the store that says the slot is in use. */
#define GC_KEEP() gc_keep((r3 - (u64)GC_SLOT) / 0x120)
#endif

#ifdef GC_SCAN_UNIT
/* Behind a call f(heap, start, end, r9 from the frame) for the registers of slot r15: the same call for what the thread
 * kept. The arguments on the stack are still there; the registers are the ones the title's own call may change. */
#define GC_SCAN(f, at, heap, frame) do { \
  GcHost *h_ = &rt_gc_host[(u32)r15 % GC_SLOTS]; \
  for (int i_ = (u32)r15 < GC_SLOTS ? 0 : 2; i_ < 2; i_++) { \
    u64 lo_ = i_ ? h_->rest : (u64)h_->w, hi_ = i_ ? h_->end : (u64)(h_->w + h_->n); \
    if (lo_ >= hi_) continue; \
    r1 = heap; r2 = lo_; r8 = hi_; r9 = t_ld64((u8*)(r4 + (u64)(s64)frame)); \
    r4 -= 8; p_st64((u8*)r4, (u64)H(at)); \
    c->r[0]=r0; c->r[1]=r1; c->r[2]=r2; c->r[4]=r4; c->r[5]=r5; c->r[8]=r8; c->r[9]=r9; f(c); RELOAD_CALL(); \
  } } while (0)
#endif
