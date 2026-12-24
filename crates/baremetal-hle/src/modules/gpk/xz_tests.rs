//! [`super::Lzma::quick`] against streams made here: a small LZMA2 writer that takes any symbol at any place (literals,
//! new and repeated distances of every slot the history allows, every length), so each path is met with nothing taken
//! from the game. What a stream must give is made by plain copying, byte by byte.
use super::*;

/// xorshift: the same streams every run.
struct Dice(u64);

impl Dice {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() >> 11) as usize % n
    }
    /// 0 to `n - 1`, small ones as often as large ones.
    fn log(&mut self, n: usize) -> usize {
        let bits = self.below(usize::BITS as usize - n.leading_zeros() as usize + 1);
        (self.next() as usize & ((1usize << bits) - 1)).min(n - 1)
    }
}

/// The range coder's other side.
struct Writer {
    low: u64,
    range: u32,
    cache: u8,
    held: usize,
    out: Vec<u8>,
}

impl Writer {
    fn new() -> Writer {
        Writer { low: 0, range: u32::MAX, cache: 0, held: 1, out: Vec::new() }
    }
    fn shift(&mut self) {
        if self.low < 0xFF00_0000 || self.low > 0xFFFF_FFFF {
            let carry = (self.low >> 32) as u8;
            for i in 0..self.held {
                self.out.push(if i == 0 { self.cache } else { 0xFF }.wrapping_add(carry));
            }
            self.held = 0;
            self.cache = (self.low >> 24) as u8;
        }
        self.held += 1;
        self.low = (self.low & 0x00FF_FFFF) << 8;
    }
    fn bit(&mut self, p: &mut u16, bit: usize) {
        let bound = (self.range >> 11) * u32::from(*p);
        if bit == 0 {
            self.range = bound;
            *p += (2048 - *p) >> 5;
        } else {
            self.low += u64::from(bound);
            self.range -= bound;
            *p -= *p >> 5;
        }
        while self.range < 1 << 24 {
            self.range <<= 8;
            self.shift();
        }
    }
    fn tree(&mut self, t: &mut [u16], bits: u32, v: usize) {
        let mut m = 1;
        for i in (0..bits).rev() {
            let b = v >> i & 1;
            self.bit(&mut t[m], b);
            m = m << 1 | b;
        }
    }
    fn reverse(&mut self, t: &mut [u16], offset: usize, bits: u32, v: usize) {
        let mut m = 1;
        for i in 0..bits {
            let b = v >> i & 1;
            self.bit(&mut t[offset + m - 1], b);
            m = m << 1 | b;
        }
    }
    fn direct(&mut self, bits: u32, v: usize) {
        for i in (0..bits).rev() {
            self.range >>= 1;
            self.low += u64::from(self.range) * (v >> i & 1) as u64;
            while self.range < 1 << 24 {
                self.range <<= 8;
                self.shift();
            }
        }
    }
    fn length(&mut self, l: &mut Len, pos_state: usize, len: usize) {
        self.bit(&mut l.choice, usize::from(len >= 8));
        if len < 8 {
            return self.tree(&mut l.low[pos_state], 3, len);
        }
        self.bit(&mut l.choice2, usize::from(len >= 16));
        if len < 16 { self.tree(&mut l.mid[pos_state], 3, len - 8) } else { self.tree(&mut l.high, 8, len - 16) }
    }
}

/// A match of a new distance (0: the byte before), after the bit that says match. Writes only.
fn far(w: &mut Writer, m: &mut Lzma, pos_state: usize, len: usize, dist: usize) {
    let s = m.state;
    w.bit(&mut m.is_rep[s], 0);
    w.length(&mut m.len, pos_state, len - 2);
    m.reps.copy_within(0..3, 1);
    m.reps[0] = dist as u32;
    let slot = if dist < 4 { dist } else { let top = dist.ilog2() as usize; top * 2 + (dist >> (top - 1) & 1) };
    w.tree(&mut m.slot[(len - 2).min(3)], 6, slot);
    if slot >= 4 {
        let direct = (slot as u32 >> 1) - 1;
        let first = (2 | (slot & 1)) << direct;
        if slot < 14 {
            w.reverse(&mut m.special, first - slot, direct, dist - first);
        } else {
            w.direct(direct - 4, (dist - first) >> 4);
            w.reverse(&mut m.align, 0, 4, dist & 15);
        }
    }
    m.state = if s < 7 { 7 } else { 10 };
}

