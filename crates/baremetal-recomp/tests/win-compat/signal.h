/* Test-only: enough of POSIX signals for rt_host.c to compile; no handler is ever installed, so tests that
 * need faults delivered into lifted code do not run on this host (see README.md). */
#pragma once
#include_next <signal.h>
#include <stdint.h>
#ifndef SIGTRAP
#define SIGTRAP 5
#endif
#ifndef SIGBUS
#define SIGBUS 10
#endif
#define SA_SIGINFO 0x40
typedef uint32_t sigset_t;
typedef struct { int si_signo, si_errno, si_code; void *si_addr; } siginfo_t;
struct sigaction {
  void (*sa_sigaction)(int, siginfo_t *, void *);
  sigset_t sa_mask;
  int sa_flags;
};
#define sigemptyset(set) (*(set) = 0, 0)
static inline int sigaction(int sig, const struct sigaction *act, struct sigaction *old) { (void)sig; (void)act; (void)old; return 0; }
