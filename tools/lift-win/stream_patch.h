/* Our changes to the title's streaming thread. stream_patch.py puts this text behind #include "rt.h" of the lifted
 * units that hold the thread's functions, and the SB_* lines below at its anchors. Numbers are guest addresses and
 * field offsets; m is the streaming manager.
 *
 * The title's loop (f_2592c50) sleeps on the manager's event only while no item waits for memory (states 2, 7 and 14).
 * While one does, it starts again at once, and with the streaming budget used up it repeats the same refused requests
 * and the same walk over all groups hundreds of times per frame.
 *
 *  1. SB_REQUEST: a request that must end refused is refused before its first range is mapped. The title maps the
 *     ranges that still fit, meets one that does not, and unmaps them again, in every pass.
 *  2. SB_IDLE: a pass that changed nothing waits, in steps of 1 ms, until something changed that lets a request go on.
 *     The manager's own event ends the wait at once, and a whole pass follows it.
 *  3. SB_WALK, SB_SCAN: the two walks over the groups skip the groups they would leave as they are without calls.
 *
 * BAREMETAL_STREAM_WAIT_MS=<n> is the longest wait of one pass (at most 16; 4 is what it was made for). Unset or 0
 * leaves out 1 and 2: the title's own loop. 3 gives the same result as the title's walks and is always on. */
#define SB_USE H(0x1498d26d8ull)       /* u64: streaming memory in use */
#define SB_BUDGET H(0x149c3e060ull)    /* u64: its limit */
#define SB_STARVED H(0x1498d26d0ull)   /* u8: a request was refused; the frame thread reads and clears it */
#define SB_NEW_GROUPS H(0x1498cc270ull) /* u16: head of the list of new groups, 0xffff when empty */
#define SB_GROUPS H(0x1498cc230ull)    /* u64: the array of group pointers */
#define SB_LIMITS H(0x146c392e8ull)    /* u8: how the groups' levels are limited */
#define SB_WAIT_IMPORT H(0x146793b20ull) /* import slot of WaitForSingleObject */
#define SB_COUNT(m, s) sld64((u8 *)(m) + 0x248 + 0x18 * (s)) /* items in state s after the last pass */

typedef struct {
  /* Added to by other threads. */
  u64 reads;                           /* finished reads */
  /* The streaming thread's own: this pass. */
  u64 changes;                         /* state changes of items, all passes */
  u64 top_changes, top_reads, top_marks[2];
  u64 need;                            /* the smallest free budget that one of the refused requests could use */
  u32 refused, other, pools;           /* refused for the budget; failed for another reason; both pool passes ran */
  s32 wait_ms;                         /* the setting; -1 before it is read */
  /* Totals, for a debugger or a memory reader. */
  u64 passes, early, waits, steps, by_event, by_change;
} StreamPatch;
extern __attribute__((visibility("hidden"))) StreamPatch rt_stream_patch;
#define SBP rt_stream_patch

#ifdef SB_PASS_UNIT
extern char *getenv(const char *);
__attribute__((visibility("hidden"))) StreamPatch rt_stream_patch = {.wait_ms = -1};

/* The start of a pass. The pool passes that follow see every object marked before these reads. */
static __attribute__((noinline)) void sb_top(u64 m) {
  if (SBP.wait_ms < 0) {
    const char *s = getenv("BAREMETAL_STREAM_WAIT_MS");
    int n = 0;
    for (; s && *s >= '0' && *s <= '9' && n < 16; s++) n = n * 10 + (*s - '0');
    SBP.wait_ms = n > 16 ? 16 : n;
  }
  SBP.passes++;
  SBP.top_marks[0] = sld64((u8 *)m + 0xa8);
  SBP.top_marks[1] = sld64((u8 *)m + 0x140);
  SBP.top_reads = __atomic_load_n(&SBP.reads, __ATOMIC_ACQUIRE);
  SBP.top_changes = SBP.changes;
  SBP.need = ~0ull;
  SBP.refused = SBP.other = SBP.pools = 0;
}

/* Whether something happened since the start of the pass that the next pass can act on. */
static int sb_news(u64 m, u64 left) {
  u64 use = sld64(SB_USE), budget = sld64(SB_BUDGET);
  return sld64((u8 *)m + 0xa8) != SBP.top_marks[0] || sld64((u8 *)m + 0x140) != SBP.top_marks[1] /* an object was marked */
         || __atomic_load_n(&SBP.reads, __ATOMIC_ACQUIRE) != SBP.top_reads /* a read finished */
         || use + SBP.need <= budget    /* a refused request fits now */
         || (s64)(budget - use) > (s64)left /* memory was freed or the limit raised: groups may get some */
         || sld16(SB_NEW_GROUPS) != 0xffff;
}

/* The end of a pass, in front of the title's own test whether to sleep. It has let go of all its locks here: it
 * sleeps without a limit at this place when no item waits for memory. */
