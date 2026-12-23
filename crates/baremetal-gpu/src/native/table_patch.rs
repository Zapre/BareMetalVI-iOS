//! A page table over runs patched from the last one (M1's PR2): only the 256 MiB regions whose
//! words can differ are walked again, the rest are copied.
//!
//! A page table over runs ([`addr::build_regions_skipping`]) is made of the GPU's mappings, each
//! pool's runs, the view pairs, the heap's first pair (`first`) and `keep_blocks`. Its walk goes
//! through the pages in title order (the mappings are by address), so a region's words depend on
//! the mappings over it, the runs those reach and the pairs of those runs, and a region gets the
//! next block number at its first page. So when, against the table of the last build:
//! - only mappings in some regions differ (title ranges of a mapping in one list and not in the
//!   other), and runs over some pool pages (a run in one list and not in the other, mapped to the
//!   title ranges that show those pages, a title page to each side),
//! - every pair slot that changed outside the walks (freed with its run, or taken by another heap's
//!   table) is named in those regions only,
//! - and the same regions get a block (else the block numbers after the first that differs move),
//!
//! the regions with a change are walked again and the others keep their words: the same words, and
//! the same pairs made in the same order, as the whole table's walk (new runs only reach changed
//! regions). Otherwise the table is built whole. A phone's rebuild walked every region for a change
//! in a few (cpu-frame on launch 1797690541: 11-70 builds a frame of 3-5 ms, real runs changes).
//!
//! `BAREMETAL_MEMORY_TABLE_FAST=...-patch` patches; `...-patch-verify` also builds whole, uses that
//! and says the first patch that differs. The proof on the PC: `pool_replay`'s
//! `a_patched_page_table_is_the_whole_ones` over phone traces.

use super::addr::{self, BLOCK, LEVEL_1, Mapping, PAGE, Pairs, pair_index};
use super::regions::ByPage;
use std::collections::HashMap;
use std::rc::Rc;

/// Tables kept to patch from, one per heap (its `first`), the oldest going first.
const KEPT: usize = 4;

/// What `BAREMETAL_MEMORY_TABLE_FAST` says of patching: a value that ends in `-patch` patches,
/// one in `-patch-verify` also builds whole and uses that; the rest of the value is as before
/// ([`Mode::base`], `runs_table`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Off,
    On,
    Verify,
}

impl Mode {
    pub fn of(value: &str) -> Mode {
        let v = value.trim();
        if v.ends_with("-patch-verify") {
            Mode::Verify
        } else if v.ends_with("-patch") {
            Mode::On
        } else {
            Mode::Off
        }
    }

    /// From the switch, read once.
    pub fn now() -> Mode {
        static MODE: std::sync::OnceLock<Mode> = std::sync::OnceLock::new();
        *MODE.get_or_init(|| Mode::of(&baremetal_core::switches::MEMORY_TABLE_FAST.value()))
    }

    /// The switch's value without its patch part: what the rest of the host reads it as.
    pub fn base(value: &str) -> &str {
        let v = value.trim();
        v.strip_suffix("-patch-verify").or_else(|| v.strip_suffix("-patch")).unwrap_or(v)
    }
}

/// What the patcher did so far.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Tables patched, and built whole (none to patch from, or one that could not be patched).
    pub patched: u64,
    pub whole: u64,
    /// Of the patched: regions walked again, and regions with a block.
    pub walked: u64,
    pub regions: u64,
    /// `-patch-verify`: patches that differed from the whole table.
    pub differed: u64,
    /// Tables built whole, by why ([`WHY`]).
    pub why: [u64; 5],
    /// Regions walked only because a pair slot that changed outside the walks is named there
    /// (the guard; the runs' and mappings' changes cover them when the host frees a pair only
    /// with its run).
    pub guarded: u64,
}

/// Why a table was built whole ([`Counts::why`]).
pub const WHY: [&str; 5] = [
    "no table of the heap's yet",
    "keep_blocks changed, or the pairs were all taken",
    "the pairs' changes since are too many to say",
    "a region gets a block it had not",
    "a region loses its block",
];

/// The identity of one complete table and the last successful edit to each
/// numbered block. A patch can neither change the directory nor block zero.
/// Replacing a complete table starts a different identity, even at equal length.
#[derive(Default)]
pub(crate) struct History {
    family: Rc<()>,
    age: u64,
    changed: Vec<u64>,
}

/// A table last known equal to the patcher's words at this age. Retaining
/// the family avoids accidentally accepting the identity of a later allocation.
#[derive(Clone)]
pub(crate) struct Token(Rc<()>, u64);

impl History {
    fn reset(&mut self) {
        *self = Self::default();
    }

    fn next(&mut self, blocks: usize) {
        if let Some(age) = self.age.checked_add(1) {
            self.age = age;
        } else {
            self.reset();
        }
        self.changed.resize(blocks, 0);
    }

    fn mark(&mut self, block: usize) {
        self.changed[block] = self.age;
    }

    pub(crate) fn token(&self) -> Token {
        Token(self.family.clone(), self.age)
    }

