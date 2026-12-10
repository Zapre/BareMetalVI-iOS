/* Test-only: the drivers call setvbuf(stdout, 0, _IOLBF, 0); the MSVC runtime treats a zero size as an
 * invalid parameter and stops the process. Give it a size. See README.md. */
#pragma once
#include_next <stdio.h>
static inline int win_compat_setvbuf(FILE *f, char *buf, int mode, size_t n) { return setvbuf(f, buf, mode, n ? n : 4096); }
#define setvbuf(f, buf, mode, n) win_compat_setvbuf(f, buf, mode, n)
