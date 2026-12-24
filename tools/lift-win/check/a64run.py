#!/usr/bin/env python3
"""The arm64 code of finished lift dylibs, run on this PC (x86-64 Windows) and compared with each other and with the
title's own x86-64 code.

    python tools/lift-win/check/a64run.py <lift input exe> <work folder> <dylib A> <dylib B> <rva> [<rva> ...]
        [--list <file>] [--cases 400] [--seed 1] [--timeout 300] [--jobs 4] [--closure 400] [--arena 262144]

fndiff.py compiles the lifted C for the PC, so it never runs what ships: the arm64 instructions clang made, the NEON
paths of rt_vec.h and the code behind the linker. This tool does. It disassembles the functions asked for, and every
function they call directly, out of the linked dylib, writes each instruction as C (one statement per instruction, by
the Arm manual's description, ARM's NaN rules included), compiles that for the PC and runs it in fndiff_driver.c:
the same generated cases, on the title's image at its base. The dylib's constants and jump tables are the file's own,
mapped. What a call may clobber by the arm64 ABI is overwritten after every call, and what it must keep is checked.

Compared per case, for each function:
  A and B        how the case ended, rax, every changed page of the image and the arena, and at a return the whole Cpu
                 (the upper halves of ymm6-15 apart, which the Windows ABI leaves undefined; tighten.py `xh`)
  B and the x86  the same without the Cpu: rax and the changed pages
It also counts the instructions, barriers, loads and stores each side executed in the cases that returned.

What it cannot show: the order in which another thread sees the accesses, and time. An instruction the tool does not
know stops the case and is listed.

Work folder and dylibs hold code made from the game: outside the repository.
"""
import argparse
import bisect
import collections
import concurrent.futures as cf
import os
import pickle
import re
import struct
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import fndiff as F  # noqa: E402

LLVM = Path(F.CLANG).parent
OBJDUMP, NM = LLVM / 'llvm-objdump.exe', LLVM / 'llvm-nm.exe'

PRELUDE = r'''
#define IMAGE_BASE 0x140000000ull
#include "rt.h"
#include <immintrin.h>
#include <math.h>
typedef union { u8 b[16]; u16 h[8]; u32 s[4]; u64 d[2]; s8 sb[16]; s16 sh[8]; s32 ss[4]; s64 sd[2]; float fs[4]; double fd[2]; __m128i m; } V;
typedef struct { u64 x[31], sp; V v[32]; int n, z, c, o; } A64;
extern A64 G;
#define g (&G)
extern u8 *DL;
extern u64 a64_n[6]; /* instructions, barriers, loads, stores, ordered loads and stores, calls */
void a64_stop(const char *why);
void a64_divide(void);
#define L64(p) (*(u64 *)(p))
#define FLAGS(N, Z, C_, O) do { g->n = (N); g->z = (Z); g->c = (C_); g->o = (O); } while (0)
static inline u64 add64(u64 a, u64 b, int k, int f) { u64 r = a + b + k; if (f) FLAGS(r >> 63, !r, k ? r <= a : r < a, ((a ^ r) & (b ^ r)) >> 63); return r; }
static inline u64 add32(u32 a, u32 b, int k, int f) { u32 r = a + b + k; if (f) FLAGS(r >> 31, !r, k ? r <= a : r < a, ((a ^ r) & (b ^ r)) >> 31); return r; }
static inline u32 isn32(u32 a) { return (a & 0x7fffffff) > 0x7f800000; }
static inline u32 iss32(u32 a) { return isn32(a) && !(a & 0x400000); }
static inline u64 isn64(u64 a) { return (a << 1) > 0xffe0000000000000ull; }
static inline u64 iss64(u64 a) { return isn64(a) && !(a & 0x8000000000000ull); }
static inline float f32(u32 a) { float f; memcpy(&f, &a, 4); return f; }
static inline u32 b32(float f) { u32 a; memcpy(&a, &f, 4); return a; }
static inline double f64(u64 a) { double f; memcpy(&f, &a, 8); return f; }
static inline u64 b64(double f) { u64 a; memcpy(&a, &f, 8); return a; }
/* FPProcessNaNs, FPCR.DN = 0: the first signalling operand, else the first quiet one, quieted; a new NaN is positive. */
#define FP2(NAME, U, T, B, FF, BB, Q, DEF, EXPR) \
  static __attribute__((noinline)) U NAME(U x, U y) { \
    if (iss##B(x)) return x | Q; if (iss##B(y)) return y | Q; if (isn##B(x)) return x; if (isn##B(y)) return y; \
    volatile T a = FF(x), b = FF(y); T r = (EXPR); return r != r ? DEF : BB(r); }
#define Q32 0x400000u
#define Q64 0x8000000000000ull
#define D32 0x7fc00000u
#define D64 0x7ff8000000000000ull
#define FPX(op, E) FP2(op##32, u32, float, 32, f32, b32, Q32, D32, E) FP2(op##64, u64, double, 64, f64, b64, Q64, D64, E)
FPX(fadd, a + b) FPX(fsub, a - b) FPX(fmul, a * b) FPX(fdiv, a / b)
FPX(fmax, a > b ? a : b > a ? b : signbit(a) ? b : a) FPX(fmin, a < b ? a : b < a ? b : signbit(a) ? a : b)
#define fnmul32(a, b) (fnmul_32(a, b))
static u32 fnmul32_(u32 a, u32 b) { return fmul32(a, b) ^ 0x80000000u; }
static u64 fnmul64_(u64 a, u64 b) { return fmul64(a, b) ^ 1ull << 63; }
static u32 fmaxnm32(u32 a, u32 b) { if (!iss32(a) && !iss32(b)) { if (isn32(a) && !isn32(b)) return b; if (isn32(b) && !isn32(a)) return a; } return fmax32(a, b); }
static u32 fminnm32(u32 a, u32 b) { if (!iss32(a) && !iss32(b)) { if (isn32(a) && !isn32(b)) return b; if (isn32(b) && !isn32(a)) return a; } return fmin32(a, b); }
static u64 fmaxnm64(u64 a, u64 b) { if (!iss64(a) && !iss64(b)) { if (isn64(a) && !isn64(b)) return b; if (isn64(b) && !isn64(a)) return a; } return fmax64(a, b); }
static u64 fminnm64(u64 a, u64 b) { if (!iss64(a) && !iss64(b)) { if (isn64(a) && !isn64(b)) return b; if (isn64(b) && !isn64(a)) return a; } return fmin64(a, b); }
/* a + n * m, one rounding. The addend is the first operand for NaNs; infinity times zero is a new NaN even beside a quiet one. */
#define FMA(NAME, U, T, B, FF, BB, Q, DEF, INF, CALL) \
  static __attribute__((noinline)) U NAME(U a, U n, U m) { \
    if (iss##B(a)) return a | Q; if (iss##B(n)) return n | Q; if (iss##B(m)) return m | Q; \
    U an = n << 1, am = m << 1; if ((an == INF && !am) || (am == INF && !an)) return DEF; \
    if (isn##B(a)) return a; if (isn##B(n)) return n; if (isn##B(m)) return m; \
    T r = CALL; return r != r ? DEF : BB(r); }
FMA(fma32, u32, float, 32, f32, b32, Q32, D32, 0xff000000u, _mm_cvtss_f32(_mm_fmadd_ss(_mm_set_ss(f32(n)), _mm_set_ss(f32(m)), _mm_set_ss(f32(a)))))
FMA(fma64, u64, double, 64, f64, b64, Q64, D64, 0xffe0000000000000ull, _mm_cvtsd_f64(_mm_fmadd_sd(_mm_set_sd(f64(n)), _mm_set_sd(f64(m)), _mm_set_sd(f64(a)))))
#define N32 0x80000000u
#define N64 0x8000000000000000ull
static u32 fsqrt32(u32 a) { if (isn32(a)) return a | Q32; if (a >> 31 && a << 1) return D32; return b32(_mm_cvtss_f32(_mm_sqrt_ss(_mm_set_ss(f32(a))))); }
static u64 fsqrt64(u64 a) { if (isn64(a)) return a | Q64; if (a >> 63 && a << 1) return D64; return b64(_mm_cvtsd_f64(_mm_sqrt_sd(_mm_setzero_pd(), _mm_set_sd(f64(a))))); }
#define RND(NAME, M) static u32 NAME##32(u32 a) { return isn32(a) ? a | Q32 : b32(_mm_cvtss_f32(_mm_round_ss(_mm_setzero_ps(), _mm_set_ss(f32(a)), M))); } \
  static u64 NAME##64(u64 a) { return isn64(a) ? a | Q64 : b64(_mm_cvtsd_f64(_mm_round_sd(_mm_setzero_pd(), _mm_set_sd(f64(a)), M))); }
RND(frintn, 8) RND(frintm, 9) RND(frintp, 10) RND(frintz, 11) RND(frinti, 8) RND(frintx, 8)
static u64 frinta64(u64 a) { if (isn64(a)) return a | Q64; double v = f64(a); return b64(copysign(round(v), v)); }
static u32 frinta32(u32 a) { if (isn32(a)) return a | Q32; float v = f32(a); return b32(copysignf(roundf(v), v)); }
static double wide(u32 a) { return (double)f32(a); }
static u64 to_s(double v, int bits) { if (v != v) return 0; double lim = ldexp(1.0, bits - 1); if (v >= lim) return bits == 64 ? ~0ull >> 1 : 0x7fffffff; if (v < -lim) return bits == 64 ? 1ull << 63 : 0x80000000u; s64 r = (s64)v; return bits == 64 ? (u64)r : (u32)r; }
static u64 to_u(double v, int bits) { if (v != v || v <= -1) return 0; if (v < 0) return 0; double lim = ldexp(1.0, bits); if (v >= lim) return bits == 64 ? ~0ull : 0xffffffffu; return (u64)v; }
static double r_n(double v) { return _mm_cvtsd_f64(_mm_round_sd(_mm_setzero_pd(), _mm_set_sd(v), 8)); }
static double r_z(double v) { return trunc(v); }
static double r_a(double v) { return round(v); }
static double r_m(double v) { return floor(v); }
static double r_p(double v) { return ceil(v); }
static u64 cvt_sd(u32 a) { if (isn32(a)) return (u64)(a >> 31) << 63 | 0x7ff8000000000000ull | (u64)(a & 0x3fffff) << 29; return b64((double)f32(a)); }
static u32 cvt_ds(u64 a) { if (isn64(a)) return (u32)(a >> 63) << 31 | 0x7fc00000u | (u32)(a >> 29 & 0x3fffff); return b32((float)f64(a)); }
static u32 cvt_hs(u16 h) { u32 s = (u32)(h >> 15) << 31, e = h >> 10 & 31, m = h & 1023; if (e == 31) return s | 0x7f800000u | m << 13 | (m ? Q32 : 0); if (!e) return s | b32((float)m * 0x1p-24f); return s | (e + 112) << 23 | m << 13; }
static u16 cvt_sh(u32 a) { if (isn32(a)) return a >> 16 & 0x8000 | 0x7e00 | a >> 13 & 0x1ff; return (u16)_mm_cvtsi128_si32(_mm_cvtps_ph(_mm_set_ss(f32(a)), 0)); }
static void fcmp64(double a, double b) { if (a != a || b != b) FLAGS(0, 0, 1, 1); else if (a == b) FLAGS(0, 1, 1, 0); else if (a < b) FLAGS(1, 0, 0, 0); else FLAGS(0, 0, 1, 0); }
static u64 pdep_bits(u64 v, int n) { u64 r = 0; for (int i = 0; i < n; i++) if (v >> i & 1) r |= 1ull << (n - 1 - i); return r; }
static u64 rol(u64 v, int k, int n) { u64 m = n == 64 ? ~0ull : (1ull << n) - 1; v &= m; k &= n - 1; return k ? (v >> k | v << (n - k)) & m : v; }
static s64 shl_s(s64 v, s8 k, int n, int sg) { /* sshl, ushl of one lane, zero- or sign-extended */
  if (k >= 0) return k >= n ? 0 : (s64)((u64)v << k); int q = -k; if (sg) return v >> (q > 63 ? 63 : q); return q >= n ? 0 : (s64)((u64)v >> q); }
static void div128(int sg) { /* a quotient that fits in 64 bits, by the PC's own instruction; another one is not modelled */
  u64 lo = g->x[0], hi = g->x[1], d = g->x[2], q, r; int neg = 0;
  if (sg) { if ((s64)hi < 0) { lo = 0 - lo; hi = ~hi + !lo; neg ^= 1; } if ((s64)g->x[3] < 0) { d = 0 - d; neg ^= 1; } else if (g->x[3]) a64_stop("div128"); }
  if ((!sg && g->x[3]) || !d || hi >= d) a64_stop("div128");
  __asm__("divq %4" : "=a"(q), "=d"(r) : "a"(lo), "d"(hi), "r"(d));
  g->x[0] = neg ? 0 - q : q; g->x[1] = neg && q ? ~0ull : 0; }
static u8 cnt8(u8 v) { return (u8)__builtin_popcount(v); }
/* A call leaves these registers undefined (AAPCS64; x18 is the platform's). x0-x7 and v0-v7 hold the result or what is left there. */
static void clobber(int keep) {
  for (int i = keep; i < 18; i++) g->x[i] = 0xdead000000000000ull + i * 0x1111111111ull;
  for (int i = 0; i < 32; i++) { if (i < 8 || i >= 16) g->v[i].d[0] = 0x7ff4dead00000000ull + i; g->v[i].d[1] = 0x7ff4beef00000000ull + i; }
  FLAGS(1, 0, 1, 0);
}
extern Cpu *a64_cpu;
static void run(void (*f)(void), Cpu *c) {
  A64 keep = G;
  clobber(0);
  G.x[0] = (u64)c; G.sp = keep.sp - 0x100; G.x[29] = 0x2929; G.x[30] = 0x3030;
  f();
  if (G.sp != keep.sp - 0x100 || G.x[29] != 0x2929) a64_stop("sp or x29 not kept");
  for (int i = 19; i < 29; i++) if (G.x[i] != keep.x[i]) a64_stop("a preserved x register not kept");
  for (int i = 8; i < 16; i++) if (G.v[i].d[0] != keep.v[i].d[0]) a64_stop("a preserved d register not kept");
  G = keep;
}
'''

