//! The decoder's hot loops written for the processor's vector registers and with the bits kept in one. Every one gives
//! what the plain loop in the parent module gives, bit for bit: the same operations on the same numbers, in an order that
//! needs fewer loads and stores. `BAREMETAL_SOUND_XMA_PLAIN` goes back to the plain ones, and the tests compare the two.

use std::sync::OnceLock;

use super::tables::*;
use super::{
    Bits, Channel, Error, FRAME_SAMPLES, LOOKUP_BITS, Rotations, Vlc, codes, large_value,
    vector_escape,
};

/// Two doubles, which is one vector register on every host.
#[derive(Clone, Copy)]
struct Pair([f64; 2]);

impl Pair {
    #[inline(always)]
    fn add(self, o: Pair) -> Pair {
        Pair([self.0[0] + o.0[0], self.0[1] + o.0[1]])
    }

    #[inline(always)]
    fn sub(self, o: Pair) -> Pair {
        Pair([self.0[0] - o.0[0], self.0[1] - o.0[1]])
    }

    #[inline(always)]
    fn mul(self, o: Pair) -> Pair {
        Pair([self.0[0] * o.0[0], self.0[1] * o.0[1]])
    }
}

/// Pairs of points of a block and of its rotations.
#[derive(Clone, Copy)]
struct Point {
    re: Pair,
    im: Pair,
}

/// `a + w·b` and `a − w·b`, as the plain butterfly has them.
#[inline(always)]
fn butterfly(a: Point, b: Point, w: Point) -> (Point, Point) {
    let re = b.re.mul(w.re).sub(b.im.mul(w.im));
    let im = b.re.mul(w.im).add(b.im.mul(w.re));
    (
        Point {
            re: a.re.add(re),
            im: a.im.add(im),
        },
        Point {
            re: a.re.sub(re),
            im: a.im.sub(im),
        },
    )
}

/// [`Rotations::butterflies`] with two stages in one pass over the points: their loads and stores are most of its time.
/// For 64 points and more.
pub(super) fn butterflies(rotations: &Rotations, re: &mut [f64], im: &mut [f64]) {
    let m = re.len().min(im.len());
    let (re, im) = (&mut re[..m], &mut im[..m]);
    let (wr, wi) = (
        &rotations.twiddle_re[..m - 1],
        &rotations.twiddle_im[..m - 1],
    );
    // The stages of blocks of two and of four points, four points at a time.
    let one = Point {
        re: Pair([wr[0]; 2]),
        im: Pair([wi[0]; 2]),
    };
    let two = Point {
        re: Pair([wr[1], wr[2]]),
        im: Pair([wi[1], wi[2]]),
    };
    for (r, i) in re
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(im.as_chunks_mut::<4>().0)
    {
        let a = Point {
            re: Pair([r[0], r[2]]),
            im: Pair([i[0], i[2]]),
        };
        let b = Point {
            re: Pair([r[1], r[3]]),
            im: Pair([i[1], i[3]]),
        };
        let (s, d) = butterfly(a, b, one);
        let a = Point {
            re: Pair([s.re.0[0], d.re.0[0]]),
            im: Pair([s.im.0[0], d.im.0[0]]),
        };
        let b = Point {
            re: Pair([s.re.0[1], d.re.0[1]]),
            im: Pair([s.im.0[1], d.im.0[1]]),
        };
        let (s, d) = butterfly(a, b, two);
        *r = [s.re.0[0], s.re.0[1], d.re.0[0], d.re.0[1]];
        *i = [s.im.0[0], s.im.0[1], d.im.0[0], d.im.0[1]];
    }
    let mut half = 4;
    while 4 * half <= m {
        two_stages(re, im, wr, wi, half);
        half *= 4;
    }
    if 2 * half <= m {
        let (wr, wi) = (&wr[half - 1..][..half], &wi[half - 1..][..half]);
        for (re, im) in re
            .chunks_exact_mut(2 * half)
            .zip(im.chunks_exact_mut(2 * half))
        {
            let (ar, br) = re.split_at_mut(half);
            let (ai, bi) = im.split_at_mut(half);
            let (ar, br) = (ar.as_chunks_mut::<2>().0, br.as_chunks_mut::<2>().0);
            let (ai, bi) = (ai.as_chunks_mut::<2>().0, bi.as_chunks_mut::<2>().0);
            let w = wr.as_chunks::<2>().0.iter().zip(wi.as_chunks::<2>().0);
            for (((ar, ai), (br, bi)), (&wr, &wi)) in
                ar.iter_mut().zip(ai).zip(br.iter_mut().zip(bi)).zip(w)
            {
                let a = Point {
                    re: Pair(*ar),
                    im: Pair(*ai),
                };
                let b = Point {
                    re: Pair(*br),
                    im: Pair(*bi),
                };
                let (s, d) = butterfly(
                    a,
                    b,
                    Point {
                        re: Pair(wr),
                        im: Pair(wi),
                    },
                );
                (*ar, *ai, *br, *bi) = (s.re.0, s.im.0, d.re.0, d.im.0);
            }
        }
    }
}

