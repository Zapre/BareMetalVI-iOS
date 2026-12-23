//! From a decoded picture to the planes the title registered.
//!
//! The converted films hold 10 bits a sample in the limited range (a matte: in the full one), at most 720 lines or
//! columns on the short side. The title's shader wants what its own film library gives: 8 bits, the full range, the
//! matrix of BT.601 (the numbers the library itself names in its handle: 1.402, -0.7141, -0.3441, 1.772), at the
//! clip's own size, chroma halved both ways and centred, and the red difference in front of the blue one.
//!
//! Films made by `tools/films/convert.py` have the library's matrix. Older ones went to that of BT.709 once, or by
//! mistake twice; the film file says how often, and that is undone here. A change of matrix takes a little chroma into
//! the luma.
//!
//! Everything is done in one go from the decoder's memory into the title's, in whole numbers: first the matrix, at
//! the size of the decoded picture, then the size, across and down with four source samples each way (Catmull-Rom).

/// A decoded picture: 10 bits in the upper ones of 16, chroma as pairs of blue and red difference, at half the size.
/// Strides are in samples.
#[derive(Clone, Copy)]
pub struct Raw<'a> {
    pub width: usize,
    pub height: usize,
    pub luma: &'a [u16],
    pub luma_stride: usize,
    pub chroma: &'a [u16],
    pub chroma_stride: usize,
}

impl Raw<'_> {
    /// Whether every row is inside its slice.
    pub fn whole(&self) -> bool {
        let rows = |len: usize, stride: usize, w: usize, h: usize| {
            w > 0 && h > 0 && stride >= w && len >= stride * (h - 1) + w
        };
        let (cw, ch) = (self.width.div_ceil(2), self.height.div_ceil(2));
        rows(self.luma.len(), self.luma_stride, self.width, self.height)
            && rows(self.chroma.len(), self.chroma_stride, 2 * cw, ch)
    }

    /// CRC-32 of the samples, row by row, luma first.
    pub fn crc(&self) -> u32 {
        let mut sum = crc32fast::Hasher::new();
        if !self.whole() {
            return 0;
        }
        let mut line = Vec::new();
        let (cw, ch) = (self.width.div_ceil(2), self.height.div_ceil(2));
        for (from, stride, w, h) in [
            (self.luma, self.luma_stride, self.width, self.height),
            (self.chroma, self.chroma_stride, 2 * cw, ch),
        ] {
            for y in 0..h {
                line.clear();
                line.extend(from[y * stride..][..w].iter().flat_map(|s| (s & 0xffc0).to_le_bytes()));
                sum.update(&line);
            }
        }
        sum.finalize()
    }
}

/// A plane of the title's: `stride` bytes a row.
pub struct Plane<'a> {
    pub bytes: &'a mut [u8],
    pub width: usize,
    pub height: usize,
    pub stride: usize,
}

impl Plane<'_> {
    fn row(&mut self, y: usize) -> &mut [u8] {
        let at = y * self.stride;
        &mut self.bytes[at..at + self.width]
    }

    pub fn fill(&mut self, value: u8) {
        for y in 0..self.height {
            self.row(y).fill(value);
        }
    }
}

/// Weights are in 1/2^12.
const WEIGHT: u32 = 12;
/// Between the steps a sample has 12 bits, chroma around zero: two more than the source, for the rounding.
const SAMPLE: u32 = 12;
const ONE: f64 = (1u32 << SAMPLE) as f64;

/// One target sample: the first of its four source samples, and their weights.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Tap {
    from: u32,
    weight: [i16; 4],
}

impl Tap {
    fn of(&self, source: &[i16]) -> i16 {
        let s: &[i16; 4] = source[self.from as usize..self.from as usize + 4].try_into().unwrap();
        let sum: i32 = (0..4).map(|k| i32::from(s[k]) * i32::from(self.weight[k])).sum();
        ((sum + (1 << (WEIGHT - 1))) >> WEIGHT) as i16
    }
}

