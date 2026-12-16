//! Where a bad pointer lives: the search a fault report makes of title memory (17 Dec 2026 review).
//!
//! A fault at address `A` read through a pointer `A - d` with a small `d` (a field offset). Something stored
//! that pointer: the search looks for qwords in `[A - 0x200, A]` in the memory it is fed, and keeps the hits most
//! likely to be the victim with the memory around each. What the neighbourhood shows names the writer: a run of
//! records every 0x20 bytes is an array writer, one odd word among good pointers is a single stray store.
//!
//! The crashes this is for have a 32-bit 0 or 1 over the low half of a pointer whose high half survived
//! (`0x78_00000001`, `0x1_00000000` from an image pointer). So a hit ranks higher the more of its neighbours
//! are pointers, and higher if its high half is the fault address's own: zero-extended `0xffffffff`s, which also
//! lie under `0x1_00000000`, sink to the bottom.
//!
//! Pure: the system layer feeds it memory (resident pages only, read with a call that cannot fault) and prints
//! what [`Scan::best`] returns.

use std::collections::BTreeMap;

/// How far below the fault address a pointer can be: the largest field offset looked for.
pub const BACK: u64 = 0x200;
/// Qwords of context kept on each side of a hit (0x100 bytes).
pub const AROUND: usize = 32;
/// Neighbours on each side that are judged for being pointers.
const JUDGED: usize = 8;

/// Whether `v` could be a pointer of the title: above the first 4 GiB and 64 KiB, below the title's address
/// space's end. `0x1_00000000` and `0x1_00000001` themselves are not.
pub fn pointer_like(v: u64) -> bool {
    (0x1_0001_0000..0x80_0000_0000).contains(&v)
}

/// A qword in the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    /// Where it is (the address the memory was fed under).
    pub at: u64,
    pub value: u64,
    /// How many of the 16 qwords around it are pointers.
    pub pointers_near: u32,
    /// Whether its high half is the fault address's.
    pub same_high: bool,
    /// Up to [`AROUND`] qwords before it, itself, and up to [`AROUND`] after, with the address of the first.
    pub context_at: u64,
    pub context: Vec<u64>,
}

impl Hit {
    fn rank(&self) -> (u32, bool) {
        (self.pointers_near, self.same_high)
    }

    /// The context as hex words, the hit between `>` and `<`.
    pub fn words(&self) -> String {
        let mine = ((self.at - self.context_at) / 8) as usize;
        self.context
            .iter()
            .enumerate()
            .map(|(i, w)| if i == mine { format!(">{w:x}<") } else { format!("{w:x}") })
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// What the neighbourhood looks like, for the line's start: the stride at which words of the damage's shape
    /// (a low half of 0 or 1 under a high half that is not 0) repeat, if they do: an array writer's records.
    pub fn stride(&self) -> Option<u64> {
        let mine = ((self.at - self.context_at) / 8) as usize;
        let small = |w: u64| (w & 0xffff_ffff) <= 1 && w >> 32 != 0;
        if !small(self.value) {
            return None;
        }
        // The same shape 1, 2, 4 or 8 qwords away on at least two more places in a row.
        [1usize, 2, 4, 8].into_iter().find_map(|step| {
            let run = (1..=3)
                .take_while(|k| self.context.get(mine + k * step).is_some_and(|&w| small(w)))
                .count()
                + (1..=3)
                    .take_while(|k| mine.checked_sub(k * step).and_then(|i| self.context.get(i)).is_some_and(|&w| small(w)))
                    .count();
            (run >= 2).then_some(step as u64 * 8)
        })
    }
}

/// A search for the qwords in `[fault - BACK, fault]`.
pub struct Scan {
    lo: u64,
    hi: u64,
    keep: usize,
    /// The best hits so far, unordered; trimmed to `keep` when twice that many are held.
    hits: Vec<Hit>,
    /// Every hit, by value.
    pub by_value: BTreeMap<u64, u64>,
    /// Bytes fed.
    pub scanned: u64,
}

impl Scan {
    /// For a fault at `fault`, keeping the `keep` best hits.
    pub fn new(fault: u64, keep: usize) -> Scan {
        Scan { lo: fault.saturating_sub(BACK), hi: fault, keep: keep.max(1), hits: Vec::new(), by_value: BTreeMap::new(), scanned: 0 }
    }