/// The stages of blocks of `2 * half` and of `4 * half` points.
#[inline(always)]
fn two_stages(re: &mut [f64], im: &mut [f64], wr: &[f64], wi: &[f64], half: usize) {
    let n = half / 2;
    let pairs = |w: &'_ [f64], at: usize| -> *const [f64; 2] { w[at..][..half].as_ptr().cast() };
    let (w1r, w1i) = (pairs(wr, half - 1), pairs(wi, half - 1));
    let (w2r, w2i) = (pairs(wr, 2 * half - 1), pairs(wi, 2 * half - 1));
    let (w3r, w3i) = (pairs(wr, 3 * half - 1), pairs(wi, 3 * half - 1));
    for (re, im) in re
        .chunks_exact_mut(4 * half)
        .zip(im.chunks_exact_mut(4 * half))
    {
        let (r, i) = (
            re.as_mut_ptr().cast::<[f64; 2]>(),
            im.as_mut_ptr().cast::<[f64; 2]>(),
        );
        for k in 0..n {
            // SAFETY: each block is four times `half` = 2n doubles long, so the pairs k, n+k, 2n+k and 3n+k are in it;
            // the rotations' ranges of `half` doubles were cut out above.
            unsafe {
                let point = |at: usize| Point {
                    re: Pair(*r.add(at)),
                    im: Pair(*i.add(at)),
                };
                let turn = |r: *const [f64; 2], i: *const [f64; 2]| Point {
                    re: Pair(*r.add(k)),
                    im: Pair(*i.add(k)),
                };
                let w = turn(w1r, w1i);
                let (a, b) = butterfly(point(k), point(n + k), w);
                let (c, d) = butterfly(point(2 * n + k), point(3 * n + k), w);
                let (a, c) = butterfly(a, c, turn(w2r, w2i));
                let (b, d) = butterfly(b, d, turn(w3r, w3i));
                for (at, p) in [(k, a), (n + k, b), (2 * n + k, c), (3 * n + k, d)] {
                    *r.add(at) = p.re.0;
                    *i.add(at) = p.im.0;
                }
            }
        }
    }
}

/// `imdct_half` for the subframe sizes: `input` and `out` have `2 * rotations.pre_re.len()` samples.
pub(super) fn imdct_half(rotations: &Rotations, input: &[f32], out: &mut [f32], scale: f32) {
    let m = rotations.pre_re.len();
    let mut points = [0f64; FRAME_SAMPLES];
    let (re, im) = points.split_at_mut(FRAME_SAMPLES / 2);
    let (re, im) = (&mut re[..m], &mut im[..m]);
    let ends = input
        .as_chunks::<2>()
        .0
        .iter()
        .zip(input.as_rchunks::<2>().1.iter().rev());
    let turns = rotations
        .pre_re
        .iter()
        .zip(&rotations.pre_im)
        .zip(&rotations.reversed);
    for (([a, _], [_, b]), ((&c, &s), &to)) in ends.zip(turns) {
        let (a, b) = (f64::from(*a), f64::from(*b));
        // Below `m`, a power of two: the same place, without a check.
        let to = to as usize & (m - 1);
        re[to] = a * c - b * s;
        im[to] = a * s + b * c;
    }
    butterflies(rotations, re, im);
    let turns = rotations.post_re.iter().zip(&rotations.post_im);
    let (front, back) = out[..2 * m].split_at_mut(m);
    // Point k gives samples 2k and n-1-2k: the first half of the points the even samples of the front half and the odd
    // ones of the back half from its end, the other points the rest.
    let ends = front
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .zip(back.as_chunks_mut::<2>().0.iter_mut().rev());
    let points = re.iter().zip(im.iter()).zip(turns);
    let (first, last) = (points.clone().take(m / 2), points.skip(m / 2));
    for ((((&re, &im), (&c, &s)), ((&re2, &im2), (&c2, &s2))), (f, b)) in
        first.zip(last.rev()).zip(ends)
    {
        f[0] = -((re * s + im * c) as f32) * scale;
        b[1] = ((re * c - im * s) as f32) * scale;
        // Point m-1-k: samples n-2-2k and 2k+1.
        b[0] = -((re2 * s2 + im2 * c2) as f32) * scale;
        f[1] = ((re2 * c2 - im2 * s2) as f32) * scale;
    }
}