/// The taps from `from` samples to `to`, of which a plane has `room` (what is past the picture repeats its edge).
fn taps(from: usize, to: usize, room: usize) -> Vec<Tap> {
    (0..room)
        .map(|i| {
            let i = i.min(to - 1);
            let at = (i as f64 + 0.5) * from as f64 / to as f64 - 0.5;
            let base = at.floor();
            let t = at - base;
            let w = [
                ((-0.5 * t + 1.0) * t - 0.5) * t,
                (1.5 * t - 2.5) * t * t + 1.0,
                ((-1.5 * t + 2.0) * t + 0.5) * t,
                (0.5 * t - 0.5) * t * t,
            ];
            // samples outside the picture are its edge: their weights go to the first or last one
            let last = from as i64 - 1;
            let first = (base as i64 - 1).clamp(0, (last - 3).max(0));
            let mut sum = [0.0; 4];
            for (k, w) in w.into_iter().enumerate() {
                let s = (base as i64 - 1 + k as i64).clamp(0, last);
                sum[(s - first) as usize] += w;
            }
            let mut weight = sum.map(|w| (w * f64::from(1 << WEIGHT)).round() as i16);
            let off = (1 << WEIGHT) - weight.iter().map(|&w| i32::from(w)).sum::<i32>();
            let largest = (0..4).max_by_key(|&k| weight[k]).unwrap();
            weight[largest] += off as i16;
            Tap { from: first as u32, weight }
        })
        .collect()
}

/// Taps that come again and again: `out` samples are made of every `step` source samples. Most films are shown at one
/// and a half times or twice the size of their pictures, and this form lets the compiler do many samples at once.
struct Beat {
    out: usize,
    step: usize,
    /// The samples it holds for, whole groups of `out`, and the first source sample of the first group.
    range: std::ops::Range<usize>,
    from: usize,
    weight: [[i32; 4]; 3],
}

impl Beat {
    fn find(across: &[Tap]) -> Option<Beat> {
        [(3, 2), (2, 1)].into_iter().find_map(|(out, step)| {
            // each tap is the one before it in the beat, `step` samples on; taps at the edges are not
            let same = |i: usize| {
                across[i].weight == across[i + out].weight && across[i].from + step as u32 == across[i + out].from
            };
            let first = (0..across.len().saturating_sub(out)).step_by(out).find(|&i| (i..i + out).all(|i| i + out < across.len() && same(i)))?;
            let groups = (first..).step_by(out).take_while(|&i| i + 2 * out <= across.len() && (i..i + out).all(same)).count();
            let from = across[first].from as usize;
            let mut weight = [[0; 4]; 3];
            for (p, w) in weight.iter_mut().enumerate().take(out) {
                // every phase starts one sample after the one before it, or with it
                if across[first + p].from as usize != from + p * (out - 1) / 2 {
                    return None;
                }
                *w = across[first + p].weight.map(i32::from);
            }
            (groups * out >= 16).then_some(Beat { out, step, range: first..first + groups * out, from, weight })
        })
    }

    fn row(&self, source: &[i16], line: &mut [i16]) {
        let half = 1 << (WEIGHT - 1);
        let source = &source[self.from..];
        let [a, b, c] = self.weight;
        let line = &mut line[self.range.clone()];
        let dot = |s: &[i16], w: [i32; 4]| {
            let v = i32::from(s[0]) * w[0] + i32::from(s[1]) * w[1] + i32::from(s[2]) * w[2] + i32::from(s[3]) * w[3];
            ((v + half) >> WEIGHT) as i16
        };
        if (self.out, self.step) == (3, 2) {
            // even and odd samples apart, a block at a time: then every phase is a plain sum of rows
            const BLOCK: usize = 32;
            let (mut even, mut odd) = ([0i16; BLOCK + 2], [0i16; BLOCK + 2]);
            let mut out = [[0i16; BLOCK]; 3];
            for (block, line) in line.chunks_mut(3 * BLOCK).enumerate() {
                let n = line.len() / 3;
                // (the last sample of the last block is one past what its last phase needs)
                let source = &source[2 * BLOCK * block..];
                let pairs = source.len().min(2 * (n + 2)) / 2;
                for ((e, o), s) in even.iter_mut().zip(&mut odd).zip(source[..2 * pairs].chunks_exact(2)) {
                    (*e, *o) = (s[0], s[1]);
                }
                for (out, (w, at)) in out.iter_mut().zip([(a, 0), (b, 1), (c, 2)]) {
                    let [r0, r1, r2, r3]: [&[i16]; 4] = match at {
                        0 => [&even[..], &odd, &even[1..], &odd[1..]],
                        1 => [&odd[..], &even[1..], &odd[1..], &even[2..]],
                        _ => [&even[1..], &odd[1..], &even[2..], &odd[2..]],
                    };
                    let [r0, r1, r2, r3] = [r0, r1, r2, r3].map(|r| <&[i16; BLOCK]>::try_from(&r[..BLOCK]).unwrap());
                    for g in 0..BLOCK {
                        let v = i32::from(r0[g]) * w[0] + i32::from(r1[g]) * w[1] + i32::from(r2[g]) * w[2] + i32::from(r3[g]) * w[3];
                        out[g] = ((v + half) >> WEIGHT) as i16;
                    }
                }
                let [x, y, z] = &out;
                for (((o, x), y), z) in line.chunks_exact_mut(3).zip(x).zip(y).zip(z) {
                    (o[0], o[1], o[2]) = (*x, *y, *z);
                }
            }
        } else {
            let n = line.len() / 2;
            let source = &source[..n + 3];
            for (o, s) in line.chunks_exact_mut(2).zip(source.windows(4)) {
                o[0] = dot(s, a);
                o[1] = dot(s, b);
            }
        }
    }
}