/// One symbol: written, and its bytes put onto `all`. `base`: where the dictionary begins. At most `room` bytes.
fn symbol(w: &mut Writer, m: &mut Lzma, dice: &mut Dice, all: &mut Vec<u8>, base: usize, room: usize, literals: usize) {
    let pos = all.len() - base;
    let pos_state = pos & ((1 << m.pb) - 1);
    let s = m.state;
    if pos == 0 || room < 2 || dice.below(100) < literals {
        w.bit(&mut m.is_match[s][pos_state], 0);
        // often what the last distance foretells, or like the byte before: long agreement, then a break
        let led = if s >= 7 { all[all.len() - m.reps[0] as usize - 1] } else { 0 };
        let byte = match dice.below(4) {
            0 => led,
            1 => led ^ (1 << dice.below(8)),
            2 => dice.below(16) as u8,
            _ => dice.next() as u8,
        };
        let prev = if pos == 0 { 0 } else { all[all.len() - 1] as usize };
        let at = (((pos & ((1 << m.lp) - 1)) << m.lc) + (prev >> (8 - m.lc))) * 0x300;
        let t = &mut m.lit[at..at + 0x300];
        let (mut n, mut same) = (1usize, s >= 7);
        for i in (0..8).rev() {
            let (b, l) = (byte as usize >> i & 1, led as usize >> i & 1);
            w.bit(&mut t[if same { ((1 + l) << 8) + n } else { n }], b);
            same &= b == l;
            n = n << 1 | b;
        }
        all.push(byte);
        m.state = if s < 4 { 0 } else if s < 10 { s - 3 } else { s - 6 };
        return;
    }
    w.bit(&mut m.is_match[s][pos_state], 1);
    let mut len = 2 + dice.log(272.min(room - 1));
    let which = dice.below(8);
    if which < 4 && (m.reps[which] as usize) < pos {
        w.bit(&mut m.is_rep[s], 1);
        let dist = m.reps[which];
        if which == 0 {
            w.bit(&mut m.is_rep_g0[s], 0);
            if dice.below(3) == 0 {
                w.bit(&mut m.is_rep0_long[s][pos_state], 0);
                m.state = if s < 7 { 9 } else { 11 };
                len = 1;
            } else {
                w.bit(&mut m.is_rep0_long[s][pos_state], 1);
            }
        } else {
            w.bit(&mut m.is_rep_g0[s], 1);
            w.bit(&mut m.is_rep_g1[s], usize::from(which > 1));
            if which > 1 {
                w.bit(&mut m.is_rep_g2[s], which - 2);
            }
            m.reps.copy_within(0..which, 1);
            m.reps[0] = dist;
        }
        if len > 1 {
            w.length(&mut m.rep_len, pos_state, len - 2);
            m.state = if s < 7 { 8 } else { 11 };
        }
    } else {
        let dist = if dice.below(3) == 0 { dice.below(pos.min(20)) } else { dice.log(pos) };
        far(w, m, pos_state, len, dist);
    }
    let from = all.len() - m.reps[0] as usize - 1;
    for i in 0..len {
        all.push(all[from + i]);
    }
}

/// An LZMA2 stream of about `size` bytes with its end marker, and what it unpacks to.
pub fn made(seed: u64, size: usize) -> (Vec<u8>, Vec<u8>) {
    let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let (mut src, mut all, mut base) = (Vec::new(), Vec::new(), 0);
    let literals = [5, 40, 90][dice.below(3)];
    let mut model: Option<Lzma> = None;
    let mut fresh = true; // the state must begin anew
    while all.len() < size {
        if dice.below(8) == 0 {
            let anew = all.is_empty() || dice.below(3) == 0;
            let n = 1 + dice.log(3000);
            src.extend([if anew { 1 } else { 2 }, ((n - 1) >> 8) as u8, (n - 1) as u8]);
            if anew {
                (base, model) = (all.len(), None);
            }
            for _ in 0..n {
                let b = dice.next() as u8;
                src.push(b);
                all.push(b);
            }
            fresh = true;
            continue;
        }
        let kind = if all.is_empty() || dice.below(10) == 0 { 3 } else if model.is_none() { 2 } else if fresh { 1 + dice.below(2) } else { dice.below(3) };
        if kind >= 2 {
            let lc = dice.below(5) as u32;
            model = Some(Lzma::new(lc, dice.below(5 - lc as usize) as u32, dice.below(5) as u32));
        } else if kind == 1 {
            model.as_mut().unwrap().reset();
        }
        if kind == 3 {
            base = all.len();
        }
        let m = model.as_mut().unwrap();
        fresh = false;
        let (mut w, first, most) = (Writer::new(), all.len(), 1 + dice.log(1 << 21));
        while all.len() - first < most && all.len() < size && w.out.len() + w.held < 65_000 {
            let room = most - (all.len() - first);
            symbol(&mut w, m, &mut dice, &mut all, base, room, literals);
        }
        for _ in 0..5 {
            w.shift();
        }
        let (n, packed) = (all.len() - first - 1, w.out.len() - 1);
        src.extend([0x80 | (kind as u8) << 5 | (n >> 16) as u8, (n >> 8) as u8, n as u8, (packed >> 8) as u8, packed as u8]);
        if kind >= 2 {
            src.push(((m.pb * 5 + m.lp) * 9 + m.lc) as u8);
        }
        src.extend(&w.out);
    }
    src.push(0);
    (src, all)
}

