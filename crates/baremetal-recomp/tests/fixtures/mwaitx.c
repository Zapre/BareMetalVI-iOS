/* rt_monitorx / rt_mwaitx (rt_host.c), as lifted monitorx and mwaitx call them: mwaitx returns at once when nothing is
 * armed or the word already changed, parks until its timer ends (at most 1 ms) when the word stays, returns when
 * another thread changes the word, and watches the aligned 8-byte word. Prints one line per case; exits 1 on any
 * failure. Built with rt_host.c by tests/mwaitx.rs. */
#define IMAGE_BASE 0x140000000ull
#include "rt.h"
#include <stdio.h>
#include <time.h>
#ifdef _WIN32
#include <process.h>
#else
#include <pthread.h>
#endif

/* The table a lifted unit would define; this test has no lifted code. */
const RtEntry rt_table[1];
const unsigned rt_table_n = 0;

void rt_monitorx(u64 addr);
void rt_mwaitx(u32 ecx, u32 ebx);

static int fails;
static u64 now(void) { return clock_gettime_nsec_np(CLOCK_UPTIME_RAW); }
static void expect(int ok, const char *what, u64 ns) {
  printf("%s %s (%llu ns)\n", ok ? "ok" : "FAIL", what, (unsigned long long)ns);
  if (!ok) fails++;
}

static volatile u64 word __attribute__((aligned(64)));
static volatile u64 delay_ns;
static int started, go; /* the writer runs before the wait starts: no thread start inside the timed part */
#ifdef _WIN32
static unsigned __stdcall writer(void *arg) {
#else
static void *writer(void *arg) {
#endif
  (void)arg;
  __atomic_store_n(&started, 1, __ATOMIC_RELEASE);
  while (!__atomic_load_n(&go, __ATOMIC_ACQUIRE)) {}
  u64 t = now() + delay_ns;
  while (now() < t) {}
  __atomic_store_n(&word, 99, __ATOMIC_RELEASE);
  return 0;
}
static void start_writer(u64 ns) {
  delay_ns = ns;
#ifdef _WIN32
  _beginthreadex(0, 0, writer, 0, 0, 0);
#else
  pthread_t t;
  pthread_create(&t, 0, writer, 0);
  pthread_detach(t);
#endif
}

int main(void) {
  u64 t;
  /* Nothing armed: no wait. */
  t = now(); rt_mwaitx(2, 500000); t = now() - t;
  expect(t < 400000, "mwaitx without monitorx returns at once", t);

  /* The word changed after monitorx: no wait. */
  word = 1; rt_monitorx((u64)&word); word = 2;
  t = now(); rt_mwaitx(2, 500000); t = now() - t;
  expect(t < 400000, "a word that changed before mwaitx returns at once", t);

  /* The timer: 300 us, and a timer past the cap waits the cap (1 ms), and no timer waits the cap. */
  word = 3; rt_monitorx((u64)&word);
  t = now(); rt_mwaitx(2, 300000); t = now() - t;
  expect(t >= 300000 && t < 50000000, "the timer (300 us) runs out with the word unchanged", t);
  rt_monitorx((u64)&word);
  t = now(); rt_mwaitx(2, 4000000000u); t = now() - t;
  expect(t >= 1000000 && t < 50000000, "a timer past 1 ms waits 1 ms", t);
  rt_monitorx((u64)&word);
  t = now(); rt_mwaitx(0, 0); t = now() - t;
  expect(t >= 1000000 && t < 50000000, "no timer (ecx bit 1 clear) waits 1 ms", t);

  /* One wait per monitorx. */
  t = now(); rt_mwaitx(2, 500000); t = now() - t;
  expect(t < 400000, "a second mwaitx without monitorx returns at once", t);

  /* Another thread changes the word: the wait ends before its timer. */
  word = 4;
  start_writer(200000);
  while (!__atomic_load_n(&started, __ATOMIC_ACQUIRE)) {}
  rt_monitorx((u64)&word);
  __atomic_store_n(&go, 1, __ATOMIC_RELEASE);
  t = now(); rt_mwaitx(0, 0); t = now() - t;
  expect(__atomic_load_n(&word, __ATOMIC_ACQUIRE) == 99 && t < 1000000, "a store by another thread ends the wait", t);

  /* An unaligned address watches its aligned word. */
  word = 5; rt_monitorx((u64)&word + 3); word = 6;
  t = now(); rt_mwaitx(2, 500000); t = now() - t;
  expect(t < 400000, "monitorx of an unaligned address watches the aligned word", t);

  printf("failures %d\n", fails);
  return fails ? 1 : 0;
}