SIZES = {'16b': ('b', 16), '8b': ('b', 8), '8h': ('h', 8), '4h': ('h', 4), '4s': ('s', 4), '2s': ('s', 2), '2d': ('d', 2), '1d': ('d', 1)}
BITS = {'b': 8, 'h': 16, 's': 32, 'd': 64, 'q': 128}
WIDER = {'b': 'h', 'h': 's', 's': 'd'}
COND = {'eq': 'g->z', 'ne': '!g->z', 'hs': 'g->c', 'cs': 'g->c', 'lo': '!g->c', 'cc': '!g->c', 'mi': 'g->n', 'pl': '!g->n', 'vs': 'g->o', 'vc': '!g->o',
        'hi': '(g->c && !g->z)', 'ls': '(!g->c || g->z)', 'ge': '(g->n == g->o)', 'lt': '(g->n != g->o)', 'gt': '(!g->z && g->n == g->o)',
        'le': '(g->z || g->n != g->o)', 'al': '1', 'nv': '1'}


class Unknown(Exception):
    pass


def split(s):
    out, d, a = [], 0, 0
    for i, ch in enumerate(s):
        d += ch in '[{'
        d -= ch in ']}'
        if ch == ',' and d == 0:
            out.append(s[a:i].strip())
            a = i + 1
    if s[a:].strip():
        out.append(s[a:].strip())
    return out


def imm(s):
    s = s.strip()
    if not s.startswith('#'):
        raise Unknown('immediate ' + s)
    return int(s[1:], 0)


def u(v):
    return f'{v & (1 << 64) - 1:#x}ull'


def X(r):
    if r in ('xzr', 'wzr'):
        return '0ull'
    if r == 'sp':
        return 'g->sp'
    if r == 'wsp':
        return '(u64)(u32)g->sp'
    m = re.fullmatch(r'([xw])(\d+)', r)
    if not m:
        raise Unknown('register ' + r)
    return f'g->x[{m[2]}]' if m[1] == 'x' else f'(u64)(u32)g->x[{m[2]}]'


def setx(r, v):
    if r in ('xzr', 'wzr'):
        return f'(void)({v});'
    if r == 'sp':
        return f'g->sp = {v};'
    m = re.fullmatch(r'([xw])(\d+)', r)
    if not m:
        raise Unknown('register ' + r)
    return f'g->x[{m[2]}] = {v};' if m[1] == 'x' else f'g->x[{m[2]}] = (u32)({v});'


def isx(r):
    return bool(re.fullmatch(r'[xw](\d+|zr)|w?sp', r))


def width(r):
    return 32 if r[0] == 'w' else 64


def fpreg(r):
    """(number, element letter) of a scalar SIMD register."""
    m = re.fullmatch(r'([bhsdq])(\d+)', r)
    return (int(m[2]), m[1]) if m else None


def vreg(r):
    m = re.fullmatch(r'v(\d+)', r)
    if m:
        return int(m[1])
    m = re.fullmatch(r'[bhsdq](\d+)', r)
    if m:
        return int(m[1])
    raise Unknown('vector ' + r)


def lane(r):
    m = re.fullmatch(r'v(\d+)\[(\d+)\]', r)
    return (int(m[1]), int(m[2])) if m else None


def shifted(ops, w):
    """An operand 2: immediate or register with an optional shift or extension."""
    a = ops[0]
    if a.startswith('#'):
        v = imm(a)
        if len(ops) > 1:
            v <<= int(re.fullmatch(r'lsl #(\w+)', ops[1])[1], 0)
        return u(v) if w == 64 else f'(u64)(u32){u(v)}'
    s = X(a)
    if len(ops) == 1:
        return s
    m = re.fullmatch(r'(\w+)(?: #(\w+))?', ops[1])
    k, n = m[1], int(m[2] or '0', 0)
    if k == 'lsl':
        return f'({s} << {n})' if w == 64 else f'(u64)(u32)({s} << {n})'
    if k == 'lsr':
        return f'({s} >> {n})'
    if k == 'asr':
        return f'(u64)((s64){s} >> {n})' if w == 64 else f'(u64)(u32)((s32){s} >> {n})'
    if k == 'ror':
        return f'rol({s}, {n}, {w})'
    t = {'uxtb': 'u8', 'uxth': 'u16', 'uxtw': 'u32', 'uxtx': 'u64', 'sxtb': 's8', 'sxth': 's16', 'sxtw': 's32', 'sxtx': 's64'}[k]
    e = f'((u64)(s64)({t}){s} << {n})' if t[0] == 's' else f'((u64)({t}){s} << {n})'
    return e if w == 64 else f'(u64)(u32){e}'


def address(ops):
    """(address expression, statement after the access) of [..], [..]! and [..], #n."""
    a = ops[0]
    pre = a.endswith('!')
    m = re.fullmatch(r'\[(.*)\]!?', a)
    if not m:
        raise Unknown('address ' + a)
    p = split(m[1])
    base = X(p[0])
    if len(p) == 1:
        e = base
    elif p[1].startswith('#'):
        e = f'({base} + {u(imm(p[1]))})'
    else:
        e = f'({base} + {shifted(p[1:], 64)})'
    if pre:
        return e, f'{base} = {e};', True
    if len(ops) > 1:
        return base, f'{base} += {u(imm(ops[1]))};' if ops[1].startswith('#') else f'{base} += {X(ops[1])};', False
    return e, '', False


def vec(d, n, t, expr, pre='', keep=False):
    """A lane-wise statement: `expr` uses a, b, c (the source registers copied) and i."""
    return f'{{ {pre} V r = {{0}}; for (int i = 0; i < {n}; i++) r.{t}[i] = {expr}; g->v[{d}] = r; }}'


