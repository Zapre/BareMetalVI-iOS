//! A small .xz decoder: the container (stream header, blocks, index) with one LZMA2 filter per block, which is
//! what the pack builder writes (`lzma.compress(FORMAT_XZ, CHECK_NONE, LZMA2)`). Pure Rust, no dependencies.
//! Header and index CRCs are not checked (the pack is verified when it is built); a block check, if present, is
//! skipped. The output size is known to the caller: the whole stream is decoded into one buffer, which is also
//! the LZMA dictionary.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XzError(pub &'static str);

impl std::fmt::Display for XzError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "xz: {}", self.0)
    }
}

impl std::error::Error for XzError {}

type R<T> = Result<T, XzError>;

/// The first bytes of an .xz stream.
pub const MAGIC: [u8; 6] = [0xFD, b'7', b'z', b'X', b'Z', 0];

fn varint(d: &[u8], at: &mut usize) -> R<u64> {
    let (mut v, mut shift) = (0u64, 0);
    loop {
        let b = *d.get(*at).ok_or(XzError("truncated number"))?;
        *at += 1;
        v |= ((b & 0x7F) as u64) << shift;
        if b & 0x80 == 0 {
            return Ok(v);
        }
        shift += 7;
        if shift > 56 {
            return Err(XzError("number too long"));
        }
    }
}

/// Decodes a whole .xz stream; `size_hint` is the expected decoded size (the buffer grows if it is wrong).
pub fn decode(src: &[u8], size_hint: usize) -> R<Vec<u8>> {
    decode_stream(src, size_hint, usize::MAX)
}

/// Decode a pack entry of known length. Check each chunk against the remaining
/// space across all blocks before appending any bytes from it.
pub fn decode_bounded(src: &[u8], expected: usize) -> R<Vec<u8>> {
    let out = decode_stream(src, expected, expected)?;
    if out.len() != expected {
        return Err(XzError("decoded stream shorter than expected"));
    }
    Ok(out)
}

fn decode_stream(src: &[u8], size_hint: usize, limit: usize) -> R<Vec<u8>> {
    if src.len() < 12 || src[..6] != MAGIC {
        return Err(XzError("not an xz stream"));
    }
    let check_len = match src[7] & 0x0F {
        0 => 0,
        1 => 4,
        4 => 8,
        10 => 32,
        _ => return Err(XzError("unknown check")),
    };
    let mut out = Vec::new();
    out.try_reserve_exact(size_hint).map_err(|_| XzError("cannot allocate output"))?;
    let mut at = 12;
    loop {
        let first = *src.get(at).ok_or(XzError("truncated"))?;
        if first == 0 {
            break; // the index: every block is decoded
        }
        let header_len = (first as usize + 1) * 4;
        let header = src.get(at..at + header_len).ok_or(XzError("truncated block header"))?;
        let flags = header[1];
        let mut p = 2;
        if flags & 0x40 != 0 {
            varint(header, &mut p)?;
        }
        if flags & 0x80 != 0 {
            varint(header, &mut p)?;
        }
        if flags & 3 != 0 {
            return Err(XzError("more than one filter"));
        }
        if varint(header, &mut p)? != 0x21 {
            return Err(XzError("filter is not LZMA2"));
        }
        let props = varint(header, &mut p)?;
        if p > header_len - 4 || props > (header_len - 4 - p) as u64 {
            return Err(XzError("bad block header"));
        }
        at += header_len;
        let used = lzma2(&src[at..], &mut out, limit)?;
        at += (used + 3) & !3;
        at += check_len;
    }
    // The first zero only starts the index. Require a complete index and matching
    // stream footer before publishing a decoded result. Stream padding is optional.
    let mut tail = &src[at..];
    while let Some(rest) = tail.strip_suffix(&[0; 4]) { tail = rest; }
    if tail.len() < 20 || !tail.ends_with(b"YZ") {
        return Err(XzError("missing stream footer"));
    }
    let footer = &tail[tail.len() - 12..];
    let words = u32::from_le_bytes(footer[4..8].try_into().unwrap());
    if (u64::from(words) + 1) * 4 != (tail.len() - 12) as u64 || footer[8..10] != src[6..8] {
        return Err(XzError("inconsistent stream footer"));
    }
    Ok(out)
}

