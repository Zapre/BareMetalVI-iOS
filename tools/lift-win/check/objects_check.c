/* objects_check.c: the title's object loader with objects whose bytes are missing, on this PC. objects_check.py takes
 * the loader's lifted C out of a unit folder, builds this file around it and the host's own loader.rs, and runs it.
 *
 *   objects_check <title's executable> <cases> <seed>
 *
 * Each case is a new set of objects of four kinds, with things they need, parents, three ways an archive says where
 * bytes are, headers, whole and cut objects and objects without a file. A part of them has bytes that are not here,
 * and of a few the read fails though they seemed to be here. Objects are asked for, let go of and removed at random
 * for many rounds. A round is the title's own code: the walk of every shard (+0x258b150), the merge (+0x5441dc0),
 * the giving back (+0x9da750), and for every item that is read its last steps (+0x2593560). An object that the title
 * decodes itself (as its +0x2a8a870 says) is read as it is stored, in pieces, and goes through the title's queue for
 * that (+0x2a8ca50) and its worker (+0x19b4ec0).
 *
 * Models stand in for the choice of the next object to read, the reads, the decoder, the drawing side and the allocators.
 *
 * Checked: no object is made of bytes that did not arrive, or decoded from them (the title stops there), or before what it needs is there; an entry counts exactly
 * the entries that need it, after every round; when nothing is asked for any more, no entry, item or count is left,
 * but for objects whose read failed; nothing is read again and again; an object that is complete is loaded; each
 * missing object is told once; the descriptors of streams are read as the title reads them (+0x550db40).
 *
 * Each case is also run without the host's part, which must find objects made of missing bytes: the check sees the
 * fault it is for. */
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include "rt.h"

u8 *IMG;
#define G(va) ((u64)(IMG + ((va) - IMAGE_BASE)))
#define R(rva) ((u64)(IMG + (rva)))
#define M8(a) (*(u8 *)(a))
#define M16(a) (*(u16 *)(a))
#define M32(a) (*(u32 *)(a))
#define M64(a) (*(u64 *)(a))

static u64 rng, checks, bad;
static u64 rnd(void) { rng ^= rng << 13; rng ^= rng >> 7; rng ^= rng << 17; return rng * 0x2545f4914f6cdd1dull >> 11; }
static u32 one_in(u32 n) { return rnd() % n == 0; }
#define CHECK(ok, ...) do { checks++; if (!(ok)) { if (bad++ < 30) { printf("  case %u%s round %u: ", case_no, hold ? "" : " (without the host's part)", round_no); printf(__VA_ARGS__); printf("\n"); } } } while (0)
static u32 case_no, round_no, hold;

/* ---- the runtime ---- */
#define STACK_SZ 0x100000
static u8 *stack, *arena;
static u64 arena_at;
#define ARENA_SZ 0x4000000
static Cpu *cur;
static u8 teb[0x2000], tls[0x2000];
static u64 tls_array[4];
static const char *doing = "";
void rt_trap(const char *why) { printf("trap: %s (case %u round %u, %s)\n", why, case_no, round_no, doing); fflush(stdout); ExitProcess(3); }
void rt_de(Cpu *c, u64 ip, int overflow) { rt_trap("division"); ExitProcess(3); }
static void leave(Cpu *c, u64 rax) { c->r[0] = rax; c->r[4] += 8; }
static u64 take(u64 n) { u64 a = (arena_at + 15) & ~15ull; arena_at = a + n; if (arena_at > (u64)arena + ARENA_SZ) rt_trap("the arena is full"); memset((void *)a, 0, n); return a; }

typedef struct Loader Loader;
u32 loader_known(u64 base, u64 len);
Loader *loader_new(u64 base, u32 hold);
void loader_free(Loader *);
u32 loader_watch(Loader *, const u64 *ours);
u64 loader_call(Loader *, u32 method, u64 sp, const u64 *args);
u32 loader_guard(Loader *, u64 ours);
u64 loader_size(Loader *, u64 sp, const u64 *args);
void loader_frame(Loader *);
void loader_read(Loader *, u64 file, u64 offset, u32 len);
void loader_read_failed(Loader *, u64 file, u64 offset, u32 len);
u32 loader_proven(Loader *);
void loader_counts(Loader *, u32 *out);
void loader_stream(u64 descriptor, u32 form, u32 *out);
static Loader *L;

#define STUB(name, what) void f_##name(Cpu *c) { what; }
STUB(4d9c140, leave(c, take(c->r[2])))
STUB(4d9c130, leave(c, 0))
STUB(501e9e0, leave(c, 0))
STUB(4d9e0b0, leave(c, 0))
STUB(4e6fbd0, leave(c, 0))
STUB(4fc59d0, leave(c, 1))
STUB(5647140, c->r[4] += 8)
STUB(9d9750, leave(c, 0))
STUB(50e6310, leave(c, 0))
STUB(4e51f40, leave(c, 1))
STUB(55ae0a0, leave(c, 0))
STUB(55ae050, leave(c, 0))
STUB(4e70150, leave(c, 0))
STUB(1292b0, leave(c, 9))
STUB(323580, M32(c->r[1]) = 0; leave(c, 0))
STUB(4da2350, leave(c, c->r[1] & 0x7fff))
STUB(5f40560, memcpy((void *)c->r[1], (void *)c->r[2], c->r[8]); leave(c, c->r[1]))
STUB(5f40580, memset((void *)c->r[1], (u8)c->r[2], c->r[8]); leave(c, c->r[1]))
static u32 locked;
STUB(e8f70, if (locked++) rt_trap("the lock was taken twice"); M32(c->r[1]) = (u32)c->r[2]; leave(c, 0))
STUB(e8c30, if (!locked--) rt_trap("the lock was not held"); leave(c, 0))

