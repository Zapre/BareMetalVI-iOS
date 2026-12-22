/* stream_check.c: the title's streaming functions before and after stream_patch.py, on this PC. stream_check.py takes
 * the functions' lifted C from both unit folders (b_* before, a_* after), builds this file around them and runs it.
 *
 *   stream_check <cases> <seed>
 *
 * request   f_50141e0 with the title's own budget test and release path below it and models of the allocators under
 *           those: both sides must end with the same result, memory in use and live blocks.
 * walk      f_1b2e60 and f_1b2cd0 over random tables of groups: the same calls in the same order with the same groups,
 *           and the same bytes in every group.
 * pass      the thread's loop f_2592c50 over scripted passes. Both sides must make the same calls apart from the new
 *           wait, and the new wait must come exactly when the script says that nothing can go on, and end when it says
 *           something can.
 * registers sb_idle leaves the Cpu as it was. */
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include "rt.h"

u8 *IMG;
#define G(va) ((u64)(IMG + ((va) - IMAGE_BASE)))
#define M8(a) (*(u8 *)(a))
#define M16(a) (*(u16 *)(a))
#define M32(a) (*(u32 *)(a))
#define M64(a) (*(u64 *)(a))
#define USE G(0x1498d26d8ull)
#define BUDGET G(0x149c3e060ull)
#define STARVED G(0x1498d26d0ull)

static u64 rng, checks, bad;
static u64 rnd(void) { rng ^= rng << 13; rng ^= rng >> 7; rng ^= rng << 17; return rng * 0x2545f4914f6cdd1dull >> 11; }
static u32 one_in(u32 n) { return rnd() % n == 0; }
#define CHECK(ok, ...) do { checks++; if (!(ok)) { if (bad++ < 20) { printf("  "); printf(__VA_ARGS__); printf("\n"); } } } while (0)

static u8 *stack, *arena;
#define STACK_SZ 0x40000
#define ARENA_SZ 0x200000
static u64 ret_to;
static u64 arg1(Cpu *c) { return c->r[1]; }
static void leave(Cpu *c, u64 rax) { c->r[0] = rax; c->r[4] += 8; }
void rt_trap(const char *why) { printf("trap: %s\n", why); fflush(stdout); ExitProcess(3); }
void rt_de(Cpu *c, u64 ip, int overflow) { rt_trap("division"); ExitProcess(3); }

/* ---- calls both sides make, in order ---- */
typedef struct { u32 what; u64 a, b; } Call;
static Call calls[2][65536];
static u32 ncalls[2];
static int side;                     /* 0 before, 1 after */
static u64 script;                   /* seeds what a stub does by its place in the order of calls */
static void note(u32 what, u64 a, u64 b) {
  if (ncalls[side] < 65536) calls[side][ncalls[side]] = (Call){what, a, b};
  ncalls[side]++;
}
static u64 roll(void) { u64 x = script + ncalls[side] * 0x9e3779b97f4a7c15ull; x ^= x >> 30; x *= 0xbf58476d1ce4e5b9ull; x ^= x >> 27; x *= 0x94d049bb133111ebull; return x ^ x >> 31; }
static void same_calls(const char *name, u64 n) {
  int ok = ncalls[0] == ncalls[1];
  u32 i = 0;
  for (; ok && i < ncalls[0] && i < 65536; i++) ok = !memcmp(&calls[0][i], &calls[1][i], sizeof(Call));
  CHECK(ok, "%s case %llu: %u calls before, %u after, differ at %u (%x and %x)", name, n, ncalls[0], ncalls[1], i ? i - 1 : 0,
        i ? calls[0][i - 1].what : 0, i ? calls[1][i - 1].what : 0);
}