INT2 = {'add': 'a.{t}[i] + b.{t}[i]', 'sub': 'a.{t}[i] - b.{t}[i]', 'mul': 'a.{t}[i] * b.{t}[i]', 'and': 'a.{t}[i] & b.{t}[i]',
        'orr': 'a.{t}[i] | b.{t}[i]', 'eor': 'a.{t}[i] ^ b.{t}[i]', 'bic': 'a.{t}[i] & ~b.{t}[i]', 'orn': 'a.{t}[i] | ~b.{t}[i]',
        'cmeq': 'a.{t}[i] == b.{t}[i] ? -1 : 0', 'cmgt': 'a.s{t}[i] > b.s{t}[i] ? -1 : 0', 'cmge': 'a.s{t}[i] >= b.s{t}[i] ? -1 : 0',
        'cmhi': 'a.{t}[i] > b.{t}[i] ? -1 : 0', 'cmhs': 'a.{t}[i] >= b.{t}[i] ? -1 : 0', 'cmlt': 'a.s{t}[i] < b.s{t}[i] ? -1 : 0',
        'cmle': 'a.s{t}[i] <= b.s{t}[i] ? -1 : 0', 'cmtst': 'a.{t}[i] & b.{t}[i] ? -1 : 0',
        'smax': 'a.s{t}[i] > b.s{t}[i] ? a.{t}[i] : b.{t}[i]', 'smin': 'a.s{t}[i] < b.s{t}[i] ? a.{t}[i] : b.{t}[i]',
        'umax': 'a.{t}[i] > b.{t}[i] ? a.{t}[i] : b.{t}[i]', 'umin': 'a.{t}[i] < b.{t}[i] ? a.{t}[i] : b.{t}[i]',
        'mla': 'g->v[{d}].{t}[i] + a.{t}[i] * b.{t}[i]', 'mls': 'g->v[{d}].{t}[i] - a.{t}[i] * b.{t}[i]',
        'sshl': 'shl_s(a.s{t}[i], b.sb[i * {B}], {bits}, 1)', 'ushl': 'shl_s((s64)(u64)a.{t}[i], b.sb[i * {B}], {bits}, 0)',
        'urhadd': '((u32)a.{t}[i] + b.{t}[i] + 1) >> 1', 'uhadd': '((u32)a.{t}[i] + b.{t}[i]) >> 1',
        'uabd': 'a.{t}[i] > b.{t}[i] ? a.{t}[i] - b.{t}[i] : b.{t}[i] - a.{t}[i]',
        'uqadd': '(a.{t}[i] + b.{t}[i] >> {bits}) ? -1 : a.{t}[i] + b.{t}[i]', 'uqsub': 'a.{t}[i] > b.{t}[i] ? a.{t}[i] - b.{t}[i] : 0'}
FP2 = {'fadd', 'fsub', 'fmul', 'fdiv', 'fmax', 'fmin', 'fmaxnm', 'fminnm'}
FCMP = {'fcmeq': '==', 'fcmgt': '>', 'fcmge': '>=', 'fcmlt': '<', 'fcmle': '<='}
TOINT = {'fcvtzs': ('s', 'z'), 'fcvtzu': ('u', 'z'), 'fcvtas': ('s', 'a'), 'fcvtau': ('u', 'a'), 'fcvtns': ('s', 'n'), 'fcvtnu': ('u', 'n'),
         'fcvtms': ('s', 'm'), 'fcvtmu': ('u', 'm'), 'fcvtps': ('s', 'p'), 'fcvtpu': ('u', 'p')}
FP1 = {'fsqrt', 'frintn', 'frintm', 'frintp', 'frintz', 'frinta', 'frinti', 'frintx'}


def fimm(s):
    return float(s[1:])


def fbits(v, t):
    import struct
    return struct.unpack('<I', struct.pack('<f', v))[0] if t == 's' else struct.unpack('<Q', struct.pack('<d', v))[0]