/* ---- the objects ---- */
#define KINDS 4
#define PER 48
#define N (KINDS * PER)
typedef struct { u64 offset; u32 len, step; } Part;
typedef struct {
  u32 id, handle, kind;
  u32 deps[4], ndeps, parent;
  u32 form, headed, nofile, cut;      /* how the archive says where it is */
  u64 offset; u32 size;
  Part part[4]; u32 nparts;
  u8 absent, damaged;                 /* parts not here; parts whose read fails though they seem to be */
  u8 wanted, loaded, placed, arrived, in_table, told, late, reading;
  u32 reads, drops;
  u32 rec[6]; u64 cuts[8];
  u32 codec, hashes, raw;             /* decoded by the title: a codec for all of it, or one of two records */
  u64 flags[8];
} Obj;
static Obj ob[N];
static u64 mgr, ctx, pool, module[KINDS], device, info, file_object, props;
#define SHARDS 503
#define FILE_ID 0x77770000ull
#define METHOD(k) (R(0xB800000) + (k) * 16)
#define OURS(k) (R(0xB900000) + (k) * 16)
#define OUR_SIZE R(0xB980000)
static u32 first_of(u32 kind) { return 0x1000 * (kind + 1); }
static Obj *of(u32 id) { id &= 0xfffffff; u32 k = id / 0x1000 - 1; return k < KINDS && id % 0x1000 < PER ? &ob[k * PER + id % 0x1000] : 0; }
static Obj *obj(u32 id) { Obj *o = of(id); if (!o) { printf("id %x\n", id); rt_trap("an id of no object"); } return o; }
static u32 present, made_of_nothing, made_early, places, told_twice, decoded, decoded_nothing, not_decoded;
static u64 jobs;

static void m_place(Cpu *c, Obj *o) {
  places++;
  if (o->arrived != (1u << o->nparts) - 1 && !o->nofile) { made_of_nothing++; if (hold) CHECK(0, "object %x was made of bytes that did not arrive", o->id); }
  for (u32 i = 0; i < o->ndeps; i++) if (!obj(o->deps[i])->loaded) { made_early++; CHECK(0, "object %x was made without %x", o->id, o->deps[i]); }
  if (o->parent && !obj(o->parent)->loaded && !obj(o->parent)->placed) { made_early++; CHECK(0, "object %x was made without %x, which it is a part of", o->id, o->parent); }
  o->placed = 1;
  leave(c, 0);
}
static void m_depends(Cpu *c, Obj *o) {
  u64 list = c->r[8];
  for (u32 i = 0; i < o->ndeps; i++) { M32(list + 8 + 4 * M32(list + 4)) = o->deps[i]; M32(list + 4)++; }
  leave(c, 0);
}
static void method(Cpu *c, u32 slot) {
  Obj *o = 0;
  u32 index = (u32)(slot == 0x70 / 8 ? c->r[8] : c->r[2]), kind = 0;
  while (kind < KINDS && module[kind] != c->r[1]) kind++;
  if (kind == KINDS) rt_trap("a method of no kind");
  if (slot != 0x48 / 8 && slot != 0x50 / 8) o = obj(first_of(kind) + (index & 0x3fffff));
  switch (slot * 8) {
  case 0x18: m_place(c, o); return;
  case 0x20: leave(c, 0); return;                                  /* how much of its memory it still needs: all */
  case 0x28: if (o->nofile) o->placed = 1; leave(c, o->placed); return;
  case 0x60: o->drops++; o->placed = 0; o->arrived = 0; leave(c, 0); return;
  case 0x68: leave(c, o->loaded ? (u64)o : 0); return;
  case 0x70: memset((void *)c->r[2], 0, 0x68); leave(c, 0); return;
  case 0x98: leave(c, 0); return;
  case 0xa0: m_depends(c, o); return;
  case 0xd0: leave(c, 0); return;
  default: leave(c, 0); return;
  }
}
void f_4da2430(Cpu *c) { leave(c, module[obj((u32)c->r[8])->kind]); }
void f_4e700f0(Cpu *c) { Obj *o = obj((u32)c->r[2]); M32(c->r[1]) = o->parent ? o->parent : 0xfffffff; leave(c, c->r[1]); }
void f_4fd5f70(Cpu *c) {
  u64 e = c->r[1]; Obj *o = obj((u32)c->r[2]);
  M32(e) = (u32)c->r[2]; M64(e + 4) = 0x800000000fffffffull; M64(e + 0xc) = 0; M16(e + 0x14) = 0;
  M8(e + 0x16) = o->kind; M8(e + 0x17) = 0; M8(e + 0x18) = 4 | o->nofile; M8(e + 0x19) = 0; M16(e + 0x1a) = 9;
  leave(c, e);
}

/* ---- the decoder of whole objects: its two forms (streams, and one piece) ---- */
static void decode(Cpu *c) {
  u64 d = c->r[2]; Obj *o = &ob[M16(d + 0x58)];
  if (!o->raw) rt_trap("an object is decoded that the title does not decode");
  /* (the title takes a header off the size in the first form alone, and there always) */
  if (M64(d + 8) != o->size + (o->headed ? 0x10 : 0) - (o->form ? 0 : 0x10)) CHECK(0, "object %x is decoded from %llx bytes, it has %x", o->id, M64(d + 8), o->size);
  decoded++;
  /* the title's decoder fails here, and its worker stops the title */
  if (o->arrived != (1u << o->nparts) - 1) { decoded_nothing++; if (hold) CHECK(0, "object %x is decoded from bytes that did not arrive", o->id); }
  M64(d + 0x10) = M64(d + 8);
  leave(c, 1);
}
STUB(1330cd0, decode(c))
STUB(1331380, decode(c))
STUB(5930, leave(c, 1))