static __attribute__((noinline)) void sb_idle(Cpu *c, u64 m, u64 sp) {
  if (SBP.wait_ms <= 0 || !SBP.refused || SBP.other || !SBP.pools || SBP.changes != SBP.top_changes) return;
  if (!(SB_COUNT(m, 2) | SB_COUNT(m, 7) | SB_COUNT(m, 14))) return; /* the title sleeps by itself */
  if (SB_COUNT(m, 3) | SB_COUNT(m, 6)) return; /* a read to be started, data to be unpacked by this thread */
  if (sld64((u8 *)m + 0xa0) | sld64((u8 *)m + 0x138)) return; /* granted memory: the next pool pass hands it over */
  u64 use = sld64(SB_USE), left = sld64(SB_BUDGET) - use;
  if (sb_news(m, left)) return;
  SBP.waits++;
  Cpu saved = *c;                      /* the lifted function counts on what it stored last */
  for (int i = 0; i < SBP.wait_ms; i++) {
    SBP.steps++;
    c->r[1] = sld64((u8 *)m);
    c->r[2] = 1;
    c->r[4] = sp - 8;
    st64((u8 *)(sp - 8), (u64)H(0x1425933daull)); /* the return address of the title's own wait, two lines on */
    rt_dispatch(c, sld64(SB_WAIT_IMPORT));
    if ((u32)c->r[0] != 0x102) { SBP.by_event++; break; } /* signalled: a whole pass follows */
    if (sb_news(m, left)) { SBP.by_change++; break; }
  }
  *c = saved;
}
#define SB_TOP() sb_top(r13)
#define SB_POOLS() (void)(SBP.pools = (u8)r0) /* the second pool pass's result, or the first's 0 */
#define SB_IDLE() sb_idle(c, r13, r4)
#define SB_STATE() (void)(SBP.changes += ((sld32((u8 *)r1 + 8) ^ (u32)r2) & 0x1f) != 0)
#define SB_READ() (void)__atomic_fetch_add(&SBP.reads, 1, __ATOMIC_SEQ_CST)
#endif

#ifdef SB_REQUEST_UNIT
/* The title's budget test (f_14c640) for all ranges of a request at once: d+0 and d+1 count the ranges of two kinds,
 * d+0x18 + 24*i is where range i's address goes, d+0x20 + 24*i its size. A range of 0x801 bytes or more needs its size
 * rounded up to 64 KiB, and one of 0xf002 or more is then in use while the next is tested. Smaller ranges come from
 * other allocators, which can only add to the memory in use. Returns 1 when some range must be refused; the title then
 * ends with every range given back, the flag set and 0 returned. */
static __attribute__((noinline)) int sb_request(u64 d) {
  u32 n = (u32)sld8((u8 *)d) + sld8((u8 *)d + 1);
  if (SBP.wait_ms <= 0 || !n || n > 8 || sld16((u8 *)d + 2)) return 0;
  u64 taken = 0, need = 0;
  for (u32 i = 0; i < n; i++) {
    u64 size = sld64((u8 *)d + 0x20 + 24 * i);
    if (size >> 40) return 0;
    if (size < 0x801) continue;
    u64 round = (size + 0xffff) & ~0xffffull;
    if (taken + round > need) need = taken + round;
    if (size >= 0xf002) taken += round;
  }
  u64 use = sld64(SB_USE), budget = sld64(SB_BUDGET);
  if (!need || use >> 62 || use + need <= budget) return 0;
  for (u32 i = 0; i < n; i++) sst64((u8 *)d + 0x18 + 24 * i, 0);
  sst8(SB_STARVED, 1);
  SBP.early++;
  SBP.refused++;
  if (need < SBP.need) SBP.need = need;
  return 1;
}
/* The title's own path refused. With less than 64 KiB left that is the budget, whatever was asked for. */
static __attribute__((noinline)) void sb_failed(void) {
  if (sld64(SB_USE) + 0x10000 <= sld64(SB_BUDGET)) { SBP.other = 1; return; }
  SBP.refused++;
  if (SBP.need > 0x10000) SBP.need = 0x10000;
}
#define SB_REQUEST() if (sb_request(r2)) { c->r[0] = 0; c->r[4] = r4 + 8; return; }
#define SB_FAILED() sb_failed()
#endif

#ifdef SB_GROUPS_UNIT
/* f_1b2e60 updates every group from the last to the first. A steady one (state byte 2) gets the level its usage bits
 * ask for written into bits 1-3 of byte 0xd. Nothing else happens when that level, limited by bits 1-3 of byte 0xe, is
 * the one in bits 4-6. Steps over such groups and stops at the first other one, or with *i at -1 behind the last. */
static inline __attribute__((always_inline)) u64 sb_walk(u64 i) {
  u64 groups = sld64(SB_GROUPS);
  do {
    u64 g = sld64((u8 *)(groups + i * 8)), w = sld64((u8 *)g + 8);
    if ((u8)(w >> 32) != 2) break;
    u64 used = sld64((u8 *)g) & 0xffffffffffffull;
    if (!used) break;
    u32 level = used >> 32 ? 3 : used > 0xffffff ? 2 : used > 0xffff ? 1 : 0;
    u32 now = (u8)(w >> 40), limit = (u32)(w >> 49) & 7;
    if ((level < limit ? level : limit) != ((now >> 4) & 7)) break;
    u32 to = (now & 0xf1) | level << 1;
    if (to != now) sst8((u8 *)g + 0xd, to);
  } while ((s64)i-- > 0);
  return i;
}
/* The walk's registers at its loop head: rdi the index, ebp the index before it (the count at the start). */
#define SB_WALK(done) { r7 = sb_walk(r7); if ((s64)r7 < 0) goto done; r5 = (u32)(r7 + 1); }

/* f_1b2cd0 collects the groups that may give up memory; f_3e43ea0 is its test. Steps over those that may not. at and
 * end are byte offsets into the array, mask the classes in question. */
static inline __attribute__((always_inline)) u64 sb_scan(u64 groups, u64 at, u64 end, u32 mask) {
  int limits = sld8(SB_LIMITS) != 0;
  do {
    u64 w = sld64((u8 *)sld64((u8 *)(groups + at)) + 8);
    u32 e = (u8)(w >> 48);
    if ((e & 0xe) < 6) break;
    if ((w >> 40) & 0xe && (!limits || !(u16)mask || mask >> (e >> 4) & 1)) break;
    at += 8;
  } while (at != end);
  return at;
}
#define SB_SCAN(done) { r13 = sb_scan(r12, r13, r15, (u32)r6); if (r13 == r15) goto done; }
#endif