/// Scales one plane: rows are asked for from the top down.
struct Scale {
    across: Vec<Tap>,
    beat: Option<Beat>,
    down: Vec<Tap>,
    same_across: bool,
    /// The last source rows that were needed, across already: row `y` is in `lines[y % 4]`, if `held` says so.
    lines: [Vec<i16>; 4],
    held: [usize; 4],
    /// A source row with at least four samples.
    wide: Vec<i16>,
}

const NONE: usize = usize::MAX;

impl Scale {
    /// `from` and `to` are sizes, `room` that of the plane behind it.
    fn new(from: (usize, usize), to: (usize, usize), room: (usize, usize)) -> Scale {
        let across = taps(from.0, to.0, room.0);
        Scale {
            beat: Beat::find(&across),
            across,
            down: taps(from.1, to.1, room.1),
            same_across: from.0 == to.0,
            lines: std::array::from_fn(|_| vec![0; room.0]),
            held: [NONE; 4],
            wide: vec![0; from.0.max(4)],
        }
    }

    /// Before the first row of every picture.
    fn start(&mut self) {
        self.held = [NONE; 4];
    }

    /// Source row `y` across, into its line.
    fn across(&mut self, y: usize, source: &[i16]) {
        self.held[y % 4] = y;
        let line = &mut self.lines[y % 4];
        if self.same_across {
            let n = source.len().min(line.len());
            line[..n].copy_from_slice(&source[..n]);
            line[n..].fill(source[n - 1]);
            return;
        }
        let source = if source.len() < 4 {
            self.wide[..source.len()].copy_from_slice(source);
            &self.wide[..]
        } else {
            source
        };
        let beat = self.beat.as_ref().map_or(0..0, |b| b.range.clone());
        for (o, t) in line[..beat.start].iter_mut().zip(&self.across) {
            *o = t.of(source);
        }
        if let Some(b) = &self.beat {
            b.row(source, line);
        }
        for (o, t) in line[beat.end..].iter_mut().zip(&self.across[beat.end..]) {
            *o = t.of(source);
        }
    }

    /// Target row `y`, `out.len()` samples. `source(y)` gives a source row.
    fn row<'a>(&mut self, y: usize, source: &impl Fn(usize) -> &'a [i16], out: &mut [i16]) {
        let Tap { from, weight } = self.down[y];
        for k in (0..4).filter(|&k| weight[k] != 0) {
            let y = from as usize + k;
            if self.held[y % 4] != y {
                self.across(y, source(y));
            }
        }
        let n = out.len();
        let rows = [0, 1, 2, 3].map(|k| &self.lines[(from as usize + k) % 4][..n]);
        if let Some(k) = weight.iter().position(|&w| w == 1 << WEIGHT) {
            out.copy_from_slice(rows[k]);
            return;
        }
        // (a line with no weight may hold anything of the right length)
        let [a, b, c, d] = rows;
        let [wa, wb, wc, wd] = weight.map(i32::from);
        for (i, o) in out.iter_mut().enumerate() {
            let v = i32::from(a[i]) * wa + i32::from(b[i]) * wb + i32::from(c[i]) * wc + i32::from(d[i]) * wd;
            *o = ((v + (1 << (WEIGHT - 1))) >> WEIGHT) as i16;
        }
    }
}