def simd(op, suf, o):
    """A SIMD or scalar float instruction as a statement, or None when it is not one."""
    if suf and suf not in SIZES and suf not in BITS:
        raise Unknown(suf)
    m = re.fullmatch(r'fcvt([ln])(2?)', op)
    if m:                                               # fcvtl v0.2d, v1.2s: both arrangements are written out
        (d, da), (s, _) = (re.fullmatch(r'v(\d+)\.(\w+)', x).groups() for x in o)
        wide_ = da if m[1] == 'l' else re.search(r'\.(\w+)$', o[1])[1]
        n, a, b = (2, 'd', 's') if wide_ == '2d' else (4, 's', 'h')
        off = f' + {n}' if m[2] else ''
        if m[1] == 'l':
            return f'{{ V a = g->v[{s}], r = {{0}}; for (int i = 0; i < {n}; i++) r.{a}[i] = cvt_{b}{a}(a.{b}[i{off}]); g->v[{d}] = r; }}'
        return f'{{ V a = g->v[{s}], r = {f"g->v[{d}]" if m[2] else "{0}"}; for (int i = 0; i < {n}; i++) r.{b}[i{off}] = cvt_{a}{b}(a.{a}[i]); g->v[{d}] = r; }}'
    # shape: element letter and lanes
    if suf in SIZES:
        t, n = SIZES[suf]
    else:
        r = fpreg(o[0]) or next((fpreg(x) for x in o[1:] if fpreg(x)), None)
        t, n = (suf or (r[1] if r else None)), 1
        if t is None:
            return None
    B = BITS[t] // 8
    bits = BITS[t]
    src = lambda k: f'V {"abcde"[k - 1]} = g->v[{vreg(o[k])}];'  # noqa: E731
    # ---- moves
    if op in ('mov', 'fmov', 'umov', 'smov', 'ins'):
        d, s = o[0], o[1]
        if (l := lane(d)):
            v = f'g->v[{lane(s)[0]}].{t}[{lane(s)[1]}]' if lane(s) else X(s)
            return f'g->v[{l[0]}].{t}[{l[1]}] = {v};'
        if isx(d):
            if (l := lane(s)):
                e = f'g->v[{l[0]}].{t}[{l[1]}]'
                return setx(d, f'(u64)(s64)g->v[{l[0]}].s{t}[{l[1]}]' if op == 'smov' else e)
            q, k = fpreg(s)
            return setx(d, f'g->v[{q}].{k}[0]')
        q = vreg(d)
        if s.startswith('#'):
            v = fbits(fimm(s), t)
            return vec(q, n, t, u(v))
        if (l := lane(s)):
            return f'{{ V r = {{0}}; r.{t}[0] = g->v[{l[0]}].{t}[{l[1]}]; g->v[{q}] = r; }}'
        if isx(s):
            return f'{{ V r = {{0}}; r.{t}[0] = {X(s)}; g->v[{q}] = r; }}'
        return vec(q, n, t, 'a.%s[i]' % t, src(1))
    if op == 'dup':
        e = f'g->v[{lane(o[1])[0]}].{t}[{lane(o[1])[1]}]' if lane(o[1]) else X(o[1])
        return f'{{ u64 e = {e}; V r = {{0}}; for (int i = 0; i < {n}; i++) r.{t}[i] = e; g->v[{vreg(o[0])}] = r; }}'
    if op in ('movi', 'mvni'):
        v = imm(o[1])
        if len(o) > 2:
            m = re.fullmatch(r'(lsl|msl) #(\d+)', o[2])
            v = v << int(m[2]) | ((1 << int(m[2])) - 1 if m[1] == 'msl' else 0)
        if op == 'mvni':
            v = ~v
        if not suf:
            t, n = 'd', 1
        return vec(vreg(o[0]), n, t, u(v))
    if op in ('orr', 'bic') and o[1].startswith('#'):
        v = imm(o[1])
        if len(o) > 2:
            v <<= int(re.fullmatch(r'lsl #(\d+)', o[2])[1])
        e = f'a.{t}[i] | {u(v)}' if op == 'orr' else f'a.{t}[i] & ~{u(v)}'
        return vec(vreg(o[0]), n, t, e, f'V a = g->v[{vreg(o[0])}];')
    d = vreg(o[0]) if not isx(o[0]) else None
    # ---- compares with zero and one-operand forms
    if op in FCMP:
        w = {'s': 'fs', 'd': 'fd'}[t]
        rhs = '0.0' if o[2].startswith('#') else f'b.{w}[i]'
        return vec(d, n, t, f'a.{w}[i] {FCMP[op]} {rhs} ? -1 : 0', src(1) + ('' if o[2].startswith('#') else src(2)))
    if op in INT2 and len(o) == 3 and o[2].startswith('#'):
        if imm(o[2]) != 0:
            raise Unknown(op)
        return vec(d, n, t, INT2[op].format(t=t, B=B, bits=bits, d=d), src(1) + ' V b = {0};')
    if op in INT2 and len(o) == 3 and not (op == 'mul' and False):
        if (l := lane(o[2])):
            return vec(d, n, t, INT2[op].format(t=t, B=B, bits=bits, d=d).replace('b.%s[i]' % t, 'b.%s[%d]' % (t, l[1])), src(1) + f'V b = g->v[{l[0]}];')
        return vec(d, n, t, INT2[op].format(t=t, B=B, bits=bits, d=d), src(1) + src(2))
    if op in FP2 and len(o) == 3:
        if (l := lane(o[2])):
            return vec(d, n, t, f'{op}{bits}(a.{t}[i], b.{t}[{l[1]}])', src(1) + f'V b = g->v[{l[0]}];')
        return vec(d, n, t, f'{op}{bits}(a.{t}[i], b.{t}[i])', src(1) + src(2))
    if op == 'fnmul':
        return vec(d, n, t, f'fnmul{bits}_(a.{t}[i], b.{t}[i])', src(1) + src(2))
    if op in ('fmla', 'fmls'):
        neg = f' ^ N{bits}' if op == 'fmls' else ''
        l = lane(o[2])
        return vec(d, n, t, f'fma{bits}(g->v[{d}].{t}[i], a.{t}[i]{neg}, b.{t}[{l[1] if l else "i"}])', src(1) + f'V b = g->v[{l[0] if l else vreg(o[2])}];')
    if op in ('fmadd', 'fmsub', 'fnmadd', 'fnmsub'):
        a, m = {'fmadd': ('', ''), 'fmsub': ('', '^'), 'fnmadd': ('^', '^'), 'fnmsub': ('^', '')}[op]
        N = f' ^ N{bits}'
        return vec(d, 1, t, f'fma{bits}(c.{t}[0]{N if a else ""}, a.{t}[0]{N if m else ""}, b.{t}[0])', src(1) + src(2) + src(3))
    if op in FP1:
        return vec(d, n, t, f'{op}{bits}(a.{t}[i])', src(1))
    if op == 'fneg':
        return vec(d, n, t, f'a.{t}[i] ^ N{bits}', src(1))
    if op == 'fabs':
        return vec(d, n, t, f'a.{t}[i] & ~N{bits}', src(1))
    if op == 'fabd':
        return vec(d, n, t, f'fsub{bits}(a.{t}[i], b.{t}[i]) & ~N{bits}', src(1) + src(2))
    if op == 'neg':
        return vec(d, n, t, f'0 - a.{t}[i]', src(1))
    if op == 'abs':
        return vec(d, n, t, f'a.s{t}[i] < 0 ? 0 - a.{t}[i] : a.{t}[i]', src(1))
    if op in ('mvn', 'not'):
        return vec(d, n, t, f'~a.{t}[i]', src(1))
    if op == 'cnt':
        return vec(d, n, t, 'cnt8(a.b[i])', src(1))
    if op == 'rbit':
        return vec(d, n, t, 'pdep_bits(a.b[i], 8)', src(1))
    if op == 'clz':
        return vec(d, n, t, f'a.{t}[i] ? __builtin_clzll((u64)a.{t}[i]) - {64 - bits} : {bits}', src(1))
    if op in ('shl', 'ushr', 'sshr', 'usra', 'ssra', 'sri', 'sli'):
        k = imm(o[2])
        if op == 'shl':
            e = f'(u64)a.{t}[i] << {k}'
        elif op in ('ushr', 'usra'):
            e = f'(u64)a.{t}[i] >> {k}' if k < 64 else '0'
        elif op in ('sshr', 'ssra'):
            e = f'(s64)a.s{t}[i] >> {min(k, 63)}'
        elif op == 'sri':
            e = f'g->v[{d}].{t}[i] & ~(u64)({u((1 << bits) - 1)} >> {k}) | (u64)a.{t}[i] >> {k}'
        else:
            e = f'g->v[{d}].{t}[i] & {u((1 << k) - 1)} | (u64)a.{t}[i] << {k}'
        if op in ('usra', 'ssra'):
            e = f'g->v[{d}].{t}[i] + ({e})'
        return vec(d, n, t, e, src(1))
    if op in ('bsl', 'bit', 'bif'):
        D = f'g->v[{d}].{t}[i]'
        e = {'bsl': f'{D} & a.{t}[i] | ~{D} & b.{t}[i]', 'bit': f'b.{t}[i] & a.{t}[i] | ~b.{t}[i] & {D}', 'bif': f'~b.{t}[i] & a.{t}[i] | b.{t}[i] & {D}'}[op]
        return vec(d, n, t, e, src(1) + src(2))
    if op in ('bcax', 'eor3'):
        return vec(d, n, t, 'a.b[i] ^ (b.b[i] & ~c.b[i])' if op == 'bcax' else 'a.b[i] ^ b.b[i] ^ c.b[i]', src(1) + src(2) + src(3))
    # ---- permutes
    if op in ('zip1', 'zip2', 'uzp1', 'uzp2', 'trn1', 'trn2'):
        k = int(op[3]) - 1
        e = {'zip': f'i & 1 ? b.{t}[{k * n // 2} + i / 2] : a.{t}[{k * n // 2} + i / 2]',
             'uzp': f'i < {n // 2} ? a.{t}[2 * i + {k}] : b.{t}[2 * (i - {n // 2}) + {k}]',
             'trn': f'i & 1 ? b.{t}[(i & ~1) + {k}] : a.{t}[(i & ~1) + {k}]'}[op[:3]]
        return vec(d, n, t, e, src(1) + src(2))
    if op == 'ext':
        k = imm(o[3])
        return vec(d, n, t, f'i + {k} < {n} ? a.b[i + {k}] : b.b[i + {k} - {n}]', src(1) + src(2))
    if op in ('rev64', 'rev32', 'rev16'):
        k = int(op[3:]) // bits
        return vec(d, n, t, f'a.{t}[i ^ {k - 1}]', src(1))
    if op in ('tbl', 'tbx'):
        regs = [vreg(x.strip()) for x in o[1].strip('{ }').split(',')]
        pre = f'V T[{len(regs)}] = {{' + ', '.join(f'g->v[{q}]' for q in regs) + '}; ' + src(2)
        other = '0' if op == 'tbl' else f'g->v[{d}].b[i]'
        return vec(d, n, t, f'b.b[i] < {16 * len(regs)} ? T[b.b[i] >> 4].b[b.b[i] & 15] : {other}', pre)
    # ---- across
    if op in ('addv', 'smaxv', 'umaxv', 'sminv', 'uminv', 'uaddlv', 'saddlv'):
        T = f'a.{t}[i]' if op[0] in 'ua' else f'(s64)a.s{t}[i]'
        ty = 'u64' if op[0] in 'ua' else 's64'
        f = 'r + v' if 'add' in op else 'v > r ? v : r' if 'max' in op else 'v < r ? v : r'
        rt = fpreg(o[0])[1]
        return f'{{ {src(1)} {ty} r = {T.replace("[i]", "[0]")}; for (int i = 1; i < {n}; i++) {{ {ty} v = {T}; r = {f}; }} V q = {{0}}; q.{rt}[0] = r; g->v[{d}] = q; }}'
    if op in ('fmaxv', 'fminv', 'fmaxnmv', 'fminnmv'):
        f = op[:-1] + '32'
        return f'{{ {src(1)} V q = {{0}}; q.s[0] = {f}({f}(a.s[0], a.s[1]), {f}(a.s[2], a.s[3])); g->v[{d}] = q; }}'
    if op in ('addp', 'faddp', 'fmaxp', 'fminp', 'fmaxnmp', 'fminnmp', 'smaxp', 'sminp', 'umaxp', 'uminp'):
        if op == 'addp':
            f = lambda x, y: f'{x} + {y}'  # noqa: E731
        elif op[0] == 'f':
            f = lambda x, y: f'{op[:-1]}{bits}({x}, {y})'  # noqa: E731
        else:
            s = 's' if op[0] == 's' else ''
            c = '>' if 'max' in op else '<'
            f = lambda x, y: f'({x.replace("." + t, "." + s + t)} {c} {y.replace("." + t, "." + s + t)} ? {x} : {y})'  # noqa: E731
        if len(o) == 2:
            return f'{{ {src(1)} V r = {{0}}; r.{t}[0] = {f(f"a.{t}[0]", f"a.{t}[1]")}; g->v[{d}] = r; }}'
        h = n // 2
        return vec(d, n, t, f'i < {h} ? {f(f"a.{t}[2 * i]", f"a.{t}[2 * i + 1]")} : {f(f"b.{t}[2 * i - {n}]", f"b.{t}[2 * i - {n} + 1]")}', src(1) + src(2))
    # ---- widening and narrowing
    m = re.fullmatch(r'([us])(addl|subl|addw|subw|mull|mlal|mlsl|shll|xtl|abdl)(2?)', op)
    if m:
        # the suffix is the destination's arrangement or the source's: Apple's syntax gives the destination's for these
        s, k, hi = m[1], m[2], m[3]
        w = t
        nt = {'h': 'b', 's': 'h', 'd': 's'}.get(w)
        if nt is None:
            raise Unknown(op)
        off = f'+ {n}' if hi else ''
        sg = 's' if s == 's' else ''
        ty = '(s64)' if s == 's' else '(u64)'
        A, Bx = f'{ty}a.{sg}{nt}[i {off}]', f'{ty}b.{sg}{nt}[i {off}]'
        if k in ('shll', 'xtl'):
            return vec(d, n, w, f'(u64)({A}) << {imm(o[2]) if len(o) > 2 else 0}', src(1))
        l = lane(o[2])
        if l:
            Bx = f'{ty}b.{sg}{nt}[{l[1]}]'
        pre = src(1) + f'V b = g->v[{l[0] if l else vreg(o[2])}];'
        e = {'addl': f'{A} + {Bx}', 'subl': f'{A} - {Bx}', 'addw': f'a.{w}[i] + {Bx}', 'subw': f'a.{w}[i] - {Bx}', 'mull': f'{A} * {Bx}',
             'mlal': f'g->v[{d}].{w}[i] + {A} * {Bx}', 'mlsl': f'g->v[{d}].{w}[i] - {A} * {Bx}', 'abdl': f'({A} > {Bx} ? {A} - {Bx} : {Bx} - {A})'}[k]
        return vec(d, n, w, e, pre)
    m = re.fullmatch(r'(xtn|sqxtn|uqxtn|sqxtun|shrn)(2?)', op)
    if m:
        k, hi = m[1], m[2]
        w = WIDER[t]
        half = n // 2 if hi else n
        sh = f' >> {imm(o[2])}' if k == 'shrn' else ''
        S = f'(s64)a.s{w}[i]'
        top, lo = (1 << bits - 1) - 1, -(1 << bits - 1)
        e = {'xtn': f'a.{w}[i]', 'shrn': f'(u64)a.{w}[i]{sh}', 'sqxtn': f'{S} > {top}ll ? {top}ll : {S} < {lo}ll ? {lo}ll : {S}',
             'uqxtn': f'(u64)a.{w}[i] > {u((1 << bits) - 1)} ? {u((1 << bits) - 1)} : a.{w}[i]',
             'sqxtun': f'{S} < 0 ? 0 : {S} > {(1 << bits) - 1}ll ? {(1 << bits) - 1}ll : {S}'}[k]
        first = f'V r = g->v[{d}]; ' if hi else 'V r = {0}; '
        return f'{{ {src(1)} {first} for (int i = 0; i < {half}; i++) r.{t}[i{" + %d" % half if hi else ""}] = {e}; {"" if not hi else ""} g->v[{d}] = r; }}'
    # ---- conversions
    if op in TOINT:
        s, r = TOINT[op]
        if isx(o[0]):
            q, k = fpreg(o[1])
            v = f'wide(g->v[{q}].s[0])' if k == 's' else f'g->v[{q}].fd[0]'
            if len(o) > 2:
                v = f'ldexp({v}, {imm(o[2])})'
            return setx(o[0], f'to_{s}(r_{r}({v}), {width(o[0])})')
        v = 'wide(a.s[i])' if t == 's' else 'a.fd[i]'
        if len(o) > 2:
            v = f'ldexp({v}, {imm(o[2])})'
        return vec(d, n, t, f'to_{s}(r_{r}({v}), {bits})', src(1))
    if op in ('scvtf', 'ucvtf'):
        s = op[0]
        F_, BB = ('float', 'b32') if t == 's' else ('double', 'b64')
        k = len(o) > 2 and imm(o[2])
        tail = (lambda e: f'{BB}({e})') if not k else (lambda e: f'{BB}(({F_})ldexp({e}, -{k}))')
        if isx(o[1]):
            w = width(o[1])
            v = f'({s}{w}){X(o[1])}'
            return f'{{ V r = {{0}}; r.{t}[0] = {tail(f"({F_}){v}")}; g->v[{d}] = r; }}'
        return vec(d, n, t, tail(f'({F_})a.{"s" if s == "s" else ""}{t}[i]'), src(1))
    if op == 'fcvt':
        (q, dt), (r, st) = fpreg(o[0]), fpreg(o[1])
        e = {'ds': 'cvt_sd(a.s[0])', 'sd': 'cvt_ds(a.d[0])', 'sh': 'cvt_hs(a.h[0])', 'hs': 'cvt_sh(a.s[0])', 'dh': 'cvt_sd(cvt_hs(a.h[0]))'}[dt + st]
        return f'{{ {src(1)} V r = {{0}}; r.{dt}[0] = {e}; g->v[{q}] = r; }}'
    if op in ('shll', 'shll2'):                         # a widening shift by the source's width
        nt = {'h': 'b', 's': 'h', 'd': 's'}[t]
        return vec(d, n, t, f'(u64)a.{nt}[i{f" + {n}" if op[-1] == "2" else ""}] << {imm(o[2])}', src(1))
    if op in ('addhn', 'addhn2', 'subhn', 'subhn2'):
        w, half, hi = WIDER[t], n // 2 if op[-1] == '2' else n, op[-1] == '2'
        return (f'{{ {src(1)} {src(2)} V r = {f"g->v[{d}]" if hi else "{0}"}; for (int i = 0; i < {half}; i++) '
                f'r.{t}[i{f" + {half}" if hi else ""}] = (u{2 * bits})(a.{w}[i] {"+" if op[0] == "a" else "-"} b.{w}[i]) >> {bits}; g->v[{d}] = r; }}')
    if op in ('fcmp', 'fcmpe'):
        q, k = fpreg(o[0])
        f = lambda r: '0.0' if r.startswith('#') else (f'wide(g->v[{vreg(r)}].s[0])' if k == 's' else f'g->v[{vreg(r)}].fd[0]')  # noqa: E731
        return f'fcmp64({f(o[0])}, {f(o[1])});'
    if op == 'fccmp':
        q, k = fpreg(o[0])
        f = lambda r: f'wide(g->v[{vreg(r)}].s[0])' if k == 's' else f'g->v[{vreg(r)}].fd[0]'  # noqa: E731
        z = imm(o[2])
        return f'if ({COND[o[3]]}) fcmp64({f(o[0])}, {f(o[1])}); else FLAGS({z >> 3 & 1}, {z >> 2 & 1}, {z >> 1 & 1}, {z & 1});'
    if op == 'fcsel':
        return f'{{ V r = {{0}}; r.{t}[0] = {COND[o[3]]} ? g->v[{vreg(o[1])}].{t}[0] : g->v[{vreg(o[2])}].{t}[0]; g->v[{d}] = r; }}'
    return None


