/* step_check.c: the three functions step_patch.py changes, three ways on this PC: the title's own x86-64 code, its
 * lifted C (b_*), and the lifted C after step_patch.py (a_*). step_check.py takes the lifted C from the unit folders,
 * builds this file around it and runs it.
 *
 *   step_check <image.exe> <cases> <seed> [<library>]
 *
 * The image is laid out as the loader maps it, wherever there is room. The functions they call are models here, the
 * same for all three sides (in the title's code their first bytes become a jump to the model), except f_5305350 and
 * f_43bebf0, which call nothing and run as themselves.
 *
 * THE SMOOTHING OF A PERSON'S POINT, f_102ffa0. A case sets up a person, the step of the main clock and what the models
 * answer, runs each side from the same bytes, and compares the person's memory and the calls that were made.
 *
 * own    the lifted C before the change against the title's code. Bit for bit, except where a reciprocal square root
 *        estimate is used (the cut to 0.75 from the goal, and f_5305350): this PC's processor has another table for
 *        it than the console's, which the lifted code has. Those are compared to 1 part in 10,000 and counted.
 * same   after against before, bit for bit: whenever 18 * step is 1 or less, or the point is not taken towards its goal.
 * whole  after, where 18 * step is over 1: bit for bit what the code before gives at the step where 18 * step is
 *        exactly 1, and what the title's own code gives there.
 * rest   frames in a row with one goal, at steps from 16 to 250 ms: before and the title's code swing at 0.75 from the
 *        goal for ever from 112 ms on; after is at the goal with the first frame from 56 ms on, and the same as before
 *        up to 55 ms.
 *
 * THE TURN TOWARDS A LINE OF POINTS, f_4b4fc60. A case sets up the heading of whoever follows the line, the line's
 * direction and the step; what is compared is the direction the function hands on (to f_2e5b80), and the calls.
 *
 * turn own, same, whole  as above; the share of the way is 10 * step here, so "same" is every step up to 100 ms.
 * turn rest              frames in a row, each heading being what the last frame handed on: how far the heading is
 *                        from the line. Before and in the title's code it passes the line from 101 ms on and never
 *                        settles from 200 ms on; after, it is on the line with the first frame from 100 ms on.
 *
 * THE DIRECTION SOMEBODY KEEPS, f_2c8fe70. A case sets up the kept direction, what the models answer (where somebody
 * looks and goes, how fast he turns, which of the two rates) and the step.
 *
 * aim own      as above, to 1 part in 10,000: the estimate is used in every case. A direction of nearly no length
 *              before it is made one long says nothing and is counted apart.
 * aim same     after against before, bit for bit, whenever rate * step is 1 or less.
 * aim whole    beyond it, for somebody who does not turn (the goal is turned ahead by the step): bit for bit the
 *              direction the code before gives at the step where the rate times it is 1; the speed kept beside it is
 *              the code's before at the same step. And for everybody the direction is the goal, worked out here.
 * aim rest     frames in a row with one goal: how far the kept direction is from it.
 *
 * WHAT SHIPS (built with -DARM_SIDE; step_check.py --dylib): the arm64 code of the three functions and of the two below
 * them, out of the finished library, written as C instruction by instruction (a64run.py's reading) and run as one more
 * side in every case and frame above. It must make the calls and give the bytes of the changed lifted C. */
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <math.h>
#include "rt.h"

u8 *IMG;
#define G(va) (IMG + ((va) - IMAGE_BASE))
#define F_SMOOTH 0x14102ffa0ull
#define STEP G(0x14abbef4cull)       /* float: the main clock's step */
#define POOL G(0x14abbe2e8ull)       /* u64: a pool of what a person can be attached to */
#define SWITCH G(0x149e33e26ull)     /* u8 */
#define M32(a) (*(u32 *)(a))
#define M64(a) (*(u64 *)(a))

static u64 rng, checks, bad;
static u64 rnd(void) { rng ^= rng << 13; rng ^= rng >> 7; rng ^= rng << 17; return rng * 0x2545f4914f6cdd1dull >> 11; }
static u32 below(u32 n) { return (u32)(rnd() % n); }
static float within(float lo, float hi) { return lo + (hi - lo) * (float)(rnd() & 0xffffff) / 16777216.0f; }
#define CHECK(ok, ...) do { checks++; if (!(ok)) { if (bad++ < 24) { printf("  "); printf(__VA_ARGS__); printf("\n"); } } } while (0)
void rt_trap(const char *why) { printf("trap: %s\n", why); fflush(stdout); ExitProcess(3); }
void rt_de(Cpu *c, u64 ip, int overflow) { rt_trap("division"); }
void rt_dispatch(Cpu *c, u64 to) { rt_trap("a call by address"); }

/* ---- the person, and what the models hand out ---- */
#define PERSON_SZ 0x2000
static u8 *person, *kept, *result[5];
static _Alignas(64) u8 owner[0x100], first[0x1100], second[0x40], found[0x100], link[0x40], pool[0x40], slots[0x1000], attached[0x40],
    other[0x100], body[0x40];
static u32 pool_words[8];
static struct {
  u32 flags;                       /* bit 0: the point is steered, not smoothed */
  int found;                       /* 0 nothing, 1 no link, 2 a link to nothing, 3 a link into the pool */
  u32 handle;
  u8 close_by[2];                    /* f_501bbd0, first and second call */
  float goal[2][4];                /* f_351aad0, first and second call */
  int other;                       /* f_4de7c70: 0 nothing, 1 and 2 of another kind, 3 the kind that moves the goal */
  u8 moves;                        /* f_1913f0 */
  float moved[4];                  /* what f_4dc3790 makes of the goal */
  u8 has_body, body_says;          /* f_4dd7540, f_501bf10 */
  u8 attached;                     /* f_4eaa5a0 */
  float far_goal[4];               /* what f_103ba50 leaves as the goal */
} S;

/* ---- the calls a side makes, and the goal it ends with ---- */
typedef struct { u32 what; u64 a, b; } Call;
static Call calls[5][64];
static u32 ncalls[5], nth[16];
static int side;
static float goal_now[4];
static void note(u32 what, u64 a, u64 b) {
  if (ncalls[side] < 64) calls[side][ncalls[side]] = (Call){what, a, b};
  ncalls[side]++;
}
static void put4(u64 at, const float *v) { memcpy((void *)at, v, 16); memcpy(goal_now, v, 16); }

static u64 m_4da6540(u32 id) { note(1, id, 0); return (u64)first; }
static u64 m_50e1520(u32 id) { note(2, id, 0); return S.found ? (u64)found : 0; }
static u64 m_501bbd0(u32 id, u8 dl) { note(3, id, dl); return S.close_by[nth[3]++ & 1]; }
static void m_351aad0(u64 from, u64 to, u32 how) { note(4, from - (u64)person, how); u32 n = nth[4]++ & 1; float v[4]; memcpy(v, S.goal[n], 16); put4(to, v); }
static void m_3515630(u64 at) { note(5, at - (u64)person, 0); }
static u64 m_4de7c70(u32 id) { note(6, id, 0); return S.other ? (u64)other : 0; }
static u64 m_1913f0(u64 at) { note(7, at, 0); return S.moves; }
static void m_4dc3790(u64 by, u64 goal) { note(8, M64(by), M64(by + 8)); put4(goal, S.moved); }
static u64 m_4dd7540(u32 id) { note(9, id, 0); return S.has_body ? (u64)body : 0; }
static u64 m_501bf10(u64 at) { note(10, at - (u64)body, 0); return S.body_says; }
static u64 m_4eaa5a0(u32 id) { note(11, id, 0); return S.attached ? (u64)attached : 0; }
static void m_103ba50(u64 own, u64 to, u64 out, u64 goal) { note(12, own - (u64)owner, to - (u64)attached); (void)out; put4(goal, S.far_goal); }

