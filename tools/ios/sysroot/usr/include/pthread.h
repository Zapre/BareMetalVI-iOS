/* Minimal <pthread.h> for SDK-less arm64 iOS builds (layouts asserted below; see README.txt). */
#pragma once
#include <stdint.h>
#include <stddef.h>
typedef struct _opaque_pthread_t *pthread_t;
typedef struct { long __sig; char __opaque[56]; } pthread_mutex_t;
typedef struct { long __sig; char __opaque[8]; } pthread_mutexattr_t;
typedef struct { long __sig; char __opaque[56]; } pthread_attr_t;
typedef unsigned long pthread_key_t;
#define PTHREAD_MUTEX_INITIALIZER { 0x32AAABA7, { 0 } }
_Static_assert(sizeof(pthread_mutex_t) == 64, "arm64 Darwin pthread_mutex_t");
int pthread_mutex_init(pthread_mutex_t *, const pthread_mutexattr_t *);
int pthread_mutex_lock(pthread_mutex_t *);
int pthread_mutex_trylock(pthread_mutex_t *);
int pthread_mutex_unlock(pthread_mutex_t *);
int pthread_mutex_destroy(pthread_mutex_t *);
pthread_t pthread_self(void);
int pthread_threadid_np(pthread_t, uint64_t *);
int pthread_create(pthread_t *, const pthread_attr_t *, void *(*)(void *), void *);
int pthread_join(pthread_t, void **);
int pthread_key_create(pthread_key_t *, void (*)(void *));
void *pthread_getspecific(pthread_key_t);
int pthread_setspecific(pthread_key_t, const void *);