    /// All words potentially changed since the buffer's own publication.
    /// Unknown identity, age or extent requires a full check or full copy.
    pub(crate) fn ranges(&self, token: Option<&Token>, len: usize, mut emit: impl FnMut(std::ops::Range<usize>)) {
        let Some(Token(family, at)) = token else { return emit(0..len) };
        if !Rc::ptr_eq(&self.family, family) || *at > self.age || LEVEL_1 + self.changed.len() * BLOCK != len {
            return emit(0..len);
        }
        let mut i = 1;
        while i < self.changed.len() {
            if self.changed[i] <= *at {
                i += 1;
                continue;
            }
            let first = i;
            i += 1;
            while i < self.changed.len() && self.changed[i] > *at {
                i += 1;
            }
            emit(LEVEL_1 + first * BLOCK..LEVEL_1 + i * BLOCK);
        }
    }
}

/// A table built, with what it was built from.
#[derive(Default)]
struct Built {
    first: u32,
    keep_blocks: bool,
    words: Vec<u32>,
    tracker: History,
    /// By block number: the pairs its entries name (1-based, in order, each once).
    named: Vec<Vec<u32>>,
    /// Immutable list from the filtered page view. The unfiltered mapping
    /// snapshot remains independent so the host can keep updating it in place.
    maps: Rc<Vec<Mapping>>,
    runs: Vec<(usize, Vec<(u64, u64)>)>,
    /// The pairs' epoch after it, and whether a new key found no pair then.
    epoch: u64,
    full: bool,
}

/// The tables to patch from, and the counts.
#[derive(Default)]
pub struct Patcher {
    kept: Vec<Built>,
    pub counts: Counts,
}

impl Patcher {
    /// The words [`addr::build_regions_skipping`] makes of `maps` and the runs of `by_page`,
    /// patched from the last table of the heap whose pairs start at `first` where that gives the
    /// same words. With `verify`, the whole table too: its words are the ones returned.
    pub fn build(&mut self, maps: &Rc<Vec<Mapping>>, by_page: &ByPage<'_>, pairs: &mut Pairs, first: u32, keep_blocks: bool, verify: bool) -> &[u32] {
        self.build_tracked(maps, by_page, pairs, first, keep_blocks, verify).0
    }

    pub(crate) fn build_tracked(
        &mut self, maps: &Rc<Vec<Mapping>>, by_page: &ByPage<'_>, pairs: &mut Pairs,
        first: u32, keep_blocks: bool, verify: bool,
    ) -> (&[u32], &History) {
        let find = |pool: usize, at: u64| by_page.find(pool, at);
        let next = |pool: usize, at: u64| by_page.next_start(pool, at);
        let at = self.kept.iter().position(|b| b.first == first);
        let patched = match at {
            None => Err(0),
            Some(i) => {
                let b = &mut self.kept[i];
                if b.keep_blocks != keep_blocks || b.full { Err(1) } else { patch(b, maps, by_page, pairs, first, keep_blocks, &find, &next) }
            }
        };
        let i = at.unwrap_or_else(|| {
            if self.kept.len() >= KEPT {
                self.kept.remove(0);
            }
            self.kept.push(Built::default());
            self.kept.len() - 1
        });
        let c = &mut self.counts;
        let b = &mut self.kept[i];
        match patched {
            Ok((walked, regions, guarded)) => {
                c.patched += 1;
                c.walked += walked;
                c.regions += regions;
                c.guarded += guarded;
                if verify {
                    let whole = addr::build_regions_skipping(maps, pairs, first, keep_blocks, &find, &next);
                    if whole != b.words {
                        c.differed += 1;
                        let at = whole.iter().zip(&b.words).position(|(a, b)| a != b).unwrap_or(whole.len().min(b.words.len()));
                        static ONCE: std::sync::Once = std::sync::Once::new();
                        ONCE.call_once(|| {
                            tracing::warn!(word = at, whole = whole.len(), patched = b.words.len(), "BAREMETAL_MEMORY_TABLE_FAST=...-patch-verify: a patched page table differs from the whole one; the whole one is used (first time)");
                        });
                        b.tracker.reset();
                        b.words = whole;
                        b.named = named_by_block(&b.words, first);
                    }
                }
            }
            Err(why) => {
                b.tracker.reset();
                c.whole += 1;
                c.why[why] += 1;
                b.words = addr::build_regions_skipping(maps, pairs, first, keep_blocks, &find, &next);
                b.named = named_by_block(&b.words, first);
            }
        }
        (b.first, b.keep_blocks) = (first, keep_blocks);
        b.maps = Rc::clone(maps);
        b.runs.clear();
        b.runs.extend(by_page.runs().map(|(pool, runs)| (pool, runs.to_vec())));
        (b.epoch, b.full) = (pairs.epoch, pairs.full());
        self.say();
        (&self.kept[i].words, &self.kept[i].tracker)
    }

    /// One line every 30 s with tables built: patched and whole.
    fn say(&self) {
        static LAST: std::sync::Mutex<Option<(std::time::Instant, Counts)>> = std::sync::Mutex::new(None);
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let now = std::time::Instant::now();
        let Some((at, before)) = *last else {
            *last = Some((now, self.counts));
            return;
        };
        if now.duration_since(at) < std::time::Duration::from_secs(30) {
            return;
        }
        let c = self.counts;
        tracing::info!(
            patched = c.patched - before.patched,
            whole = c.whole - before.whole,
            walked = c.walked - before.walked,
            regions = c.regions - before.regions,
            differed = c.differed - before.differed,
            whole_why = ?std::array::from_fn::<u64, 5, _>(|i| c.why[i] - before.why[i]),
            "page tables over runs in the last 30 s: patched (regions walked again, of regions with a block) and built whole (BAREMETAL_MEMORY_TABLE_FAST=...-patch)"
        );
        *last = Some((now, c));
    }
}

