/* Minimal <setjmp.h> for SDK-less arm64 iOS builds (layouts asserted below; see README.txt).
 * arm64 Darwin: a jmp_buf is 48 ints (x19-x28, fp, lr, sp, d8-d15, signal state). */
#pragma once
typedef int jmp_buf[48];
typedef int sigjmp_buf[49];
int setjmp(jmp_buf) __attribute__((returns_twice));
int _setjmp(jmp_buf) __attribute__((returns_twice));
int sigsetjmp(sigjmp_buf, int) __attribute__((returns_twice));
_Noreturn void longjmp(jmp_buf, int);
_Noreturn void _longjmp(jmp_buf, int);
_Noreturn void siglongjmp(sigjmp_buf, int);
_Static_assert(sizeof(jmp_buf) == 192, "arm64 Darwin jmp_buf");