/* ---- models of the allocators ---- */
typedef struct { u64 at, charge; } Block;
static Block blocks[64];
static u32 nblocks;
static u64 next_block, fail_mask, tiny_calls;
static u64 block_new(u64 charge) {
  next_block += 0x1000000;
  blocks[nblocks++] = (Block){next_block, charge};
  M64(USE) += charge;
  return next_block;
}
static void block_free(u64 at) {
  for (u32 i = 0; i < nblocks; i++) if (blocks[i].at == at) { M64(USE) -= blocks[i].charge; blocks[i] = blocks[--nblocks]; return; }
  CHECK(0, "a block that is not live was released: %llx", at);
}
static u64 vtable[0x300 / 8], object[2], context[4];
void f_4b40(Cpu *c) { leave(c, 0); }
void f_4d9dab0(Cpu *c) { leave(c, 0); }
void f_4f8ec40(Cpu *c) { leave(c, 0); }
void f_4f8eca0(Cpu *c) { leave(c, (u64)context); }
void f_194110(Cpu *c) { M32(G(0x149c3e0b4ull)) = 0; leave(c, 0); }
/* The reservation can fail for another reason than the budget. The charge comes with the mapping (f_14c640 adds it). */
static u64 reserved, no_space;
void f_221b9e0(Cpu *c) { if (fail_mask & 1) { fail_mask >>= 1; no_space++; leave(c, 0); return; } fail_mask >>= 1; next_block += 0x1000000; reserved = next_block; leave(c, reserved); }
void f_f7c20(Cpu *c) { blocks[nblocks++] = (Block){c->r[8], c->r[9]}; leave(c, 0); }
void f_52384c0(Cpu *c) { leave(c, block_new(next_block >> 24 & 1 ? 0x10000 : 0)); }
void f_4f8f330(Cpu *c) { leave(c, 0); }
void f_4f8ef80(Cpu *c) { leave(c, 0); }
void f_104070(Cpu *c) {
  tiny_calls++;
  u64 page = (c->r[2] >> 4 & 1) ? 0x10000 : 0;
  M8(c->r[1] + 0x31) = page != 0;
  if (page && M64(USE) + page > M64(BUDGET)) { M8(STARVED) = 1; leave(c, 0); return; }
  leave(c, block_new(page));
}
void f_93420(Cpu *c) { block_free(c->r[2]); leave(c, 0); }
void f_4f8eba0(Cpu *c) {
  u64 d = c->r[1];
  for (u32 i = 0, n = M8(d) + M8(d + 1); i < n; i++) if (M64(d + 0x18 + 24 * i)) block_free(M64(d + 0x18 + 24 * i));
  leave(c, 0);
}

/* ---- the groups' callees ---- */
static u64 g_base; static u32 g_count;
static u64 gi(u64 g) { return (g - g_base) / 32; }
static void change(u64 g) {
  u64 r = roll();
  if (r % 3 == 0) M8(g + 0xc) = r >> 8 & 3;
  if (r % 5 < 2) M8(g + 0xd) = (M8(g + 0xd) & 0x8f) | (r >> 16 & 7) << 4;
}
void f_4daba20(Cpu *c) { u64 g = arg1(c); note(1, gi(g), M64(g + 8)); change(g); leave(c, 0); }
void f_4dac230(Cpu *c) { u64 g = arg1(c); note(2, gi(g), M64(g + 8)); change(g); leave(c, 0); }
void f_4dab760(Cpu *c) { u64 g = arg1(c); note(3, gi(g), M64(g + 8)); change(g); leave(c, 0); }
void f_4dabf60(Cpu *c) { u64 g = arg1(c); note(4, gi(g), M64(g + 8)); change(g); leave(c, 0); }
void f_558f490(Cpu *c) { note(5, gi(arg1(c)), 0); leave(c, 0); }
void f_189080(Cpu *c) { note(6, gi(c->r[2]), 0); leave(c, 0); }
void f_5b13a90(Cpu *c) { note(7, (u32)c->r[1], 0); M32(G(0x1498cc228ull)) = (u32)c->r[1]; leave(c, 0); }
void f_1b2e10(Cpu *c) { note(8, 0, 0); leave(c, 0); }
void f_55db994(Cpu *c) { note(9, 0, 0); leave(c, 0); }
static u16 class_mask;
void f_3e439f0(Cpu *c) { M16(c->r[1]) = class_mask; leave(c, 0); }
void f_3e43210(Cpu *c) { u64 g = arg1(c); note(10, gi(g), M64(g + 8)); leave(c, roll() & 0xff); }
void f_3e43ee0(Cpu *c) { note(11, gi(M64(c->r[1])), M8(c->r[2])); M32(G(0x1498cc2bcull))++; leave(c, 0); }
void f_3e43fe0(Cpu *c) { note(12, (c->r[2] - c->r[1]) / 4, 0); leave(c, 0); }
void f_3e44630(Cpu *c) { note(13, M64(c->r[1]), 0); leave(c, 0); }
void f_3e446e0(Cpu *c) { note(14, 0, 0); leave(c, 0); }
void f_3e44840(Cpu *c) { note(15, M64(c->r[1]), 0); leave(c, 0); }