#[test]
fn streams_of_every_kind_of_symbol_unpack_to_what_they_were_made_of() {
    for seed in 1..=60 {
        let (src, all) = made(seed, if seed % 10 == 0 { 3 << 20 } else { 1 + (seed as usize) * 3000 });
        let mut out = Vec::with_capacity(all.len());
        assert_eq!(lzma2(&src, &mut out, all.len()), Ok(src.len()), "seed {seed}");
        assert!(out == all, "seed {seed}");
    }
}

#[test]
fn the_quick_loop_does_nearly_all_of_a_chunk() {
    // one chunk by hand: what is left to the careful loop is at most what one symbol may need
    let (mut dice, mut m, mut w, mut all) = (Dice(7), Lzma::new(3, 0, 2), Writer::new(), Vec::new());
    while w.out.len() < 50_000 {
        symbol(&mut w, &mut m, &mut dice, &mut all, 0, usize::MAX, 40);
    }
    for _ in 0..5 {
        w.shift();
    }
    let mut rc = Rc { src: &w.out, at: 5, range: u32::MAX, code: u32::from_be_bytes(w.out[1..5].try_into().unwrap()) };
    let mut out = Vec::with_capacity(all.len());
    Lzma::new(3, 0, 2).quick(&mut rc, &mut out, 0, all.len()).unwrap();
    assert!(w.out.len() - rc.at <= SYMBOL_IN || all.len() - out.len() <= SYMBOL_OUT, "{} of {} read, {} of {} written", rc.at, w.out.len(), out.len(), all.len());
    assert!(out[..] == all[..out.len()]);
}

/// One chunk that begins everything anew, of what `write` puts in, said to unpack to `size` bytes.
fn chunk(size: usize, write: impl FnOnce(&mut Writer, &mut Lzma)) -> Vec<u8> {
    let (mut w, mut m) = (Writer::new(), Lzma::new(3, 0, 2));
    write(&mut w, &mut m);
    for _ in 0..5 {
        w.shift();
    }
    let (n, packed) = (size - 1, w.out.len() - 1);
    let mut src = vec![0xE0 | (n >> 16) as u8, (n >> 8) as u8, n as u8, (packed >> 8) as u8, packed as u8, (2 * 5) * 9 + 3];
    src.extend(&w.out);
    src.push(0);
    src
}

/// Symbols without a meaning, enough of them that the quick loop meets what lies before.
fn filler(w: &mut Writer, m: &mut Lzma) {
    let (mut dice, mut any) = (Dice(77), vec![1; 7000]);
    for _ in 0..400 {
        symbol(w, m, &mut dice, &mut any, 0, 9, 100);
    }
}

const PAST: R<usize> = Err(XzError("distance past the start"));

#[test]
fn a_distance_past_the_first_byte_is_refused() {
    for before in [1usize, 2, 5, 17, 300, 5000] {
        for over in [0, 1, 1000] {
            let mut dice = Dice(before as u64 + 5);
            let src = chunk(before + 410, |w, m| {
                // (all of it fits together, so that only the distance can be what is refused)
                let mut all = vec![0xEE; 6100];
                for _ in 0..before {
                    symbol(w, m, &mut dice, &mut all, 6100, 9, 100);
                }
                let s = m.state;
                w.bit(&mut m.is_match[s][before & 3], 1);
                far(w, m, before & 3, 10, before + over);
                for _ in 0..10 {
                    all.push(all[all.len() - before - over - 1]);
                }
                for _ in 0..400 {
                    symbol(w, m, &mut dice, &mut all, 6100, 9, 100);
                }
            });
            // the bytes before the dictionary's beginning are another block's
            assert_eq!(lzma2(&src, &mut vec![0xEE; 6100], usize::MAX), PAST, "{before} bytes, {over} more");
        }
    }
}