/// The coefficients of a band times its gain. A band is a multiple of four long, which the compiler does not see.
#[inline(always)]
pub(super) fn scale(to: &mut [f32], from: &[f32], gain: f32) {
    let ((to, rest), (from, last)) = (to.as_chunks_mut::<4>(), from.as_chunks::<4>());
    for (to, from) in to.iter_mut().zip(from) {
        *to = from.map(|v| v * gain);
    }
    for (to, from) in rest.iter_mut().zip(last) {
        *to = from * gain;
    }
}

/// `window_overlap` over both halves at once.
pub(super) fn window_overlap(block: &mut [f32], window: &[f32]) {
    let len = block.len() / 2;
    let (head, tail) = block[..2 * len].split_at_mut(len);
    let (rising, falling) = window[..2 * len].split_at(len);
    let heads = head
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(rising.as_chunks::<4>().0);
    let tails = tail
        .as_rchunks_mut::<4>()
        .1
        .iter_mut()
        .rev()
        .zip(falling.as_rchunks::<4>().1.iter().rev());
    for ((h, wi), (t, wj)) in heads.zip(tails) {
        let (s0, wi) = (*h, *wi);
        let s1 = [t[3], t[2], t[1], t[0]];
        let wj = [wj[3], wj[2], wj[1], wj[0]];
        let a: [f32; 4] = std::array::from_fn(|k| s0[k] * wj[k] - s1[k] * wi[k]);
        let b: [f32; 4] = std::array::from_fn(|k| s0[k] * wi[k] + s1[k] * wj[k]);
        *h = a;
        *t = [b[3], b[2], b[1], b[0]];
    }
}

/// The first frame of samples of each channel, as 16-bit samples behind `out`, channel by channel in turn.
pub(super) fn output(ch: &[Channel], out: &mut Vec<i16>) {
    let at = out.len();
    out.resize(at + FRAME_SAMPLES * ch.len(), 0);
    let to = &mut out[at..];
    match ch {
        [one] => {
            for (to, &v) in to.iter_mut().zip(&one.out[..FRAME_SAMPLES]) {
                *to = super::to_i16(v);
            }
        }
        [left, right] => {
            let samples = left.out[..FRAME_SAMPLES]
                .iter()
                .zip(&right.out[..FRAME_SAMPLES]);
            for (to, (&l, &r)) in to.as_chunks_mut::<2>().0.iter_mut().zip(samples) {
                *to = [super::to_i16(l), super::to_i16(r)];
            }
        }
        _ => {}
    }
}

/// What the next [`LOOKUP_BITS`] bits begin in a run-level table: the code's length (0: longer than that, or one of the
/// two that are no level), the run of zeros before the level, and the level.
#[derive(Clone, Copy, Default)]
struct Level {
    level: f32,
    run: u16,
    len: u16,
}

fn levels() -> &'static [Box<[Level]>; 2] {
    static LEVELS: OnceLock<[Box<[Level]>; 2]> = OnceLock::new();
    LEVELS.get_or_init(|| {
        let of = |codes: &Vlc, run: &[u16], level: &[f32]| {
            let entry = |&(len, code): &(u8, i32)| {
                if len == 0 || code < 2 {
                    return Level::default();
                }
                Level {
                    level: level[code as usize],
                    run: run[code as usize],
                    len: u16::from(len),
                }
            };
            codes.lookup.iter().map(entry).collect()
        };
        [
            of(&codes().coef[0], &COEF0_RUN, &COEF0_LEVEL),
            of(&codes().coef[1], &COEF1_RUN, &COEF1_LEVEL),
        ]
    })
}

/// The bits from `pos` on at the top of a word, 57 of them or more; past the data they are zeros.
#[inline(always)]
fn window(data: &[u8], pos: usize) -> u64 {
    let byte = pos / 8;
    let word = match data.get(byte..).and_then(|d| d.first_chunk::<8>()) {
        Some(&word) => u64::from_be_bytes(word),
        None => (0..8).fold(0, |v, i| {
            v << 8 | u64::from(data.get(byte.saturating_add(i)).copied().unwrap_or(0))
        }),
    };
    word << (pos % 8)
}