/// The matrix from BT.709 differences to BT.601 ones, as often as `times` says: (luma's share, blue, red), each of
/// (blue, red).
fn matrix(times: u32) -> [[f64; 2]; 3] {
    let m = once();
    (0..times).fold([[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]], |n, _| {
        // luma's own share stays one: what it gets from the differences adds up
        let row = |r: [f64; 2]| [0, 1].map(|c| r[0] * n[1][c] + r[1] * n[2][c]);
        let y = row(m[0]);
        [[n[0][0] + y[0], n[0][1] + y[1]], row(m[1]), row(m[2])]
    })
}

fn once() -> [[f64; 2]; 3] {
    // R = Y + a Cr, G = Y - b Cb - c Cr, B = Y + d Cb (BT.709)
    let (kr, kb) = (0.2126, 0.0722);
    let kg = 1.0 - kr - kb;
    let (a, d) = (2.0 * (1.0 - kr), 2.0 * (1.0 - kb));
    let (b, c) = (d * kb / kg, a * kr / kg);
    // Y' = 0.299 R + 0.587 G + 0.114 B, Cb' = (B - Y') / 1.772, Cr' = (R - Y') / 1.402 (BT.601)
    let y = [0.114 * d - 0.587 * b, 0.299 * a - 0.587 * c];
    [y, [(d - y[0]) / 1.772, -y[1] / 1.772], [-y[0] / 1.402, (a - y[1]) / 1.402]]
}

const FULL: f64 = 255.0;
/// Limited range, 10 bits: luma 64 to 940, chroma 448 each way of 512.
const LUMA: f64 = 876.0;
const CHROMA: f64 = 896.0;
/// The shares of blue and red differences are in 1/2^13; what they give has the full range.
const SHARE: u32 = 13;
/// The last step to 8 bits is in 1/2^14, and that of luma to the full range.
const LAST: u32 = 14;

fn fixed(v: f64, bits: u32) -> i32 {
    (v * f64::from(1u32 << bits)).round() as i32
}

/// Turns the pictures of one clip into the title's.
pub struct Converter {
    from: (usize, usize),
    luma: Scale,
    /// What luma gets from chroma, at the size of the source's luma; `None` if nothing.
    mix: Option<Scale>,
    /// The shares of blue and red in luma, blue and red.
    share: [[i32; 2]; 3],
    chroma: Scale,
    rows: [Vec<i16>; 2],
    /// The three pictures made of the source's chroma, and its luma or matte.
    parts: [Vec<i16>; 4],
}

impl Converter {
    /// `from`: the size of the decoded pictures. `to`: the clip's. `room`, `half`: the title's planes, which are a
    /// little larger. `matrices`: how many times the colours were changed from BT.601 to BT.709.
    pub fn new(
        from: (u32, u32),
        to: (u32, u32),
        room: (usize, usize),
        half: (usize, usize),
        matrices: u32,
    ) -> Converter {
        let size = |s: (u32, u32)| (s.0 as usize, s.1 as usize);
        let up = |s: (usize, usize)| (s.0.div_ceil(2), s.1.div_ceil(2));
        let (from, to) = (size(from), size(to));
        Converter {
            from,
            luma: Scale::new(from, to, room),
            mix: (matrices != 0).then(|| Scale::new(up(from), from, from)),
            share: matrix(matrices).map(|m| m.map(|v| fixed(v * ONE / CHROMA, SHARE))),
            chroma: Scale::new(up(from), up(to), half),
            rows: [vec![0; room.0.max(half.0).max(from.0)], vec![0; from.0]],
            parts: Default::default(),
        }
    }

    fn fits(&self, raw: &Raw<'_>) -> bool {
        (raw.width, raw.height) == self.from && raw.whole()
    }

    fn take_luma(&mut self, raw: &Raw<'_>) {
        let (w, h) = self.from;
        let to = &mut self.parts[3];
        to.resize(w * h, 0);
        for (y, row) in to.chunks_exact_mut(w).enumerate() {
            let from = &raw.luma[y * raw.luma_stride..][..w];
            for (o, &s) in row.iter_mut().zip(from) {
                *o = ((s >> 6) << (SAMPLE - 10)) as i16;
            }
        }
    }