/// 256 MiB regions, one bit each.
#[derive(Clone)]
struct Regions([u64; LEVEL_1 / 64], Vec<u64>);

impl Regions {
    fn new() -> Regions {
        Regions([0; LEVEL_1 / 64], Vec::new())
    }

    fn set(&mut self, l1: usize) {
        self.0[l1 / 64] |= 1 << (l1 % 64);
    }

    fn has(&self, l1: usize) -> bool {
        self.0[l1 / 64] >> (l1 % 64) & 1 != 0
    }

    /// The regions title bytes `[from, to)` reach (below 1 TiB, as the walk).
    fn span(&mut self, from: u64, to: u64) {
        let to = to.min(1 << 40);
        if from < to {
            if self.1.is_empty() { self.1.resize(LEVEL_1, 0); }
            let (a, z) = ((from >> 28) as usize, ((to - 1) >> 28) as usize);
            let lo = u64::MAX << ((from >> 22) & 63);
            let hi = u64::MAX >> (63 - (((to - 1) >> 22) & 63));
            for i in a..=z {
                self.set(i);
                self.1[i] |= (if i == a { lo } else { u64::MAX }) & (if i == z { hi } else { u64::MAX });
            }
        }
    }

    fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        (0..LEVEL_1).filter(|&l1| self.has(l1))
    }

    /// Dirty 4 MiB portions of each 256 MiB region. Coalesce neighbours
    /// across region boundaries and visit in ascending title address order.
    fn ranges(&self) -> Vec<(usize, usize)> {
        let mut out: Vec<(usize, usize)> = Vec::new();
        for l1 in self.iter() {
            let mut bits = self.1[l1];
            while bits != 0 {
                let a = bits.trailing_zeros() as usize;
                let z = a + (bits >> a).trailing_ones() as usize;
                let (lo, hi) = ((l1 * 64 + a) << 22, (l1 * 64 + z) << 22);
                match out.last_mut() {
                    Some(last) if last.1 == lo => last.1 = hi,
                    _ => out.push((lo, hi)),
                }
                bits = if z == 64 { 0 } else { bits & (u64::MAX << z) };
            }
        }
        out
    }

}

/// Mappings in one list and not in the other (both by address, none over another).
fn touch_changed_mappings(old: &[Mapping], maps: &[Mapping], touched: &mut Regions) {
    let (mut i, mut j) = (0, 0);
    while i < old.len() || j < maps.len() {
        match (old.get(i), maps.get(j)) {
            (Some(o), Some(n)) if o == n => (i, j) = (i + 1, j + 1),
            (Some(o), Some(n)) if o.at < n.at => {
                touched.span(o.at, o.at + o.len);
                i += 1;
            }
            (Some(o), Some(n)) if n.at < o.at => {
                touched.span(n.at, n.at + n.len);
                j += 1;
            }
            (Some(o), Some(n)) => {
                touched.span(o.at, o.at + o.len);
                touched.span(n.at, n.at + n.len);
                (i, j) = (i + 1, j + 1);
            }
            (Some(o), None) => {
                touched.span(o.at, o.at + o.len);
                i += 1;
            }
            (None, Some(n)) => {
                touched.span(n.at, n.at + n.len);
                j += 1;
            }
            (None, None) => break,
        }
    }
}

