/* Test-only: the mmap the harness and runtime use, over VirtualAlloc (see ../README.md). */
#pragma once
#include <stddef.h>
#define PROT_READ 1
#define PROT_WRITE 2
#define PROT_EXEC 4
#define MAP_PRIVATE 2
#define MAP_ANON 0x1000
#define MAP_FAILED ((void *)-1)
__declspec(dllimport) void *__stdcall VirtualAlloc(void *, size_t, unsigned long, unsigned long);
static inline void *mmap(void *addr, size_t n, int prot, int flags, int fd, long long off) {
  (void)flags; (void)fd; (void)off;
  void *p = VirtualAlloc(addr, n, 0x3000 /* MEM_COMMIT | MEM_RESERVE */, (prot & PROT_EXEC) ? 0x40 /* RWX */ : 0x04 /* RW */);
  return p ? p : MAP_FAILED;
}
