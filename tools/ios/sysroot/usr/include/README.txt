Hand-written C library declarations for building C code for arm64 iOS without Apple's SDK
(clang --target=arm64-apple-ios17.0 -isysroot tools/ios/sysroot). Only what our builds use is
declared: the functions exist in the phone's libSystem and are bound at load time through the .tbd
link stubs. Nothing here is copied from Apple's headers. stdint.h, stddef.h, stdarg.h, stdbool.h,
limits.h, float.h and arm_neon.h come from clang itself.

setjmp.h, pthread.h, time.h, signal.h, dlfcn.h, sys/mman.h and sys/ucontext.h came from the lifter's set
(formerly crates/baremetal-recomp/ios-sdkless/include): what the lifted code and its runtime (rt.h,
rt_host.c) need. Where a struct layout matters to them it is checked by _Static_assert in the header:
jmp_buf 192 bytes, pthread_mutex_t 64, struct sigaction 16, siginfo_t 104, the arm64 thread state 272
with __sp at 248 and __pc at 256, mcontext with __ss at 16.
sys/sysctl.h declares sysctlbyname alone: a runtime built with BAREMETAL_LIFT_FPCR_AH asks the system for
hw.optional.arm.FEAT_AFP.
TargetConditionals.h says "an iPhone, not a Mac": libdeflate (crates/baremetal-inflate) asks.