/* ---- the loop's callees ---- */
typedef struct {
  u32 pools[2];                      /* results of the pool passes */
  u32 refuse[2];                     /* requests tried by each: 0 none, 1 refused for the budget, 2 granted, 3 other failure */
  u32 grant_pending;                 /* the pool with memory to hand over in the next pass, or 2 */
  u32 marks;                         /* bit k: an object is marked at place k of the pass */
  u32 reads;                         /* bit k: a read finishes at place k */
  u32 item_moves, same_state;        /* an item changes state; a setter is called with the state it has */
  u32 counts[16];
  u32 flush, groups;                 /* a flush is asked for in the pass; a new group is queued behind the walk */
  u32 frees;                         /* memory is given back after the last request */
  u32 step_event, step_mark, step_read, step_free, step_group; /* the wait step in which this happens, 99 never */
} Pass;
static Pass pass; static u32 pass_no, passes_wanted, steps_seen, waits_expected, steps_expected, own_waits, place;
static u64 mgr, item, desc_ok, desc_big, io_object; static int event_set, event_before, step_no, new_wait;
static void (*request_fn)(Cpu *), (*state_fn)(Cpu *), (*read_fn)(Cpu *);
static void call(Cpu *c, void (*f)(Cpu *), u64 a, u64 b, u64 d) {
  Cpu keep = *c;
  c->r[4] = (c->r[4] & ~15ull) - 0x100 - 8;
  c->r[1] = a; c->r[2] = b; c->r[8] = d;
  M64(c->r[4]) = ret_to;
  f(c);
  u64 rax = c->r[0];
  *c = keep;
  c->r[0] = rax;
}
static void at_place(Cpu *c) {
  if (pass.marks >> place & 1) { M64(mgr + (place & 1 ? 0xa8 : 0x140)) += 1; }
  if (pass.reads >> place & 1) call(c, read_fn, io_object, 0, 0);
  place++;
}
/* What the pool pass does with its allocation list, reduced to one request. */
static void try_request(Cpu *c, u32 kind) {
  u8 flag = 0;
  if (!kind) return;
  u64 d = kind == 2 ? desc_ok : desc_big;
  fail_mask = kind == 3 ? 1 : 0;
  if (kind == 3) d = desc_ok;
  call(c, request_fn, mgr, d, (u64)&flag);
  CHECK((u8)c->r[0] == (kind == 2), "pass: request of kind %u gave %u", kind, (u8)c->r[0]);
  if (kind == 2) { for (u32 i = 0; i < M8(d); i++) block_free(M64(d + 0x18 + 24 * i)); }
}
static Pass next_pass(void);
static void check_wait(void);
void f_5647140(Cpu *c) { leave(c, c->r[0]); }
void f_4fab4b0(Cpu *c) { leave(c, 0); }
void f_2590e60(Cpu *c) {
  u32 k = arg1(c) == mgr + 0x18;     /* the second pool pass */
  if (!k) { check_wait(); pass = next_pass(); place = 0; at_place(c); }
  note(20 + k, pass_no, M8(STARVED));
  M8(STARVED) = 0;
  if (M8(mgr + 0x10)) { leave(c, 1); return; }
  M64(mgr + 0xa0 + (k ? 0 : 0x98)) = 0; /* what was granted before is handed over */
  try_request(c, pass.refuse[k]);
  if (pass.grant_pending == k) M64(mgr + 0xa0 + (k ? 0 : 0x98)) = 7;
  at_place(c);
  leave(c, pass.pools[k]);
}
void f_507af40(Cpu *c) { note(22, 0, 0); M32(mgr + 0x15c) = 1; at_place(c); leave(c, 0); }
void f_2593560(Cpu *c) {
  note(23, c->r[2] - mgr, M32(c->r[2] + 8));
  if (pass.same_state) call(c, state_fn, c->r[2], M32(c->r[2] + 8) & 0x1f, 0);
  if (pass.item_moves) call(c, state_fn, c->r[2], (M32(c->r[2] + 8) + 1 + pass_no % 14) & 0xf, 0);
  at_place(c); leave(c, 0);
}
void f_2593450(Cpu *c) { note(24, 0, 0); at_place(c); leave(c, 0); }
void f_1b2b00(Cpu *c) { note(25, 0, 0); if (pass.frees && M64(USE) >= 0x20000) M64(USE) -= 0x20000; at_place(c); leave(c, 0); }
void f_ac3f30(Cpu *c) {
  note(26, 0, 0);
  /* The loop copies its table of counts from [rsp+0xb0] to the manager after this call. */
  for (u32 s = 0; s < 16; s++) M64(c->r[4] + 8 + 0xb0 + 0x18 + 0x18 * s) = pass.counts[s];
  if (pass.flush) { M8(mgr + 0xbbe8) = 1; event_set = 1; }
  if (pass_no == passes_wanted) { M8(mgr + 0x10) = 1; event_set = 1; } /* the title asks the thread to end */
  event_before = event_set;          /* it stays signalled until a wait takes it */
  if (pass.groups) M16(G(0x1498cc270ull)) = 5;
  at_place(c); leave(c, 0);
}
void f_5f40580(Cpu *c) { memset((void *)c->r[1], (int)c->r[2], c->r[8]); leave(c, c->r[1]); }
void f_5f40560(Cpu *c) { memcpy((void *)c->r[1], (void *)c->r[2], c->r[8]); leave(c, c->r[1]); }
void f_465670(Cpu *c) { M32(c->r[1]) = 0; leave(c, 0); }
void f_62d0(Cpu *c) { note(27, 0, 0); leave(c, 0); }
void f_54df0(Cpu *c) { note(28, 0, 0); leave(c, 0); }
void f_4da86d0(Cpu *c) { note(29, 0, 0); leave(c, 0); }
void f_50498a0(Cpu *c) { note(30, 0, 0); leave(c, 0); }
void f_2219570(Cpu *c) { note(31, 0, 0); CHECK(c->r[1] == 0x777, "pass: the title's wait on another handle"); own_waits++; event_set = 0; leave(c, 0); }
void f_25919c0(Cpu *c) { leave(c, 0); }
void f_6180(Cpu *c) { leave(c, 0); }
void f_55aecd0(Cpu *c) { leave(c, 0); }
void f_507b460(Cpu *c) { leave(c, 0); }
void f_154f2d0(Cpu *c) { leave(c, 0); }
/* The import: only the new wait comes here. */
void rt_dispatch(Cpu *c, u64 target) {
  CHECK(target == 0x1234567, "pass: dispatch to %llx", target);
  CHECK(side == 1 && c->r[1] == 0x777 && (u32)c->r[2] == 1 && M64(c->r[4]) == G(0x1425933daull) && c->r[4] % 16 == 8,
        "pass: wait with handle %llx, %u ms, rsp %llx", c->r[1], (u32)c->r[2], c->r[4]);
  step_no++; new_wait = 1; steps_seen++;
  int got = event_set || pass.step_event == step_no;
  event_set = 0;
  if (pass.step_mark == step_no) M64(mgr + 0xa8) += 1;
  if (pass.step_read == step_no) call(c, read_fn, io_object, 0, 0);
  if (pass.step_free == step_no) M64(USE) -= 0x20000;
  if (pass.step_group == step_no) M16(G(0x1498cc270ull)) = 5;
  for (int i = 0; i < 16; i++) { if (i != 4 && (i < 3 || i > 7) && i < 12) c->r[i] = rnd(); if (i < 6) c->x[i].q[0] = rnd(); }
  leave(c, got ? 0 : 0x102);
}