/* ---- the archive ---- */
void f_4efca30(Cpu *c) { leave(c, (u32)c->r[2] >> 16 == 3 ? device : 0); }
static u64 record(u64 hash, u32 handle) {
  Obj *o = &ob[(u16)handle];
  u64 at = o->offset - (o->headed ? 0x10 : 0), size = o->size + (o->headed ? 0x10 : 0);
  if (at & 15 || size & 15) rt_trap("a place in the archive that is not aligned");
  if (hash == 0xe0c12d7a5d4884c5ull) return o->cut ? (u64)o->cuts : 0;
  if (hash == 0x286030a358a789fbull) { if (o->hashes == 3) o->flags[7] = 4; return o->hashes & 1 ? (u64)o->flags : 0; }
  if (hash == 0xa096526ac706b66bull) return o->hashes & 2 ? (u64)o->flags : 0;
  if (hash == 0xba180afb232d1b4bull && o->form == 0) { o->rec[2] = size >> 4; o->rec[3] = at >> 4; o->rec[4] = o->codec << 8; return (u64)o->rec; }
  if (hash == 0x33f70dfaf2c50989ull && o->form == 1) { M64(o->rec) = at >> 4 | 0xabull << 40 | (u64)o->codec << 48; M64(o->rec + 2) = size >> 4 | 0xcdull << 40; return (u64)o->rec; }
  if (hash == 0x4eaa16dd829995bcull && o->form == 2) { o->rec[0] = size >> 4; o->rec[1] = at >> 4; o->rec[3] = o->codec << 24; return (u64)o->rec; }
  return 0;
}
void f_38300(Cpu *c) { leave(c, record(c->r[2], (u32)c->r[8])); }
void f_28ce1b0(Cpu *c) { leave(c, record(c->r[2], (u32)c->r[8]) != 0); }

#include "functions.h"

static void dispatch(Cpu *c, u64 at) {
  if (at - METHOD(0) < 0x100 * 16) { method(c, (at - METHOD(0)) / 16); return; }
  if (at - OURS(0) < 7 * 16) {
    Cpu *was = cur; cur = c;
    u64 a[4] = {c->r[1], c->r[2], c->r[8], c->r[9]};
    c->r[0] = loader_call(L, (at - OURS(0)) / 16, c->r[4], a);
    if ((at - OURS(0)) / 16 == 2 && !c->r[0]) {
      /* not made: the walk keeps it for good, counted once more */
      u32 k = 0; while (module[k] != a[0]) k++;
      Obj *o = &ob[k * PER + (a[1] & 0x3fffff)];
      CHECK(o->told, "object %x was not made and not told", o->id);
      o->late = 1;
    }
    cur = was; c->r[4] += 8; return;
  }
  if (at == OUR_SIZE) {
    Cpu *was = cur; cur = c;
    u64 a[4] = {c->r[1], c->r[2], c->r[8], c->r[9]};
    c->r[0] = loader_size(L, c->r[4], a);
    cur = was; c->r[4] += 8; return;
  }
  u64 rva = at - (u64)IMG;
  for (u32 i = 0; i < sizeof REAL / sizeof *REAL; i++) if (REAL[i].rva == rva) { REAL[i].f(c); return; }
  printf("at %llx\n", rva); rt_trap("a call of something else");
}
void rt_dispatch(Cpu *c, u64 at) { dispatch(c, at); }
u64 host_call(u64 at, const u64 *args, u32 n) {
  static const u8 reg[4] = {1, 2, 8, 9};
  Cpu c; Cpu *was = cur;
  memset(&c, 0xa5, sizeof c);           /* the host may rely on nothing else */
  c.gs_base = (u64)teb;
  c.r[4] = ((cur ? cur->r[4] - 0x200 : (u64)stack + STACK_SZ - 0x100) & ~15ull) - 0x38;
  if (c.r[4] < (u64)stack + 0x4000) rt_trap("the stack is full");
  M64(c.r[4]) = 0;
  for (u32 i = 0; i < n; i++) c.r[reg[i]] = args[i];
  /* what the callee must keep */
  u64 sp = c.r[4];
  if (at - (u64)IMG == 0x4e700f0) { f_4e700f0(&c); return c.r[0]; }
  if (at - (u64)IMG == 0xe8f70) { f_e8f70(&c); return c.r[0]; }
  if (at - (u64)IMG == 0xe8c30) { f_e8c30(&c); return c.r[0]; }
  cur = 0;
  dispatch(&c, at);
  cur = was;
  if (c.r[4] != sp + 8) rt_trap("the stack is not where it was");
  return c.r[0];
}
#define RUN(rva, ...) host_call(R(rva), (u64[]){__VA_ARGS__}, sizeof((u64[]){__VA_ARGS__}) / 8)

static int in_part(Obj *o, u64 offset, u32 len) { for (u32 i = 0; i < o->nparts; i++) if (o->part[i].offset == offset && o->part[i].len == len) return i; return -1; }
static u32 asked_elsewhere;
u32 host_held(u64 file, u64 offset, u32 len) {
  if (file != FILE_ID) return 2;
  for (u32 i = 0; i < N; i++) {
    if (ob[i].raw) { if (ob[i].part[0].offset == offset && ob[i].size == len) return !ob[i].absent; continue; }
    int p = ob[i].nofile ? -1 : in_part(&ob[i], offset, len); if (p >= 0) return !(ob[i].absent >> p & 1);
  }
  asked_elsewhere++;
  CHECK(0, "bytes of no object were worked out: %llx +%x", offset, len);
  return 2;
}
void host_missing(u32 id, u32 kind, u32 ranges, u64 bytes, u32 need, u32 late) {
  Obj *o = obj(id);
  CHECK(kind == o->kind, "object %x told as of kind %u", id, kind);
  CHECK(!o->told, "object %x told twice", id);
  o->told = 1;
  if (ranges) {
    u64 want = 0; u32 n = 0;
    for (u32 i = 0; i < o->nparts; i++) if (((late ? o->absent | o->damaged : o->absent) >> i & 1) || (!late && o->damaged >> i & 1)) { want += o->part[i].len; n++; }
    if (o->raw && n) { want = o->size; if (late) want += 0x10; }
    CHECK(n && bytes <= want, "object %x: %u ranges, %llu bytes told, %u, %llu missing", id, ranges, bytes, n, want);
  } else CHECK(need, "object %x told without a reason", id);
}