    /// Searches `bytes`, which are the memory at `at` (a multiple of 8; a tail shorter than a qword is left).
    pub fn feed(&mut self, at: u64, bytes: &[u8]) {
        self.feed_window(at, bytes, 0, bytes.len());
    }

    /// As [`Self::feed`], searching only `bytes[from..to]` (multiples of 8): what lies before and after is context
    /// for the hits at the window's ends, searched by the feeds before and after this one.
    pub fn feed_window(&mut self, at: u64, bytes: &[u8], from: usize, to: usize) {
        let n = bytes.len() / 8;
        let (first, last) = (from / 8, (to / 8).min(n));
        self.scanned += (last.saturating_sub(first) * 8) as u64;
        let word = |i: usize| u64::from_le_bytes(bytes[i * 8..i * 8 + 8].try_into().expect("8 bytes"));
        let span = self.hi - self.lo;
        for i in first..last {
            let v = word(i);
            if v.wrapping_sub(self.lo) > span {
                continue;
            }
            *self.by_value.entry(v).or_default() += 1;
            let near = (i.saturating_sub(JUDGED)..(i + JUDGED + 1).min(n)).filter(|&k| k != i && pointer_like(word(k))).count() as u32;
            let first = i.saturating_sub(AROUND);
            self.hits.push(Hit {
                at: at + i as u64 * 8,
                value: v,
                pointers_near: near,
                same_high: v >> 32 == self.hi >> 32,
                context_at: at + first as u64 * 8,
                context: (first..(i + AROUND + 1).min(n)).map(word).collect(),
            });
            if self.hits.len() >= self.keep * 2 {
                self.trim();
            }
        }
    }

    fn trim(&mut self) {
        // Best first; among equals the lowest address, so the result does not depend on the order fed.
        self.hits.sort_by(|a, b| b.rank().cmp(&a.rank()).then(a.at.cmp(&b.at)));
        self.hits.truncate(self.keep);
    }

    /// How many qwords were in the window.
    pub fn total(&self) -> u64 {
        self.by_value.values().sum()
    }

    /// The hits kept, best first.
    pub fn best(mut self) -> Vec<Hit> {
        self.trim();
        self.hits
    }