#define SB_PASS_UNIT 1
#define SB_REQUEST_UNIT 1
#define SB_GROUPS_UNIT 1
#include "stream_patch.h"
#include "functions.h"

#ifndef WAIT_MS
#define WAIT_MS 4
#endif
#define SETTING (WAIT_MS ? WAIT_MS : -1) /* 0: the setting is not given, and the patch must find that out */
static u32 k99(u32 n) { return one_in(n) ? 1 + rnd() % 5 : 99; }
/* The passes are made of the state both sides see, so both get the same script: it is drawn from its own generator. */
static u64 pass_rng;
static Pass next_pass(void) {
  Pass p = {0};
  u64 keep = rng;
  rng = pass_rng;
  pass_no++;
  int calm = rnd() % 4;               /* most passes are the stuck ones the change is about */
  p.pools[0] = calm || !one_in(4); p.pools[1] = calm || !one_in(4);
  p.refuse[0] = calm ? rnd() % 2 : rnd() % 4;
  p.refuse[1] = calm ? 1 : rnd() % 4;
  if (!p.pools[0]) p.refuse[1] = 0;
  p.grant_pending = calm ? 2 : rnd() % 6;
  p.marks = calm || !one_in(3) ? 0 : 1u << rnd() % 8;
  p.reads = calm || !one_in(3) ? 0 : 1u << rnd() % 8;
  p.item_moves = !calm && one_in(3); p.same_state = one_in(4);
  for (u32 s = 0; s < 16; s++) p.counts[s] = (s == 3 || s == 6) ? (!calm && one_in(6)) : one_in(3);
  if (calm) p.counts[one_in(2) ? 2 : one_in(2) ? 7 : 14] = 1 + rnd() % 9;
  p.flush = one_in(12); p.groups = !calm && one_in(8);
  p.frees = !calm && one_in(6);
  p.step_event = k99(3); p.step_mark = k99(8); p.step_read = k99(8); p.step_free = k99(8); p.step_group = k99(12);
  pass_rng = rng; rng = keep;
  M16(G(0x1498cc270ull)) = 0xffff;
  M64(USE) = 0x7fff0000 - 0x40000; /* two more pages than the big request leaves */
  step_no = 0; new_wait = 0;
  return p;
}
/* Called when the next pass begins: whether the last one should have waited, and for how many steps. */
static void check_wait(void) {
  if (!pass_no || side == 0) return;
  Pass *p = &pass;
  int refused = p->refuse[0] == 1 || (p->pools[0] && p->refuse[1] == 1), other = p->refuse[0] == 3 || (p->pools[0] && p->refuse[1] == 3);
  int stuck = p->counts[2] || p->counts[7] || p->counts[14];
  int quiet = p->pools[0] && p->pools[1] && refused && !other && !p->counts[3] && !p->counts[6] && !p->item_moves && !p->marks && !p->reads
              && p->grant_pending > 1 && !p->groups && !p->frees; /* what is freed makes the refused request fit */
  int expect = stuck && quiet && WAIT_MS;
  int steps = 0;
  if (expect) {
    steps = WAIT_MS;
    u32 ends[] = {event_before ? 1 : 99, p->step_event, p->step_mark, p->step_read, p->step_free, p->step_group};
    for (u32 i = 0; i < 6; i++) if ((int)ends[i] < steps) steps = ends[i];
    waits_expected++;
  }
  steps_expected += steps;
  CHECK(step_no == steps, "pass %u: %d steps, expected %d (stuck %d quiet %d refuse %u %u marks %x reads %x pools %u%u moves %u grant %u)", pass_no, step_no,
        steps, stuck, quiet, p->refuse[0], p->refuse[1], p->marks, p->reads, p->pools[0], p->pools[1], p->item_moves, p->grant_pending);
}