/* ---- the loader's state ---- */
static u64 shard(u32 s) { return mgr + 0x20 + s * 0xa0; }
static u64 entry(u32 id) {
  u64 t = shard(id % SHARDS) + 16 * M32(mgr + 0x14);
  for (u32 i = 0; i < M32(t + 4); i++) if ((M32(M64(t + 8) + i * 0x1c) & 0xfffffff) == id) return M64(t + 8) + i * 0x1c;
  return 0;
}
static u32 st(u64 e) { return M16(e + 0x1a) >> 5 & 15; }
#define ITEM 0xb0
#define ITEMS 400
static u64 item_at(u32 i) { return M64(pool + 0x18) + i * ITEM; }
static u32 slot_of(u64 item) { return (item - M64(pool + 0x18)) / ITEM; }
static void item_free(u64 item) {
  u32 i = slot_of(item);
  if (!(M8(M64(pool + 0x40) + i / 8) >> i % 8 & 1)) rt_trap("an item was freed twice");
  M8(M64(pool + 0x40) + i / 8) &= ~(1 << i % 8);
  M16(item) = M32(pool + 0x38); M32(pool + 0x38) = i; M64(pool + 0x28)--;
}

typedef struct { u64 item, second; u32 rec[4]; u32 wait; } Read;
static Read reading[ITEMS]; static u32 nreading;

static void cut_up(Obj *o) {
  /* the streams of an object as an archive describes them, and where the title reads them */
  o->nparts = o->cut ? 1 + rnd() % 4 : 1;
  u64 at = o->offset;
  u32 form = o->cut ? 2 + rnd() % 3 : 0;
  for (u32 i = 0; i < o->nparts; i++) {
    u32 pad = o->cut ? rnd() % 16 : 0, space = (1 + rnd() % 0xff) * 16;
    if (form == 3) space = 16 * (1 + rnd() % 0xffe) ;
    u32 len = space - pad;
    u64 d = 0;
    if (form == 2) d = (u64)pad << 58 | (u64)(space >> 4) << 32 | rnd() % 0xffffff0 >> 4;
    if (form == 3) { d = (u64)(0x10000 - len) << 16 | rnd() & 0xffff; if ((d >> 16 & 15) != pad) rt_trap("a stream's padding"); }
    if (form == 4) d = (u64)pad << 52 | (u64)(space >> 4) << 28 | rnd() & 0xfffffff;
    o->cuts[1 + i] = d;
    o->part[i] = (Part){at, len, space};
    at += space;
  }
  o->size = at - o->offset;
  if (o->cut) { M32(o->cuts) = 8; M16((u64)o->cuts + 4) = o->nparts; M8((u64)o->cuts + 7) = form; }
}