/// Decodes LZMA2 chunks from `src` onto the end of `out` (earlier bytes of `out` are not referenced: every
/// block starts with a dictionary reset). Returns the bytes of `src` used, including the end marker.
fn lzma2(src: &[u8], out: &mut Vec<u8>, limit: usize) -> R<usize> {
    let mut at = 0;
    let mut lzma: Option<Lzma> = None;
    let mut base = out.len();
    loop {
        let control = *src.get(at).ok_or(XzError("truncated chunk"))?;
        at += 1;
        if control == 0 {
            return Ok(at);
        }
        let be16 = |at: usize| -> R<usize> { Ok(((*src.get(at).ok_or(XzError("truncated chunk"))? as usize) << 8) | *src.get(at + 1).ok_or(XzError("truncated chunk"))? as usize) };
        // The dictionary can restart inside a block. Both the first literal's
        // context and the match distance bound are relative to the new start.
        if control == 1 || control >= 0xe0 {
            base = out.len();
        }
        if control < 0x80 {
            if control > 2 {
                return Err(XzError("bad chunk"));
            }
            let n = be16(at)? + 1;
            at += 2;
            if n > limit.saturating_sub(out.len()) {
                return Err(XzError("chunk exceeds output limit"));
            }
            out.extend_from_slice(src.get(at..at + n).ok_or(XzError("truncated chunk"))?);
            at += n;
            continue;
        }
        let unpacked = (((control & 0x1F) as usize) << 16 | be16(at)?) + 1;
        if unpacked > limit.saturating_sub(out.len()) {
            return Err(XzError("chunk exceeds output limit"));
        }
        let packed = be16(at + 2)? + 1;
        at += 4;
        let reset = (control >> 5) & 3;
        if reset >= 2 {
            let b = *src.get(at).ok_or(XzError("truncated chunk"))?;
            at += 1;
            if b >= 225 {
                return Err(XzError("bad properties"));
            }
            let (lc, rest) = (b % 9, b / 9);
            let (lp, pb) = (rest % 5, rest / 5);
            if lc + lp > 4 {
                return Err(XzError("bad properties"));
            }
            lzma = Some(Lzma::new(lc as u32, lp as u32, pb as u32));
        } else if reset == 1 {
            lzma.as_mut().ok_or(XzError("chunk without properties"))?.reset();
        }
        let l = lzma.as_mut().ok_or(XzError("chunk without properties"))?;
        let chunk = src.get(at..at + packed).ok_or(XzError("truncated chunk"))?;
        l.decode(chunk, out, base, unpacked)?;
        at += packed;
    }
}

const STATES: usize = 12;

struct Len {
    choice: u16,
    choice2: u16,
    low: [[u16; 8]; 16],
    mid: [[u16; 8]; 16],
    high: [u16; 256],
}

impl Len {
    fn new() -> Len {
        Len { choice: 1024, choice2: 1024, low: [[1024; 8]; 16], mid: [[1024; 8]; 16], high: [1024; 256] }
    }
}

struct Lzma {
    lc: u32,
    lp: u32,
    pb: u32,
    state: usize,
    reps: [u32; 4],
    lit: Vec<u16>,
    is_match: [[u16; 16]; STATES],
    is_rep: [u16; STATES],
    is_rep_g0: [u16; STATES],
    is_rep_g1: [u16; STATES],
    is_rep_g2: [u16; STATES],
    is_rep0_long: [[u16; 16]; STATES],
    slot: [[u16; 64]; 4],
    special: [u16; 128],
    align: [u16; 16],
    len: Len,
    rep_len: Len,
}

struct Rc<'a> {
    src: &'a [u8],
    at: usize,
    range: u32,
    code: u32,
}