/// Patches `b`'s words in place: returns the regions walked again, those with a block, and those
/// walked for the guard alone; where it cannot be, why ([`WHY`]: the caller builds the table whole,
/// `b`'s words are lost).
#[allow(clippy::too_many_arguments)]
fn patch(
    b: &mut Built,
    maps: &Rc<Vec<Mapping>>,
    by_page: &ByPage<'_>,
    pairs: &mut Pairs,
    first: u32,
    keep_blocks: bool,
    find: &dyn Fn(usize, u64) -> Option<(u64, u64)>,
    next: &dyn Fn(usize, u64) -> Option<u64>,
) -> Result<(u64, u64, u64), usize> {
    let mut touched = Regions::new();
    b.tracker.next((b.words.len() - LEVEL_1) / BLOCK);
    // The same live snapshot proves only the mappings. Runs and pair slots
    // can still change independently while that snapshot remains current.
    if !Rc::ptr_eq(&b.maps, maps) {
        touch_changed_mappings(&b.maps, maps, &mut touched);
    }
    // Runs in one list and not in the other: the regions of every title page that shows them.
    let changed = changed_pool_pages(&b.runs, by_page);
    if !changed.is_empty() {
        for m in maps.iter() {
            if let Some((_, pages)) = changed.iter().find(|(pool, _)| *pool == m.pool) {
                touch_mapping(m, pages, &mut touched);
            }
        }
    }
    // Pair slots that changed outside this walk: an untouched block that names one is walked too.
    let mut changed_pairs = Vec::<u64>::new();
    for slot in pairs.changed_since(b.epoch).ok_or(2usize)? {
        let n = slot + 1;
        if changed_pairs.len() <= n / 64 {
            changed_pairs.resize(n / 64 + 1, 0);
        }
        changed_pairs[n / 64] |= 1 << (n % 64);
    }
    let mut guarded = 0;
    if !changed_pairs.is_empty() {
        let changed = |n: u32| changed_pairs.get(n as usize / 64).is_some_and(|bits| bits >> (n % 64) & 1 != 0);
        for l1 in 0..LEVEL_1 {
            let block = b.words[l1] as usize;
            if block != 0 && b.named.get(block).is_some_and(|named| named.iter().any(|&n| changed(n))) {
                if !touched.has(l1) { guarded += 1; }
                // A slot may be named far from the edit within the same block.
                touched.span((l1 as u64) << 28, ((l1 + 1) as u64) << 28);
            }
        }
    }
    let words = &mut b.words;
    let regions = words[..LEVEL_1].iter().filter(|&&w| w != 0).count() as u64;
    let walked = touched.iter().count() as u64;
    let empty = [pair_index(first, 0), 0];
    let mut claimed = Regions::new();
    for (lo, hi) in touched.ranges() {
        for i in (lo >> 28)..=((hi - 1) >> 28) {
            let block = words[i] as usize;
            if block != 0 {
                let a = lo.max(i << 28) - (i << 28);
                let z = hi.min((i + 1) << 28) - (i << 28);
                let at = LEVEL_1 + block * BLOCK;
                words[at + (a >> 15)..at + (z >> 15)].as_chunks_mut::<2>().0.fill(empty);
            }
        }
        let (lo, hi) = (lo as u64, hi as u64);
        let s = maps.partition_point(|m| m.at + m.len <= lo);
        let e = s + maps[s..].partition_point(|m| m.at < hi);
        let mut block = |words: &mut Vec<u32>, l1: usize| -> Option<usize> {
            // A region with no block that now gets one: the block numbers after it move.
            if words[l1] == 0 {
                return None;
            }
            claimed.set(l1);
            Some(LEVEL_1 + words[l1] as usize * BLOCK)
        };
        if !addr::walk_regions(&maps[s..e], pairs, first, keep_blocks, find, next, (lo, hi), words, &mut block) {
            return Err(3);
        }
    }
    // A region that had a block and was given none: the block numbers after it move too.
    for l1 in touched.iter().filter(|&i| words[i] != 0 && !claimed.has(i)) {
        // A previously claimed block may have lost all of its entries. A
        // surviving non-null page proves a claim outside the partial walk.
        let at = LEVEL_1 + words[l1] as usize * BLOCK;
        if words[at..at + BLOCK].iter().step_by(2).any(|&slot| slot != empty[0]) { continue; }
        if keep_blocks {
            // A whole mapped page survives even with no resident run. This
            // follows walk_regions' bounds. Adjacent mappings can only be
            // merged at page boundaries, never across a split page.
            let (lo, hi) = ((l1 as u64) << 28, ((l1 + 1) as u64) << 28);
            let first = maps.partition_point(|m| m.at + m.len <= lo);
            if maps[first..].iter().take_while(|m| m.at < hi).any(|m| {
                let start = m.at.next_multiple_of(PAGE).max(lo);
                start + PAGE <= m.at + m.len && m.offset + (start - m.at) + PAGE <= m.pool_len
            }) { continue; }
        }
        return Err(4);
    }
    for l1 in touched.iter() {
        let block = b.words[l1] as usize;
        if block != 0 {
            b.tracker.mark(block);
            b.named[block] = named_in(&b.words, block, first);
        }
    }
    Ok((walked, regions, guarded))
}

/// [`named_in`] for every block of `words`, by block number.
fn named_by_block(words: &[u32], first: u32) -> Vec<Vec<u32>> {
    (0..(words.len() - LEVEL_1) / BLOCK).map(|block| named_in(words, block, first)).collect()
}

/// The pairs block `block` of `words` names (1-based, in order, each once): a run's pages are
/// next to each other, so its pair comes in runs of the same entry.
fn named_in(words: &[u32], block: usize, first: u32) -> Vec<u32> {
    let mut named: Vec<u32> = Vec::new();
    let mut last = None;
    for &w in words[LEVEL_1 + block * BLOCK..][..BLOCK].iter().step_by(2) {
        if last == Some(w) {
            continue;
        }
        last = Some(w);
        if w > first && (w - first).is_multiple_of(2) {
            named.push((w - first) / 2);
        }
    }
    named.sort_unstable();
    named.dedup();
    named
}