static Cpu cpu;
static u64 keep_regs[16];
static void enter(Cpu *c, u64 a, u64 b, u64 d) {
  for (int i = 0; i < 16; i++) { c->r[i] = 0x1111111111111111ull * i ^ 0x5a5a; c->x[i].q[0] = i; c->x[i].q[1] = ~(u64)i; }
  c->r[4] = (u64)(stack + STACK_SZ - 0x1000) - 8;
  M64(c->r[4]) = ret_to;
  c->r[1] = a; c->r[2] = b; c->r[8] = d;
  memcpy(keep_regs, c->r, sizeof keep_regs);
}
static void left(Cpu *c, const char *name, u64 n) {
  static const int saved[] = {3, 5, 6, 7, 12, 13, 14, 15};
  int ok = c->r[4] == keep_regs[4] + 8;
  for (int i = 0; i < 8; i++) ok &= c->r[saved[i]] == keep_regs[saved[i]];
  CHECK(ok, "%s case %llu side %d: a preserved register changed", name, n, side);
}

static void requests(u64 cases) {
  u64 early = 0, title = 0, granted = 0, other = 0;
  u64 d0[24], d1[24]; u8 flag[2];
  for (u64 n = 0; n < cases; n++) {
    memset(d0, 0, sizeof d0);
    u32 two = rnd() % 10, ranges = two < 6 ? 1 : 1 + rnd() % 4;
    u8 *d = (u8 *)d0;
    d[0] = rnd() % (ranges + 1); d[1] = ranges - d[0];
    if (one_in(40)) *(u16 *)(d + 2) = 1 + rnd() % 9;
    for (u32 i = 0; i < ranges; i++) {
      static const u64 edge[] = {0, 1, 0x800, 0x801, 0x1000, 0xf000, 0xf001, 0xf002, 0xffff, 0x10000, 0x10001, 0x1ffff, 0x20000};
      u64 s = one_in(3) ? edge[rnd() % 13] : one_in(3) ? rnd() % 0x900 : one_in(2) ? rnd() % 0x20000 : rnd() % 0x2000000;
      M64(d + 0x20 + 24 * i) = s;
      M64(d + 0x18 + 24 * i) = one_in(2) ? 0 : 0xdead0000 + i;
    }
    memcpy(d1, d0, sizeof d0);
    u64 budget = 0x80000000, room = one_in(3) ? rnd() % 0x40000 : one_in(2) ? (rnd() % 64) << 16 : rnd() % 0x6000000;
    u64 use = budget - room, fails = one_in(8) ? 1 + rnd() % 15 : 0, first = (rnd() % 0xffff + 1) << 24;
    if (one_in(50)) use = budget + (rnd() % 0x40000);
    struct { u64 al, use, live, starved, count; } end[2];
    no_space = 0;
    for (side = 0; side < 2; side++) {
      M64(BUDGET) = budget; M64(USE) = use; M8(STARVED) = 0; nblocks = 0; next_block = first; fail_mask = fails;
      M32(G(0x149c3e0b4ull)) = one_in(2) ? 0 : 999; M32(G(0x149c3e0b8ull)) = 1000;
      flag[side] = 0; SBP.wait_ms = WAIT_MS; SBP.need = ~0ull; SBP.refused = SBP.other = 0; SBP.early = 0;
      enter(&cpu, mgr, (u64)(side ? d1 : d0), (u64)&flag[side]);
      (side ? a_f_50141e0 : b_f_50141e0)(&cpu);
      left(&cpu, "request", n);
      u64 live = 0;
      for (u32 i = 0; i < nblocks; i++) live += blocks[i].charge + 1;
      end[side].al = (u8)cpu.r[0]; end[side].use = M64(USE); end[side].live = live; end[side].starved = M8(STARVED); end[side].count = nblocks;
    }
    /* A range the title could not reserve is not charged, so a later one may pass the budget test it would have failed:
     * the request is refused all the same, without the flag. Only a full address range does that. */
    if (no_space && SBP.early) end[0].starved = 1;
    CHECK(!memcmp(&end[0], &end[1], sizeof end[0]), "request case %llu: al %llu %llu, use %llx %llx, live %llx %llx, starved %llu %llu", n, end[0].al, end[1].al,
          end[0].use, end[1].use, end[0].live, end[1].live, end[0].starved, end[1].starved);
    if (end[0].al) { granted++; CHECK(!memcmp(d0, d1, sizeof d0) && flag[0] == flag[1], "request case %llu: another descriptor", n); CHECK(!SBP.refused && !SBP.other, "request case %llu: counted as refused", n); }
    else if (SBP.early) {
      early++;
      for (u32 i = 0; i < ranges; i++) M64((u8 *)d0 + 0x18 + 24 * i) = 0; /* the title leaves addresses it gave back */
      CHECK(!memcmp(d0, d1, sizeof d0), "request case %llu: another descriptor after an early refusal", n);
      /* The recorded need is exact: one byte less is refused too, that much is not. */
      u64 need = SBP.need;
      M64(USE) = use; M64(BUDGET) = use + need - 1; CHECK(sb_request((u64)d1), "request case %llu: need %llx is too large", n, need);
      M64(BUDGET) = use + need; CHECK(!sb_request((u64)d1), "request case %llu: need %llx is too small", n, need);
    } else {
      int plain = WAIT_MS && !no_space && !*(u16 *)(d + 2); /* whole blocks only, and only the budget can refuse them */
      for (u32 i = 0; i < ranges; i++) plain &= M64(d + 0x20 + 24 * i) >= 0xf002;
      CHECK(!plain, "request case %llu: the early test let a refused request through", n);
      title++; other += SBP.other; CHECK(!memcmp(d0, d1, sizeof d0), "request case %llu: another descriptor after the title's refusal", n); CHECK(SBP.refused + SBP.other == 1, "request case %llu: not counted", n); }
  }
  printf("request: %llu cases, %llu granted, %llu refused early, %llu refused by the title's path (%llu not for the budget)\n", cases, granted, early, title, other);
}