impl Rc<'_> {
    #[inline(always)]
    fn normalize(&mut self) {
        if self.range < 1 << 24 {
            self.range <<= 8;
            // past the end reads zeros; the caller checks the position when the chunk is done
            let b = if self.at < self.src.len() { self.src[self.at] } else { 0 };
            self.at += 1;
            self.code = (self.code << 8) | b as u32;
        }
    }

    #[inline(always)]
    fn bit(&mut self, p: &mut u16) -> u32 {
        self.normalize();
        let bound = (self.range >> 11) * *p as u32;
        if self.code < bound {
            self.range = bound;
            *p += (2048 - *p) >> 5;
            0
        } else {
            self.range -= bound;
            self.code -= bound;
            *p -= *p >> 5;
            1
        }
    }

    #[inline(always)]
    fn tree(&mut self, probs: &mut [u16], bits: u32) -> u32 {
        let mut m = 1usize;
        for _ in 0..bits {
            m = (m << 1) | self.bit(&mut probs[m]) as usize;
        }
        m as u32 - (1 << bits)
    }

    #[inline(always)]
    fn reverse(&mut self, probs: &mut [u16], offset: usize, bits: u32) -> u32 {
        let (mut m, mut v) = (1usize, 0u32);
        for i in 0..bits {
            let b = self.bit(&mut probs[offset + m - 1]);
            m = (m << 1) | b as usize;
            v |= b << i;
        }
        v
    }

    #[inline(always)]
    fn direct(&mut self, bits: u32) -> u32 {
        let mut v = 0u32;
        for _ in 0..bits {
            self.normalize();
            self.range >>= 1;
            self.code = self.code.wrapping_sub(self.range);
            let t = 0u32.wrapping_sub(self.code >> 31);
            self.code = self.code.wrapping_add(self.range & t);
            v = (v << 1).wrapping_add(t.wrapping_add(1));
        }
        v
    }

    #[inline(always)]
    fn length(&mut self, l: &mut Len, pos_state: usize) -> u32 {
        if self.bit(&mut l.choice) == 0 {
            self.tree(&mut l.low[pos_state], 3)
        } else if self.bit(&mut l.choice2) == 0 {
            8 + self.tree(&mut l.mid[pos_state], 3)
        } else {
            16 + self.tree(&mut l.high, 8)
        }
    }
}

impl Lzma {
    fn new(lc: u32, lp: u32, pb: u32) -> Lzma {
        Lzma {
            lc,
            lp,
            pb,
            state: 0,
            reps: [0; 4],
            lit: vec![1024; 0x300 << (lc + lp)],
            is_match: [[1024; 16]; STATES],
            is_rep: [1024; STATES],
            is_rep_g0: [1024; STATES],
            is_rep_g1: [1024; STATES],
            is_rep_g2: [1024; STATES],
            is_rep0_long: [[1024; 16]; STATES],
            slot: [[1024; 64]; 4],
            special: [1024; 128],
            align: [1024; 16],
            len: Len::new(),
            rep_len: Len::new(),
        }
    }

    fn reset(&mut self) {
        *self = Lzma::new(self.lc, self.lp, self.pb);
    }