LOAD = re.compile(r'(ldr|ldur|ldar|ldapr|ldapur|str|stur|stlr|stlur)(b|h|sb|sh|sw)?')
ATOM = re.compile(r'(ldadd|ldclr|ldset|ldeor|swp|cas)(a?l?)(b|h)?')


def memory(op, o):
    """A load or a store as (statement, loads, stores, ordered), or None."""
    m = LOAD.fullmatch(op)
    if m:
        kind, ext = m[1], m[2] or ''
        ordered = 'a' in kind[2:] or kind.startswith('stl')
        r = o[0]
        if kind == 'ldr' and re.match(r'0x', o[1]):
            at, after, pre = f'(u64)(DL + {int(o[1].split()[0], 16):#x})', '', False
        else:
            at, after, pre = address(o[1:])
        fr = fpreg(r)
        t = {'b': 'u8', 'h': 'u16', 'sb': 's8', 'sh': 's16', 'sw': 's32'}.get(ext) or ('u32' if r[0] == 'w' else 'u64')
        if kind[0] == 'l':
            if fr:
                if fr[1] == 'q':
                    s = f'V r; r.m = _mm_loadu_si128((void *)p); g->v[{fr[0]}] = r;'
                else:
                    s = f'V r = {{0}}; r.{fr[1]}[0] = *(u{BITS[fr[1]]} *)p; g->v[{fr[0]}] = r;'
            else:
                s = setx(r, f'(u64)(s64)*({t} *)p' if t[0] == 's' else f'*({t} *)p')
            return f'{{ u64 p = {at}; {after if pre else ""} {s} {"" if pre else after} }}', 1, 0, ordered
        if fr:
            s = f'_mm_storeu_si128((void *)p, g->v[{fr[0]}].m);' if fr[1] == 'q' else f'*(u{BITS[fr[1]]} *)p = g->v[{fr[0]}].{fr[1]}[0];'
        else:
            s = f'*({t} *)p = {X(r)};'
        return f'{{ u64 p = {at}; {s} {after} }}', 0, 1, ordered
    if op in ('ldp', 'stp', 'ldnp', 'stnp', 'ldpsw'):
        at, after, pre = address(o[2:])
        fr = [fpreg(r) for r in o[:2]]
        size = BITS[fr[0][1]] // 8 if fr[0] else (4 if o[0][0] == 'w' or op == 'ldpsw' else 8)
        if op[0] == 'l':
            if fr[0] and size == 16:
                s = f'V a, b; a.m = _mm_loadu_si128((void *)p); b.m = _mm_loadu_si128((void *)(p + 16)); g->v[{fr[0][0]}] = a; g->v[{fr[1][0]}] = b;'
            elif fr[0]:
                k = fr[0][1]
                s = f'V a = {{0}}, b = {{0}}; a.{k}[0] = *(u{size * 8} *)p; b.{k}[0] = *(u{size * 8} *)(p + {size}); g->v[{fr[0][0]}] = a; g->v[{fr[1][0]}] = b;'
            else:
                t = 's32' if op == 'ldpsw' else f'u{size * 8}'
                c = '(u64)(s64)' if op == 'ldpsw' else ''
                s = f'u64 a = {c}*({t} *)p, b = {c}*({t} *)(p + {size}); {setx(o[0], "a")} {setx(o[1], "b")}'
            return f'{{ u64 p = {at}; {after if pre else ""} {s} {"" if pre else after} }}', 1, 0, False
        if fr[0] and size == 16:
            s = f'_mm_storeu_si128((void *)p, g->v[{fr[0][0]}].m); _mm_storeu_si128((void *)(p + 16), g->v[{fr[1][0]}].m);'
        elif fr[0]:
            k = fr[0][1]
            s = f'*(u{size * 8} *)p = g->v[{fr[0][0]}].{k}[0]; *(u{size * 8} *)(p + {size}) = g->v[{fr[1][0]}].{k}[0];'
        else:
            s = f'u64 a = {X(o[0])}, b = {X(o[1])}; *(u{size * 8} *)p = a; *(u{size * 8} *)(p + {size}) = b;'
        return f'{{ u64 p = {at}; {s} {after} }}', 0, 1, False
    m = ATOM.fullmatch(op)
    if m:
        t = {'b': 'u8', 'h': 'u16'}.get(m[3]) or ('u32' if o[0][0] == 'w' else 'u64')
        at, _, _ = address(o[2:])
        if m[1] == 'cas':
            e = f'{t} w = {X(o[0])}; {t} was = __sync_val_compare_and_swap(({t} *)p, w, ({t}){X(o[1])});'
            return f'{{ u64 p = {at}; {e} {setx(o[0], "was")} }}', 1, 1, True
        e = {'ldadd': 'was + v', 'ldclr': 'was & ~v', 'ldset': 'was | v', 'ldeor': 'was ^ v', 'swp': 'v'}[m[1]]
        return f'{{ u64 p = {at}; {t} v = {X(o[0])}, was = *({t} *)p; *(volatile {t} *)p = {e}; {setx(o[1], "was")} }}', 1, 1, True
    if op in ('caspal', 'caspa', 'caspl', 'casp'):
        at, _, _ = address(o[4:])
        a, b, c, d = o[:4]
        return (f'{{ u64 p = {at}; u64 l = L64(p), h = L64(p + 8); if (l == {X(a)} && h == {X(b)}) {{ L64(p) = {X(c)}; L64(p + 8) = {X(d)}; }} '
                f'else *(volatile u64 *)p = l; {setx(a, "l")} {setx(b, "h")} }}'), 1, 1, True
    return None