static void groups_table(u8 *base, u32 n) {
  g_base = (u64)base; g_count = n;
  for (u32 i = 0; i < n; i++) {
    u8 *g = base + 32 * i;
    u64 used = one_in(12) ? 0 : 1ull << rnd() % 48 | (one_in(2) ? rnd() & 0xffff : 0);
    if (one_in(6)) used = (u64[]){0xffff, 0x10000, 0xffffff, 0x1000000, 0xffffffff, 0x100000000ull}[rnd() % 6];
    M64(g) = used | (rnd() & 0xffff) << 48;
    M32(g + 8) = (u32)rnd();
    M8(g + 0xc) = one_in(12) ? rnd() % 5 : 2;
    M8(g + 0xe) = (u8)rnd(); M8(g + 0xf) = (u8)rnd();
    u32 level = used >> 32 ? 3 : used > 0xffffff ? 2 : used > 0xffff ? 1 : 0, limit = M8(g + 0xe) >> 1 & 7;
    u32 now = one_in(10) ? rnd() % 8 : level < limit ? level : limit;
    M8(g + 0xd) = (u8)((rnd() & 0x81) | now << 4 | (one_in(3) ? rnd() % 8 : level) << 1);
    M64(g + 16) = rnd(); M64(g + 24) = 0;
  }
}
static void walks(u64 cases) {
  u64 ncall = 0, ngroup = 0;
  u8 *base = arena + 0x10000, *spare = arena + 0x80000, *list = arena + 0x100000, *nodes = arena + 0x120000, *next = arena + 0x130000, *bits = arena + 0x140000, *tls = arena + 0x150000;
  u64 *pool = (u64 *)(arena + 0x160000);
  for (u64 n = 0; n < cases; n++) {
    u32 count = one_in(20) ? rnd() % 3 : rnd() % 200, queued = one_in(4) ? rnd() % 4 : 0;
    groups_table(base, count + queued);
    memcpy(spare, base, 32 * (count + queued));
    u64 order = rnd(), flagval = one_in(3) ? 0 : one_in(3) ? 4 : 1 + rnd() % 3, second = rnd() % 4 == 0, tlsval = rnd() % 3;
    class_mask = one_in(3) ? 0 : (u16)rnd();
    u8 after[2][16]; u32 counts[2][4]; static u8 mem[2][32 * 256], lists[2][8 * 256];
    script = rnd();
    int which = rnd() & 1;
    for (side = 0; side < 2; side++) {
      ncalls[side] = 0;
      memcpy(base, spare, 32 * (count + queued));
      for (u32 i = 0; i < count; i++) M64(list + 8 * i) = (u64)(base + 32 * ((i * 7 + order) % count));
      /* a permutation when 7 does not divide the count, else some groups twice: both are fine for the comparison */
      M32(G(0x1498cc22cull)) = count; M32(G(0x1498cc228ull)) = count + (order & 3); M64(G(0x1498cc230ull)) = (u64)list;
      M32(G(0x1498cc26cull)) = 16; M64(G(0x1498cc278ull)) = (u64)next; M64(G(0x1498cc260ull)) = (u64)nodes; M64(G(0x1498cc258ull)) = 0;
      M16(G(0x1498cc272ull)) = 0xffff; M16(G(0x1498cc270ull)) = queued ? queued - 1 : 0xffff;
      for (u32 i = 0; i < queued; i++) { M16(next + 2 * i) = i ? i - 1 : 0xffff; M64(nodes + 16 * i) = (u64)(base + 32 * (count + i)); }
      pool[0] = (u64)base; M32(pool + 1) = 32; M32(pool + 2) = 200; pool[3] = second; M32(pool + 4) = 0; pool[5] = (u64)bits; memset(bits, 0xff, 64);
      M64(G(0x1498cc208ull)) = (u64)pool;
      M8(G(0x146c392e8ull)) = (u8)flagval; M8(G(0x1498cc2a6ull)) = (u8)second; M32(G(0x146e08b2cull)) = 0; M32(G(0x1498cc2bcull)) = 0; M64(G(0x1498cc2c0ull)) = (u64)(arena + 0x170000);
      M64(tls + 0x58) = (u64)(tls + 0x100); M64(tls + 0x100) = (u64)(tls + 0x200); M8(tls + 0x208) = (u8)(tlsval != 0); M64(tls + 0x200 + 0x1448) = tlsval == 1;
      cpu.gs_base = (u64)tls;
      enter(&cpu, 0, 0, 0);
      if (which) (side ? a_f_1b2e60 : b_f_1b2e60)(&cpu); else (side ? a_f_1b2cd0 : b_f_1b2cd0)(&cpu);
      left(&cpu, which ? "walk" : "scan", n);
      memcpy(mem[side], base, 32 * (count + queued)); memcpy(lists[side], list, 8 * (count + queued));
      counts[side][0] = M32(G(0x1498cc22cull)); counts[side][1] = M32(pool + 2); counts[side][2] = M32(pool + 4); counts[side][3] = M32(G(0x1498cc2bcull));
      memcpy(after[side], bits, 16);
    }
    same_calls(which ? "walk" : "scan", n);
    CHECK(!memcmp(mem[0], mem[1], 32 * (count + queued)), "%s case %llu: other bytes in a group", which ? "walk" : "scan", n);
    CHECK(!memcmp(lists[0], lists[1], 8 * (count + queued)) && !memcmp(counts[0], counts[1], sizeof counts[0]) && !memcmp(after[0], after[1], 16),
          "%s case %llu: another table", which ? "walk" : "scan", n);
    ncall += ncalls[0]; ngroup += count + queued;
  }
  printf("walk, scan: %llu cases, %llu groups, %llu calls to other functions on each side\n", cases, ngroup, ncall);
}