    /// One LZMA2 chunk: `unpacked` bytes appended to `out`; matches reach back to `base` at most.
    fn decode(&mut self, src: &[u8], out: &mut Vec<u8>, base: usize, unpacked: usize) -> R<()> {
        if src.len() < 5 || src[0] != 0 {
            return Err(XzError("bad range coder start"));
        }
        let mut rc = Rc { src, at: 5, range: 0xFFFF_FFFF, code: u32::from_be_bytes([src[1], src[2], src[3], src[4]]) };
        let end = out.len() + unpacked;
        out.reserve(unpacked);
        let (pb_mask, lp_mask) = ((1usize << self.pb) - 1, (1usize << self.lp) - 1);
        // Most of the chunk; the loop below does its last bytes, and all that this one does not take.
        self.quick(&mut rc, out, base, end)?;
        let mut state = self.state;
        let [mut rep0, mut rep1, mut rep2, mut rep3] = self.reps;
        while out.len() < end {
            let pos = out.len() - base;
            let pos_state = pos & pb_mask;
            if rc.bit(&mut self.is_match[state][pos_state]) == 0 {
                let prev = if out.len() > base { out[out.len() - 1] as usize } else { 0 };
                let at = (((pos & lp_mask) << self.lc) + (prev >> (8 - self.lc))) * 0x300;
                let probs = &mut self.lit[at..at + 0x300];
                let mut symbol = 1usize;
                if state >= 7 {
                    let mut match_byte = out[out.len() - rep0 as usize - 1] as usize;
                    while symbol < 0x100 {
                        let match_bit = (match_byte >> 7) & 1;
                        match_byte <<= 1;
                        let bit = rc.bit(&mut probs[((1 + match_bit) << 8) + symbol]) as usize;
                        symbol = (symbol << 1) | bit;
                        if match_bit != bit {
                            break;
                        }
                    }
                }
                while symbol < 0x100 {
                    symbol = (symbol << 1) | rc.bit(&mut probs[symbol]) as usize;
                }
                out.push(symbol as u8);
                state = if state < 4 { 0 } else if state < 10 { state - 3 } else { state - 6 };
                continue;
            }
            let len;
            if rc.bit(&mut self.is_rep[state]) != 0 {
                if out.len() == base {
                    return Err(XzError("repeat with no history"));
                }
                if rc.bit(&mut self.is_rep_g0[state]) == 0 {
                    if rc.bit(&mut self.is_rep0_long[state][pos_state]) == 0 {
                        state = if state < 7 { 9 } else { 11 };
                        if rep0 as usize >= out.len() - base {
                            return Err(XzError("distance past the start"));
                        }
                        let b = out[out.len() - rep0 as usize - 1];
                        out.push(b);
                        continue;
                    }
                } else {
                    let dist;
                    if rc.bit(&mut self.is_rep_g1[state]) == 0 {
                        dist = rep1;
                    } else {
                        if rc.bit(&mut self.is_rep_g2[state]) == 0 {
                            dist = rep2;
                        } else {
                            dist = rep3;
                            rep3 = rep2;
                        }
                        rep2 = rep1;
                    }
                    rep1 = rep0;
                    rep0 = dist;
                }
                len = rc.length(&mut self.rep_len, pos_state) + 2;
                state = if state < 7 { 8 } else { 11 };
            } else {
                rep3 = rep2;
                rep2 = rep1;
                rep1 = rep0;
                let l = rc.length(&mut self.len, pos_state);
                len = l + 2;
                state = if state < 7 { 7 } else { 10 };
                let slot = rc.tree(&mut self.slot[l.min(3) as usize], 6);
                if slot < 4 {
                    rep0 = slot;
                } else {
                    let direct = (slot >> 1) - 1;
                    let mut dist = (2 | (slot & 1)) << direct;
                    if slot < 14 {
                        dist += rc.reverse(&mut self.special, (dist - slot) as usize, direct);
                    } else {
                        dist = dist.wrapping_add(rc.direct(direct - 4) << 4);
                        dist = dist.wrapping_add(rc.reverse(&mut self.align, 0, 4));
                    }
                    rep0 = dist;
                }
            }
            let (dist, len) = (rep0 as usize + 1, len as usize);
            if dist > out.len() - base {
                return Err(XzError("distance past the start"));
            }
            if out.len() + len > end {
                return Err(XzError("match past the chunk"));
            }
            copy_match(out, dist, len);
        }
        rc.normalize();
        if rc.at != src.len() || rc.code != 0 {
            return Err(XzError("invalid range coder termination"));
        }
        self.state = state;
        self.reps = [rep0, rep1, rep2, rep3];
        Ok(())
    }
}

/// Input a symbol can take at most: it has 48 bits at most (match, repeat, 10 of the length, 6 of the slot, 26 direct,
/// 4 of the alignment), and each asks for one byte at most.
const SYMBOL_IN: usize = 64;
/// Output a symbol can write at most, with what a copy in steps of 16 writes past its end: 273 + 15.
const SYMBOL_OUT: usize = 320;