def lanes(op, suf, o):
    """ld1, st1, ld1r and ld2 to ld4."""
    m = re.fullmatch(r'(ld|st)([1-4])(r?)', op)
    if not m:
        return None
    k = int(m[2])
    g_ = re.fullmatch(r'\{ (.*) \}(?:\[(\d+)\])?', o[0])
    regs = [vreg(x.strip()) for x in g_[1].split(',')]
    at, after, _ = address(o[1:])
    s = []
    if g_[2] is not None:
        t, i = suf, int(g_[2])
        for j, q in enumerate(regs):
            P = f'((u{BITS[t]} *)p)[{j}]'
            s.append(f'g->v[{q}].{t}[{i}] = {P};' if m[1] == 'ld' else f'{P} = g->v[{q}].{t}[{i}];')
    else:
        t, n = SIZES[suf]
        if m[3]:
            for j, q in enumerate(regs):
                s.append(f'{{ u64 e = ((u{BITS[t]} *)p)[{j}]; V r = {{0}}; for (int i = 0; i < {n}; i++) r.{t}[i] = e; g->v[{q}] = r; }}')
        elif k == 1:
            for j, q in enumerate(regs):
                P = f'((u{BITS[t]} *)p)[{j * n} + i]'
                s.append(f'{{ V r = {{0}}; for (int i = 0; i < {n}; i++) r.{t}[i] = {P}; g->v[{q}] = r; }}' if m[1] == 'ld' else
                         f'for (int i = 0; i < {n}; i++) {P} = g->v[{q}].{t}[i];')
        else:
            if m[1] == 'ld':
                s.append(f'V r[{k}] = {{0}}; for (int i = 0; i < {n}; i++) for (int j = 0; j < {k}; j++) r[j].{t}[i] = ((u{BITS[t]} *)p)[{k} * i + j];')
                s += [f'g->v[{q}] = r[{j}];' for j, q in enumerate(regs)]
            else:
                s += [f'for (int i = 0; i < {n}; i++) ((u{BITS[t]} *)p)[{k} * i + {j}] = g->v[{q}].{t}[i];' for j, q in enumerate(regs)]
    return f'{{ u64 p = {at}; {" ".join(s)} {after} }}', int(m[1] == 'ld'), int(m[1] == 'st'), False


def integer(op, o):
    w = width(o[0])
    T, S = f'u{w}', f's{w}'
    if op == 'mov':
        return setx(o[0], shifted(o[1:], w))
    if op == 'movk':
        k = int(re.fullmatch(r'lsl #(\d+)', o[2])[1]) if len(o) > 2 else 0
        return setx(o[0], f'{X(o[0])} & ~(0xffffull << {k}) | {imm(o[1]):#x}ull << {k}')
    if op in ('movz', 'movn'):
        v = shifted(o[1:], 64)
        return setx(o[0], f'~{v}' if op == 'movn' else v)
    if op in ('add', 'sub', 'adds', 'subs', 'cmp', 'cmn', 'neg', 'negs', 'adc', 'sbc', 'adcs', 'sbcs', 'ngc'):
        f = int(op in ('adds', 'subs', 'cmp', 'cmn', 'negs', 'adcs', 'sbcs'))
        if op in ('cmp', 'cmn'):
            d, a, b = None, X(o[0]), shifted(o[1:], w)
        elif op in ('neg', 'negs', 'ngc'):
            d, a, b = o[0], '0ull', shifted(o[1:], w)
        else:
            d, a, b = o[0], X(o[1]), shifted(o[2:], w)
        sub = op[:3] in ('sub', 'cmp', 'neg', 'sbc', 'ngc')
        k = 'g->c' if op[:3] in ('adc', 'sbc', 'ngc') else ('1' if sub else '0')
        e = f'add{w}({a}, {"~" if sub else ""}{b}, {k}, {f})'
        return setx(d, e) if d else f'(void){e};'
    if op in ('and', 'orr', 'eor', 'bic', 'orn', 'eon', 'ands', 'bics', 'tst', 'mvn'):
        if op == 'tst':
            d, a, b = None, X(o[0]), shifted(o[1:], w)
        elif op == 'mvn':
            d, a, b = o[0], '0ull', shifted(o[1:], w)
        else:
            d, a, b = o[0], X(o[1]), shifted(o[2:], w)
        n = '~' if op in ('bic', 'orn', 'eon', 'bics', 'mvn') else ''
        c = {'and': '&', 'ands': '&', 'bic': '&', 'bics': '&', 'tst': '&', 'orr': '|', 'orn': '|', 'mvn': '|', 'eor': '^', 'eon': '^'}[op]
        s = f'{T} r = {a} {c} {n}{b};' + (f' FLAGS(r >> {w - 1}, !r, 0, 0);' if op in ('ands', 'bics', 'tst') else '')
        return f'{{ {s} {setx(d, "r") if d else ""} }}'
    if op in ('lsl', 'lsr', 'asr', 'ror'):
        k = str(imm(o[2])) if o[2][0] == '#' else f'({X(o[2])} & {w - 1})'
        a = X(o[1])
        e = {'lsl': f'({T}){a} << {k}', 'lsr': f'({T}){a} >> {k}', 'asr': f'(u64)({T})(({S}){a} >> {k})', 'ror': f'rol({a}, {k}, {w})'}[op]
        return setx(o[0], e)
    if op in ('ubfx', 'sbfx', 'ubfiz', 'sbfiz', 'bfi', 'bfxil'):
        l, n = imm(o[2]), imm(o[3])
        m = (1 << n) - 1
        a = X(o[1])
        if op in ('ubfx', 'ubfiz'):
            return setx(o[0], f'({a} >> {l}) & {u(m)}' if op == 'ubfx' else f'({a} & {u(m)}) << {l}')
        if op in ('sbfx', 'sbfiz'):
            v = f'(s64)(({a} >> {l if op == "sbfx" else 0}) << {64 - n}) >> {64 - n}'
            return setx(o[0], f'(u64)({v})' + (f' << {l}' if op == 'sbfiz' else ''))
        if op == 'bfi':
            return setx(o[0], f'{X(o[0])} & ~{u(m << l)} | ({a} & {u(m)}) << {l}')
        return setx(o[0], f'{X(o[0])} & ~{u(m)} | ({a} >> {l}) & {u(m)}')
    if op == 'extr':
        k = imm(o[3])
        return setx(o[0], f'({T}){X(o[2])} >> {k} | (u64)({X(o[1])} << {w - k})' if k else X(o[2]))
    if op in ('sxtb', 'sxth', 'sxtw', 'uxtb', 'uxth', 'uxtw'):
        t = {'b': '8', 'h': '16', 'w': '32'}[op[3]]
        return setx(o[0], f'(u64)(s64)(s{t}){X(o[1])}' if op[0] == 's' else f'(u{t}){X(o[1])}')
    if op in ('mul', 'mneg', 'madd', 'msub'):
        p = f'{X(o[1])} * {X(o[2])}'
        return setx(o[0], {'mul': p, 'mneg': f'0 - {p}', 'madd': f'{X(o[3]) if len(o) > 3 else 0} + {p}', 'msub': f'{X(o[3]) if len(o) > 3 else 0} - {p}'}[op])
    m = re.fullmatch(r'([us])m(ull|addl|subl|negl|ulh)', op)
    if m:
        c = '(s64)(s32)' if m[1] == 's' else '(u64)(u32)'
        if m[2] == 'ulh':
            t = '__int128' if m[1] == 's' else 'unsigned __int128'
            q = '(s64)' if m[1] == 's' else ''
            return setx(o[0], f'(u64)(({t}){q}{X(o[1])} * {q}{X(o[2])} >> 64)')
        p = f'(u64)({c}{X(o[1])} * {c}{X(o[2])})'
        return setx(o[0], {'ull': p, 'negl': f'0 - {p}', 'addl': f'{X(o[3]) if len(o) > 3 else 0} + {p}', 'subl': f'{X(o[3]) if len(o) > 3 else 0} - {p}'}[m[2]])
    if op == 'udiv':
        return f'{{ {T} a = {X(o[1])}, b = {X(o[2])}; {setx(o[0], "b ? a / b : 0")} }}'
    if op == 'sdiv':
        return f'{{ {S} a = {X(o[1])}, b = {X(o[2])}; {setx(o[0], f"(u64)({T})(b ? b == -1 ? ({S})(0 - ({T})a) : a / b : 0)")} }}'
    if op in ('csel', 'csinc', 'csinv', 'csneg'):
        b = {'csel': '{}', 'csinc': '({} + 1)', 'csinv': '(~{})', 'csneg': '(0 - {})'}[op].format(X(o[2]))
        return setx(o[0], f'{COND[o[3]]} ? {X(o[1])} : {b}')
    if op in ('cset', 'csetm'):
        return setx(o[0], f'{COND[o[1]]} ? {"~0ull" if op == "csetm" else 1} : 0ull')
    if op in ('cinc', 'cinv', 'cneg'):
        a = X(o[1])
        return setx(o[0], f'{COND[o[2]]} ? {dict(cinc=f"{a} + 1", cinv=f"~{a}", cneg=f"0 - {a}")[op]} : {a}')
    if op in ('ccmp', 'ccmn'):
        z = imm(o[2])
        n = '~' if op == 'ccmp' else ''
        return f'if ({COND[o[3]]}) (void)add{w}({X(o[0])}, {n}{shifted([o[1]], w)}, {int(op == "ccmp")}, 1); else FLAGS({z >> 3 & 1}, {z >> 2 & 1}, {z >> 1 & 1}, {z & 1});'
    if op == 'clz':
        return setx(o[0], f'({T}){X(o[1])} ? __builtin_clzll({X(o[1])}) - {64 - w} : {w}')
    if op == 'cls':
        raise Unknown(op)
    if op == 'rbit':
        return setx(o[0], f'pdep_bits({X(o[1])}, {w})')
    if op == 'rev':
        return setx(o[0], f'__builtin_bswap{w}({X(o[1])})')
    if op == 'rev16':
        return setx(o[0], f'({X(o[1])} >> 8 & 0x00ff00ff00ff00ffull) | ({X(o[1])} & 0x00ff00ff00ff00ffull) << 8')
    return None


IMPORTS = {  # what the dylib imports: the statement that calls this PC's version, and the first register left undefined
    'rt_dispatch': ('rt_dispatch((Cpu *)g->x[0], g->x[1]);', 0),
    'rt_trap': ('rt_trap((const char *)g->x[0]);', 0),
    'rt_de': ('a64_divide();', 0),
    'memcpy': ('{ u64 d = g->x[0]; memmove((void *)d, (void *)g->x[1], g->x[2]); g->x[0] = d; }', 1),
    'memset': ('{ u64 d = g->x[0]; memset((void *)d, (int)g->x[1], g->x[2]); g->x[0] = d; }', 1),
    'bzero': ('memset((void *)g->x[0], 0, g->x[1]);', 0),
    '__stack_chk_fail': ('a64_stop("stack check");', 0),
    'getenv': ('g->x[0] = 0;', 1),
    '__divti3': ('div128(1);', 2),
    '__udivti3': ('div128(0);', 2),
}


