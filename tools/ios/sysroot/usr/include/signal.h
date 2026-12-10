/* Minimal <signal.h> for SDK-less arm64 iOS builds (layouts asserted below; see README.txt). */
#pragma once
#include <stdint.h>
#include <stddef.h>
#define SIGILL 4
#define SIGTRAP 5
#define SIGABRT 6
#define SIGFPE 8
#define SIGBUS 10
#define SIGSEGV 11
#define SA_ONSTACK 0x0001
#define SA_RESTART 0x0002
#define SA_NODEFER 0x0010
#define SA_SIGINFO 0x0040
#define SIG_DFL ((void (*)(int))0)
#define SIG_IGN ((void (*)(int))1)
typedef uint32_t sigset_t;
typedef int pid_t;
typedef uint32_t uid_t;
union sigval { int sival_int; void *sival_ptr; };
typedef struct __siginfo {
  int si_signo, si_errno, si_code;
  pid_t si_pid;
  uid_t si_uid;
  int si_status;
  void *si_addr;
  union sigval si_value;
  long si_band;
  unsigned long __pad[7];
} siginfo_t;
struct sigaction {
  union {
    void (*__sa_handler)(int);
    void (*__sa_sigaction)(int, siginfo_t *, void *);
  } __sigaction_u;
  sigset_t sa_mask;
  int sa_flags;
};
#define sa_handler __sigaction_u.__sa_handler
#define sa_sigaction __sigaction_u.__sa_sigaction
#define sigemptyset(set) (*(set) = 0, 0)
#define sigfillset(set) (*(set) = ~(sigset_t)0, 0)
#define sigaddset(set, signo) (*(set) |= 1u << ((signo) - 1), 0)
int sigaction(int, const struct sigaction *, struct sigaction *);
int raise(int);
_Static_assert(sizeof(siginfo_t) == 104, "arm64 Darwin siginfo_t");
_Static_assert(sizeof(struct sigaction) == 16, "arm64 Darwin struct sigaction");