impl Lzma {
    /// The bulk of a chunk: what [`Lzma::decode`] does, without a check for each byte. It stops where a symbol might
    /// need more input or room than the chunk has left, and leaves the rest to the caller. The bits of literals, lengths
    /// and distances are as good as random, so they are taken without branches; a wrong guess costs more than a bit.
    #[inline(never)]
    fn quick(&mut self, rc: &mut Rc, out: &mut Vec<u8>, base: usize, end: usize) -> R<()> {
        use std::hint::select_unpredictable as pick;
        let [mut rep0, mut rep1, mut rep2, mut rep3] = self.reps;
        let mut state = self.state;
        if rc.src.len() < rc.at + SYMBOL_IN || end - out.len() < SYMBOL_OUT || out.capacity() < end || state >= STATES {
            return Ok(());
        }
        let (lc, pb_mask, lp_mask) = (self.lc, (1usize << self.pb) - 1, (1usize << self.lp) - 1);
        assert!(lc <= 8 && pb_mask < 16 && self.lit.len() >= (lp_mask + 1) * (0x300 << lc));
        let lit = self.lit.as_mut_ptr();
        let (mut range, mut code) = (rc.range, rc.code);
        // SAFETY: input: a turn begins only while SYMBOL_IN bytes are left, and takes fewer. Output: a turn begins only
        // while SYMBOL_OUT bytes are left before `end`, which is within the capacity, and writes fewer. Matches: each
        // distance is checked against the bytes since `base` before it is used, and a literal after a match uses the
        // distance of that match, or of one in an earlier chunk: `out` only grows. Tables: a tree's index has as many bits as its table;
        // `state` is below STATES; the literal table's size is checked above.
        unsafe {
            let whole_out = out.as_mut_ptr();
            let first = whole_out.add(base);
            let mut op = whole_out.add(out.len());
            let op_last = whole_out.add(end - SYMBOL_OUT);
            let mut ip = rc.src.as_ptr().add(rc.at);
            let ip_last = rc.src.as_ptr().add(rc.src.len() - SYMBOL_IN);
            let mut fault = false;

            macro_rules! normalize {
                () => {
                    if range < 1 << 24 {
                        range <<= 8;
                        code = (code << 8) | *ip as u32;
                        ip = ip.add(1);
                    }
                };
            }
            // the bits of a state
            macro_rules! of_state {
                ($t:ident) => { (&raw mut self.$t).cast::<u16>().add(state) };
                ($t:ident, $pos_state:expr) => { (&raw mut self.$t).cast::<u16>().add(state * 16 + $pos_state) };
            }
            // a bit that decides what follows: with a branch
            macro_rules! branch {
                ($p:expr) => {{
                    let p: *mut u16 = $p;
                    normalize!();
                    let v = *p as u32;
                    let bound = (range >> 11) * v;
                    if code < bound {
                        range = bound;
                        *p = (v + ((2048 - v) >> 5)) as u16;
                        false
                    } else {
                        range -= bound;
                        code -= bound;
                        *p = (v - (v >> 5)) as u16;
                        true
                    }
                }};
            }
            // a bit that is only a value: without one
            macro_rules! value {
                ($p:expr) => {{
                    let p: *mut u16 = $p;
                    let v = *p as u32;
                    value!(p, v)
                }};
                ($p:expr, $v:expr) => {{
                    let v: u32 = $v;
                    normalize!();
                    let bound = (range >> 11) * v;
                    let one = code >= bound;
                    range = pick(one, range.wrapping_sub(bound), bound);
                    code = pick(one, code.wrapping_sub(bound), code);
                    // one: v - (v >> 5); zero: v + ((2048 - v) >> 5)
                    let step = pick(one, v, v.wrapping_sub(2048 - 31)) as i32 >> 5;
                    *$p = v.wrapping_sub(step as u32) as u16;
                    one
                }};
            }
            // the bits of a tree, highest first: both probabilities that may come next are read before the bit is known
            macro_rules! tree {
                ($p:expr, $($bit:literal)+) => {{
                    let t: *mut u16 = $p;
                    let mut m = 1usize;
                    let mut v = *t.add(1) as u32;
                    $(
                        let _ = $bit;
                        let next = t.add(m << 1);
                        let (v0, v1) = (*next as u32, *next.add(1) as u32);
                        let one = value!(t.add(m), v);
                        v = pick(one, v1, v0);
                        m = (m << 1) + one as usize;
                    )+
                    let one = value!(t.add(m), v);
                    (m << 1) + one as usize
                }};
            }
            macro_rules! length {
                ($l:expr, $pos_state:expr) => {{
                    let l: *mut Len = $l;
                    if !branch!(&raw mut (*l).choice) {
                        tree!((&raw mut (*l).low[$pos_state]).cast::<u16>(), 0 1) - 8
                    } else if !branch!(&raw mut (*l).choice2) {
                        tree!((&raw mut (*l).mid[$pos_state]).cast::<u16>(), 0 1)
                    } else {
                        tree!((&raw mut (*l).high).cast::<u16>(), 0 1 2 3 4 5 6) - 256 + 16
                    }
                }};
            }

            while op <= op_last && ip <= ip_last {
                let pos = op.offset_from(first) as usize;
                let pos_state = pos & pb_mask;
                if !branch!(of_state!(is_match, pos_state)) {
                    let prev = if pos != 0 { *op.sub(1) as usize } else { 0 };
                    let probs = lit.add((((pos & lp_mask) << lc) + (prev >> (8 - lc))) * 0x300);
                    let symbol = if state < 7 {
                        state = state.saturating_sub(3);
                        tree!(probs, 0 1 2 3 4 5 6)
                    } else {
                        state -= if state < 10 { 3 } else { 6 };
                        // the byte at the last distance leads as long as it was right
                        let mut lead = (*op.sub(rep0 as usize + 1) as usize) << 1;
                        let (mut offs, mut of_lead, mut m) = (0x100usize, lead & 0x100, 1usize);
                        let mut at = probs.add(0x100 + of_lead + 1);
                        let mut v = *at as u32;
                        macro_rules! led {
                            ($($bit:literal)+) => {$(
                                let _ = $bit;
                                lead <<= 1;
                                let (offs0, offs1) = (offs ^ of_lead, of_lead);
                                let (lead0, lead1) = (lead & offs0, lead & offs1);
                                let (at0, at1) = (probs.add(offs0 + lead0 + (m << 1)), probs.add(offs1 + lead1 + (m << 1) + 1));
                                let (v0, v1) = (*at0 as u32, *at1 as u32);
                                let one = value!(at, v);
                                offs = pick(one, offs1, offs0);
                                of_lead = pick(one, lead1, lead0);
                                at = pick(one, at1, at0);
                                v = pick(one, v1, v0);
                                m = (m << 1) + one as usize;
                            )+};
                        }
                        led!(0 1 2 3 4 5 6);
                        let _ = (offs, of_lead);
                        let one = value!(at, v);
                        (m << 1) + one as usize
                    };
                    *op = symbol as u8;
                    op = op.add(1);
                    continue;
                }
                let len;
                if branch!(of_state!(is_rep)) {
                    if !branch!(of_state!(is_rep_g0)) {
                        if !branch!(of_state!(is_rep0_long, pos_state)) {
                            if rep0 as usize >= pos {
                                fault = true;
                                break;
                            }
                            state = if state < 7 { 9 } else { 11 };
                            *op = *op.sub(rep0 as usize + 1);
                            op = op.add(1);
                            continue;
                        }
                    } else {
                        let dist;
                        if !branch!(of_state!(is_rep_g1)) {
                            dist = rep1;
                        } else {
                            if !branch!(of_state!(is_rep_g2)) {
                                dist = rep2;
                            } else {
                                dist = rep3;
                                rep3 = rep2;
                            }
                            rep2 = rep1;
                        }
                        rep1 = rep0;
                        rep0 = dist;
                    }
                    len = length!(&raw mut self.rep_len, pos_state) + 2;
                    state = if state < 7 { 8 } else { 11 };
                } else {
                    rep3 = rep2;
                    rep2 = rep1;
                    rep1 = rep0;
                    let l = length!(&raw mut self.len, pos_state);
                    len = l + 2;
                    state = if state < 7 { 7 } else { 10 };
                    let slot = tree!((&raw mut self.slot[l.min(3)]).cast::<u16>(), 0 1 2 3 4) as u32 - 64;
                    if slot < 4 {
                        rep0 = slot;
                    } else {
                        let direct = (slot >> 1) - 1;
                        let mut dist = (2 | (slot & 1)) << direct;
                        if slot < 14 {
                            let t = (&raw mut self.special).cast::<u16>().add((dist - slot) as usize);
                            let mut m = 1usize;
                            for i in 0..direct {
                                let bit = value!(t.add(m - 1));
                                m = (m << 1) + bit as usize;
                                dist += (bit as u32) << i;
                            }
                        } else {
                            let mut v = 0u32;
                            for _ in 0..direct - 4 {
                                normalize!();
                                range >>= 1;
                                code = code.wrapping_sub(range);
                                let t = 0u32.wrapping_sub(code >> 31);
                                code = code.wrapping_add(range & t);
                                v = (v << 1).wrapping_add(t.wrapping_add(1));
                            }
                            dist = dist.wrapping_add(v << 4);
                            let t = (&raw mut self.align).cast::<u16>();
                            let mut m = 1usize;
                            for i in 0..4 {
                                let bit = value!(t.add(m - 1));
                                m = (m << 1) + bit as usize;
                                dist = dist.wrapping_add((bit as u32) << i);
                            }
                        }
                        rep0 = dist;
                    }
                }
                if rep0 as usize >= pos {
                    fault = true;
                    break;
                }
                let dist = rep0 as usize + 1;
                let stop = op.add(len);
                if dist >= 16 {
                    let mut from = op.sub(dist).cast_const();
                    loop {
                        std::ptr::copy_nonoverlapping(from, op, 16);
                        op = op.add(16);
                        from = from.add(16);
                        if op >= stop { break; }
                    }
                } else if dist == 1 {
                    std::ptr::write_bytes(op, *op.sub(1), len);
                } else {
                    // the pattern byte by byte until a whole number of it is 16 bytes or more, then in steps
                    let whole = dist * 16usize.div_ceil(dist);
                    let from = op.sub(dist);
                    let alone = len.min(whole - dist);
                    for i in 0..alone {
                        *op.add(i) = *from.add(i);
                    }
                    op = op.add(alone);
                    while op < stop {
                        std::ptr::copy_nonoverlapping(op.sub(whole), op, 16);
                        op = op.add(16);
                    }
                }
                op = stop;
            }
            rc.at = ip.offset_from(rc.src.as_ptr()) as usize;
            out.set_len(op.offset_from(whole_out) as usize);
            if fault {
                return Err(XzError("distance past the start"));
            }
        }
        (rc.range, rc.code) = (range, code);
        self.state = state;
        self.reps = [rep0, rep1, rep2, rep3];
        Ok(())
    }
}