    /// The picture into the title's planes; `false` if it is not of the size it should be, and nothing is written.
    pub fn colour<'a>(
        &mut self,
        raw: &Raw<'_>,
        y: &mut Plane<'_>,
        cr: &mut Plane<'a>,
        cb: &mut Plane<'a>,
    ) -> bool {
        if !self.fits(raw) || !self.takes(y, false) || !self.takes(cr, true) || !self.takes(cb, true) {
            return false;
        }
        self.luma.start();
        if let Some(mix) = &mut self.mix {
            mix.start();
        }
        self.take_luma(raw);
        let (cw, ch) = (self.from.0.div_ceil(2), self.from.1.div_ceil(2));
        for (part, share) in self.parts.iter_mut().zip(self.share) {
            part.resize(cw * ch, 0);
            for (y, row) in part.chunks_exact_mut(cw).enumerate() {
                let from = &raw.chroma[y * raw.chroma_stride..][..2 * cw];
                for (o, s) in row.iter_mut().zip(from.chunks_exact(2)) {
                    let (b, r) = (i32::from(s[0] >> 6) - 512, i32::from(s[1] >> 6) - 512);
                    *o = ((b * share[0] + r * share[1] + (1 << (SHARE - 1))) >> SHARE) as i16;
                }
            }
        }
        let [mix, blue, red, luma] = &mut self.parts;
        let [first, second] = &mut self.rows;
        // luma to the full range, and chroma's share of it
        let gain = fixed(1024.0 / LUMA, LAST);
        let start = (1 << (LAST - 1)) - (64 << (SAMPLE - 10)) * gain;
        let w = self.from.0;
        for (row, line) in luma.chunks_exact_mut(w).enumerate() {
            if let Some(scale) = &mut self.mix {
                scale.row(row, &|y| &mix[y * cw..][..cw], &mut second[..w]);
            }
            for (l, &m) in line.iter_mut().zip(second.iter()) {
                *l = (((i32::from(*l) * gain + start) >> LAST) + i32::from(m)) as i16;
            }
        }
        let of_full = fixed(FULL / ONE, LAST);
        for row in 0..y.height {
            self.luma.row(row, &|y| &luma[y * w..][..w], &mut first[..y.width]);
            for (o, &l) in y.row(row).iter_mut().zip(first.iter()) {
                *o = ((i32::from(l) * of_full + (1 << (LAST - 1))) >> LAST).clamp(0, 255) as u8;
            }
        }
        for (part, plane) in [(red, cr), (blue, cb)] {
            self.chroma.start();
            for row in 0..plane.height {
                self.chroma.row(row, &|y| &part[y * cw..][..cw], &mut first[..plane.width]);
                for (o, &c) in plane.row(row).iter_mut().zip(first.iter()) {
                    *o = ((i32::from(c) * of_full + (128 << LAST) + (1 << (LAST - 1))) >> LAST).clamp(0, 255) as u8;
                }
            }
        }
        true
    }

    /// The matte, which is a luma of the full range.
    pub fn matte(&mut self, raw: &Raw<'_>, to: &mut Plane<'_>) -> bool {
        if !self.fits(raw) || !self.takes(to, false) {
            return false;
        }
        self.luma.start();
        self.take_luma(raw);
        let gain = fixed(FULL * 1024.0 / 1023.0 / ONE, LAST);
        let (matte, w) = (&self.parts[3], self.from.0);
        for row in 0..to.height {
            let line = &mut self.rows[0][..to.width];
            self.luma.row(row, &|y| &matte[y * w..][..w], line);
            for (o, &v) in to.row(row).iter_mut().zip(line.iter()) {
                *o = ((i32::from(v) * gain + (1 << (LAST - 1))) >> LAST).clamp(0, 255) as u8;
            }
        }
        true
    }

    fn takes(&self, plane: &Plane<'_>, half: bool) -> bool {
        let scale = if half { &self.chroma } else { &self.luma };
        (plane.width, plane.height) == (scale.across.len(), scale.down.len())
            && plane.width > 0
            && plane.stride >= plane.width
            && plane.bytes.len() >= plane.stride * (plane.height - 1) + plane.width
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weights_sum_to_one_and_stay_inside() {
        for (from, to) in [(720, 1080), (1280, 1920), (360, 540), (2, 7), (1, 4), (3, 3), (405, 720), (640, 1280)] {
            for t in taps(from, to, to + 5) {
                assert_eq!(t.weight.iter().map(|&w| i32::from(w)).sum::<i32>(), 1 << WEIGHT);
                let used = t.weight.iter().rposition(|&w| w != 0).unwrap();
                assert!(t.from as usize + used < from, "{from} to {to}: {t:?}");
            }
        }
        // the same size: every sample is its own
        for (i, t) in taps(9, 9, 9).into_iter().enumerate() {
            let k = i - t.from as usize;
            assert_eq!(t.weight[k], 1 << WEIGHT);
        }
    }

    /// Colours by the two standards' own formulas, against what the converter makes of flat pictures.
    #[test]
    fn flat_pictures_keep_their_colour() {
        for rgb in [[0.0, 0.0, 0.0], [1.0, 1.0, 1.0], [0.8, 0.1, 0.3], [0.2, 0.6, 0.9], [0.5, 0.5, 0.1]] {
            let [r, g, b] = rgb;
            let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            let coded = [
                64.0 + 876.0 * y,
                512.0 + 896.0 * (b - y) / 1.8556,
                512.0 + 896.0 * (r - y) / 1.5748,
            ]
            .map(|v: f64| (v.round() as u16) << 6);
            let y = 0.299 * r + 0.587 * g + 0.114 * b;
            let want = [y, 0.5 + (r - y) / 1.402, 0.5 + (b - y) / 1.772];
            let luma = vec![coded[0]; 40 * 20];
            let chroma: Vec<u16> = [coded[1], coded[2]].repeat(24 * 10);
            let raw = Raw { width: 36, height: 20, luma: &luma, luma_stride: 40, chroma: &chroma, chroma_stride: 48 };
            let mut out = [vec![7u8; 70 * 32], vec![7; 40 * 16], vec![7; 40 * 16]];
            let [a, b, c] = &mut out;
            let plane = |bytes, width, height, stride| Plane { bytes, width, height, stride };
            let mut to = Converter::new((36, 20), (54, 30), (64, 32), (32, 16), 1);
            assert!(to.colour(
                &raw,
                &mut plane(a, 64, 32, 70),
                &mut plane(b, 32, 16, 40),
                &mut plane(c, 32, 16, 40)
            ));
            for (i, (got, want)) in out.iter().zip(want).enumerate() {
                let want = want * 255.0 + if i == 0 { 0.0 } else { 0.5 };
                assert!((f64::from(got[0]) - want).abs() <= 1.3, "{rgb:?} plane {i}: {} for {want}", got[0]);
                let (width, stride) = if i == 0 { (64, 70) } else { (32, 40) };
                for row in got.chunks(stride) {
                    assert!(row[..width].iter().all(|&v| v == got[0]));
                    assert!(row[width..].iter().all(|&v| v == 7), "written past the plane");
                }
            }
        }
    }

    #[test]
    fn the_matrix_can_be_none_or_come_twice() {
        assert_eq!(matrix(0), [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]);
        // as measured on films that went through it twice: least squares of the library's planes over theirs
        let measured = [[0.1862, 0.3769], [0.997, -0.2249], [-0.1514, 0.9808]];
        for (row, want) in matrix(2).into_iter().zip(measured) {
            for (v, want) in row.into_iter().zip(want) {
                assert!((v - want).abs() < 0.011, "{v} for {want}");
            }
        }
    }

    #[test]
    fn a_picture_of_another_size_is_refused() {
        let luma = [0; 64];
        let raw = Raw { width: 8, height: 8, luma: &luma, luma_stride: 8, chroma: &luma, chroma_stride: 8 };
        let mut to = Converter::new((8, 6), (8, 6), (32, 16), (16, 8), 0);
        let mut bytes = vec![3; 32 * 16];
        assert!(!to.matte(&raw, &mut Plane { bytes: &mut bytes, width: 32, height: 16, stride: 32 }));
        let raw = Raw { height: 6, ..raw };
        assert!(to.matte(&raw, &mut Plane { bytes: &mut bytes, width: 32, height: 16, stride: 32 }));
        assert!(!to.matte(&raw, &mut Plane { bytes: &mut bytes, width: 32, height: 16, stride: 31 }));
        assert!(!to.matte(&raw, &mut Plane { bytes: &mut bytes[..500], width: 32, height: 16, stride: 32 }));
    }
}