/* The models as the title's code calls them (the Windows x64 convention, which is this program's own). */
static u64 x_4da6540(u32 id) { return m_4da6540(id); }
static u64 x_50e1520(u32 id) { return m_50e1520(id); }
static u64 x_501bbd0(u32 id, u8 dl) { return m_501bbd0(id, dl); }
static void x_351aad0(u64 a, u64 b, u32 d) { m_351aad0(a, b, d); }
static void x_3515630(u64 a) { m_3515630(a); }
static u64 x_4de7c70(u32 id) { return m_4de7c70(id); }
static u64 x_1913f0(u64 a) { return m_1913f0(a); }
static void x_4dc3790(u64 a, u64 b) { m_4dc3790(a, b); }
static u64 x_4dd7540(u32 id) { return m_4dd7540(id); }
static u64 x_501bf10(u64 a) { return m_501bf10(a); }
static u64 x_4eaa5a0(u32 id) { return m_4eaa5a0(id); }
static void x_103ba50(u64 a, u64 b, u64 d, u64 e) { m_103ba50(a, b, d, e); }

/* And as the lifted C calls them: the arguments in the Cpu, the return address taken off its stack. */
static void leave(Cpu *c, u64 rax) { c->r[0] = rax; c->r[4] += 8; }
void f_4da6540(Cpu *c) { leave(c, m_4da6540((u32)c->r[1])); }
void f_50e1520(Cpu *c) { leave(c, m_50e1520((u32)c->r[1])); }
void f_501bbd0(Cpu *c) { leave(c, m_501bbd0((u32)c->r[1], (u8)c->r[2])); }
void f_351aad0(Cpu *c) { m_351aad0(c->r[1], c->r[2], (u32)c->r[8]); leave(c, c->r[0]); }
void f_3515630(Cpu *c) { m_3515630(c->r[1]); leave(c, c->r[0]); }
void f_4de7c70(Cpu *c) { leave(c, m_4de7c70((u32)c->r[1])); }
void f_1913f0(Cpu *c) { leave(c, m_1913f0(c->r[1])); }
void f_4dc3790(Cpu *c) { m_4dc3790(c->r[1], c->r[2]); leave(c, c->r[0]); }
void f_4dd7540(Cpu *c) { leave(c, m_4dd7540((u32)c->r[1])); }
void f_501bf10(Cpu *c) { leave(c, m_501bf10(c->r[1])); }
void f_4eaa5a0(Cpu *c) { leave(c, m_4eaa5a0((u32)c->r[1])); }
void f_103ba50(Cpu *c) { m_103ba50(c->r[1], c->r[2], c->r[8], c->r[9]); leave(c, c->r[0]); }

/* ---- the turn towards a line of points: its models ---- */
#define F_TURN 0x144b4fc60ull
static _Alignas(64) u8 follower[0x200], route[0x600], seat[0x40], frame_of[0x40];
static struct { u8 busy; float line[4], heading, pose[4], pose_w; } U;
static float handed[5][4];
static u32 handed_n[5];
static u64 n_4dd11b0(u32 id) { note(21, id, 0); return U.busy; }
static void n_4b4fda0(u64 self, u64 out, u32 at) { note(22, self - (u64)route, at); memcpy((void *)out, U.line, 16); }
static u64 n_4d9f7c0(u32 id) { note(23, id, 0); return (u64)seat; }
static u64 n_4ecfea0(u64 at) { note(24, at - (u64)seat, 0); return (u64)frame_of; }
static float n_4edcc50(u64 pose, float w, u8 how) { note(25, M64(pose) ^ M64(pose + 8), (u64)M32(&w) << 8 | how); return U.heading; }
static void n_2e5b80(u32 n, u64 job) {
  u64 kept_by = M64(job);
  note(26, n, M64(kept_by) - (u64)follower);
  note(27, M64(job + 8) - (u64)IMG, M64(job + 16) - (u64)IMG);
  note(28, M64(job + 24) - (u64)IMG, 0);
  memcpy(handed[side], (void *)(kept_by + 0x10), 16);
  handed_n[side]++;
}
static u64 y_4dd11b0(u32 id) { return n_4dd11b0(id); }
static void y_4b4fda0(u64 a, u64 b, u32 d) { n_4b4fda0(a, b, d); }
static u64 y_4d9f7c0(u32 id) { return n_4d9f7c0(id); }
static u64 y_4ecfea0(u64 a) { return n_4ecfea0(a); }
static float y_4edcc50(u64 a, float w, u8 how) { return n_4edcc50(a, w, how); }
static float y_cosf(float a) { return cosf(a); }
static float y_sinf(float a) { return sinf(a); }
static void y_2e5b80(u32 n, u64 job) { n_2e5b80(n, job); }
static void answer(Cpu *c, float v) { X128 x; memset(&x, 0, 16); x.f[0] = v; c->x[0] = x; c->r[4] += 8; }
void f_4dd11b0(Cpu *c) { leave(c, n_4dd11b0((u32)c->r[1])); }
void f_4b4fda0(Cpu *c) { n_4b4fda0(c->r[1], c->r[2], (u32)c->r[8]); leave(c, c->r[0]); }
void f_4d9f7c0(Cpu *c) { leave(c, n_4d9f7c0((u32)c->r[1])); }
void f_4ecfea0(Cpu *c) { leave(c, n_4ecfea0(c->r[1])); }
void f_4edcc50(Cpu *c) { answer(c, n_4edcc50(c->r[1], c->x[1].f[0], (u8)c->r[8])); }
void f_5f40770(Cpu *c) { answer(c, cosf(c->x[0].f[0])); }   /* the executable's imports of cosf and sinf */
void f_5f407b0(Cpu *c) { answer(c, sinf(c->x[0].f[0])); }
void f_2e5b80(Cpu *c) { n_2e5b80((u32)c->r[1], c->r[2]); leave(c, c->r[0]); }