static void loops(u64 cases) {
  u64 total = 0;
  for (u64 n = 0; n < cases; n++) {
    u64 seed = rnd() | 1;
    passes_wanted = 2 + rnd() % 60;
    script = rnd();
    for (side = 0; side < 2; side++) {
      ncalls[side] = 0; pass_rng = seed; pass_no = 0; event_set = 0; nblocks = 0; next_block = 1 << 24;
      memset((void *)mgr, 0, 0x10000);
      M64(mgr) = 0x777; M64(mgr + 0x160) = mgr + 0xc000; M64(mgr + 0xc000) = item = mgr + 0xc100; M32(item + 8) = 0xabcdef62;
      M64(BUDGET) = 0x7fff0000; M8(STARVED) = 0; M64(G(0x146793b20ull)) = 0x1234567; M16(G(0x1498cc270ull)) = 0xffff;
      M32(G(0x149c3e0b4ull)) = 0; M32(G(0x149c3e0b8ull)) = 1000;
      desc_ok = mgr + 0xc200; M8(desc_ok) = 1; M64(desc_ok + 0x20) = 0x20000;
      desc_big = mgr + 0xc300; M8(desc_big) = 2; M64(desc_big + 0x20) = 0x30000; M64(desc_big + 0x38) = 0x30000; /* fits only with 0x60000 */
      io_object = mgr + 0xc400;
      memset(&rt_stream_patch, 0, sizeof rt_stream_patch); SBP.wait_ms = SETTING;
      memset(&pass, 0, sizeof pass);
      request_fn = side ? a_f_50141e0 : b_f_50141e0; state_fn = side ? a_f_2591de0 : b_f_2591de0; read_fn = side ? a_f_2594620 : b_f_2594620;
      steps_seen = waits_expected = steps_expected = 0;
      enter(&cpu, mgr, 0, 0);
      (side ? a_f_2592c50 : b_f_2592c50)(&cpu);
      left(&cpu, "pass", n);
      total += side ? pass_no : 0;
    }
    same_calls("pass", n);
    CHECK(SBP.steps == steps_seen && SBP.waits == waits_expected && steps_seen == steps_expected, "pass case %llu: %llu waits in %u steps, expected %u in %u", n, SBP.waits, steps_seen, waits_expected, steps_expected);
    static u64 w, s, e, h; w += SBP.waits; s += SBP.steps; e += SBP.by_event; h += SBP.by_change;
    if (n + 1 == cases) printf("pass: %llu runs, %llu passes, %llu waits (%llu steps, %llu ended by the event, %llu by a change)\n", cases, total, w, s, e, h);
  }
}