/// The pool pages of runs in one list and not in the other: one bit a page,
/// by pool (the pools with a change only).
fn changed_pool_pages(old: &[(usize, Vec<(u64, u64)>)], by_page: &ByPage<'_>) -> Vec<(usize, Vec<u64>)> {
    let now: HashMap<usize, &[(u64, u64)]> = by_page.runs().collect();
    let mut out: Vec<(usize, Vec<u64>)> = Vec::new();
    let mut mark = |pool: usize, (from, size): (u64, u64)| {
        let at = match out.iter().position(|(p, _)| *p == pool) {
            Some(at) => at,
            None => {
                out.push((pool, Vec::new()));
                out.len() - 1
            }
        };
        let bits = &mut out[at].1;
        let (a, z) = ((from / PAGE) as usize, (from + size).div_ceil(PAGE) as usize);
        if bits.len() * 64 < z {
            bits.resize(z.div_ceil(64), 0);
        }
        (a..z).for_each(|p| bits[p / 64] |= 1 << (p % 64));
    };
    for (pool, was) in old {
        let is = now.get(pool).copied().unwrap_or(&[]);
        if was[..] != *is {
            differ(was, is, &mut |r| mark(*pool, r));
        }
    }
    for (&pool, is) in &now {
        if !old.iter().any(|(p, _)| *p == pool) {
            is.iter().for_each(|&r| mark(pool, r));
        }
    }
    out
}

/// Calls `each` with every run of `was` not in `is` and of `is` not in `was` (both in order).
fn differ(was: &[(u64, u64)], is: &[(u64, u64)], each: &mut dyn FnMut((u64, u64))) {
    let (mut i, mut j) = (0, 0);
    while i < was.len() || j < is.len() {
        match (was.get(i), is.get(j)) {
            (Some(o), Some(n)) if o == n => (i, j) = (i + 1, j + 1),
            (Some(&o), Some(&n)) if o <= n => {
                each(o);
                i += 1;
            }
            (Some(_), Some(&n)) => {
                each(n);
                j += 1;
            }
            (Some(&o), None) => {
                each(o);
                i += 1;
            }
            (None, Some(&n)) => {
                each(n);
                j += 1;
            }
            (None, None) => break,
        }
    }
}

