/* steps_check.c: how many frames the title's loader needs for an object, by the depth of what it needs, and with more
 * than one walk in a frame (BAREMETAL_LOAD_STEPS). objects_check.py --steps builds and runs it; the loader's code is the
 * title's own, as in objects_check.c, which this file is built around.
 *
 *   steps_check <title's executable> <chains of each depth> <seed>
 *
 * One object is asked for. It needs a second, that a third, and so on. A frame is one walk (+0x9d9030: shards, merge,
 * choice, give back, what is over), or several in a row with nothing between them but the streaming thread, as the host's
 * switch does. A read arrives either before the next walk, or not before the frame is over. Counted are the frames
 * from the request to the walk that says the object is there. The last table is the host's own rule for it
 * (crates/baremetal-hle/src/modules/load_steps.rs, compiled as it is) over a clock: frames of a third of a second, walks
 * of WALK_US and reads of READ_US.
 *
 * Checked: more walks never take more frames; every object is read once and loaded; nothing is made before what it needs;
 * after every walk each entry counts exactly the entries that need it (objects_check.c does the last two); the title's
 * count of requests that are not there is not 0 while one is missing; and what the host compares to see whether a walk
 * moved something is another number when an entry is at another step, in that walk or the next one.
 */
#define main objects_main
#include "objects_check.c"
#undef main

#define DEEPEST 7