class Dylib:
    def __init__(self, path, cache):
        self.path = Path(path).resolve()
        st = self.path.stat()
        key = (str(self.path), st.st_size, st.st_mtime_ns)
        old = pickle.load(open(cache, 'rb')) if cache.exists() else None
        if old and old[0] == key:
            self.at, self.stubs = old[1:]
        else:
            t = subprocess.run([str(NM), '-n', str(self.path)], capture_output=True, text=True, check=True).stdout
            self.at = [(int(p[0], 16), p[2]) for p in (l.split() for l in t.splitlines()) if len(p) == 3 and p[1] in 'tTS']
            t = subprocess.run([str(OBJDUMP), '--macho', '--indirect-symbols', str(self.path)], capture_output=True, text=True, check=True).stdout
            t = t[t.index('__stubs'):t.index('(__DATA_CONST,__got)')]
            self.stubs = {int(l.split()[0], 16): l.split()[2][1:] for l in t.splitlines() if l.startswith('0x')}
            pickle.dump((key, self.at, self.stubs), open(cache, 'wb'))
        self.addr = [a for a, _ in self.at]
        self.of = {n[1:]: a for a, n in self.at}
        self.end = {n[1:]: b for (a, n), (b, _) in zip(self.at, self.at[1:])}

    def island(self, t):
        """Where the linker's island at `t` goes (adrp x16; add x16; br x16), or None when that is not what is there.
        One symbol can stand in front of several islands, so they are read from the file: its code is at the same
        offset there as in memory."""
        with open(self.path, 'rb') as f:
            f.seek(t)
            adrp, add, br = struct.unpack('<III', f.read(12))
        if adrp & 0x9f00001f != 0x90000010 or add & 0xffc003ff != 0x91000210 or br != 0xd61f0200:
            return None
        page = (adrp >> 5 & 0x7ffff) << 2 | adrp >> 29 & 3
        page -= (page & 1 << 20) << 1
        return (t & ~0xfff) + (page << 12) + (add >> 10 & 0xfff)

    def disassemble(self, names):
        out = {}
        names = sorted(names)
        for k in range(0, len(names), 200):
            t = subprocess.run([str(OBJDUMP), '-d', '--no-show-raw-insn', '--disassemble-symbols=' + ','.join('_' + n for n in names[k:k + 200]),
                                str(self.path)], capture_output=True, text=True, check=True).stdout
            cur = None
            for l in t.splitlines():
                m = re.match(r'^([0-9a-f]+) <_(.*)>:$', l)
                if m:
                    cur = out.setdefault(m[2], [])
                    continue
                m = re.match(r'^\s*([0-9a-f]+):\s+(\S+)\s*(.*)$', l)
                if m and cur is not None:
                    cur.append((int(m[1], 16), m[2], m[3].split(';')[0].strip()))
        return out


CALLS = ('bl', 'b')


def target(s):
    return int(s.split()[0], 16)


def owner(dl, a):
    i = bisect.bisect_right(dl.addr, a) - 1
    return dl.at[i][1][1:], dl.at[i][0]


def translate(dl, name, code, unknown, cost):
    """The function as C, and the functions it calls."""
    lo, hi = code[0][0], code[-1][0] + 4
    calls, body = set(), []
    jumps = any(op == 'br' for _, op, _ in code)
    marks = set()
    for a, op, rest in code:
        if op in ('b', 'cbz', 'cbnz', 'tbz', 'tbnz') or op.startswith('b.'):
            t = target(split(rest)[-1])
            if lo <= t < hi:
                marks.add(t)

    def leave(t):
        n, at = owner(dl, t)
        far = re.fullmatch(r'(.*)\.thunk\.\d+', n)     # the linker's island to a far function: x16 and a branch
        if far and at == t:
            n, at = far[1], t
        elif far and dl.island(t) is not None:          # a later island behind the same name: read where it goes
            to = dl.island(t)
            n, at = owner(dl, to)
            far, t = None, to
        if t in dl.stubs or (far and n not in dl.of):
            i = dl.stubs.get(t, n)
            if i not in IMPORTS:
                unknown[f'import {i}'] += 1
                return f'a64_stop("import {i}");'
            s, k = IMPORTS[i]
            return f'{s} clobber({k});'
        if at != t:
            raise Unknown('jump into ' + n)
        calls.add(n)
        return f'A_{n}();'
    run = []                                            # the straight-line run's cost: added at its first instruction

    def flush():
        if run:
            c = [sum(x[k] for x in run) for k in range(5)]
            body[run[0][5]] = ' '.join(f'a64_n[{k}] += {v};' for k, v in enumerate(c) if v)
            run.clear()
    for a, op, rest in code:
        if a in marks or jumps:
            flush()
            body.append(f'L_{a:x}:;')
        if not run:
            body.append('')
            run_at = len(body) - 1
        c = [1, 0, 0, 0, 0]
        base, _, suf = op.partition('.')
        o = split(rest)
        try:
            end = False
            if op == 'ret':
                s, end = 'return;', True
            elif op == 'br':
                s, end = f'{{ u64 t = {X(o[0])} - (u64)DL; switch (t) {{ JUMPS default: a64_stop("br"); }} }}', True
            elif op == 'bl':
                t = target(rest)
                s, end = f'g->x[30] = (u64)(DL + {a + 4:#x}); a64_n[5]++; {leave(t)}', True
            elif op == 'b':
                t = target(rest)
                s, end = (f'goto L_{t:x};' if lo <= t < hi else f'{leave(t)} return;'), True
            elif base == 'b' and suf in COND:
                s, end = f'if ({COND[suf]}) goto L_{target(rest):x};', True
            elif op in ('cbz', 'cbnz'):
                s, end = f'if ({"!" if op == "cbz" else ""}({X(o[0])})) goto L_{target(o[1]):x};', True
            elif op in ('tbz', 'tbnz'):
                s, end = f'if ({"!" if op == "tbz" else ""}({X(o[0])} >> {imm(o[1])} & 1)) goto L_{target(o[2]):x};', True
            elif op in ('dmb', 'dsb', 'isb'):
                s = '__asm__ volatile("" ::: "memory");'
                c[1] = 1
            elif op in ('nop', 'yield', 'prfm', 'hint', 'prfum'):
                s = ';'
            elif op in ('brk', 'udf'):
                s, end = 'a64_stop("brk");', True
            elif op in ('adrp', 'adr'):
                m = re.match(r'(?:0x)?([0-9a-f]+)', o[1])
                s = setx(o[0], f'(u64)(DL + {int(m[1], 16):#x})')
            elif (q := memory(op, o) if not suf else None) or (q := lanes(base, suf, o)):
                s = q[0]
                c[2], c[3], c[4] = q[1], q[2], int(q[3])
            else:
                s = None
                if not suf and o and isx(o[0]) and not fpreg(o[-1] if len(o) > 1 else ''):
                    s = integer(op, o)
                if s is None:
                    s = simd(base, suf, o)
                if s is None:
                    raise Unknown('')
        except (Unknown, KeyError, TypeError, IndexError, ValueError, AttributeError) as e:
            shape = re.sub(r'#-?[\w.]+', '#', re.sub(r'\d+', '', rest))
            unknown[f'{op} {shape}'] += 1
            s, end = f'a64_stop("{op}");', False
        run.append(c + [run_at])
        body.append(s)
        if end:
            flush()
    flush()
    text = '\n'.join(x for x in body if x)
    if jumps:
        text = text.replace('JUMPS', ' '.join(f'case {a:#x}: goto L_{a:x};' for a, _, _ in code))
    return f'void A_{name}(void) {{\n{text}\na64_stop("fell off");\n}}\n', calls