static void set_up(void) {
  arena_at = (u64)arena;
  memset(ob, 0, sizeof ob); nreading = 0; locked = 0; cur = 0;
  mgr = take(0x17000); ctx = take(0x2ca8 * 2); pool = take(0x400);
  M64(R(0x764b240)) = mgr; M64(R(0x7bc5d90)) = pool; M32(R(0x764aa00)) = 100; M8(R(0x788fba0)) = 0;
  M16(mgr + 0x16700) = 0xffff; M16(mgr + 0x16702) = 0xffff; M32(mgr + 0x16980) = 0xfffffff;
  M64(mgr + 0x16850) = take(0x1000);
  M32(mgr + 0x1670c) = 1; M64(mgr + 0x16710) = ctx;
  M32(ctx + 0x10) = 64; M64(ctx + 0x18) = take(64 * 12); M32(ctx + 0x20) = 64; M64(ctx + 0x28) = take(64 * 4);
  M64(ctx + 0x38) = ctx + 0x40; M32(ctx + 0x30) = 1; M64(ctx + 0x50) = ctx + 0x58; M32(ctx + 0x48) = 1;
  for (u32 s = 0; s < SHARDS; s++) {
    M64(shard(s) + 0x38) = take(64); M32(shard(s) + 0x40) = 16; M32(shard(s) + 0x44) = 1; M64(shard(s) + 0x48) = take(64); M64(shard(s) + 0x78) = take(64);
    M64(shard(s) + 0x28) = take(N * 8); M32(shard(s) + 0x20) = 1;
  }
  M64(pool + 0x18) = take(ITEMS * ITEM); M32(pool + 0x20) = ITEM; M64(pool + 0x40) = take(64); M64(pool + 0x50) = take(64);
  for (u32 i = 0; i < ITEMS; i++) M16(item_at(i)) = i + 1 < ITEMS ? i + 1 : 0xfffe;
  /* the archive's device, over one plain file */
  M64(R(0x62fd480) + 0x2e0) = R(0x1330ad0); M64(R(0x62fd480) + 0x2e8) = R(0x1331670); M64(R(0x62fd480) + 0x2f0) = R(0x4f885c0);
  M64(R(0x62fd480) + 0x2f8) = R(0xf62e0); M64(R(0x62fd480) + 0x308) = R(0x5523db0); M64(R(0x62fd480) + 0x318) = R(0x4efca60);
  /* the queue of objects to decode: a ring of free jobs and one of jobs that wait */
  jobs = take(0xa41b8); M64(R(0x7bc7f88)) = jobs; M64(jobs + 0xa4190) = take(0x100);
  for (u32 q = 0; q < 2; q++) {
    u64 ring = jobs + (q ? 0x9c028 : 0x9c000); u32 room = 0x800;
    M32(ring) = room; M32(ring + 8) = q ? 0 : room; M64(ring + 0x10) = take(4 * room); M64(ring + 0x18) = take(4 * room);
    for (u32 i = 0; i < room; i++) { M32(M64(ring + 0x10) + 4 * i) = q ? i : i + 1; M32(M64(ring + 0x18) + 4 * i) = q ? 0 : i | 0x10000; }
  }
  device = take(0x100); info = take(0x100); file_object = take(0x40); u64 plain = take(0x40), plain_table = take(0x300);
  M64(device) = R(0x62fd480); M64(device + 8) = info; M64(device + 0x58) = device;
  M64(info + 0x10) = plain; M64(info + 0x18) = file_object; M64(info + 0x20) = rnd() % 64 << 12; M64(plain) = plain_table; M64(plain_table + 0x1f8) = R(0x55b1fb0);
  M64(file_object) = FILE_ID;
  M64(R(0x62fd480) + 0x78) = R(0x5ebdac0); M64(R(0x62fd480) + 0x3f0) = R(0x28ce0a0); M64(R(0x62fd480) + 0x3f8) = R(0x28ce0b0);
  M64(R(0x98d4b30)) = take(0x40); M64(R(0x7bc7fc0)) = 0; M64(R(0x8fdce30)) = take(0x100); M32(R(0x764a92c)) = 0x33;
  M64(R(0xabcc598)) = take(4 * 0x6000); M64(R(0xabcc5b0)) = take(0x6000 / 8);
  M64(R(0xabcd210)) = take(8 * 8); M16(R(0xabcd208)) = KINDS;
  for (u32 k = 0; k < KINDS; k++) {
    /* two kinds share a table, and lie at the title's place for such */
    u64 table = R(0xBA00000) + (k == 3 ? 2 : k) * 0x200;
    for (u32 i = 0; i < 0x40; i++) M64(table + 8 * i) = METHOD(i);
    module[k] = take(0x100); M64(module[k]) = table; M32(module[k] + 8) = first_of(k); M32(module[k] + 0xc) = k;
    M64(M64(R(0xabcd210)) + 8 * k) = module[k];
  }
  u64 at = 0x100000;
  u32 missing_in = 2 + rnd() % 12;
  for (u32 i = 0; i < N; i++) {
    Obj *o = &ob[i];
    o->kind = i / PER; o->id = first_of(o->kind) + i % PER;
    o->form = rnd() % 3; o->headed = one_in(2); o->nofile = o->kind == 2 && one_in(3); o->cut = one_in(2);
    o->offset = at + 0x10; cut_up(o);
    /* (one that is no longer than a header leaves nothing to decode) */
    if (!o->nofile && o->size > 0x10 && one_in(4)) { if (one_in(2)) o->codec = 1 + rnd() % 3; else o->hashes = 1 + rnd() % 3; }
    M32(M64(R(0xabcc598)) + 4 * o->id) = o->nofile ? 0x3ffff : 3 << 16 | i;
    if (o->headed) M32(M64(R(0xabcc5b0)) + (o->id >> 5) * 4) |= 1u << (o->id & 31);
    at += (o->size + 0x40 + 15) & ~15ull;
    if (o->kind < 2) {
      o->ndeps = rnd() % 4;
      for (u32 d = 0; d < o->ndeps; d++) {
        u32 k = o->kind == 0 ? 1 + rnd() % 2 : 2, id;
        int again;
        do { id = first_of(k) + rnd() % PER; again = 0; for (u32 e = 0; e < d; e++) again |= o->deps[e] == id; } while (again);
        o->deps[d] = id;
      }
    }
    if (o->kind == 0 && one_in(3)) o->parent = first_of(3) + rnd() % PER;
    if (!o->nofile && case_no % 8 && one_in(missing_in)) o->absent = 1 + rnd() % ((1u << o->nparts) - 1);
    else if (!o->nofile && case_no % 8 && one_in(40)) o->damaged = 1 + rnd() % ((1u << o->nparts) - 1);
  }
  /* the part of the archive's directory that lies in front: its base */
  for (u32 i = 0; i < N; i++) for (u32 p = 0; p < ob[i].nparts; p++) ob[i].part[p].offset += M64(info + 0x20);
  /* the title's own word for which objects it decodes itself */
  for (u32 i = 0; i < N; i++) if (!ob[i].nofile) {
    ob[i].raw = RUN(0x2a8a870, 3 << 16 | i) & 0xff;
    CHECK(ob[i].raw == (ob[i].codec || ob[i].cut && ob[i].hashes >= 2), "object %x is raw %u, codec %u, records %u, cut %u", ob[i].id, ob[i].raw, ob[i].codec, ob[i].hashes, ob[i].cut);
  }
}

/* ---- a round ---- */
static u64 swap64(u64 at) { u64 v = M64(at); M64(at) = 0; return v; }
static void ask(Obj *o) {
  u64 s = shard(o->id % SHARDS); u32 n = M16(s + 0x30);
  o->wanted = 1;
  M32(M64(s + 0x28) + n * 8) = o->id; M16(M64(s + 0x28) + n * 8 + 4) = rnd() % 4; M8(M64(s + 0x28) + n * 8 + 6) = 0x10;
  M16(s + 0x30) = n + 1;
}
static void let_go(Obj *o) { u64 e = entry(o->id); o->wanted = 0; if (e) M8(e + 0x19) &= ~0x10; }