static void idle_keeps_cpu(u64 cases) {
  side = 1;
  for (u64 n = 0; n < cases; n++) {
    static Cpu before;
    enter(&cpu, 0, 0, 0);
    for (u32 i = 0; i < sizeof(Cpu) / 8; i++) ((u64 *)&cpu)[i] ^= rnd();
    before = cpu;
    memset((void *)mgr, 0, 0x1000); M64(mgr) = 0x777; M64(mgr + 0x278) = 1; M16(G(0x1498cc270ull)) = 0xffff;
    M64(BUDGET) = 0x7fff0000; M64(USE) = 0x7ffe0000;
    memset(&rt_stream_patch, 0, sizeof rt_stream_patch); SBP.wait_ms = WAIT_MS; SBP.refused = SBP.pools = 1; SBP.need = 0x20000;
    event_set = 0; memset(&pass, 0, sizeof pass); pass.step_event = pass.step_mark = pass.step_read = pass.step_free = pass.step_group = 99; step_no = 0;
    if (one_in(2)) pass.step_event = 1 + rnd() % 4;
    sb_idle(&cpu, mgr, (u64)(stack + STACK_SZ - 0x2000));
    CHECK((step_no || !WAIT_MS) && !memcmp(&before, &cpu, sizeof cpu), "registers case %llu: the Cpu changed (%d steps)", n, step_no);
  }
  printf("registers: %llu cases\n", cases);
}

int main(int argc, char **argv) {
  u64 cases = strtoull(argv[1], 0, 10);
  rng = strtoull(argv[2], 0, 10) * 0x9e3779b97f4a7c15ull | 1;
  IMG = VirtualAlloc(0, 0xB000000, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
  stack = VirtualAlloc(0, STACK_SZ, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
  arena = VirtualAlloc(0, ARENA_SZ, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
  if (!IMG || !stack || !arena) return 2;
  mgr = (u64)(arena + 0x180000);
  ret_to = G(0x140001000ull);
  context[2] = (u64)object; object[0] = (u64)vtable; vtable[0x268 / 8] = G(0x1450143f0ull);
  requests(cases);
  walks(cases / 20 + 1);
  loops(cases / 100 + 1);
  idle_keeps_cpu(cases / 100 + 1);
  printf("%llu checks, %llu failed\n", checks, bad);
  return bad != 0;
}
