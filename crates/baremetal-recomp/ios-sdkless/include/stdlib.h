/* Minimal <stdlib.h> for SDK-less arm64 Darwin builds of the lifted code (see ../README.md). */
#pragma once
#include <stddef.h>
void *malloc(size_t);
void *calloc(size_t, size_t);
void *realloc(void *, size_t);
void free(void *);
_Noreturn void abort(void);
_Noreturn void exit(int);
char *getenv(const char *);
int atoi(const char *);
long strtol(const char *, char **, int);
unsigned long long strtoull(const char *, char **, int);