/* ---- the direction somebody keeps: its models ---- */
#define F_AIM 0x142c8fe70ull
#define AIM_SZ 0x3800
#define AIM_AT 0x3140
#define AIM_SPEED 0x3150
static u8 *aimer, *aim_kept, *aim_result[5];
static _Alignas(64) u8 rider[0x100], turner[0x40];
static struct { float looks[4], goes[4], between[4], slope[4], turning[4], pace; u8 leads, slow; } V;
static void o_2789530(u64 who, u64 out, u64 other) { note(31, who - (u64)rider, other); memcpy((void *)out, V.looks, 16); }
static void o_2c95060(u64 who, u64 out) { note(32, who - (u64)rider, 0); memcpy((void *)out, V.goes, 16); }
static void o_2c97cd0(u64 out, u64 a, u64 b, float by) {
  note(33, M64(a) ^ M64(b), (M64(a + 8) ^ M64(b + 8)) + M32(&by));
  memcpy((void *)out, V.between, 16);
}
static u64 o_9629a0(u64 who) { note(34, who - (u64)rider, 0); return V.leads; }
static float o_2789570(u64 who, u64 other) { note(35, who - (u64)rider, other); return V.pace; }
static void o_24cbe00(u64 from, u64 out) { note(36, from - (u64)seat, 0); memcpy((void *)out, V.slope, 16); }
static u64 o_2c98330(u64 who) { note(37, who - (u64)rider, 0); return V.slow; }
static u64 o_4e63d10(u32 id) { note(38, id, 0); return (u64)turner; }
static void o_4fe4920(u64 at, u64 out) { note(39, at - (u64)turner, 0); memcpy((void *)out, V.turning, 16); }
static void z_2789530(u64 a, u64 b, u64 d) { o_2789530(a, b, d); }
static void z_2c95060(u64 a, u64 b) { o_2c95060(a, b); }
static void z_2c97cd0(u64 a, u64 b, u64 d, float by) { o_2c97cd0(a, b, d, by); }
static u64 z_9629a0(u64 a) { return o_9629a0(a); }
static float z_2789570(u64 a, u64 b) { return o_2789570(a, b); }
static void z_24cbe00(u64 a, u64 b) { o_24cbe00(a, b); }
static u64 z_2c98330(u64 a) { return o_2c98330(a); }
static u64 z_4e63d10(u32 id) { return o_4e63d10(id); }
static void z_4fe4920(u64 a, u64 b) { o_4fe4920(a, b); }
void f_2789530(Cpu *c) { o_2789530(c->r[1], c->r[2], c->r[8]); leave(c, c->r[0]); }
void f_2c95060(Cpu *c) { o_2c95060(c->r[1], c->r[2]); leave(c, c->r[0]); }
void f_2c97cd0(Cpu *c) { o_2c97cd0(c->r[1], c->r[2], c->r[8], c->x[3].f[0]); leave(c, c->r[0]); }
void f_9629a0(Cpu *c) { leave(c, o_9629a0(c->r[1])); }
void f_2789570(Cpu *c) { answer(c, o_2789570(c->r[1], c->r[2])); }
void f_24cbe00(Cpu *c) { o_24cbe00(c->r[1], c->r[2]); leave(c, c->r[0]); }
void f_2c98330(Cpu *c) { leave(c, o_2c98330(c->r[1])); }
void f_4e63d10(Cpu *c) { leave(c, o_4e63d10((u32)c->r[1])); }
void f_4fe4920(Cpu *c) { o_4fe4920(c->r[1], c->r[2]); leave(c, c->r[0]); }

#include "functions.h"