static u32 exact;                       /* steps_check.c: every read is chosen at once and arrives when it says */
static void issue(void) {
  /* the title's choice among what can be read: all of it here, a few left for a later round */
  u32 n = M32(ctx + 0x14); M32(ctx + 0x14) = 0;
  for (u32 i = 0; i < n; i++) {
    u32 id = M32(M64(ctx + 0x18) + 12 * i); Obj *o = obj(id); u64 e = entry(id);
    if (!e || st(e) != 3 || o->reading || (!exact && one_in(4))) continue;
    CHECK(!o->loaded, "object %x is read though it is there", id);
    u64 item = RUN(0x9db960, pool, id, 0);
    if (!item) continue;
    RUN(0x9db920, e, 4);
    o->reading = 1; o->reads++; o->arrived = 0;
    u64 second = 0;
    if (o->raw) {
      /* read as it is stored, over its streams and what lies between them */
      second = RUN(0x9db960, pool, id, 0);
      if (!second) rt_trap("no item is left");
      u64 at = o->part[0].offset, end = at + o->size;
      u32 step = 16 * (1 + rnd() % 0x1000), gone = 0;
      if (step < o->size / 64) step = o->size / 64 + 15 & ~15u;
      for (; at < end; at += step) {
        u32 len = min(step, end - at), lost = 0;
        for (u32 p = 0; p < o->nparts; p++) if (((o->absent | o->damaged) >> p & 1) && at < o->part[p].offset + o->part[p].len && o->part[p].offset < at + len) lost = 1;
        loader_read(L, FILE_ID, at, len);
        if (lost) { loader_read_failed(L, FILE_ID, at, len); gone = 1; }
      }
      if (!gone) o->arrived = (1u << o->nparts) - 1;
      M8(second + 8) = 1; M8(second + 9) = 0; M64(second + 0x18) = 0x30000; M64(second + 0x20) = 0x40000; M64(second + 0x28) = o->size + 0x100;
    } else for (u32 p = 0; p < o->nparts; p++) {
      /* an object that is not cut is read in pieces */
      u32 step = o->cut ? o->part[p].len : one_in(2) ? o->part[p].len : (o->part[p].len / 32 + 1) * 16;
      int lost = (o->absent | o->damaged) >> p & 1;
      for (u32 a = 0; a < o->part[p].len; a += step) {
        u32 len = min(step, o->part[p].len - a);
        loader_read(L, FILE_ID, o->part[p].offset + a, len);
        if (lost && a == 0) loader_read_failed(L, FILE_ID, o->part[p].offset + a, len);
      }
      if (!lost) o->arrived |= 1 << p;
    }
    M8(item + 8) = 1; M8(item + 9) = 0; M64(item + 0x18) = 0x10000; M64(item + 0x20) = 0x20000; M64(item + 0x28) = o->size;
    reading[nreading++] = (Read){item, second, {id, 3 << 16 | (u32)(o - ob), (o->raw ? 8 | 0x200000 : 9) | o->kind << 5, slot_of(item) | (o->raw ? slot_of(second) << 16 : 0xffff0000)}, exact ? ~0u : rnd() % 4};
  }
}
static u32 retries;
static void finish_reads(void) {
  u32 left = 0;
  for (u32 i = 0; i < nreading; i++) {
    Read r = reading[i];
    /* the title's first step, before the reads: what the object is a part of has been made (or given up) */
    Obj *up = obj(r.rec[0])->parent ? obj(obj(r.rec[0])->parent) : 0;
    if (up && !up->loaded && !up->placed && !up->late) { reading[left++] = r; continue; }
    if (r.wait) { r.wait--; reading[left++] = r; continue; }
    u8 done[16] = {0};
    u32 all = decoded, step = r.rec[2] & 31;
    RUN(0x2593560, pool, (u64)r.rec, (u64)done, (u64)done);
    if (r.second && M8(r.second + 0xa0) == 3) { item_free(r.second); r.second = 0; }
    if (step == 8) {
      /* its job is queued; the title's worker takes it, now or while the item is asked again */
      CHECK(!done[0] && (r.rec[2] & 31) == 9, "the item of %x is at step %u after the decoder's queue", r.rec[0], r.rec[2] & 31);
      if (one_in(2)) { u8 again[16] = {0}; RUN(0x2593560, pool, (u64)r.rec, (u64)again, (u64)again); CHECK(!again[0] && (r.rec[2] & 31) == 9, "the item of %x did not wait for the decoder", r.rec[0]); }
      RUN(0x19b4ec0, jobs);
      CHECK(M32(jobs + 0x9c02c) == M32(jobs + 0x9c030) && M32(jobs + 0x9c008) - M32(jobs + 0x9c004) == 0x800, "a job is left");
      if (decoded == all) { not_decoded++; CHECK(hold && obj(r.rec[0])->absent | obj(r.rec[0])->damaged, "object %x is complete and not decoded", r.rec[0]); }
    }
    if (!done[0]) { retries++; reading[left++] = r; continue; }
    CHECK(M8(r.item + 0xa0) == 8, "an item is in state %x", M8(r.item + 0xa0));
    obj(r.rec[0])->reading = 0;
  }
  nreading = left;
}
static void drain(void) {
  for (u32 k = 0; k < 19; k++) {
    /* loaded */
    for (u64 it = swap64(mgr + 0x16718 + 8 * k); it;) {
      u64 next = M64(it + 0x80); Obj *o = obj(M32(it)); u32 id = o->id;
      CHECK(o->placed && !o->loaded, "object %x is over: made %u, loaded %u", id, o->placed, o->loaded);
      o->loaded = 1; M32(M64(mgr + 0x16850) + id / 32 * 4) |= 1u << id % 32;
      item_free(it); it = next;
    }
    /* to be unloaded: its entry is gone */
    for (u64 it = k < 17 ? swap64(mgr + 0x167b0 + 8 * k) : 0; it;) {
      u64 next = M64(it + 0x80); Obj *o = obj(M32(it)); u32 id = o->id;
      o->loaded = 0; o->placed = 0; o->arrived = 0; M32(M64(mgr + 0x16850) + id / 32 * 4) &= ~(1u << id % 32);
      item_free(it); it = next;
    }
  }
}
static void counts(void) {
  /* what every entry is counted by */
  static u32 want[N]; memset(want, 0, sizeof want);
  u32 other = 0;
  for (u32 i = 0; i < N; i++) {
    u64 e = entry(ob[i].id); ob[i].in_table = e != 0;
    if (!e || st(e) == 0) continue;
    if (ob[i].late) want[i]++;
    for (u32 d = 0; d < ob[i].ndeps; d++) want[obj(ob[i].deps[d]) - ob]++;
    if (M8(e + 0x18) & 2) want[obj(ob[i].parent) - ob]++;
  }
  for (u32 i = 0; i < N; i++) {
    u64 e = entry(ob[i].id);
    if (!e) { CHECK(!want[i], "object %x is counted %u times and has no entry", ob[i].id, want[i]); continue; }
    u32 n = M16(e + 0x14);
    CHECK(n == want[i], "object %x (state %u%s) counts %u, %u need it", ob[i].id, st(e), ob[i].late ? ", failed" : "", n, want[i]);
    if (hold && ob[i].absent && loader_proven(L)) CHECK(st(e) != 5, "object %x is loaded and has no bytes", ob[i].id);
  }
}
static u32 removed_by_title;
static void round_of(int asking) {
  round_no++;
  if (asking) for (u32 i = rnd() % 10; i--;) { Obj *o = &ob[rnd() % N]; if (o->wanted) let_go(o); else ask(o); }
  doing = "walk";
  M32(mgr + 0x10) = 1;
  for (u32 s = 0; s < SHARDS; s++) RUN(0x258b150, mgr, ctx, s);
  doing = "merge";
  RUN(0x5441dc0, mgr);
  doing = "give back";
  RUN(0x9da750, 1, ctx);
  doing = "reads";
  issue();
  drain();
  counts();
  finish_reads();
  doing = "removal";
  /* the title's own removal of an entry nobody counts */
  if (one_in(3)) for (u32 k = 0; k < 8; k++) {
    Obj *o = &ob[rnd() % N]; u64 e = entry(o->id);
    if (!e || o->wanted || o->reading || st(e) == 5 || st(e) == 4 || M16(e + 0x14)) continue;
    u32 was = st(e), d = o->drops;
    if (RUN(0xe9520, mgr, o->id, 0) & 0xff) { removed_by_title += was == 6; CHECK(!entry(o->id) && o->drops == d + 1, "object %x (state %u) was not removed", o->id, was); }
  }
  counts();
  doing = "frame";
  if (hold) {
    if (one_in(4)) { M32(mgr + 0x10) = 1; loader_frame(L); M32(mgr + 0x10) = 0; }
    loader_frame(L);
  }
  counts();
  CHECK(!locked, "the lock is still held");
}

