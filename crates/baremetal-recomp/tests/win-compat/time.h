/* Test-only: clock_gettime_nsec_np over the performance counter (see README.md). */
#pragma once
#include_next <time.h>
#include <stdint.h>
#define CLOCK_UPTIME_RAW 8
__declspec(dllimport) int __stdcall QueryPerformanceCounter(long long *);
__declspec(dllimport) int __stdcall QueryPerformanceFrequency(long long *);
static inline uint64_t clock_gettime_nsec_np(int clock) {
  (void)clock;
  long long t, f;
  QueryPerformanceCounter(&t); QueryPerformanceFrequency(&f);
  return (uint64_t)(t / f) * 1000000000ull + (uint64_t)(t % f) * 1000000000ull / (uint64_t)f;
}
