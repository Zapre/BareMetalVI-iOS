/* Test-only: the fields of the arm64 signal context that rt_host.c names, so it compiles; never used on
 * this host (see ../README.md). */
#pragma once
#include <stdint.h>
struct win_compat_mcontext {
  struct { uint64_t __far; uint32_t __esr, __exception; } __es;
  struct { uint64_t __x[29], __fp, __lr, __sp, __pc; uint32_t __cpsr, __pad; } __ss;
};
typedef struct { struct win_compat_mcontext *uc_mcontext; } ucontext_t;