static u32 total[5], total_made, base_made, base_decoded, total_told, kept, rounds, loaded_all, proven_cases;
static void one(u64 seed, u32 with) {
  rng = seed; hold = with; round_no = 0; made_of_nothing = made_early = decoded_nothing = 0;
  set_up();
  L = loader_new((u64)IMG, with);
  u64 ours[7]; for (u32 i = 0; i < 7; i++) ours[i] = OURS(i);
  u32 n = loader_watch(L, ours);
  CHECK(n == 3 && loader_watch(L, ours) == 3, "%u tables watched", n);
  CHECK(loader_guard(L, OUR_SIZE), "the archive's table is not as expected");
  u32 most = 60 + rnd() % 200;
  while (round_no < most) round_of(1);
  /* everything that is complete, with all it needs, is loaded when it is asked for */
  for (u32 i = 0; i < N; i++) if (!ob[i].wanted) ask(&ob[i]);
  while (round_no < most + 60) round_of(0);
  for (u32 i = 0; i < N && with; i++) {
    Obj *o = &ob[i]; int whole = !(o->absent | o->damaged) || o->nofile;
    for (u32 d = 0; d < o->ndeps; d++) { Obj *a = obj(o->deps[d]); whole &= !(a->absent | a->damaged) || a->nofile; for (u32 f = 0; f < a->ndeps; f++) { Obj *b = obj(a->deps[f]); whole &= !(b->absent | b->damaged) || b->nofile; } }
    if (o->parent) { Obj *a = obj(o->parent); whole &= !(a->absent | a->damaged); }
    if (whole) { CHECK(o->loaded, "object %x is complete and not loaded (state %u)", o->id, entry(o->id) ? st(entry(o->id)) : 99); loaded_all++; }
    else CHECK(!o->loaded && o->told, "object %x is not complete: loaded %u, told %u", o->id, o->loaded, o->told);
  }
  /* no reads for what stays away */
  static u32 reads[N]; for (u32 i = 0; i < N; i++) reads[i] = ob[i].reads;
  while (round_no < most + 80) round_of(0);
  for (u32 i = 0; i < N && with; i++) CHECK(reads[i] == ob[i].reads, "object %x is read again and again", ob[i].id);
  /* and nothing is left when nothing is wanted */
  for (u32 i = 0; i < N; i++) if (ob[i].wanted) let_go(&ob[i]);
  while (round_no < most + 200) round_of(0);
  u32 late = 0, items = 0, held_items = 0;
  if (with) {
    static u8 kept_by[N]; memset(kept_by, 0, sizeof kept_by);
    for (u32 i = 0; i < N; i++) if (ob[i].late) { late++; kept_by[i] = 1; }
    for (u32 again = 1; again;) { again = 0; for (u32 i = 0; i < N; i++) if (kept_by[i]) {
      for (u32 d = 0; d < ob[i].ndeps; d++) { u32 j = obj(ob[i].deps[d]) - ob; if (!kept_by[j]) kept_by[j] = again = 1; }
      if (ob[i].parent) { u32 j = obj(ob[i].parent) - ob; if (!kept_by[j]) kept_by[j] = again = 1; } } }
    for (u32 i = 0; i < N; i++) CHECK(!entry(ob[i].id) || kept_by[i], "object %x is left, state %u", ob[i].id, st(entry(ob[i].id)));
    for (u32 i = 0; i < ITEMS; i++) items += M8(M64(pool + 0x40) + i / 8) >> i % 8 & 1;
    CHECK(items == late, "%u items are left, %u reads failed", items, late);
    CHECK(!decoded_nothing, "%u objects were decoded from missing bytes", decoded_nothing);
    CHECK(!made_of_nothing && !made_early, "%u objects were made of missing bytes", made_of_nothing);
    u32 c[5]; loader_counts(L, c); for (u32 i = 0; i < 5; i++) total[i] += c[i];
    CHECK(c[4] == 0, "%u things were not as expected", c[4]);
    CHECK(c[2] == late, "%u failed reads counted, %u kept", c[2], late);
    proven_cases += loader_proven(L);
    for (u32 i = 0; i < N; i++) total_told += ob[i].told;
    kept += late; rounds += round_no;
  } else { base_made += made_of_nothing; base_decoded += decoded_nothing; }
  loader_free(L);
}