def build(dl, side, roots, a, work, exe):
    """The program that runs the roots' arm64 code of one dylib."""
    d = work / side
    d.mkdir(parents=True, exist_ok=True)
    have, todo, unknown = {}, {f'f_{r}' for r in roots if f'f_{r}' in dl.of}, collections.Counter()
    while todo:
        for n, code in dl.disassemble(todo).items():
            have[n] = translate(dl, n, code, unknown, None)
        for n in todo - have.keys():
            unknown['not found ' + n] += 1
            have[n] = (f'void A_{n}(void) {{ a64_stop("not found"); }}\n', set())
        todo = {c for _, calls in have.values() for c in calls} - have.keys()
        if len(have) > a.closure:                       # the rest stay outside: a call to one ends the case
            for n in todo:
                have[n] = (f'void A_{n}(void) {{ a64_outside(0x{n[2:]}ull); }}\n' if re.fullmatch(r'f_[0-9a-f]+', n) else
                           f'void A_{n}(void) {{ a64_stop("outside {n}"); }}\n', set())
            todo = set()
    lifted = sorted((n for n in have if re.fullmatch(r'f_[0-9a-f]+', n)), key=lambda n: int(n[2:], 16))
    head = PRELUDE + 'void a64_outside(u64 rva);\n' + ''.join(f'void A_{n}(void);\n' for n in have)
    parts = [[] for _ in range(max(1, min(24, len(have) // 20)))]
    for t, _ in sorted(have.values(), key=lambda x: -len(x[0])):
        min(parts, key=lambda p: sum(map(len, p))).append(t)
    parts[0] += ['A64 G;\nvoid a64_enter(u64 sp) { memset(&G, 0x5a, sizeof G); G.sp = sp; }\n'] + [f'void {n}(Cpu *c) {{ run(A_{n}, c); }}\n' for n in lifted]
    srcs = []
    for k, p in enumerate(parts):
        srcs.append(d / f'fns{k}.c')
        new = head + ''.join(p)
        if not srcs[-1].exists() or srcs[-1].read_text() != new:
            srcs[-1].write_text(new)
            (d / f'fns{k}.obj').unlink(missing_ok=True)
    protos = ''.join(f'void {n}(Cpu *c);\n' for n in lifted)
    entries = ''.join(f'  {{ 0x{n[2:]}, {n}, 0 }},\n' for n in lifted)
    ident = [l for l in open(a.table, encoding='utf-8') if l.startswith('const RtImageId rt_image_id')]
    (d / 'table.c').write_text('#define IMAGE_BASE 0x140000000ull\n#include "rt.h"\n' + protos + f'const RtEntry rt_table[] = {{\n{entries}}};\n'
                               f'const unsigned rt_table_n = {len(lifted)};\n' + ''.join(ident))
    flags = a.base + ['-O1', '-ffp-contract=off', '-fno-strict-aliasing', '-mcx16', '-msse4.1', '-mf16c', '-mfma', '-DLIFTED', '-DA64RUN',
                      f'-DARENA_SZ={a.arena}ull', '-I', a.rtdir]
    srcs += [d / 'table.c', HERE / 'fndiff_driver.c']
    objs = [d / (src.stem + '.obj') for src in srcs]
    with cf.ThreadPoolExecutor(a.jobs) as pool:
        list(pool.map(lambda x: x[1].exists() and x[1].stem.startswith('fns') or F.run([F.CLANG] + flags + ['-c', x[0], '-o', x[1]]), zip(srcs, objs)))
    F.run([F.CLANG, '--target=x86_64-pc-windows-msvc', *objs, a.rtdir / 'rt_host.obj', a.rtdir / 'win_compat.obj', '-o', exe])
    return len(have), unknown


def same_access(x, y):
    """Both fault, write the same pages with the same contents, and the fault addresses are less than 32 bytes apart: a
    256-bit access (two or four on arm64) across the end of the arena, whose parts x86 does not order either."""
    x, y = x.split(' '), y.split(' ')
    return x[1] == y[1] == 'fault' and x[2:4] == y[2:4] and x[5:] == y[5:] and abs(int(x[4], 16) - int(y[4], 16)) < 32


def stray(line):
    """A fault outside the arena, the image and the stacks: what is mapped there differs from process to process, and the
    code may have read other such memory before it. (At -1: an address that is not canonical, the same everywhere.)"""
    q = line.split(' ')
    if q[1] != 'fault':
        return False
    at = int(q[4], 16)
    return at < 1 << 47 and not (0x10000000 <= at < 0x10800000 or 0x140000000 <= at < 0x150000000 or 0x20000000 <= at < 0x20200000 or at < 0x10000)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument('exe', type=Path)
    ap.add_argument('work', type=Path)
    ap.add_argument('a')
    ap.add_argument('b')
    ap.add_argument('functions', nargs='*')
    ap.add_argument('--list', type=Path)
    ap.add_argument('--table', type=Path, required=True, help="the lift's table.c (for the image id)")
    ap.add_argument('--cases', type=int, default=400)
    ap.add_argument('--seed', type=int, default=1)
    ap.add_argument('--timeout', type=int, default=300)
    ap.add_argument('--jobs', type=int, default=4)
    ap.add_argument('--closure', type=int, default=400)
    ap.add_argument('--arena', type=int, default=1 << 18)
    ap.add_argument('--show', type=int, default=3)
    ap.add_argument('--build-only', action='store_true')
    a = ap.parse_args()
    work = a.work.resolve()
    if F.ROOT in work.parents:
        sys.exit('the work folder must be outside the repository')
    work.mkdir(parents=True, exist_ok=True)
    roots = [f'{int(x, 16):x}' for x in a.functions + (a.list.read_text().split() if a.list else [])]
    image, iat = work / 'image.bin', work / 'iat.txt'
    if not image.exists():
        F.flat_image(a.exe, image, iat)
    a.rtdir = work / 'rt'
    a.rtdir.mkdir(exist_ok=True)
    src = F.RECOMP / 'src'
    (a.rtdir / 'rt.h').write_bytes((src / 'rt.h').read_bytes() + (src / 'rt_vec.h').read_bytes())
    compat = F.RECOMP / 'tests' / 'win-compat'
    a.base = ['--target=x86_64-pc-windows-msvc', '-w', '-D_CRT_SECURE_NO_WARNINGS', '-isystem', compat]
    F.run([F.CLANG] + a.base + ['-O2', '-mcx16', '-msse4.1', '-mf16c', '-DLIFTED', '-Drt_trap=rt_trap_host', '-I', src, '-c', src / 'rt_host.c',
                               '-o', a.rtdir / 'rt_host.obj'])
    F.run([F.CLANG] + a.base + ['-O2', '-c', compat / 'win_compat.c', '-o', a.rtdir / 'win_compat.obj'])
    orig = work / 'orig.exe'
    F.run([F.CLANG] + a.base + ['-O1', f'-DARENA_SZ={a.arena}ull', '-I', a.rtdir, HERE / 'fndiff_driver.c', '-o', orig])
    exes = {}
    for side, path in (('A', a.a), ('B', a.b)):
        dl = Dylib(path, work / f'{side}.pkl')
        exes[side] = work / f'{side}.exe'
        n, unknown = build(dl, side, roots, a, work, exes[side])
        print(f'{side}: {path}: {n} functions translated' + (', not known: ' + '; '.join(f'{k} x{v}' for k, v in unknown.most_common(40)) if unknown else ''), flush=True)
        exes[side + 'env'] = dict(os.environ, A64_DYLIB=str(dl.path), A64_IMG=hex(dl.of['IMG']), A64_GUARD=hex(guard(dl)))
        missing = [r for r in roots if f'f_{r}' not in dl.of]
        if missing:
            print('  not in the dylib:', ' '.join(missing))
            roots = [r for r in roots if r not in missing]
    if a.build_only:
        return

    def one(r):
        args = [str(x) for x in (image, iat, r, a.cases, a.seed, a.timeout)]
        res = {}
        for side in ('o', 'A', 'B', 'o2', 'A2', 'B2'):
            s = side[0]
            p = subprocess.run([str(orig if s == 'o' else exes[s])] + args, capture_output=True, text=True, env=None if s == 'o' else exes[s + 'env'])
            res[side] = p.stdout.splitlines()
            if p.returncode:
                res[side].append(f'exit {p.returncode} {p.stderr[-300:]}')
        return r, res
    total = collections.Counter()
    counts = {'A': [0] * 6, 'B': [0] * 6}
    with cf.ThreadPoolExecutor(a.jobs) as pool:
        for r, res in pool.map(one, roots):
            for side in ('A', 'B'):
                m = next((l for l in res[side] if l.startswith('counts ')), None)
                res[side + 'n'] = [int(x) for x in m.split()[1:]] if m else [0] * 6
            L = {k: [l for l in v if not l.startswith('counts ')] for k, v in res.items() if len(k) == 1 or k.endswith('2')}
            n = collections.Counter()
            shown = 0
            if L['o'] and L['o'][-1].startswith('exit ') and len(L['A']) == len(L['B']) > len(L['o']):
                # the title's code took the test process down on this PC: the two builds are still compared
                n['the x86 run ended early'] += 1
                for x, y, x2, y2 in list(zip(L['A'], L['B'], L['A2'], L['B2']))[len(L['o']) - 1:]:
                    n['A = B, no x86 run' if x == y else 'unstable' if x != x2 or y != y2 else 'a fault at an address of no known block'
                      if stray(x) or stray(y) else 'differ, no x86 run'] += 1
                L['o'].pop()
            for i, o in enumerate(L['o']):
                if i >= min(*(len(L[k]) for k in ('A', 'B', 'o2', 'A2', 'B2'))):
                    n['lines missing'] += 1
                    continue
                x, y = L['A'][i], L['B'][i]
                k = o.split(' ')[1]
                n[k] += 1
                if F.norm(o) != F.norm(L['o2'][i]) or x != L['A2'][i] or y != L['B2'][i]:
                    n['unstable'] += 1
                    continue
                stop = [z for z in (x, y) if z.split(' ')[1] == 'stop']
                if stop:
                    n['stopped'] += 1
                    n['stop: ' + ' '.join(stop[0].split(' args ')[0].split(' ')[2:])] += 1
                    continue
                fo, fx, fy = F.norm(o), F.norm(x.split(' cpu ')[0]), F.norm(y.split(' cpu ')[0])
                what = None
                if any(stray(z) for z in (o, x, y)):
                    what = 'a fault at an address of no known block' if x != y or fo != fy else None
                elif x != y and same_access(x, y):
                    what = 'one access faults at another of its bytes'
                elif x != y:
                    what = 'differ, B as the x86' if fy == fo and fx != fo else 'differ, A as the x86' if fx == fo and fy != fo else \
                           'differ in the Cpu only' if fx == fy else 'all three differ'
                elif fo != fy:
                    q = y.split(' ')[1]
                    what = 'A = B, x86 not: ' + ('the call left the closure' if q == 'call' else 'a fault' if 'fault' in (k, q) else 'other')
                if what:
                    n[what] += 1
                    if shown < a.show and not what.endswith(('closure', 'a fault', 'block', 'bytes')):
                        shown += 1
                        print(f'  {r} {what}\n    x86 {o[:300]}\n    A   {x[:1100]}\n    B   {y[:1100]}')
            na, nb = res['An'], res['Bn']
            if not n['stopped'] and not n['lines missing']:
                for k in range(6):
                    counts['A'][k] += na[k]
                    counts['B'][k] += nb[k]
            total.update(n)
            total['functions'] += 1
            print(f'f_{r}: {dict(n)}; instructions {na[0]} -> {nb[0]}, barriers {na[1]} -> {nb[1]}, loads {na[2]} -> {nb[2]}, stores {na[3]} -> {nb[3]}', flush=True)
    print('\ntotal:', dict(total))
    print('executed in cases that returned (instructions, barriers, loads, stores, ordered loads and stores, calls):')
    for s in 'AB':
        print(f'  {s}', counts[s])
    bad = sum(v for k, v in total.items() if k.startswith('differ') and k != 'differ, B as the x86') + total['all three differ'] + total['lines missing']
    sys.exit(1 if bad else 0)


def guard(dl):
    """The address of the __stack_chk_guard slot, 0 when there is none."""
    t = subprocess.run([str(OBJDUMP), '--macho', '--indirect-symbols', str(dl.path)], capture_output=True, text=True, check=True).stdout
    m = re.search(r'^0x([0-9a-f]+) +\d+ ___stack_chk_guard', t, re.M)
    return int(m[1], 16) if m else 0


if __name__ == '__main__':
    main()
