/* Test-only: dladdr finds nothing on this host (rt_trap then prints no symbol). See README.md. */
#pragma once
typedef struct { const char *dli_fname; void *dli_fbase; const char *dli_sname; void *dli_saddr; } Dl_info;
static inline int dladdr(const void *addr, Dl_info *info) { (void)addr; (void)info; return 0; }
