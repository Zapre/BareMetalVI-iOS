#pragma once
#include <stdarg.h>
#include <stddef.h>
#ifdef __cplusplus
extern "C" {
#endif
typedef struct __sFILE FILE;
extern FILE* __stdinp;
extern FILE* __stdoutp;
extern FILE* __stderrp;
#define stdin __stdinp
#define stdout __stdoutp
#define stderr __stderrp
#define EOF (-1)
#define SEEK_SET 0
#define SEEK_CUR 1
#define SEEK_END 2
int printf(const char* fmt, ...) __attribute__((format(printf, 1, 2)));
int fprintf(FILE* f, const char* fmt, ...) __attribute__((format(printf, 2, 3)));
int snprintf(char* s, size_t n, const char* fmt, ...) __attribute__((format(printf, 3, 4)));
int vsnprintf(char* s, size_t n, const char* fmt, va_list ap);
int vfprintf(FILE* f, const char* fmt, va_list ap);
int puts(const char* s);
int fputs(const char* s, FILE* f);
int fputc(int c, FILE* f);
FILE* fopen(const char* path, const char* mode);
int fclose(FILE* f);
int fflush(FILE* f);
size_t fread(void* p, size_t size, size_t count, FILE* f);
size_t fwrite(const void* p, size_t size, size_t count, FILE* f);
int fseek(FILE* f, long off, int whence);
long ftell(FILE* f);
#ifdef __cplusplus
}
#endif