/// The caller checked the dictionary and the remaining chunk length. For overlapping
/// copies, every completed copy extends the pattern available at its original start.
#[inline]
fn copy_match(out: &mut Vec<u8>, dist: usize, len: usize) {
    let from = out.len() - dist;
    if dist >= len {
        out.extend_from_within(from..from + len);
    } else if dist == 1 {
        out.resize(out.len() + len, out[from]);
    } else {
        let mut left = len;
        while left != 0 {
            let n = left.min(out.len() - from);
            out.extend_from_within(from..from + n);
            left -= n;
        }
    }
}

#[cfg(test)]
#[path = "xz_tests.rs"]
mod made;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_decode_requires_the_exact_size_and_hints_still_allow_growth() {
        // Python lzma.compress(b'abc', preset=3, check=lzma.CHECK_NONE), a raw chunk.
        let src = [
            253, 55, 122, 88, 90, 0, 0, 0, 255, 18, 217, 65, 2, 0, 33, 1, 20, 0, 0, 0, 255, 231,
            236, 9, 1, 0, 2, 97, 98, 99, 0, 0, 0, 1, 19, 3, 3, 165, 96, 216, 6, 114, 158, 122, 1,
            0, 0, 0, 0, 0, 89, 90,
        ];
        assert_eq!(decode(&src, 0).unwrap(), b"abc");
        assert_eq!(decode(&src, 10).unwrap(), b"abc");
        assert_eq!(decode_bounded(&src, 3).unwrap(), b"abc");
        assert_eq!(decode_bounded(&src, 2), Err(XzError("chunk exceeds output limit")));
        assert_eq!(decode_bounded(&src, 4), Err(XzError("decoded stream shorter than expected")));
        assert!(decode_bounded(&src, usize::MAX).is_err());
    }

    #[test]
    fn oversized_chunks_are_rejected_before_appending_or_starting_the_decoder() {
        let mut out = vec![9];
        // The first raw chunk fits, the next would overrun by one byte.
        let raw = [1, 0, 0, 8, 2, 0, 1, 7, 6, 0];
        assert_eq!(lzma2(&raw, &mut out, 3), Err(XzError("chunk exceeds output limit")));
        assert_eq!(out, [9, 8]);
        // A fresh block starts with a dictionary reset and declares two output
        // bytes. Even a truncated header must hit the bound before LZMA setup.
        assert_eq!(lzma2(&[0xe0, 0, 1], &mut out, 3), Err(XzError("chunk exceeds output limit")));
        assert_eq!(out, [9, 8]);
    }

    #[test]
    fn oversized_property_lengths_do_not_wrap_into_the_header() {
        let mut src = vec![0xfd, b'7', b'z', b'X', b'Z', 0, 0, 0, 0, 0, 0, 0];
        src.extend([3, 0, 0x21, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f, 0, 0, 0, 0]);
        assert_eq!(decode_bounded(&src, 0), Err(XzError("bad block header")));
    }

    #[test]
    fn a_decoded_prefix_does_not_prove_the_stream_is_complete() {
        // Python lzma.compress(b'A' * 64, preset=3, check=lzma.CHECK_NONE).
        let src = [
            253, 55, 122, 88, 90, 0, 0, 0, 255, 18, 217, 65, 2, 0, 33, 1, 20, 0, 0, 0, 255, 231,
            236, 9, 224, 0, 63, 0, 6, 93, 0, 32, 238, 86, 0, 0, 0, 0, 0, 0, 0, 1, 26, 64,
            96, 14, 119, 230, 6, 114, 158, 122, 1, 0, 0, 0, 0, 0, 89, 90,
        ];
        assert_eq!(decode(&src, 64).unwrap(), [b'A'; 64]);
        assert_eq!(decode_bounded(&src, 64).unwrap(), [b'A'; 64]);
        assert_eq!(decode_bounded(&src, 63), Err(XzError("chunk exceeds output limit")));
        assert!(decode_bounded(&src, 65).is_err());
        for end in 0..src.len() {
            assert!(decode(&src[..end], 64).is_err(), "end {end}");
        }
        let mut padded = src.to_vec();
        padded.extend([0; 8]);
        assert_eq!(decode(&padded, 64).unwrap(), [b'A'; 64]);
        for i in [36, src.len() - 8, src.len() - 4] {
            let mut broken = src;
            broken[i] ^= 1;
            assert!(decode(&broken, 64).is_err(), "changed {i}");
        }
    }

    #[test]
    fn a_dictionary_reset_forgets_the_previous_literal_context() {
        // An uncompressed byte followed by a new dictionary. The second
        // chunk is Python FORMAT_RAW LZMA2 of the repeated text below.
        let src = [
            0x01, 0x00, 0x00, 0xf0, 0xe0, 0x01, 0x3f, 0x00, 0x10, 0x5d, 0x00, 0x30, 0x98, 0x88,
            0x90, 0x7c, 0x14, 0xe6, 0x72, 0x39, 0x7f, 0x67, 0x75, 0x56, 0xeb, 0xf8, 0x00, 0x00,
        ];
        let mut out = vec![5];
        assert_eq!(lzma2(&src, &mut out, 322), Ok(src.len()));
        assert_eq!(out[..2], [5, 0xf0]);
        assert_eq!(out[2..], b"abc\0xyz\0".repeat(40));
    }

    #[test]
    fn repeated_matches_agree_with_bytewise_expansion() {
        let history: Vec<u8> = (0..320).map(|x| (x * 17 + x / 7) as u8).collect();
        for len in 2..=273 {
            for dist in 1..=history.len() {
                let mut expected = history.clone();
                let mut actual = history.clone();
                for _ in 0..len {
                    expected.push(expected[expected.len() - dist]);
                }
                copy_match(&mut actual, dist, len);
                assert_eq!(actual, expected, "length {len}, distance {dist}");
            }
        }
    }
}