/// `v` where the title's sign bit, the top one of `bits`, is set, and `-v` where it is not.
#[inline(always)]
fn signed(v: f32, bits: u64) -> f32 {
    f32::from_bits(v.to_bits() ^ ((!bits >> 63) as u32) << 31)
}

/// `Decoder::coefficients` behind its table bit: vectors of four values, then runs of zeros and levels.
pub(super) fn coefficients(
    b: &mut Bits,
    ch: &mut Channel,
    subframe_len: usize,
    table: usize,
    vectors_only: bool,
    esc_len: u32,
) -> Result<(), Error> {
    let codes = codes();
    let (data, end, mut pos) = (b.data, b.end, b.pos);
    let vectors = ch.num_vec_coeffs.min(FRAME_SAMPLES);
    let mut rl_mode = false;
    let mut cur = 0;
    let mut zeros = 0;
    let most_zeros = subframe_len >> 8;
    let vec4 = <&[(u8, i32); 1 << LOOKUP_BITS]>::try_from(&*codes.vec4.lookup)
        .map_err(|_| Error("tables"))?;
    while (vectors_only || !rl_mode) && cur + 3 < vectors {
        let mut bits = window(data, pos);
        let (mut len, mut symbol) = vec4[(bits >> (64 - LOOKUP_BITS)) as usize];
        if len == 0 {
            (len, symbol) = codes.vec4.long((bits >> 32) as u32);
        }
        pos += len as usize;
        bits <<= len;
        let vals = if symbol < 0 {
            b.pos = pos;
            let vals = vector_escape(b);
            pos = b.pos;
            bits = window(data, pos);
            vals
        } else {
            let symbol = symbol as u32;
            [
                symbol >> 12,
                symbol >> 8 & 0xf,
                symbol >> 4 & 0xf,
                symbol & 0xf,
            ]
        };
        let Some(to) = ch.coeffs[cur..].first_chunk_mut::<4>() else {
            break;
        };
        for (to, v) in to.iter_mut().zip(vals) {
            let there = u32::from(v != 0);
            // A zero has no sign bit, and is +0.
            *to = if v != 0 { signed(v as f32, bits) } else { 0.0 };
            bits <<= there;
            pos += there as usize;
            zeros = if v != 0 { 0 } else { zeros + 1 };
            rl_mode |= zeros > most_zeros;
        }
        cur += 4;
        if pos > end {
            return Err(Error("vector coefficients"));
        }
    }
    if cur < subframe_len {
        ch.coeffs[cur..subframe_len].fill(0.0);
        let levels = <&[Level; 1 << LOOKUP_BITS]>::try_from(&*levels()[table])
            .map_err(|_| Error("tables"))?;
        let mask = (subframe_len - 1) & (FRAME_SAMPLES - 1);
        let mut offset = cur;
        // The bits from `pos` on, `left` of them valid.
        let (mut bits, mut left) = (0u64, 0u32);
        while offset < subframe_len {
            if left <= LOOKUP_BITS {
                bits = window(data, pos);
                left = 57;
            }
            let entry = levels[(bits >> (64 - LOOKUP_BITS)) as usize];
            if entry.len != 0 {
                let len = u32::from(entry.len);
                offset += entry.run as usize;
                ch.coeffs[offset & mask] = signed(entry.level, bits << len);
                bits = bits << len << 1;
                left -= len + 1;
                pos += len as usize + 1;
            } else {
                left = 0;
                b.pos = pos;
                let code = codes.coef[table].read(b) as usize;
                if code > 1 {
                    let (run, level): (&[u16], &[f32]) = if table == 1 {
                        (&COEF1_RUN, &COEF1_LEVEL)
                    } else {
                        (&COEF0_RUN, &COEF0_LEVEL)
                    };
                    offset += run[code] as usize;
                    let v = level[code];
                    ch.coeffs[offset & mask] = if b.bit() { v } else { -v };
                } else if code == 1 {
                    pos = b.pos;
                    break;
                } else {
                    let value = large_value(b) as i32;
                    if b.bit() {
                        if b.bit() {
                            if b.bit() {
                                // A broken escape ends the channel's coefficients, as in the plain loop.
                                pos = b.pos;
                                break;
                            }
                            offset += b.read(esc_len) as usize + 4;
                        } else {
                            offset += b.read(2) as usize + 1;
                        }
                    }
                    ch.coeffs[offset & mask] = if b.bit() { value } else { -value } as f32;
                }
                pos = b.pos;
            }
            if pos > end {
                return Err(Error("run level coefficients"));
            }
            offset += 1;
        }
    }
    b.pos = pos;
    Ok(())
}