/* The host reads the descriptors of an object's streams as the title does (+0x550db40). */
static void descriptors(void) {
  for (u32 i = 0; i < 1000000; i++) {
    u64 d = rnd() << 32 ^ rnd(); u32 form = 1 + rnd() % 5, theirs[5], ours[2];
    RUN(0x550db40, d, form, (u64)theirs);
    loader_stream(d, form, ours);
    CHECK(ours[0] == theirs[0] && ours[1] == theirs[3], "descriptor %llx of form %u: %x in %x, the title has %x in %x", d, form, ours[0], ours[1], theirs[0], theirs[3]);
  }
}

static void map_title(const char *path) {
  HANDLE f = CreateFileA(path, GENERIC_READ, FILE_SHARE_READ, 0, OPEN_EXISTING, 0, 0), m = CreateFileMappingA(f, 0, PAGE_READONLY, 0, 0, 0);
  const u8 *pe = MapViewOfFile(m, FILE_MAP_READ, 0, 0, 0);
  if (!pe) { printf("%s cannot be read\n", path); ExitProcess(2); }
  const IMAGE_NT_HEADERS64 *nt = (const void *)(pe + *(const u32 *)(pe + 0x3c));
  const IMAGE_SECTION_HEADER *s = IMAGE_FIRST_SECTION(nt);
  for (u32 i = 0; i < nt->FileHeader.NumberOfSections; i++) memcpy(IMG + s[i].VirtualAddress, pe + s[i].PointerToRawData, min(s[i].SizeOfRawData, s[i].Misc.VirtualSize));
  UnmapViewOfFile(pe); CloseHandle(m); CloseHandle(f);
  if (!loader_known((u64)IMG, 0xB000000)) { printf("the executable's code is not the one expected\n"); ExitProcess(2); }
  IMG[0x258c664] ^= 1; if (loader_known((u64)IMG, 0xB000000)) { printf("another build is taken for the known one\n"); ExitProcess(2); } IMG[0x258c664] ^= 1;
}

static LONG CALLBACK fault(EXCEPTION_POINTERS *e) {
  printf("fault %lx of %llx, code at %llx (case %u round %u, %s)\n", e->ExceptionRecord->ExceptionCode, e->ExceptionRecord->NumberParameters > 1 ? (u64)e->ExceptionRecord->ExceptionInformation[1] : 0,
         (u64)e->ExceptionRecord->ExceptionAddress - (u64)GetModuleHandleA(0), case_no, round_no, doing);
  ExitProcess(4);
}
int main(int argc, char **argv) {
  setvbuf(stdout, 0, _IONBF, 0);
  AddVectoredExceptionHandler(1, fault);
  u32 cases = atoi(argv[2]); u64 seed = strtoull(argv[3], 0, 10);
  IMG = VirtualAlloc(0, 0xC000000, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
  stack = VirtualAlloc(0, STACK_SZ, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
  arena = VirtualAlloc(0, ARENA_SZ, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
  if (!IMG || !stack || !arena) return 2;
  map_title(argv[1]);
  M64(teb + 0x30) = (u64)teb; M64(teb + 0x58) = (u64)tls_array; tls_array[0] = (u64)tls; tls[0x1440] = 1;
  rng = seed * 0x9e3779b97f4a7c15ull | 1;
  descriptors();
  for (case_no = 0; case_no < cases; case_no++) {
    u64 s = (seed * 1000003 + case_no) * 0x9e3779b97f4a7c15ull | 1;
    one(s, 0);
    one(s, 1);
  }
  printf("%u cases of %u objects, %u rounds of the title's loader\n", cases, N, rounds);
  printf("without the host's part: %u objects made of bytes that did not arrive, %u decoded from such bytes\n", base_made, base_decoded);
  printf("decoded by the title's worker: %u; queued with nothing to decode: %u\n", decoded, not_decoded);
  printf("with it: 0 expected; held %u times, given up %u, removed by the title while held %u, failed reads %u, told %u, relied on in %u cases\n", total[0], total[1], removed_by_title, total[2], total_told, proven_cases);
  printf("complete objects asked for and loaded at the end: %u; items that waited for what they need: %u\n", loaded_all, retries);
  CHECK(base_made && base_decoded && not_decoded, "the check never saw the faults it is for");
  printf("%llu checks, %llu failed\n", checks, bad);
  return bad != 0;
}