/// The regions of the title pages of mapping `m` whose pool pages are marked in `pages`.
fn touch_mapping(m: &Mapping, pages: &[u64], touched: &mut Regions) {
    let p0 = (m.offset / PAGE) as usize;
    let p1 = ((m.offset + m.len).div_ceil(PAGE) as usize).min(pages.len() * 64);
    let mut p = p0;
    while p < p1 {
        let word = pages[p / 64] >> (p % 64);
        if word == 0 {
            p = (p / 64 + 1) * 64;
            continue;
        }
        p += word.trailing_zeros() as usize;
        if p >= p1 {
            break;
        }
        let at = m.at + (p as u64 * PAGE).saturating_sub(m.offset);
        // The page before too: a mapping off the pool's page grid shows two pool pages in one.
        touched.span(at.saturating_sub(PAGE).max(m.at), (at + 2 * PAGE).min(m.at + m.len));
        p += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::regions::ByPage;

    fn map(at: u64, len: u64, pool: usize, offset: u64) -> Mapping {
        Mapping { at, len, pool, base: 0x7000_0000 + pool * (1 << 30), pool_len: 4 << 30, offset }
    }

    /// A step: the GPU's mappings, and each pool's runs.
    type Step = (Vec<Mapping>, Vec<(usize, Vec<(u64, u64)>)>);

    /// The patcher's words and pairs against the whole table's with pairs of their own, through a
    /// series of mappings and runs.
    fn same(steps: &[Step]) -> Counts {
        let (mut whole_pairs, mut patch_pairs) = (Pairs::chunked(64 << 20), Pairs::chunked(64 << 20));
        let mut p = Patcher::default();
        for (n, (maps, runs)) in steps.iter().enumerate() {
            let by_page = ByPage::new(runs.iter().map(|(pool, r)| (*pool, 4u64 << 30, &r[..])));
            // The host frees the pairs of runs that went before each build.
            let has = |k: &addr::PairKey| Pairs::region(k).is_none_or(|(from, size)| runs.iter().any(|(pool, r)| *pool == k.pool && r.contains(&(from, size))));
            whole_pairs.release_where(|k, _, _| has(k));
            patch_pairs.release_where(|k, _, _| has(k));
            let want = addr::build_regions_skipping(maps, &mut whole_pairs, 1000, true, &|pool, at| by_page.find(pool, at), &|pool, at| by_page.next_start(pool, at));
            let got = p.build(&Rc::new(maps.clone()), &by_page, &mut patch_pairs, 1000, true, false);
            assert!(want[..] == *got, "step {n}: the patched table differs");
            assert_eq!(whole_pairs.keys, patch_pairs.keys, "step {n}: the pairs differ");
        }
        p.counts
    }

    const MIB: u64 = 1 << 20;

    #[test]
    fn a_new_run_in_one_region_patches_that_region() {
        let maps = vec![map(0x10_0000_0000, 64 * MIB, 1, 0), map(0x20_0000_0000, 64 * MIB, 1, 64 * MIB)];
        let before = vec![(1, vec![(0, 4 * MIB)])];
        let after = vec![(1, vec![(0, 4 * MIB), (64 * MIB, 8 * MIB)])];
        let c = same(&[(maps.clone(), before), (maps, after)]);
        assert_eq!((c.patched, c.whole, c.walked), (1, 1, 1));
    }

    #[test]
    fn a_run_that_goes_frees_its_pair_and_the_slot_goes_to_the_next() {
        let maps = vec![map(0x10_0000_0000, 64 * MIB, 1, 0), map(0x20_0000_0000, 64 * MIB, 1, 64 * MIB)];
        let c = same(&[
            (maps.clone(), vec![(1, vec![(0, 4 * MIB), (64 * MIB, 8 * MIB)])]),
            (maps.clone(), vec![(1, vec![(64 * MIB, 8 * MIB)])]),
            (maps, vec![(1, vec![(16 * MIB, 4 * MIB), (64 * MIB, 8 * MIB)])]),
        ]);
        assert_eq!(c.patched, 2);
    }

    #[test]
    fn a_mapping_moved_within_its_regions_patches_them() {
        let a = vec![map(0x10_0000_0000, 64 * MIB, 1, 0), map(0x20_0000_0000, 64 * MIB, 2, 0)];
        let b = vec![map(0x10_0000_0000, 32 * MIB, 1, 0), map(0x20_0000_0000, 64 * MIB, 2, 0)];
        let runs = vec![(1, vec![(0, 64 * MIB)]), (2, vec![(0, 64 * MIB)])];
        let c = same(&[(a, runs.clone()), (b, runs)]);
        assert_eq!((c.patched, c.walked), (1, 1));
    }

    #[test]
    fn a_region_that_gains_or_loses_its_block_is_built_whole() {
        let a = vec![map(0x10_0000_0000, 64 * MIB, 1, 0)];
        let b = vec![map(0x10_0000_0000, 64 * MIB, 1, 0), map(0x30_0000_0000, 64 * MIB, 1, 64 * MIB)];
        let runs = vec![(1, vec![(0, 128 * MIB)])];
        let c = same(&[(a.clone(), runs.clone()), (b, runs.clone()), (a, runs)]);
        assert_eq!((c.patched, c.whole), (0, 3));
    }

    #[test]
    fn the_switch_value_says_patch_and_keeps_the_rest() {
        assert_eq!((Mode::of("runs-submission-patch"), Mode::base("runs-submission-patch")), (Mode::On, "runs-submission"));
        assert_eq!((Mode::of("runs-patch-verify"), Mode::base("runs-patch-verify")), (Mode::Verify, "runs"));
        assert_eq!((Mode::of("runs-verify"), Mode::base("runs-verify")), (Mode::Off, "runs-verify"));
        assert_eq!((Mode::of("runs-submission"), Mode::base(" runs-submission ")), (Mode::Off, "runs-submission"));
    }

    #[test]
    fn nothing_changed_copies_the_table() {
        let maps = vec![map(0x10_0000_0000, 64 * MIB, 1, 0)];
        let runs = vec![(1, vec![(0, 64 * MIB)])];
        let c = same(&[(maps.clone(), runs.clone()), (maps, runs)]);
        assert_eq!((c.patched, c.walked), (1, 0));
    }

    #[test]
    fn shared_mappings_still_check_runs_and_reassigned_pairs() {
        let va = 0x10_0000_0000;
        let mut maps = Rc::new(vec![map(va, 2 * PAGE, 1, 0)]);
        let mut p = Patcher::default();
        let mut whole = Pairs::chunked(64 * MIB);
        let mut patched = Pairs::chunked(64 * MIB);
        let check = |p: &mut Patcher, maps: &Rc<Vec<Mapping>>, runs: &[(u64, u64)],
                     whole: &mut Pairs, patched: &mut Pairs| {
            let by_page = ByPage::new(std::iter::once((1, 4 * PAGE, runs)));
            let want = addr::build_regions_skipping(maps, whole, 1000, true,
                &|id, at| by_page.find(id, at), &|id, at| by_page.next_start(id, at));
            assert_eq!(p.build(maps, &by_page, patched, 1000, true, false), want);
            assert_eq!(whole.keys, patched.keys);
            assert_eq!(whole.epoch, patched.epoch);
            assert!(Rc::ptr_eq(&p.kept[0].maps, maps));
        };
        check(&mut p, &maps, &[(0, PAGE)], &mut whole, &mut patched);
        let runs = [(0, PAGE), (PAGE, PAGE)];
        check(&mut p, &maps, &runs, &mut whole, &mut patched);
        assert_eq!((p.counts.patched, p.counts.walked), (1, 1));
        // Another heap took the first slot. Both runs are unchanged.
        for pairs in [&mut whole, &mut patched] {
            let first = pairs.keys[0].unwrap();
            assert_eq!(pairs.release_keys(&[first]), [1]);
            assert_eq!(pairs.pair(Pairs::region_key(2, 0, PAGE, 0, PAGE)), Some(1));
        }
        check(&mut p, &maps, &runs, &mut whole, &mut patched);
        assert_eq!((p.counts.patched, p.counts.guarded), (2, 1));
        // Equal contents need no patch. A later edit must compare with the
        // original snapshot even though the caller uses copy-on-write.
        let old = Rc::downgrade(&maps);
        maps = Rc::new(maps.as_ref().clone());
        check(&mut p, &maps, &runs, &mut whole, &mut patched);
        assert!(old.upgrade().is_none());
        assert_eq!((p.counts.patched, p.counts.walked), (3, 2));
        Rc::make_mut(&mut maps)[0].offset = PAGE;
        check(&mut p, &maps, &runs, &mut whole, &mut patched);
        assert_eq!((p.counts.patched, p.counts.walked), (4, 3));
    }

    #[test]
    fn patch_history_releases_evicted_mapping_lists() {
        let mut p = Patcher::default();
        let mut pairs = Pairs::chunked(64 * MIB);
        let by_page = ByPage::new(std::iter::once((1, PAGE, &[(0, PAGE)][..])));
        let mut weak = Vec::new();
        for i in 0..=KEPT {
            let maps = Rc::new(vec![map(0x10_0000_0000, PAGE, 1, 0)]);
            weak.push(Rc::downgrade(&maps));
            p.build(&maps, &by_page, &mut pairs, 1000 + i as u32, true, false);
        }
        assert!(weak[0].upgrade().is_none());
        assert!(weak[1..].iter().all(|w| w.strong_count() == 1));
        drop(p);
        assert!(weak.iter().all(|w| w.upgrade().is_none()));
    }

    #[test]
    fn a_mapping_off_the_page_grid_patches_the_page_before_too() {
        let maps = vec![map(0x10_0FFF_8000, 64 * MIB, 1, 0x8000)];
        let c = same(&[(maps.clone(), vec![(1, vec![(0, 32 * MIB)])]), (maps, vec![(1, vec![(0, 16 * MIB), (16 * MIB, 16 * MIB)])])]);
        assert_eq!(c.whole, 1);
    }

    #[test]
    fn partial_blocks_keep_unrelated_pages_and_drop_empty_blocks() {
        let a = (1u64 << 40) - (1u64 << 28);
        let lo = map(a, PAGE, 1, 0);
        let far = map(a + (1 << 28) - PAGE, PAGE, 1, PAGE);
        let middle = map(a + 4 * MIB - PAGE/2, 3*PAGE, 1, PAGE*2 + PAGE/2);
        let mut maps = vec![lo, middle, far];
        for keep in [false, true] {
            let mut p = Patcher::default();
            let mut whole = Pairs::chunked(64 * MIB);
            let mut patch = Pairs::chunked(64 * MIB);
            let mut step = |maps: &[Mapping], runs: &[(u64, u64)]| {
                let by = ByPage::new(std::iter::once((1, 4u64 << 30, runs)));
                let want = addr::build_regions_skipping(maps, &mut whole, 1000, keep,
                    &|id, n| by.find(id, n), &|id, n| by.next_start(id, n));
                let got = p.build(&Rc::new(maps.to_vec()), &by, &mut patch, 1000, keep, false);
                assert_eq!(whole.keys, patch.keys);
                assert_eq!(whole.epoch, patch.epoch);
                assert!(want == got);
            };
            let all = [(0, 8 * PAGE)];
            step(&maps, &all);
            maps[1].offset += PAGE;
            step(&maps, &all);
            // Dropping the first page is independent of the page in the
            // last 4 MiB of the region, even if both have null entries.
            step(&maps, &[]);
            step(&maps[1..], &[]);
            step(&maps[1..], &all);
            step(&maps[2..], &all);
            step(&[], &all);
            maps[1] = middle;
        }
    }

    #[test]
    fn partial_block_guard_covers_a_distinct_edited_pair() {
        let a = 1u64 << 35;
        let mut maps = vec![map(a, PAGE, 1, 0), map(a + 196*MIB, PAGE, 1, 20*PAGE)];
        let mut p = Patcher::default();
        let mut whole = Pairs::chunked(64 * MIB);
        let mut patch = Pairs::chunked(64 * MIB);
        let runs = [(0, 4*PAGE), (20*PAGE, PAGE)];
        let by = ByPage::new(std::iter::once((1, 4u64 << 30, &runs[..])));
        for turn in 0..2 {
            if turn == 1 {
                for pairs in [&mut whole, &mut patch] {
                    let key = pairs.keys[1].unwrap();
                    assert_eq!(pairs.release_keys(&[key]), [2]);
                    assert_eq!(pairs.pair(Pairs::region_key(2, 0, PAGE, 0, PAGE)), Some(2));
                }
                maps[0].offset = PAGE;
            }
            let want = addr::build_regions_skipping(&maps, &mut whole, 1000, true,
                &|id, n| by.find(id, n), &|id, n| by.next_start(id, n));
            let got = p.build(&Rc::new(maps.clone()), &by, &mut patch, 1000, true, false);
            assert_eq!(whole.keys, patch.keys);
            assert_eq!(whole.epoch, patch.epoch);
            assert!(want == got);
        }
        assert_eq!(p.counts.patched, 1);
    }

    /// Two heaps that share the pairs, through random lives of mappings (cut at any 4 KiB, at the ends of 4 MiB and
    /// 256 MiB portions, past the pool's end), runs and pairs let go late: the patched words are the whole table's, and
    /// buffers brought up to date block by block from tables of their own hold them too.
    #[test]
    fn random_tables_and_their_buffers_are_the_whole_ones() {
        let (mut patched, mut copied, mut words) = (0, 0u64, 0u64);
        for seed in 1..=60u64 {
            let state = std::cell::Cell::new(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
            let below = |n: u64| {
                let mut x = state.get();
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                state.set(x);
                (x >> 11) % n
            };
            let keep = seed % 2 == 0;
            const FROM: u64 = (4u64 << 28) - 6 * MIB;
            // A pool that does not end on a title page, and one longer than what is mapped of it.
            let lens = [24 * MIB + 0x3000, 64 * MIB];
            let mut maps: Vec<Mapping> = Vec::new();
            let mut runs: Vec<Vec<(u64, u64)>> = vec![vec![(0, 8 * MIB)], vec![(0, 64 * MIB)]];
            let (mut whole_pairs, mut patch_pairs) = (Pairs::chunked(64 * MIB), Pairs::chunked(64 * MIB));
            let mut p = Patcher::default();
            let mut buffers: Vec<std::collections::VecDeque<(Vec<u32>, Option<Token>)>> = vec![vec![(Vec::new(), None); 3].into(); 2];
            for step in 0..160u64 {
                for _ in 0..below(4) {
                    // The title maps or unmaps `[at, at + len)`, cutting what is there.
                    let unit = if below(3) == 0 { 0x1000 } else { PAGE };
                    let at = FROM + below(if below(4) == 0 { 1 << 29 } else { 12 * MIB }) / unit * unit;
                    let len = (1 + below([4, 40, 400][below(3) as usize])) * unit;
                    let end = at + len;
                    let mut next: Vec<Mapping> = Vec::new();
                    for m in &maps {
                        if m.at + m.len <= at || m.at >= end {
                            next.push(*m);
                            continue;
                        }
                        if m.at < at { next.push(Mapping { len: at - m.at, ..*m }); }
                        if m.at + m.len > end { next.push(Mapping { at: end, len: m.at + m.len - end, offset: m.offset + (end - m.at), ..*m }); }
                    }
                    if below(3) != 0 {
                        let pool = below(2) as usize;
                        let offset = if below(2) == 0 { (at - FROM) % (16 * MIB) } else { below(lens[pool]) / unit * unit };
                        next.push(Mapping { at, len, pool, base: 0x7000_0000 + pool * (1 << 30), pool_len: lens[pool], offset });
                    }
                    next.sort_unstable_by_key(|m| m.at);
                    maps = next;
                }
                if below(3) == 0 {
                    // Some pages of a pool's runs go, or get a run of their own.
                    let pool = below(2) as usize;
                    let last = lens[pool].div_ceil(PAGE);
                    let from = below(last);
                    let n = (1 + below([2, 30, 300][below(3) as usize])).min(last - from);
                    let (a, z) = (from * PAGE, (from + n) * PAGE);
                    let mut next: Vec<(u64, u64)> = Vec::new();
                    for &(s, l) in &runs[pool] {
                        if s < a { next.push((s, l.min(a - s))); }
                        if s + l > z { next.push((s.max(z), s + l - s.max(z))); }
                    }
                    if below(3) != 0 { next.push((a, z - a)); }
                    next.sort_unstable();
                    runs[pool] = next;
                }
                let by_page = ByPage::new(runs.iter().enumerate().map(|(pool, r)| (pool, lens[pool], &r[..])));
                // A gone run's pair waits some builds before it is free, and now and then a live one goes too.
                let salt = below(1 << 20);
                let has = |k: &addr::PairKey| {
                    let h = (k.chunk ^ salt).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 60;
                    let live = Pairs::region(k).is_none_or(|(from, size)| runs[k.pool].iter().any(|&(s, l)| s == from && size == l.min(k.len - from)));
                    if live { h != 0 || salt % 8 != 0 } else { h < 11 }
                };
                whole_pairs.release_where(|k, _, _| has(k));
                patch_pairs.release_where(|k, _, _| has(k));
                let shown = Rc::new(maps.clone());
                for heap in 0..1 + below(2) as usize {
                    let first = 1000 + 500_000 * heap as u32;
                    let want = addr::build_regions_skipping(&shown, &mut whole_pairs, first, keep, &|pool, at| by_page.find(pool, at), &|pool, at| by_page.next_start(pool, at));
                    let (got, history) = p.build_tracked(&shown, &by_page, &mut patch_pairs, first, keep, false);
                    if want[..] != *got {
                        let at = want.iter().zip(got).position(|(a, b)| a != b);
                        panic!("seed {seed}, step {step}, heap {heap}: {} words whole, {} patched, first other word {at:?}", want.len(), got.len());
                    }
                    assert_eq!(whole_pairs.keys, patch_pairs.keys, "seed {seed}, step {step}: the pairs differ");
                    // Any of the buffers, of either heap, may be the one that is free.
                    let from = if below(5) == 0 { 1 - heap } else { heap };
                    let (mut buffer, token) = buffers[from].pop_front().unwrap();
                    if buffer.len() < got.len() { buffer.resize(got.len(), 0xdead); }
                    words += got.len() as u64;
                    history.ranges(token.as_ref(), got.len(), |r| {
                        copied += r.len() as u64;
                        buffer[r.clone()].copy_from_slice(&got[r]);
                    });
                    assert!(buffer[..got.len()] == *got, "seed {seed}, step {step}, heap {heap}: a buffer brought up from its own table differs");
                    buffers[from].push_back((buffer, Some(history.token())));
                }
            }
            patched += p.counts.patched;
        }
        println!("{patched} tables patched, {copied} of {words} words copied");
        assert!(patched > 2_000 && copied < words, "{patched} patched, {copied} of {words} copied");
    }
}
