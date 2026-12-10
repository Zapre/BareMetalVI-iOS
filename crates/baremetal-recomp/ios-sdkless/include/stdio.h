/* Minimal <stdio.h> for SDK-less arm64 Darwin builds of the lifted code (see ../README.md). */
#pragma once
#include <stddef.h>
#include <stdarg.h>
typedef struct __sFILE FILE;
extern FILE *__stdinp, *__stdoutp, *__stderrp;
#define stdin __stdinp
#define stdout __stdoutp
#define stderr __stderrp
int printf(const char *, ...) __attribute__((format(printf, 1, 2)));
int fprintf(FILE *, const char *, ...) __attribute__((format(printf, 2, 3)));
int snprintf(char *, size_t, const char *, ...) __attribute__((format(printf, 3, 4)));
int vfprintf(FILE *, const char *, va_list);
int vsnprintf(char *, size_t, const char *, va_list);
int fputs(const char *, FILE *);
int fputc(int, FILE *);
int puts(const char *);
int fflush(FILE *);
size_t fwrite(const void *, size_t, size_t, FILE *);
