/* Test-only: the pthread pieces rt_host.c uses, over Win32 (see README.md). */
#pragma once
#include <stdint.h>
typedef void *pthread_t;
typedef struct { void *srw; } pthread_mutex_t;
#define PTHREAD_MUTEX_INITIALIZER { 0 }
__declspec(dllimport) void __stdcall AcquireSRWLockExclusive(void *);
__declspec(dllimport) void __stdcall ReleaseSRWLockExclusive(void *);
__declspec(dllimport) unsigned long __stdcall GetCurrentThreadId(void);
static inline int pthread_mutex_lock(pthread_mutex_t *m) { AcquireSRWLockExclusive(m); return 0; }
static inline int pthread_mutex_unlock(pthread_mutex_t *m) { ReleaseSRWLockExclusive(m); return 0; }
static inline int pthread_threadid_np(pthread_t t, uint64_t *id) { (void)t; *id = GetCurrentThreadId(); return 0; }
