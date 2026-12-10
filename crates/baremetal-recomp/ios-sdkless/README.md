# Building the lifted code for iOS with no Apple SDK

`include/` holds the declarations `src/rt.h`, `src/rt_vec.h` and `src/rt_host.c` need from the C library,
written by hand for the arm64 Darwin ABI (iOS and macOS share it). They are our own minimal
declarations of public, stable interfaces (names, constants, struct layouts), not copies of SDK
headers: only what the runtime uses is declared. `stdint.h`, `stddef.h`, `stdarg.h` and `arm_neon.h`
come from clang itself.

Used by `tools/lift-win/lift_win.py`: `clang --target=arm64-apple-ios17.0 -isystem <this>/include ...`.
A build with the real SDK does not need this folder and must not have it on the include path.

Layouts that matter (checked by `_Static_assert` in the headers): `jmp_buf` 192 bytes,
`pthread_mutex_t` 64 bytes, `struct sigaction` 16 bytes, `siginfo_t` 104 bytes, the arm64 thread
state 272 bytes with `__sp` at 248 and `__pc` at 256, `mcontext` with `__ss` at 16.
