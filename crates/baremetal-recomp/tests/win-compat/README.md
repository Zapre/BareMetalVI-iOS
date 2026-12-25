# Running the differential tests on an x86-64 Windows host

On a Mac the tests compare the lifted code (arm64) with the original bytes run under Rosetta 2. On an
x86-64 Windows PC the same snippets can be compared with the real CPU: both flavours are built with clang
for `x86_64-pc-windows-msvc`, the "original" one executes the assembled bytes, the "lifted" one is the C
the lifter wrote. That checks the lifter's semantics against hardware (no emulator in between) and covers
instructions Rosetta cannot run; it does not exercise the arm64-only paths (`RT_NEON_HELPERS`, the TSO
accessors' instructions), which the Mac and the on-device runs cover.

This folder gives `rt_host.c` and `harness.h` the few POSIX pieces they use, as thin wrappers over Win32
(`-isystem tests/win-compat`), and `win_compat.c` supplies the 128-bit division helpers that compiler-rt
would (the MSVC runtime has none). Test-only; nothing here is part of a lift.

    set BAREMETAL_TEST_CLANG=C:\Program Files\LLVM\bin\clang.exe      (any clang 17+; needs the MSVC linker)
    cargo test -p baremetal-recomp --test diff --test diff_vex --test diff_bits --test diff_legacy --test kat

`e2e`, `litmus` and `neon_helpers` stay Mac-only (a gnullvm DLL build, ARM memory ordering, NEON).