#ifdef ARM_SIDE
/* ---- the finished library's arm64 code (arm.c, written by step_check.py) ---- */
u8 *DL;
u64 a64_n[6];
Cpu *a64_cpu;
static u64 arm_guard = 0x5ca1ab1e0badc0deull, arm_runs;
void a64_enter(u64 sp);
void m_f_102ffa0(Cpu *c);
void m_f_4b4fc60(Cpu *c);
void m_f_2c8fe70(Cpu *c);
void a64_stop(const char *why) { printf("the arm64 code stopped: %s\n", why); fflush(stdout); ExitProcess(3); }
void a64_divide(void) { a64_stop("a division"); }
static int arm_map(const char *path) {
  HANDLE f = CreateFileA(path, GENERIC_READ, FILE_SHARE_READ, 0, OPEN_EXISTING, 0, 0);
  HANDLE m = f == INVALID_HANDLE_VALUE ? 0 : CreateFileMappingA(f, 0, PAGE_WRITECOPY, 0, 0, 0);
  /* Its segments have the same offsets in the file as in memory; what the loader would bind is set here. */
  DL = m ? MapViewOfFile(m, FILE_MAP_COPY, 0, 0, 0) : 0;
  u8 *arm_stack = VirtualAlloc(0, 1 << 22, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
  if (!DL || !arm_stack) { printf("cannot map the library\n"); return 0; }
  *(u8 **)(DL + ARM_IMG) = IMG;
  if (ARM_GUARD) *(u64 **)(DL + ARM_GUARD) = &arm_guard;
  a64_enter((u64)arm_stack + (1 << 22) - 0x1000);
  return 1;
}
#endif

/* ---- the image ---- */
static const struct { u32 rva; void *to; } MODELS[] = {
  {0x4da6540, x_4da6540}, {0x50e1520, x_50e1520}, {0x501bbd0, x_501bbd0}, {0x351aad0, x_351aad0}, {0x3515630, x_3515630}, {0x4de7c70, x_4de7c70},
  {0x1913f0, x_1913f0}, {0x4dc3790, x_4dc3790}, {0x4dd7540, x_4dd7540}, {0x501bf10, x_501bf10}, {0x4eaa5a0, x_4eaa5a0}, {0x103ba50, x_103ba50},
  {0x4dd11b0, y_4dd11b0}, {0x4b4fda0, y_4b4fda0}, {0x4d9f7c0, y_4d9f7c0}, {0x4ecfea0, y_4ecfea0}, {0x4edcc50, y_4edcc50}, {0x5f40770, y_cosf},
  {0x5f407b0, y_sinf}, {0x2e5b80, y_2e5b80},
  {0x2789530, z_2789530}, {0x2c95060, z_2c95060}, {0x2c97cd0, z_2c97cd0}, {0x9629a0, z_9629a0}, {0x2789570, z_2789570}, {0x24cbe00, z_24cbe00},
  {0x2c98330, z_2c98330}, {0x4e63d10, z_4e63d10}, {0x4fe4920, z_4fe4920}};

static int map(const char *path) {
  FILE *f = fopen(path, "rb");
  if (!f) { perror(path); return 0; }
  fseek(f, 0, SEEK_END); long len = ftell(f); fseek(f, 0, SEEK_SET);
  u8 *file = malloc((size_t)len);
  if (!file || fread(file, 1, (size_t)len, f) != (size_t)len) return 0;
  fclose(f);
  u32 pe = M32(file + 0x3c), size = M32(file + pe + 24 + 56), headers = M32(file + pe + 24 + 60);
  u32 n = *(u16 *)(file + pe + 6), opt = *(u16 *)(file + pe + 20);
  IMG = VirtualAlloc(0, size, MEM_RESERVE | MEM_COMMIT, PAGE_EXECUTE_READWRITE);
  if (!IMG) return 0;
  memcpy(IMG, file, headers);
  for (u32 i = 0; i < n; i++) {
    u8 *s = file + pe + 24 + opt + 40 * i;
    u32 room = M32(s + 8), at = M32(s + 12), held = M32(s + 16), from = M32(s + 20);
    memcpy(IMG + at, file + from, held < room ? held : room);
  }
  free(file);
  /* The code these checks are for: the first bytes of each, and the rates. */
  static const u8 head[] = {0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xec, 0x98, 0x00, 0x00, 0x00};
  static const u8 turn[] = {0x56, 0x57, 0x53, 0x48, 0x81, 0xec, 0xc0, 0x00, 0x00, 0x00};
  static const u8 aim[] = {0x56, 0x57, 0x53, 0x48, 0x81, 0xec, 0x00, 0x01, 0x00, 0x00};
  if (memcmp(G(F_AIM), aim, sizeof aim) || *(float *)G(0x146159bd4ull) != 2.0f || memcmp(G(F_SMOOTH), head, sizeof head) || *(float *)G(0x14615d84cull) != 18.0f || memcmp(G(F_TURN), turn, sizeof turn) ||
      *(float *)G(0x146159bd0ull) != 10.0f) { printf("the image is another version\n"); return 0; }
  for (u32 i = 0; i < sizeof MODELS / sizeof *MODELS; i++) {
    u8 *p = IMG + MODELS[i].rva;                       /* mov rax, model; jmp rax */
    p[0] = 0x48; p[1] = 0xb8; memcpy(p + 2, &MODELS[i].to, 8); p[10] = 0xff; p[11] = 0xe0;
  }
  return 1;
}

/* ---- one side of a case ---- */
#define STACK_SZ 0x40000
static u8 *stack;
static void start(int s) { side = s; ncalls[s] = 0; memset(nth, 0, sizeof nth); memset(goal_now, 0, 16); memcpy(person, kept, PERSON_SZ); }
static void run_own(int s) {
  start(s);
  ((void (*)(void *))G(F_SMOOTH))(person);
  memcpy(result[s], person, PERSON_SZ);
}
static void run_lifted(int s, void (*f)(Cpu *)) {
  static Cpu c;
  start(s);
  for (int i = 0; i < 16; i++) { c.r[i] = 0x1111111111111111ull * (u64)(i + 1); memset(&c.x[i], 0x40 + i, 16); memset(&c.xh[i], 0, 16); }
  u64 top = (u64)(stack + STACK_SZ - 0x400);
  c.r[4] = top - 8; M64(c.r[4]) = 0x140001000ull;
  c.r[1] = (u64)person;
  Cpu was = c;
  f(&c);
  /* What a caller counts on: the stack as it was, and rbx, rbp, rsi, rdi and xmm6 kept. */
  CHECK(c.r[4] == top && c.r[3] == was.r[3] && c.r[5] == was.r[5] && c.r[6] == was.r[6] && c.r[7] == was.r[7] && !memcmp(&c.x[6], &was.x[6], 16),
        "side %d: the registers a call keeps are not kept", s);
  memcpy(result[s], person, PERSON_SZ);
}
static int same_calls(int a, int b) {
  return ncalls[a] == ncalls[b] && !memcmp(calls[a], calls[b], sizeof(Call) * (ncalls[a] < 64 ? ncalls[a] : 64));
}
#define POINT 0x13f0
#define SHOWN 0x13e0
/* 0 bit for bit, 1 the same but for the floats of the point, which are within 1 part in 10,000, 2 not the same. */
static int alike(int a, int b) {
  if (!memcmp(result[a], result[b], PERSON_SZ)) return 0;
  if (memcmp(result[a], result[b], SHOWN) || memcmp(result[a] + POINT + 16, result[b] + POINT + 16, PERSON_SZ - POINT - 16)) return 2;
  for (int i = 0; i < 8; i++) {
    float x = *(float *)(result[a] + SHOWN + 4 * i), y = *(float *)(result[b] + SHOWN + 4 * i);
    if (M32(&x) == M32(&y)) continue;
    if (!(fabsf(x - y) <= 1e-4f * (fabsf(x) + fabsf(y)) + 1e-6f)) return 2;
  }
  return 1;
}
static float off(const u8 *p, const float *goal) {
  const float *v = (const float *)(p + POINT);
  return sqrtf((v[0] - goal[0]) * (v[0] - goal[0]) + (v[1] - goal[1]) * (v[1] - goal[1]) + (v[2] - goal[2]) * (v[2] - goal[2]));
}

/* The step at which 18 * step is exactly 1, as the title multiplies them. */
static float whole_step(void) {
  float c = 1.0f / 18.0f;
  u32 bits = M32(&c);
  for (int d = -8; d <= 8; d++) {
    u32 b = bits + (u32)d;
    volatile float s = *(float *)&b, k = s * 18.0f;
    if (k == 1.0f) return s;
  }
  return 0;
}

static void models_at_rest(void) {
  memset(&S, 0, sizeof S);
  S.close_by[0] = S.close_by[1] = 1;
  *SWITCH = 1;
  M32(second + 0x14) = 0;
}

static void set_up(void) {
  for (u32 i = 0; i < PERSON_SZ; i += 8) M64(kept + i) = rnd() * 0x9e3779b97f4a7c15ull;
  M64(kept + 8) = (u64)owner;
  M32(owner + 0x9c) = (u32)rnd();
  memset(&S, 0, sizeof S);
  S.flags = (u32)rnd() << 1 | (below(10) < 3);
  M32(second + 0x14) = S.flags;
  S.close_by[0] = below(10) < 8 ? 1 + (u8)below(255) : 0;
  S.close_by[1] = below(2) ? 1 + (u8)below(255) : 0;
  *SWITCH = below(4) != 0;
  S.has_body = below(2); S.body_says = (u8)below(2);
  S.other = below(10) < 6 ? 0 : 1 + below(3);
  other[0x30] = S.other >= 2 ? 2 : 1; other[0xfa] = S.other >= 3 ? 5 : 4;
  M64(other + 0x20) = 0x5150; S.moves = (u8)below(2);
  for (int i = 0; i < 4; i++) *(float *)(other + 0x70 + 4 * i) = within(-9, 9);
  /* Somebody the person may be attached to, by a handle into a pool. */
  S.found = below(10) < 5 ? 0 : 1 + below(3);
  u32 slot = below(8), turn = 1 + below(1023);
  S.handle = turn << 17 | slot;
  M64(found + 0x88) = S.found >= 2 ? (u64)link : 0;
  M32(link + 0x18) = S.found == 2 ? 0x1ffff : S.handle;
  for (int i = 0; i < 8; i++) pool_words[i] = (u32)rnd() & 0x1ffff;
  pool_words[slot] |= (below(8) ? turn : turn ^ 1) << 17;
  M64(pool) = below(8) ? (u64)slots : 0; M32(pool + 8) = 0x100; M64(pool + 0x28) = (u64)pool_words; M32(pool + 0x30) = below(8) ? 0 : 1u << below(17);
  M64(POOL) = (u64)pool;
  for (int i = 0; i < 8; i++) M32(slots + 0x100 * i + 0x9c) = 0x7000 + i;
  S.attached = (u8)below(2);
  /* The point, and the goals: near it, at it, or far from it. */
  float *v = (float *)(kept + POINT);
  for (int i = 0; i < 4; i++) v[i] = within(-40, 40);
  u32 kind = below(20);
  float spread = kind < 9 ? 0.5f : kind < 15 ? 3.0f : 60.0f;
  for (int n = 0; n < 2; n++)
    for (int i = 0; i < 4; i++) S.goal[n][i] = kind == 19 ? v[i] : v[i] + within(-spread, spread);
  for (int i = 0; i < 4; i++) { S.moved[i] = S.goal[1][i] + within(-spread, spread); S.far_goal[i] = within(-spread, spread); }
  if (below(40) == 0) v[below(3)] = 1e30f;
  if (below(40) == 0) v[below(3)] = 0;
}

static float a_step(float whole) {
  static const float often[] = {0.0f, 1.0f / 60, 1.0f / 30, 0.05f, 0.055f, 0.0556f, 1.0f / 15, 0.1f, 0.111f, 0.1112f, 0.112f, 0.15f, 0.2f, 0.25f, 0.45f};
  u32 k = below(10);
  if (k < 4) return within(0.0f, 0.3f);
  if (k < 8) return often[below(sizeof often / sizeof *often)];
  if (k < 9) { u32 b = M32(&whole) + below(5) - 2; return *(float *)&b; }  /* around the step that is the whole way */
  return within(0.05f, 0.06f);
}

static void cases(u64 n, float whole) {
  u64 exact = 0, close = 0, smoothed = 0, steered = 0, zeroed = 0, over = 0, changed = 0, cut = 0;
  for (u64 i = 0; i < n; i++) {
    set_up();
    float step = a_step(whole);
    volatile float share = step * 18.0f;
    int smooth = !(S.flags & 1) && S.close_by[0], long_step = share > 1.0f;
    *(float *)STEP = step;
    run_own(0);
    run_lifted(1, b_f_102ffa0);
    run_lifted(2, a_f_102ffa0);
#ifdef ARM_SIDE
    run_lifted(4, m_f_102ffa0);
    arm_runs++;
    CHECK(same_calls(2, 4) && !memcmp(result[2], result[4], PERSON_SZ), "case %llu: the library's arm64 code is not the changed lifted C (step %g)", i, step);
#endif
    smoothed += smooth; steered += (S.flags & 1) != 0; zeroed += !smooth && !(S.flags & 1);
    /* own */
    float goal[4]; memcpy(goal, goal_now, 16);
    int estimate = (S.flags & 1) || off(result[1], goal) >= 0.7499f;
    int a = alike(0, 1);
    CHECK(same_calls(0, 1), "case %llu: the lifted code makes other calls than the title's (%u and %u)", i, ncalls[1], ncalls[0]);
    CHECK(a == 0 || (a == 1 && estimate), "case %llu: the lifted code differs from the title's (step %g, flags %x, kind %d)", i, step, S.flags & 1, a);
    exact += a == 0; close += a == 1;
    /* same, whole */
    CHECK(same_calls(1, 2), "case %llu: the change makes other calls", i);
    if (!(smooth && long_step)) {
      CHECK(!memcmp(result[1], result[2], PERSON_SZ), "case %llu: the change differs where it must not (step %g, smooth %d)", i, step, smooth);
    } else {
      over++;
      changed += memcmp(result[1], result[2], PERSON_SZ) != 0;
      *(float *)STEP = whole;
      run_lifted(3, b_f_102ffa0);
      CHECK(!memcmp(result[2], result[3], PERSON_SZ), "case %llu: at step %g the change is not what the code gives at the whole way", i, step);
      run_own(3);
      int w = alike(2, 3);
      CHECK(w == 0 || (w == 1 && off(result[2], goal) >= 0.7499f), "case %llu: at step %g the change is not what the title's code gives at the whole way", i, step);
      /* At the goal: the difference added to the point, rounded once, in all four floats. The point starts at the
       * first answer when it had none yet (+0x16b3 bit 1 clear) or the person's body says so. A point so far off
       * that the sum cannot hold the goal is cut to 0.75 from it, as by the title's code: counted apart. */
      const float *was = (const float *)(kept + POINT), *now = (const float *)(result[2] + POINT);
      float started[4], want[4];
      int fresh = !(kept[0x16b3] & 2) || (!*SWITCH && S.has_body && S.body_says);
      memcpy(started, fresh ? S.goal[0] : was, 16);
      for (int k = 0; k < 4; k++) { volatile float d = goal[k] - started[k], sum = d + started[k]; want[k] = sum; }
      float gone = (want[0] - goal[0]) * (want[0] - goal[0]) + (want[1] - goal[1]) * (want[1] - goal[1]) + (want[2] - goal[2]) * (want[2] - goal[2]);
      if (gone > 0.5625f) cut++;
      else CHECK(!memcmp(now, want, 16), "case %llu: the point is not at its goal (%g %g %g, goal %g %g %g)", i, now[0], now[1], now[2], goal[0], goal[1], goal[2]);
    }
  }
  printf("%llu cases: smoothed %llu, steered %llu, set to nothing %llu\n", n, smoothed, steered, zeroed);
  printf("own: lifted as the title's code, bit for bit %llu, within 1 in 10,000 where an estimate is used %llu\n", exact, close);
  printf("whole: %llu smoothed cases with 18 * step over 1; the change gives another result than before in %llu of them;\n"
         "       at the goal in %llu, and cut to 0.75 from it in %llu whose point was too far off for a float sum\n", over, changed, over - cut, cut);
  CHECK(smoothed > n / 3 && over > n / 10 && changed > over / 2, "too few cases reach the smoothing (%llu, %llu, %llu)", smoothed, over, changed);
}

static void rest(void) {
  static const int ms[] = {16, 33, 50, 55, 56, 67, 100, 111, 112, 150, 200, 250};
  enum { FRAMES = 60 };
  printf("rest: how far the point is from its goal (it starts 0.37 away), after frames 1, 2 and %d\n", FRAMES);
  printf("  step ms   the title's code            before the change           after the change\n");
  for (u32 m = 0; m < sizeof ms / sizeof *ms; m++) {
    float step = (float)ms[m] / 1000.0f;
    volatile float share = step * 18.0f;
    float goal[4] = {12.5f, -3.25f, 7.0f, 0.0f}, away[3][3];
    u8 *state[4];
    for (int s = 0; s < 4; s++) {
      state[s] = malloc(PERSON_SZ);
      memset(state[s], 0, PERSON_SZ);
      M64(state[s] + 8) = (u64)owner;
      state[s][0x16b3] = 2;
      float *v = (float *)(state[s] + POINT);
      v[0] = goal[0] + 0.3f; v[1] = goal[1] - 0.2f; v[2] = goal[2] + 0.1f; v[3] = 0;
    }
    int alike_own = 1, alike_before = 1;
    for (int f = 0; f < FRAMES; f++) {
      for (int s = 0; s < 3; s++) {
        models_at_rest();
        memcpy(S.goal[0], goal, 16); memcpy(S.goal[1], goal, 16);
        *(float *)STEP = step;
        memcpy(kept, state[s], PERSON_SZ);
        if (s == 0) run_own(0); else run_lifted(s, s == 1 ? b_f_102ffa0 : a_f_102ffa0);
        memcpy(state[s], result[s], PERSON_SZ);
        if (f < 2 || f == FRAMES - 1) away[s][f < 2 ? f : 2] = off(state[s], goal);
      }
      float a = off(state[0], goal), b = off(state[1], goal);
      alike_own &= fabsf(a - b) <= 1e-4f * (a + b) + 1e-6f;
      alike_before &= !memcmp(state[1], state[2], PERSON_SZ);
#ifdef ARM_SIDE
      models_at_rest();
      memcpy(S.goal[0], goal, 16); memcpy(S.goal[1], goal, 16);
      memcpy(kept, state[3], PERSON_SZ);
      run_lifted(4, m_f_102ffa0);
      memcpy(state[3], result[4], PERSON_SZ);
      arm_runs++;
      CHECK(!memcmp(state[3], state[2], PERSON_SZ), "%d ms, frame %d: the library's arm64 code is not the changed lifted C", ms[m], f);
#endif
    }
    printf("  %7d   %8.5f %8.5f %8.5f  %8.5f %8.5f %8.5f  %8.5f %8.5f %8.5f\n", ms[m], away[0][0], away[0][1], away[0][2], away[1][0], away[1][1], away[1][2],
           away[2][0], away[2][1], away[2][2]);
    CHECK(alike_own, "%d ms: the lifted code does not follow the title's", ms[m]);
    if (share <= 1.0f) CHECK(alike_before, "%d ms: the change differs below the whole way", ms[m]);
    else CHECK(away[2][0] <= 2e-6f && away[2][1] <= 2e-6f && away[2][2] <= 2e-6f, "%d ms: after the change the point is not at its goal", ms[m]);
    if (ms[m] >= 112) CHECK(away[0][2] > 0.7f && away[1][2] > 0.7f, "%d ms: the title's code came to rest", ms[m]);
    if (ms[m] <= 100) CHECK(away[0][2] < 1e-3f && away[1][2] < 1e-3f, "%d ms: the title's code did not come to rest", ms[m]);
    for (int s = 0; s < 4; s++) free(state[s]);
  }
}

/* ---- the turn towards a line of points ---- */
static void turn_start(int s) { side = s; ncalls[s] = 0; handed_n[s] = 0; memset(handed[s], 0, 16); }
static void turn_own(int s) {
  turn_start(s);
  ((void (*)(void *, void *))G(F_TURN))(route, follower);
}
static void turn_lifted(int s, void (*f)(Cpu *)) {
  static Cpu c;
  turn_start(s);
  for (int i = 0; i < 16; i++) { c.r[i] = 0x0101010101010101ull * (u64)(i + 3); memset(&c.x[i], 0x60 + i, 16); memset(&c.xh[i], 0, 16); }
  u64 top = (u64)(stack + STACK_SZ - 0x400);
  c.r[4] = top - 8; M64(c.r[4]) = 0x140001000ull;
  c.r[1] = (u64)route; c.r[2] = (u64)follower;
  Cpu was = c;
  f(&c);
  CHECK(c.r[4] == top && c.r[3] == was.r[3] && c.r[6] == was.r[6] && c.r[7] == was.r[7] && !memcmp(&c.x[6], &was.x[6], 32),
        "turn, side %d: the registers a call keeps are not kept", s);
}
static int turn_same(int a, int b) { return same_calls(a, b) && handed_n[a] == handed_n[b] && !memcmp(handed[a], handed[b], 16); }
static float tenth_step(void) {
  float c = 0.1f;
  u32 bits = M32(&c);
  for (int d = -8; d <= 8; d++) {
    u32 b = bits + (u32)d;
    volatile float s = *(float *)&b, k = s * 10.0f;
    if (k == 1.0f) return s;
  }
  return 0;
}
static void heading_dir(float h, float *v) { v[0] = -sinf(h); v[1] = cosf(h); v[2] = 0; v[3] = 0; }
static float turned(float a) { while (a > 3.14159265f) a -= 6.28318531f; while (a < -3.14159265f) a += 6.28318531f; return a; }

static void turn_cases(u64 n, float tenth) {
  u64 over = 0, changed = 0, skipped = 0;
  M32(follower + 0x9c) = 0x4242; M32(route + 0x178) = 3;
  for (u64 i = 0; i < n; i++) {
    static const float often[] = {0.0f, 1.0f / 60, 1.0f / 30, 1.0f / 15, 0.0999f, 0.1f, 0.1001f, 0.101f, 0.112f, 0.15f, 0.2f, 0.25f, 0.45f};
    float step = below(3) ? often[below(sizeof often / sizeof *often)] : within(0.0f, 0.3f);
    if (below(12) == 0) { u32 b = M32(&tenth) + below(5) - 2; step = *(float *)&b; }
    volatile float share = step * 10.0f;
    U.busy = below(16) == 0;
    U.heading = within(-3.2f, 3.2f);
    float to = below(8) ? U.heading + within(-3.1f, 3.1f) : below(2) ? U.heading : U.heading + 3.14159265f;
    heading_dir(to, U.line);
    if (below(6) == 0) { U.line[2] = within(-0.5f, 0.5f); }           /* a line that climbs */
    for (int k = 0; k < 4; k++) U.pose[k] = within(-1, 1);
    memcpy(frame_of, U.pose, 16); *(float *)(frame_of + 0x10) = U.pose_w = within(-1, 1);
    *(float *)STEP = step;
    turn_own(0);
    turn_lifted(1, b_f_4b4fc60);
    turn_lifted(2, a_f_4b4fc60);
#ifdef ARM_SIDE
    turn_lifted(4, m_f_4b4fc60);
    arm_runs++;
    CHECK(turn_same(2, 4), "turn case %llu: the library's arm64 code is not the changed lifted C (step %g)", i, step);
#endif
    skipped += U.busy;
    CHECK(handed_n[0] == (U.busy ? 0u : 1u), "turn case %llu: the title's code handed on %u directions", i, handed_n[0]);
    CHECK(turn_same(0, 1), "turn case %llu: the lifted code differs from the title's (step %g)", i, step);
    if (!(share > 1.0f) || U.busy) {
      CHECK(turn_same(1, 2), "turn case %llu: the change differs where it must not (step %g)", i, step);
    } else {
      over++;
      changed += memcmp(handed[1], handed[2], 16) != 0;
      CHECK(same_calls(1, 2), "turn case %llu: the change makes other calls", i);
      *(float *)STEP = tenth;
      turn_lifted(3, b_f_4b4fc60);
      CHECK(turn_same(2, 3), "turn case %llu: at step %g the change is not what the code gives at the whole way", i, step);
      turn_own(3);
      CHECK(turn_same(2, 3), "turn case %llu: at step %g the change is not what the title's code gives at the whole way", i, step);
    }
  }
  printf("turn: %llu cases (%llu with nothing to turn); own: lifted as the title's code, bit for bit, in all\n", n, skipped);
  printf("turn whole: %llu cases with 10 * step over 1; the change gives another direction than before in %llu of them\n", over, changed);
  CHECK(over > n / 6 && changed > over / 2, "too few cases reach the turn (%llu, %llu)", over, changed);
}

static void turn_rest(void) {
  static const int ms[] = {16, 33, 67, 100, 101, 112, 150, 199, 200, 250};
  enum { FRAMES = 40 };
  printf("turn rest: how far the heading is from the line, in degrees (it starts 40 away), after frames 1, 2, 3 and %d\n", FRAMES);
  printf("  step ms   the title's code                    before the change                   after the change\n");
  for (u32 m = 0; m < sizeof ms / sizeof *ms; m++) {
    float step = (float)ms[m] / 1000.0f, line = 0.6f, away[3][4];
    volatile float share = step * 10.0f;
    int alike_own = 1, alike_before = 1;
    float h[4] = {line + 0.6981317f, line + 0.6981317f, line + 0.6981317f, line + 0.6981317f};
    for (int f = 0; f < FRAMES; f++) {
      for (int s = 0; s < 3; s++) {
        U.busy = 0; U.heading = h[s]; heading_dir(line, U.line);
        *(float *)STEP = step;
        if (s == 0) turn_own(0); else turn_lifted(s, s == 1 ? b_f_4b4fc60 : a_f_4b4fc60);
        h[s] = atan2f(-handed[s][0], handed[s][1]);
        if (f < 3 || f == FRAMES - 1) away[s][f < 3 ? f : 3] = fabsf(turned(h[s] - line)) * 57.29578f;
      }
      alike_own &= M32(&h[0]) == M32(&h[1]);
      alike_before &= M32(&h[1]) == M32(&h[2]);
#ifdef ARM_SIDE
      U.busy = 0; U.heading = h[3]; heading_dir(line, U.line);
      turn_lifted(4, m_f_4b4fc60);
      h[3] = atan2f(-handed[4][0], handed[4][1]);
      arm_runs++;
      CHECK(M32(&h[3]) == M32(&h[2]), "turn, %d ms, frame %d: the library's arm64 code is not the changed lifted C", ms[m], f);
#endif
    }
    printf("  %7d ", ms[m]);
    for (int s = 0; s < 3; s++) printf("  %8.3f %8.3f %8.3f %8.3f", away[s][0], away[s][1], away[s][2], away[s][3]);
    printf("\n");
    CHECK(alike_own, "turn, %d ms: the lifted code does not follow the title's", ms[m]);
    if (share <= 1.0f) CHECK(alike_before, "turn, %d ms: the change differs below the whole way", ms[m]);
    else CHECK(away[2][0] < 0.1f && away[2][3] < 0.1f, "turn, %d ms: after the change the heading is not on the line", ms[m]);
    if (ms[m] >= 200) CHECK(away[0][3] > 20.0f && away[1][3] > 20.0f, "turn, %d ms: the title's code settled", ms[m]);
    if (ms[m] >= 67 && ms[m] <= 150) CHECK(away[0][3] < 0.1f, "turn, %d ms: the title's code did not settle", ms[m]);
  }
}

/* ---- the direction somebody keeps ---- */
static void aim_start(int s) { side = s; ncalls[s] = 0; memcpy(aimer, aim_kept, AIM_SZ); }
static void aim_own(int s) {
  aim_start(s);
  ((void (*)(void *))G(F_AIM))(aimer);
  memcpy(aim_result[s], aimer, AIM_SZ);
}
static void aim_lifted(int s, void (*f)(Cpu *)) {
  static Cpu c;
  aim_start(s);
  for (int i = 0; i < 16; i++) { c.r[i] = 0x0303030303030303ull * (u64)(i + 5); memset(&c.x[i], 0x30 + i, 16); memset(&c.xh[i], 0, 16); }
  u64 top = (u64)(stack + STACK_SZ - 0x400);
  c.r[4] = top - 8; M64(c.r[4]) = 0x140001000ull;
  c.r[1] = (u64)aimer;
  Cpu was = c;
  f(&c);
  CHECK(c.r[4] == top && c.r[3] == was.r[3] && c.r[6] == was.r[6] && c.r[7] == was.r[7] && !memcmp(&c.x[6], &was.x[6], 9 * 16),
        "aim, side %d: the registers a call keeps are not kept", s);
  memcpy(aim_result[s], aimer, AIM_SZ);
}
static const float *aim_of(int s) { return (const float *)(aim_result[s] + AIM_AT); }
static float aim_apart(const float *a, const float *b) {
  float m = 0;
  for (int i = 0; i < 4; i++) m = fmaxf(m, fabsf(a[i] - b[i]));
  return m;
}
/* Everything but the direction, bit for bit. */
static int aim_else(int a, int b) {
  return !memcmp(aim_result[a], aim_result[b], AIM_AT) && !memcmp(aim_result[a] + AIM_AT + 16, aim_result[b] + AIM_AT + 16, AIM_SZ - AIM_AT - 16);
}
static int unit(double *v) {
  double l = sqrt(v[0] * v[0] + v[1] * v[1] + v[2] * v[2]);
  if (l < 1e-3) return 0;
  for (int i = 0; i < 3; i++) v[i] /= l;
  return 1;
}
/* Where the direction goes, worked out from what the models answer: between where he looks and goes, no steeper than
 * 0.3, one long, turned ahead by two steps of his turning. 0 when it has nearly no length. */
static int aim_goal(float step, double *g) {
  int goes = V.goes[0] != 0 || V.goes[1] != 0 || V.goes[2] != 0;
  double at[3], a = 2.0 * step * V.turning[2];
  for (int i = 0; i < 2; i++) at[i] = goes ? (V.looks[i] + V.between[i]) * 0.5 : V.looks[i];
  at[2] = fmin(fmax(V.slope[2], -0.3), 0.3);
  if (at[0] * at[0] + at[1] * at[1] + at[2] * at[2] < 1e-4 || !unit(at)) return 0;
  g[0] = at[0] * cos(a) - at[1] * sin(a); g[1] = at[0] * sin(a) + at[1] * cos(a); g[2] = at[2];
  return 1;
}
static void aim_set(void) {
  for (u32 i = 0; i < AIM_SZ; i += 8) M64(aim_kept + i) = rnd() * 0x9e3779b97f4a7c15ull;
  M64(aim_kept + 0xb0) = (u64)rider;
  M32(rider + 0x9c) = 0x60007;
  float a = within(-3.1f, 3.1f), b = below(3) ? a + within(-0.6f, 0.6f) : within(-3.1f, 3.1f), c = below(2) ? a : a + within(-3.1f, 3.1f);
  float *v = (float *)(aim_kept + AIM_AT);
  heading_dir(c, v); v[2] = within(-0.3f, 0.3f);
  *(float *)(aim_kept + AIM_SPEED) = within(0, 9);
  memset(&V, 0, sizeof V);
  heading_dir(a, V.looks); heading_dir(b, V.goes); heading_dir((a + b) * 0.5f, V.between);
  if (below(4) == 0) memset(V.goes, 0, 16);
  V.slope[2] = within(-0.5f, 0.5f);
  V.turning[2] = below(2) ? 0 : within(-4, 4);
  V.pace = below(4) ? within(0, 3.5f) : 0;
  V.leads = (u8)below(2); V.slow = below(3) == 0;
}

static void aim_cases(u64 n, float tenth) {
  static const float often[] = {0.0f, 1.0f / 60, 1.0f / 30, 1.0f / 15, 0.0999f, 0.1f, 0.1001f, 0.101f, 0.112f, 0.15f, 0.2f, 0.25f, 0.45f, 0.6f};
  u64 over = 0, changed = 0, apart = 0, still = 0, exact = 0;
  for (u64 i = 0; i < n; i++) {
    aim_set();
    float step = below(3) ? often[below(sizeof often / sizeof *often)] : within(0.0f, 0.3f);
    if (below(12) == 0) { u32 b = M32(&tenth) + below(5) - 2; step = *(float *)&b; }
    volatile float share = step * (V.slow ? 2.0f : 10.0f);
    double g[3], went[3], whole_way = share > 1.0f ? 1.0 : share;
    const float *was = (const float *)(aim_kept + AIM_AT);
    int has = aim_goal(step, g), plain = has;
    *(float *)STEP = step;
    aim_own(0);
    aim_lifted(1, b_f_2c8fe70);
    aim_lifted(2, a_f_2c8fe70);
#ifdef ARM_SIDE
    aim_lifted(4, m_f_2c8fe70);
    arm_runs++;
    CHECK(same_calls(2, 4) && !memcmp(aim_result[2], aim_result[4], AIM_SZ), "aim case %llu: the library's arm64 code is not the changed lifted C (step %g)", i, step);
#endif
    CHECK(same_calls(0, 1) && same_calls(1, 2) && ncalls[0] == (V.goes[0] == 0 && V.goes[1] == 0 ? 9u : 10u), "aim case %llu: other calls (%u, %u, %u)", i, ncalls[0], ncalls[1], ncalls[2]);
    CHECK(aim_else(0, 1) && aim_else(1, 2), "aim case %llu: more than the direction differs (step %g)", i, step);
    /* own: the length before it is made one long, by the title's share without a limit. */
    double before[3] = {0};
    if (has) for (int k = 0; k < 3; k++) before[k] = was[k] + (double)share * (g[k] - was[k]);
    plain = has && before[0] * before[0] + before[1] * before[1] + before[2] * before[2] > 1e-3;
    if (plain) CHECK(aim_apart(aim_of(0), aim_of(1)) <= 1e-4f, "aim case %llu: the lifted code differs from the title's (step %g)", i, step);
    else apart++;
    exact += !memcmp(aim_of(0), aim_of(1), 16);
    if (!(share > 1.0f)) {
      CHECK(!memcmp(aim_of(1), aim_of(2), 16), "aim case %llu: the change differs where it must not (step %g)", i, step);
    } else {
      over++;
      changed += memcmp(aim_of(1), aim_of(2), 16) != 0;
      if (V.turning[2] == 0) {
        *(float *)STEP = V.slow ? 0.5f : tenth;
        aim_lifted(3, b_f_2c8fe70);
        CHECK(!memcmp(aim_of(2), aim_of(3), 16), "aim case %llu: at step %g the change is not what the code gives at the whole way", i, step);
        still++;
      }
    }
    for (int k = 0; k < 3; k++) went[k] = was[k] + whole_way * (g[k] - was[k]);
    if (has && went[0] * went[0] + went[1] * went[1] + went[2] * went[2] > 1e-3 && unit(went))
      for (int k = 0; k < 3; k++) CHECK(fabs(aim_of(2)[k] - went[k]) < 2e-4, "aim case %llu: float %d is %g, not %g (step %g)", i, k, aim_of(2)[k], went[k], step);
  }
  printf("aim: %llu cases; own: lifted as the title's code within 1 in 10,000 (bit for bit in %llu), %llu of nearly no length left out\n", n, exact, apart);
  printf("aim whole: %llu cases with rate * step over 1, %llu of them not turning; the change gives another direction in %llu\n", over, still, changed);
  CHECK(over > n / 6 && changed > over / 2 && still > over / 4 && apart < n / 20, "too few cases reach the direction (%llu, %llu)", over, changed);
}

static void aim_rest(void) {
  static const int ms[] = {16, 33, 67, 100, 101, 112, 150, 200, 225, 250};
  enum { FRAMES = 40 };
  printf("aim rest: how far the direction is from its goal, in degrees (it starts 40 away), after frames 1, 2, 3 and %d\n", FRAMES);
  printf("  step ms   the title's code                    before the change                   after the change\n");
  for (u32 m = 0; m < sizeof ms / sizeof *ms; m++) {
    float step = (float)ms[m] / 1000.0f, goal = 0.6f, away[3][4], v[4][4], line[4];
    volatile float share = step * 10.0f;
    int alike_before = 1;
    heading_dir(goal, line);
    for (int s = 0; s < 4; s++) heading_dir(goal + 0.6981317f, v[s]);
    for (int f = 0; f < FRAMES; f++) {
      for (int s = 0; s < 4; s++) {
        if (s == 3) {
#ifndef ARM_SIDE
          break;
#endif
        }
        aim_set();
        memset(V.goes, 0, 16); memcpy(V.looks, line, 16); V.slope[2] = 0; V.turning[2] = 0; V.slow = 0;
        memcpy(aim_kept + AIM_AT, v[s], 16);
        *(float *)STEP = step;
        if (s == 0) aim_own(0); else if (s < 3) aim_lifted(s, s == 1 ? b_f_2c8fe70 : a_f_2c8fe70);
#ifdef ARM_SIDE
        else { aim_lifted(4, m_f_2c8fe70); arm_runs++; }
#endif
        memcpy(v[s], aim_of(s == 3 ? 4 : s), 16);
        if (s < 3 && (f < 3 || f == FRAMES - 1)) away[s][f < 3 ? f : 3] = fabsf(turned(atan2f(-v[s][0], v[s][1]) - goal)) * 57.29578f;
      }
      alike_before &= !memcmp(v[1], v[2], 16);
#ifdef ARM_SIDE
      CHECK(!memcmp(v[2], v[3], 16), "aim, %d ms, frame %d: the library's arm64 code is not the changed lifted C", ms[m], f);
#endif
    }
    printf("  %7d ", ms[m]);
    for (int s = 0; s < 3; s++) printf("  %8.3f %8.3f %8.3f %8.3f", away[s][0], away[s][1], away[s][2], away[s][3]);
    printf("\n");
    CHECK(fabsf(away[0][3] - away[1][3]) < 0.1f, "aim, %d ms: the lifted code does not follow the title's", ms[m]);
    if (share <= 1.0f) CHECK(alike_before, "aim, %d ms: the change differs below the whole way", ms[m]);
    else for (int f = 0; f < 4; f++) CHECK(away[2][f] < 0.1f, "aim, %d ms: after the change the direction is not at its goal", ms[m]);
    if (ms[m] >= 200) CHECK(away[0][3] > 5.0f && away[1][3] > 5.0f, "aim, %d ms: the title's code settled", ms[m]);
    if (ms[m] >= 67 && ms[m] <= 150) CHECK(away[0][3] < 0.1f, "aim, %d ms: the title's code did not settle", ms[m]);
  }
}

int main(int argc, char **argv) {
  if (argc < 4) { printf("step_check <image.exe> <cases> <seed> [<library>]\n"); return 2; }
  u64 n = strtoull(argv[2], 0, 10);
  rng = strtoull(argv[3], 0, 10) * 0x9e3779b97f4a7c15ull | 1;
  if (!map(argv[1])) return 2;
#ifdef ARM_SIDE
  if (argc < 5 || !arm_map(argv[4])) return 2;
#endif
  stack = VirtualAlloc(0, STACK_SZ, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
  person = _aligned_malloc(PERSON_SZ, 64); kept = _aligned_malloc(PERSON_SZ, 64);
  for (int s = 0; s < 5; s++) result[s] = _aligned_malloc(PERSON_SZ, 64);
  aimer = _aligned_malloc(AIM_SZ, 64); aim_kept = _aligned_malloc(AIM_SZ, 64);
  for (int s = 0; s < 5; s++) aim_result[s] = _aligned_malloc(AIM_SZ, 64);
  M64(first + 0x10b8) = (u64)second;
  float whole = whole_step();
  volatile float below_it = nextafterf(whole, 0) * 18.0f;
  printf("the step that is the whole way: %.9g s (18 times it is 1; the title's longest is %.9g)\n", whole, 1.0f / 15.0f);
  CHECK(whole > 0.0555f && whole < 0.0556f && below_it <= 1.0f, "no step is the whole way");
  cases(n, whole);
  rest();
  float tenth = tenth_step();
  printf("the step that is the whole turn: %.9g s (10 times it is 1)\n", tenth);
  CHECK(tenth > 0.0999f && tenth < 0.1001f, "no step is the whole turn");
  turn_cases(n / 4 + 1, tenth);
  turn_rest();
  aim_cases(n / 2 + 1, tenth);
  aim_rest();
#ifdef ARM_SIDE
  printf("what ships: the library's arm64 code of the three functions ran in %llu cases and frames beside the changed lifted C\n", arm_runs);
#endif
  printf("%llu checks, %llu failed\n", checks, bad);
  return bad != 0;
}