#[test]
fn a_repeat_of_what_the_dictionary_no_longer_has_is_refused() {
    for short in [0, 1] {
        // before the first byte
        let src = chunk(500, |w, m| {
            w.bit(&mut m.is_match[0][0], 1);
            w.bit(&mut m.is_rep[0], 1);
            w.bit(&mut m.is_rep_g0[0], 0);
            w.bit(&mut m.is_rep0_long[0][0], short);
            if short == 1 {
                w.length(&mut m.rep_len, 0, 30);
            }
            filler(w, m);
        });
        assert!(matches!(lzma2(&src, &mut vec![0xEE; 64], usize::MAX), Err(XzError("distance past the start" | "repeat with no history"))));
        // a chunk that goes on with the old state after the dictionary began anew: the reader takes that, the distance not
        let (mut m, mut dice, mut all) = (Lzma::new(3, 0, 2), Dice(4), Vec::new());
        let mut src = Vec::new();
        for kind in [0xE0, 0x80] {
            let (mut w, first) = (Writer::new(), all.len());
            if kind == 0xE0 {
                for _ in 0..2000 {
                    symbol(&mut w, &mut m, &mut dice, &mut all, 0, 9, 100);
                }
                let s = m.state;
                w.bit(&mut m.is_match[s][0], 1);
                far(&mut w, &mut m, 0, 4, 1000);
                for _ in 0..4 {
                    all.push(all[all.len() - 1001]);
                }
                for _ in 0..4 {
                    symbol(&mut w, &mut m, &mut dice, &mut all, 0, 9, 100);
                }
                assert!(m.state < 7);
            } else {
                // five bytes stand since the new beginning
                let s = m.state;
                w.bit(&mut m.is_match[s][1], 1);
                w.bit(&mut m.is_rep[s], 1);
                w.bit(&mut m.is_rep_g0[s], 0);
                w.bit(&mut m.is_rep0_long[s][1], short);
                if short == 1 {
                    w.length(&mut m.rep_len, 1, 30);
                }
                filler(&mut w, &mut m);
                all.resize(all.len() + 500, 0);
            }
            for _ in 0..5 {
                w.shift();
            }
            let (n, packed) = (all.len() - first - 1, w.out.len() - 1);
            src.extend([kind | (n >> 16) as u8, (n >> 8) as u8, n as u8, (packed >> 8) as u8, packed as u8]);
            if kind == 0xE0 {
                src.push((2 * 5) * 9 + 3);
            }
            src.extend(&w.out);
            if kind == 0xE0 {
                src.extend([1, 0, 4, 9, 9, 9, 9, 9]);
            }
        }
        src.push(0);
        assert_eq!(lzma2(&src, &mut Vec::new(), usize::MAX), PAST);
    }
}

#[test]
fn nothing_is_written_behind_the_end_of_a_chunk() {
    // long matches of every short distance up to the end and over it, with more input behind them
    for dist in 0..40 {
        for (short, len) in (0..330).step_by(3).flat_map(|short| [(short, 273), (short, 17), (short, 160)]) {
            let first = 60usize;
            let whole = first + 8 * len;
            let mut dice = Dice(dist as u64 + 1);
            let mut all = Vec::new();
            let src = chunk(whole - short.min(whole - 1), |w, m| {
                for _ in 0..first {
                    symbol(w, m, &mut dice, &mut all, 0, 9, 100);
                }
                for _ in 0..8 {
                    let (s, at) = (m.state, all.len() & 3);
                    w.bit(&mut m.is_match[s][at], 1);
                    far(w, m, at, len, dist);
                    for _ in 0..len {
                        all.push(all[all.len() - dist - 1]);
                    }
                }
                filler(w, m);
            });
            let size = whole - short.min(whole - 1);
            let mut out: Vec<u8> = Vec::with_capacity(size + 512);
            out.spare_capacity_mut().iter_mut().for_each(|b| _ = b.write(0xA5));
            let got = lzma2(&src, &mut out, size);
            assert!(got.is_err(), "distance {dist}, length {len}, {short} fewer: more input than said");
            assert!(out.len() <= size && out[..] == all[..out.len()]);
            // SAFETY: all of the room was written above.
            let behind = unsafe { std::slice::from_raw_parts(out.as_ptr().add(size), 512) };
            assert!(behind.iter().all(|&b| b == 0xA5), "distance {dist}, length {len}, {short} fewer: written behind the end");
        }
    }
}

#[test]
fn damaged_streams_fail_or_give_the_asked_length_and_never_more() {
    let mut dice = Dice(99);
    for seed in 1..=300 {
        let (mut src, all) = made(seed, 1 + dice.below(40_000));
        for _ in 0..1 + dice.below(3) {
            let at = dice.below(src.len());
            src[at] = dice.next() as u8;
        }
        if dice.below(4) == 0 {
            src.truncate(dice.below(src.len()));
        }
        let mut out = Vec::with_capacity(all.len());
        let _ = lzma2(&src, &mut out, all.len());
        assert!(out.len() <= all.len(), "seed {seed}");
    }
}