    /// One line: how much was searched, how many hits, and the values with their counts (the 12 most frequent).
    pub fn summary(&self) -> String {
        let mut values: Vec<(u64, u64)> = self.by_value.iter().map(|(v, n)| (*v, *n)).collect();
        values.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        let shown: Vec<String> = values.iter().take(12).map(|(v, n)| format!("{v:#x} x{n}")).collect();
        format!(
            "{} qwords in [{:#x}, {:#x}] in {} MiB searched; {} distinct values{}{}",
            self.total(),
            self.lo,
            self.hi,
            self.scanned >> 20,
            values.len(),
            if shown.is_empty() { "" } else { ": " },
            shown.join(", "),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(words: &[u64]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    #[test]
    fn the_victim_among_pointers_ranks_above_zero_extended_minus_ones() {
        // A fault at 0x1_00000000 (an image pointer whose low half was zeroed, read at +0).
        let mut scan = Scan::new(0x1_0000_0000, 4);
        // A page of plain data: u32 -1 fields, which are qwords in the window too.
        let mut noise = vec![0u64; 512];
        for i in (0..512).step_by(7) {
            noise[i] = 0xffff_ffff;
        }
        scan.feed(0x7800_0000_0000, &bytes(&noise));
        // An object table: pointers, one of them with its low half gone.
        let mut table: Vec<u64> = (0..64).map(|i| 0x1_4612_3400 + i * 0x40).collect();
        table[20] = 0x1_0000_0000;
        scan.feed(0x7822_0001_0000, &bytes(&table));
        assert_eq!(scan.total(), 74 + 1);
        assert!(scan.summary().starts_with("75 qwords in [0xfffffe00, 0x100000000] in 0 MiB searched; 2 distinct values: 0xffffffff x74, 0x100000000 x1"), "{}", scan.summary());
        let best = scan.best();
        assert_eq!(best.len(), 4);
        let v = &best[0];
        assert_eq!((v.at, v.value, v.pointers_near, v.same_high), (0x7822_0001_0000 + 20 * 8, 0x1_0000_0000, 16, true));
        // 0x100 bytes on each side, where there is memory: 20 qwords before it here.
        assert_eq!((v.context_at, v.context.len()), (0x7822_0001_0000, 20 + 1 + 32));
        assert!(v.words().contains(" 1461238c0 >100000000< 146123940 "), "{}", v.words());
        assert_eq!(v.stride(), None);
        // The rest are the -1s, none among pointers.
        assert!(best[1..].iter().all(|h| h.value == 0xffff_ffff && h.pointers_near == 0 && !h.same_high));
    }

    #[test]
    fn a_field_offset_below_the_fault_address_is_found_and_an_array_writers_stride_named() {
        // A fault at 0x78_0000004a: [p + 0x49] with p = 0x78_00000001.
        let mut scan = Scan::new(0x78_0000_004a, 8);
        // Records of 0x20 bytes whose first qword a writer set to {1, 0x78}: every fourth qword.
        let mut mem: Vec<u64> = (0..96).map(|i| 0x78_2c34_4000 + i * 8).collect();
        for i in (16..48).step_by(4) {
            mem[i] = 0x78_0000_0001;
        }
        // And values outside the window: just above the fault address, and more than 0x200 below it.
        mem[60] = 0x78_0000_004b;
        mem[61] = 0x77_ffff_fe49;
        scan.feed(0x7830_0000_0000, &bytes(&mem));
        assert_eq!(scan.total(), 8);
        let best = scan.best();
        assert!(best.iter().all(|h| h.value == 0x78_0000_0001 && h.same_high));
        assert_eq!(best[0].stride(), Some(0x20));
        // Lowest address first among equals.
        assert!(best.windows(2).all(|w| w[0].rank() > w[1].rank() || w[0].at < w[1].at));
    }

    #[test]
    fn only_the_best_are_kept_however_the_memory_is_cut() {
        let fault = 0x70_0000_004b;
        let words: Vec<u64> = (0..4096u64).map(|i| if i % 5 == 0 { 0x70_0000_0001 } else if i % 3 == 0 { 0x7012_3456_7000 + i } else { i }).collect();
        let whole = {
            let mut s = Scan::new(fault, 6);
            s.feed(0x1000, &bytes(&words));
            (s.total(), s.best())
        };
        // Fed in chunks that are multiples of the context's reach apart, the counts agree and so do the ranks.
        let mut s = Scan::new(fault, 6);
        for (k, chunk) in words.chunks(1024).enumerate() {
            s.feed(0x1000 + k as u64 * 1024 * 8, &bytes(chunk));
        }
        assert_eq!(s.total(), whole.0);
        let cut = s.best();
        assert_eq!(cut.len(), 6);
        assert_eq!(cut.iter().map(Hit::rank).collect::<Vec<_>>(), whole.1.iter().map(Hit::rank).collect::<Vec<_>>());
        // Fed in chunks with the memory around each as context only, the hits are the whole feed's, context and
        // all: a hit at a chunk's first word still has its 0x100 bytes before.
        let mut s = Scan::new(fault, 6);
        let all = bytes(&words);
        for k in 0..4usize {
            let (from, to) = (k * 8192, (k + 1) * 8192);
            let (lead, tail) = (from.saturating_sub(AROUND * 8), (to + AROUND * 8).min(all.len()));
            s.feed_window(0x1000 + lead as u64, &all[lead..tail], from - lead, to - lead);
        }
        assert_eq!((s.total(), s.scanned), (whole.0, all.len() as u64));
        assert_eq!(s.best(), whole.1);
        assert!(!pointer_like(0x1_0000_0000) && !pointer_like(0x1_0000_0001) && pointer_like(0x1_4000_1000) && pointer_like(0x78_2c34_4000));
    }
}
