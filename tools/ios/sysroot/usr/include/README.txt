Hand-written C library declarations for building C code for arm64 iOS without Apple's SDK
(clang --target=arm64-apple-ios17.0 -isysroot tools/ios/sysroot). Only what our builds use is
declared: the functions exist in the phone's libSystem and are bound at load time through the .tbd
link stubs. Nothing here is copied from Apple's headers. stdint.h, stddef.h, stdarg.h, stdbool.h,
limits.h, float.h and arm_neon.h come from clang itself.