static void arrive(void) { for (u32 i = 0; i < nreading; i++) reading[i].wait = 0; }
static u32 at_once;
static u32 walks_that_moved, walks_done;
u64 steps_state(u64 loader);
typedef struct Steps Steps;
Steps *steps_new(void);
void steps_free(Steps *);
u32 steps_after_walk(Steps *, u64 loader, u64 budget_us);
#define FRAME_US 333333
#define WALK_US 8000
#define READ_US 12000
static u64 clock_us, read_at[ITEMS]; static u32 by_clock;
static u64 steps_of_entries(void) { u64 h = 0; for (u32 i = 0; i < N; i++) { u64 e = entry(ob[i].id); h = h * 31 + (e ? st(e) + 1 : 0); } return h; }
static u64 state_now(void) {
  u64 h = nreading;
  for (u32 i = 0; i < N; i++) { u64 e = entry(ob[i].id); h = h * 31 + (e ? st(e) + 1 : 0) * 4 + ob[i].loaded * 2 + ob[i].placed; }
  return h;
}
static void walk(void) {
  static u64 told, entries; static u32 unseen;
  u64 was = state_now();
  if (round_no == 0) told = 0, entries = 0, unseen = 0;
  round_no++; walks_done++;
  doing = "walk"; M32(mgr + 0x10) = 1;
  for (u32 s = 0; s < SHARDS; s++) RUN(0x258b150, mgr, ctx, s);
  doing = "merge"; RUN(0x5441dc0, mgr);
  doing = "reads"; issue();
  doing = "give back"; RUN(0x9da750, 1, ctx);
  u64 say = steps_state(mgr), now = steps_of_entries();
  if (unseen) CHECK(say != told, "an entry went to another step in the last walk, and the counts are the same still");
  unseen = round_no > 1 && say == told && now != entries;
  told = say; entries = now;
  drain(); counts();
  if (at_once) arrive();
  /* the streaming thread, until it has nothing to do */
  for (u32 n = ~0u; n != nreading;) { n = nreading; finish_reads(); }
  counts();
  walks_that_moved += state_now() != was;
}
u64 steps_now(void) { return clock_us; }
u32 steps_pending(void) { return M32(R(0x7bd24f8)); }
/* the streaming thread while the main thread rests or walks: what has arrived by now is taken */
static void let_pass(u64 us) {
  clock_us += us;
  for (u32 i = 0; i < nreading; i++) if (reading[i].wait) { u32 k = slot_of(reading[i].item); if (!read_at[k]) read_at[k] = clock_us - us + READ_US; if (clock_us >= read_at[k]) { reading[i].wait = 0; read_at[k] = 0; } }
  for (u32 n = ~0u; n != nreading;) { n = nreading; finish_reads(); }
}
void steps_rest(void) { let_pass(1000); }
void steps_walk(void) { walk(); let_pass(WALK_US); }
/* walks 0: the host's rule with `fast` microseconds a frame */
static u32 frames_of(u64 seed, u32 depth, u32 walks, u32 fast) {
  static u32 chain[DEEPEST + 1];
  rng = seed; hold = 1; round_no = 0; exact = 1; at_once = walks ? fast : 0;
  Steps *rule = steps_new(); clock_us = 1; memset(read_at, 0, sizeof read_at);
  set_up();
  L = loader_new((u64)IMG, 1);
  for (u32 i = 0; i < N; i++) { ob[i].absent = ob[i].damaged = 0; ob[i].ndeps = ob[i].parent = 0; }
  for (u32 i = 0; i <= depth; i++) {
    u32 o; int again;
    do { o = rnd() % N; again = ob[o].nofile || ob[o].raw; for (u32 k = 0; k < i; k++) again |= chain[k] == o; } while (again);
    chain[i] = o;
    if (i) { ob[chain[i - 1]].ndeps = 1; ob[chain[i - 1]].deps[0] = ob[o].id; }
  }
  ask(&ob[chain[0]]);
  u32 frames = 0;
  while (!ob[chain[0]].loaded && frames < 200) {
    frames++;
    if (!walks) {
      u64 start = clock_us;
      walk(); CHECK(steps_pending() || ob[chain[0]].loaded, "nothing is said to be missing, and object 0 of a chain of %u is", depth);
      if (fast) steps_after_walk(rule, mgr, fast);
      if (clock_us < start + FRAME_US) let_pass(start + FRAME_US - clock_us);
      continue;
    }
    for (u32 w = 0; w < walks && !ob[chain[0]].loaded; w++) walk();
    arrive();
    for (u32 n = ~0u; n != nreading;) { n = nreading; finish_reads(); }
  }
  CHECK(frames < 200, "a chain of %u is not loaded after 200 frames, %u walks each", depth, walks);
  for (u32 i = 0; i <= depth; i++) CHECK(ob[chain[i]].loaded && ob[chain[i]].reads == 1, "object %u of a chain of %u: loaded %u, read %u times", i, depth, ob[chain[i]].loaded, ob[chain[i]].reads);
  loader_free(L); L = 0; steps_free(rule);
  return frames;
}
int main(int argc, char **argv) {
  static const u32 WALKS[] = {1, 2, 3, 4, 6, 10};
  setvbuf(stdout, 0, _IONBF, 0);
  AddVectoredExceptionHandler(1, fault);
  u32 cases = atoi(argv[2]); u64 seed = strtoull(argv[3], 0, 10);
  IMG = VirtualAlloc(0, 0xC000000, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
  stack = VirtualAlloc(0, STACK_SZ, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
  arena = VirtualAlloc(0, ARENA_SZ, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
  if (!IMG || !stack || !arena) return 2;
  map_title(argv[1]);
  M64(teb + 0x30) = (u64)teb; M64(teb + 0x58) = (u64)tls_array; tls_array[0] = (u64)tls; tls[0x1440] = 1;
  for (u32 fast = 0; fast < 2; fast++) {
    printf("%s\nneeds below it | frames until it is there (mean, most), by walks in a frame\n              ", fast ? "reads arrive before the next walk" : "reads arrive when the frame is over");
    for (u32 w = 0; w < sizeof WALKS / 4; w++) printf("%12u", WALKS[w]);
    printf("\n");
    for (u32 depth = 0; depth <= DEEPEST; depth++) {
      double sum[8] = {0}; u32 most[8] = {0};
      for (case_no = 0; case_no < cases; case_no++) {
        u64 s = (seed * 1000003 + depth * 7919 + case_no) * 0x9e3779b97f4a7c15ull | 1; u32 one = 0;
        for (u32 w = 0; w < sizeof WALKS / 4; w++) {
          u32 f = frames_of(s, depth, WALKS[w], fast);
          if (!w) one = f;
          CHECK(f <= one, "a chain of %u takes %u frames with %u walks, %u with one", depth, f, WALKS[w], one);
          sum[w] += f; if (f > most[w]) most[w] = f;
        }
      }
      printf("%14u", depth);
      for (u32 w = 0; w < sizeof WALKS / 4; w++) printf("%8.2f %3u", sum[w] / cases, most[w]);
      printf("\n");
    }
  }
  static const u32 BUDGETS[] = {0, 12000, 25000, 40000, 60000, 100000};
  printf("the host's rule: frames of %u ms, walks of %u ms, reads of %u ms\nneeds below it | frames until it is there (mean, most), by ms a frame may take for it\n              ", FRAME_US / 1000, WALK_US / 1000, READ_US / 1000);
  for (u32 b = 0; b < sizeof BUDGETS / 4; b++) printf("%12u", BUDGETS[b] / 1000);
  printf("\n");
  for (u32 depth = 0; depth <= DEEPEST; depth++) {
    double sum[8] = {0}; u32 most[8] = {0};
    for (case_no = 0; case_no < cases; case_no++) {
      u64 s = (seed * 1000003 + depth * 7919 + case_no) * 0x9e3779b97f4a7c15ull | 1; u32 one = 0;
      for (u32 b = 0; b < sizeof BUDGETS / 4; b++) {
        u32 f = frames_of(s, depth, 0, BUDGETS[b]);
        if (!b) one = f;
        CHECK(f <= one, "a chain of %u takes %u frames with %u us, %u without", depth, f, BUDGETS[b], one);
        sum[b] += f; if (f > most[b]) most[b] = f;
      }
    }
    printf("%14u", depth);
    for (u32 b = 0; b < sizeof BUDGETS / 4; b++) printf("%8.2f %3u", sum[b] / cases, most[b]);
    printf("\n");
  }
  printf("%u walks, %u of them moved something\n%llu checks, %llu failed\n", walks_done, walks_that_moved, checks, bad);
  return bad != 0;
}
