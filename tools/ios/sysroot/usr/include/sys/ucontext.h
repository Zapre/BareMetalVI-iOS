/* Minimal <sys/ucontext.h> for SDK-less arm64 iOS builds (layouts asserted below; see ../README.txt):
 * the signal context of an arm64 thread, as the kernel lays it out. */
#pragma once
#include <stdint.h>
#include <stddef.h>
#include <signal.h>
struct __darwin_arm_exception_state64 { uint64_t __far; uint32_t __esr, __exception; };
struct __darwin_arm_thread_state64 { uint64_t __x[29], __fp, __lr, __sp, __pc; uint32_t __cpsr, __pad; };
struct __darwin_arm_neon_state64 { __uint128_t __v[32]; uint32_t __fpsr, __fpcr; };
struct __darwin_mcontext64 {
  struct __darwin_arm_exception_state64 __es;
  struct __darwin_arm_thread_state64 __ss;
  struct __darwin_arm_neon_state64 __ns;
};
typedef struct __darwin_mcontext64 *mcontext_t;
struct __darwin_sigaltstack { void *ss_sp; size_t ss_size; int ss_flags; };
typedef struct __darwin_sigaltstack stack_t;
typedef struct __darwin_ucontext {
  int uc_onstack;
  sigset_t uc_sigmask;
  struct __darwin_sigaltstack uc_stack;
  struct __darwin_ucontext *uc_link;
  size_t uc_mcsize;
  struct __darwin_mcontext64 *uc_mcontext;
} ucontext_t;
_Static_assert(sizeof(struct __darwin_arm_thread_state64) == 272, "arm64 thread state");
_Static_assert(offsetof(struct __darwin_arm_thread_state64, __sp) == 248, "arm64 thread state sp");
_Static_assert(offsetof(struct __darwin_arm_thread_state64, __pc) == 256, "arm64 thread state pc");
_Static_assert(offsetof(struct __darwin_mcontext64, __ss) == 16, "mcontext thread state");
_Static_assert(offsetof(ucontext_t, uc_mcontext) == 48, "ucontext mcontext pointer");
