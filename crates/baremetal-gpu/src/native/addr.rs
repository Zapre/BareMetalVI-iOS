//! The pool-offset contract: title memory at addresses a shader computes, on the native host.
//!
//! A translated shader reads a pointer it computed (`global_load`, `s_load` from a loaded address,
//! stores, atomics, BVH nodes) by looking its 40-bit title address up in a page table, the root SRV
//! `t0` in `baremetal_shader::emit::MEMORY_SPACE` (translator notes, "Title memory"): per 64 KiB title
//! page a resource-heap index of a raw buffer view and the low dword of the title address that view
//! starts at, so that the byte offset in the view is `address low dword - start`. DXIL has no way to
//! dereference a 64-bit address, and the converter's raw buffers are views `{GPU address, size}`
//! read from the descriptor heap, so this is also what Metal can express; the translator stays as
//! it is, and the host fills the table differently:
//!
//! * D3D12: views of host *copies* of title memory, refreshed per submission and copied back.
//! * Here: views of the pools themselves. A mapping `(title address, length, pool, offset)` of the
//!   pool table gives each of its 64 KiB pages `(pair of views of the pool buffer, start)`. There
//!   is one SRV/UAV pair of descriptors (two identical entries) per `(pool, 2 GiB chunk)`, a
//!   [`CHUNK`] plus a page long, because a view's size is 32 bits. The pairs live at fixed
//!   resource-heap indices just past the title's own entries of the heap the shader runs with
//!   (a heap is [`RESERVED`] entries longer than the title made it, and has a table of its own,
//!   whose view indices say where). Pair 0 is the null view (size 0, bounds-checked by the
//!   converter): what a page no pool shows reads as, with its writes dropped.
//! * `Options::zero_copy_memory`: the shader marks no pages and binds no bitmap, so the table is
//!   all the host binds besides the heap.
//!
//! The table is rebuilt (into a new buffer: the GPU may still read the old one) when the pool table
//! changed since it was made. shortcut: whole, not incrementally; at 64 KiB a page and 8 bytes an
//! entry, 16 GiB of mappings is 2 MiB of words. A 64 KiB title page that is not wholly inside one
//! mapping of one pool (mappings of 16 KiB granularity, or a pool boundary) is a null page.
//!
//! Short chunks ([`Pairs::chunked`], where the host shows pools a piece at a time): a GPU keeps
//! a view's whole buffer in memory while a command names it, and every pair is named, so a pair
//! over 2 GiB of a pool pins 2 GiB. With chunks of 64 MiB a pair pins its chunk, and a chunk the
//! title has put nothing in gets none ([`build_live`]): its pages are null pages, which read as
//! the zeros they hold. Pairs then start half a chunk apart, the table using every second one,
//! so that a root view, whose reach is not known, has a pair that shows at least half a chunk
//! from its address.

use std::rc::Rc;
use baremetal_backend::backend::ComputeBackend;

/// Bytes of a title page of the table (the console's allocation granularity).
pub const PAGE: u64 = 1 << 16;
/// How much of a pool one view pair covers before the next one starts: `size` is 32 bits.
pub const CHUNK: u64 = 1 << 31;
/// Pairs of views the host writes into every resource heap (pair 0 is the null view).
pub const PAIRS: usize = 256;
/// Entries the host adds to every resource heap, for the view pairs.
pub const RESERVED: usize = 2 * PAIRS;
/// [`PAIRS`] where a pair shows a run of pages, not a chunk ([`super::regions`]): the title maps
/// its streaming pool a page at a time, and the runs of 4 GiB of it are thousands.
pub const PAIRS_BY_PAGE: usize = 1 << 16;

/// The entries the host adds to every resource heap made from now on: [`RESERVED`] unless
/// [`reserve`] asked for more.
static RESERVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(RESERVED);

/// The entries the host adds to a resource heap, for the view pairs.
pub fn reserved() -> usize {
    RESERVE.load(std::sync::atomic::Ordering::Relaxed)
}

/// Room for `pairs` pairs in every resource heap made from now on.
pub fn reserve(pairs: usize) {
    RESERVE.store(2 * pairs.max(PAIRS), std::sync::atomic::Ordering::Relaxed);
}

/// The first entry of a resource heap that is the host's own up to the translator's clamp of heap
/// indices: its null texture views, then its null buffer views (`baremetal_shader::emit`, "Heap
/// kind guard" and "Buffer views at computed heap indices"). The title's entries and the view
/// pairs stay below it.
const NULL_VIEWS: usize = baremetal_shader::emit::NULL_TEXTURE_VIEWS as usize;

/// A resource heap of `count` title entries is about to be made: where the pairs asked for
/// ([`reserve`]) would not fit below the host's null views with it, as many as do fit (and
/// [`PAIRS`] at the least) are what heaps get from now on. Pairs are numbered the same in every
/// heap, so the heap with the least room says how many there can be.
pub fn reserve_beside(count: usize) {
    let room = NULL_VIEWS.saturating_sub(count) & !1;
    let now = reserved();
    if room < now {
        RESERVE.store(room.max(RESERVED), std::sync::atomic::Ordering::Relaxed);
    }
}

/// Whether a resource heap of `count` entries has its pairs below the translator's clamp of heap
/// indices (and the host's own null views).
pub fn fits(count: usize) -> bool {
    count + reserved() <= NULL_VIEWS
}

/// Level 1 of the table: 4096 dwords (address bits 28-39), a level-2 block number.
pub(super) const LEVEL_1: usize = 4096;
/// A level-2 block: 4096 entries of two dwords (address bits 16-27).
pub(super) const BLOCK: usize = 4096 * 2;

/// What a view pair shows: `[chunk * CHUNK, ..)` of pool `pool` (whose mapping is at `base`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PairKey {
    pub pool: usize,
    pub base: usize,
    /// The pool's length.
    pub len: u64,
    pub chunk: u64,
}

/// A mapping of the pool table, as the table builder reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mapping {
    pub at: u64,
    pub len: u64,
    pub pool: usize,
    pub base: usize,
    pub pool_len: u64,
    pub offset: u64,
}

/// The view pairs made so far: pair `n` (n >= 1) is `keys[n - 1]`, `None` once its pool was
/// released (the slot is free for the next pool). `epoch` changes whenever a slot that existed
/// changes (released or reused), so a heap whose pairs were written in another epoch writes them
/// all again; otherwise it only needs the ones after those it has.
#[derive(Default, Debug)]
pub struct Pairs {
    pub keys: Vec<Option<PairKey>>,
    pub epoch: u64,
    /// The length of a short chunk ([`Pairs::chunked`]); 0: [`CHUNK`], one pair after another.
    short: u64,
    /// Where in `keys` each key is: with a pair for every run of pages there are thousands,
    /// and a page table asks for each of them.
    index: baremetal_core::fast_hash::HashMap<PairKey, usize>,
    /// Use the lowest vacant slot as before, even after thousands are released
    /// together. Repeatedly scanning the free list made a refill quadratic.
    free: std::collections::BinaryHeap<std::cmp::Reverse<usize>>,
    /// The slot each change of `epoch` was to, the oldest kept first, and the epoch before it:
    /// with thousands of pairs a heap writes again the ones that changed, not all of them.
    changes: std::collections::VecDeque<usize>,
    changes_from: u64,
}

/// Changes of the pair list that are kept ([`Pairs::changed_since`]).
const CHANGES: usize = 1 << 16;

/// Set in [`PairKey::chunk`] of a pair that shows a run of pages ([`Pairs::region_key`]).
const REGION: u64 = 1 << 63;
/// The bits of [`PairKey::chunk`] that hold a run's length in title pages; its first page is
/// above them.
const REGION_PAGES: u32 = 24;

#[cfg(test)]
thread_local! {
    /// Searches of the pair list ([`Pairs::pair`]) this thread made.
    static SEARCHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Pairs {
    /// Pairs over chunks of `chunk` bytes (a power of two of at least two title pages) that
    /// start half a chunk apart; [`PairKey::chunk`] then counts half chunks.
    pub fn chunked(chunk: u64) -> Pairs {
        Pairs { short: chunk.next_power_of_two().max(2 * PAGE), ..Pairs::default() }
    }

    /// How much of a pool a pair shows, less the title page it shows of what follows.
    pub fn chunk(&self) -> u64 {
        if self.short == 0 { CHUNK } else { self.short }
    }

    /// How far apart pairs start: what [`PairKey::chunk`] counts.
    fn step(&self) -> u64 {
        if self.short == 0 { CHUNK } else { self.short / 2 }
    }

    /// The key of the pair the table uses for the title page at `pool_at` of a pool: the one
    /// that starts on the chunk the page is in.
    fn table_key(&self, m: &Mapping, pool_at: u64) -> PairKey {
        let chunk = pool_at / self.chunk() * (self.chunk() / self.step());
        PairKey { pool: m.pool, base: m.base, len: m.pool_len, chunk }
    }

    /// The key of the pair a root view at `pool_at` of a pool is given: the last that starts at
    /// or before it, so with short chunks the view reaches half a chunk or more from there.
    fn root_key(&self, m: &Mapping, pool_at: u64) -> PairKey {
        PairKey { pool: m.pool, base: m.base, len: m.pool_len, chunk: pool_at / self.step() }
    }

    /// Where in its pool the pair of `key` starts.
    pub fn start(&self, key: &PairKey) -> u64 {
        match Self::region(key) {
            Some((from, _)) => from,
            None => key.chunk * self.step(),
        }
    }

    /// The key of a pair that shows the run `[from, from + size)` of a pool ([`super::regions`]):
    /// `from` on a title page, `size` any length up to 1 TiB.
    pub fn region_key(pool: usize, base: usize, len: u64, from: u64, size: u64) -> PairKey {
        debug_assert!(from % PAGE == 0 && size.div_ceil(PAGE) < 1 << REGION_PAGES);
        // The length in pages, and whether the last page is whole: a pool need not end on one.
        let pages = size.div_ceil(PAGE);
        PairKey { pool, base, len, chunk: REGION | (from / PAGE) << REGION_PAGES | pages }
    }

    /// The run a pair of [`Self::region_key`] shows, `(from, size)`; `None` for a chunk's pair.
    pub fn region(key: &PairKey) -> Option<(u64, u64)> {
        (key.chunk & REGION != 0).then(|| {
            let from = (key.chunk & !REGION) >> REGION_PAGES << 16;
            let size = (key.chunk & ((1 << REGION_PAGES) - 1)) << 16;
            (from, size.min(key.len - from))
        })
    }

    /// The pair of `key`, made if it has none: 1-based, `None` when every pair is taken.
    pub fn pair(&mut self, key: PairKey) -> Option<u32> {
        #[cfg(test)]
        SEARCHES.with(|n| n.set(n.get() + 1));
        let n = match self.index.get(&key) {
            Some(&n) => n,
            None => {
                let n = match self.free.pop() {
                    Some(std::cmp::Reverse(n)) => {
                        self.keys[n] = Some(key);
                        self.changed(n);
                        n
                    }
                    None if self.keys.len() + 1 < reserved() / 2 => {
                        self.keys.push(Some(key));
                        self.keys.len() - 1
                    }
                    None => {
                        static FULL: std::sync::Once = std::sync::Once::new();
                        FULL.call_once(|| {
                            tracing::warn!(pairs = reserved() / 2 - 1, "every title memory view pair is taken: pages of further pools read as zero and drop their writes (first time)");
                        });
                        return None;
                    }
                };
                self.index.insert(key, n);
                n
            }
        };
        Some(n as u32 + 1)
    }

    /// Whether a key with no pair would find none ([`Self::pair`] gives `None`).
    pub fn full(&self) -> bool {
        self.free.is_empty() && self.keys.len() + 1 >= reserved() / 2
    }

    /// Slot `n` holds another key, or none, than it did: a heap that wrote it has it wrong.
    fn changed(&mut self, n: usize) {
        self.epoch += 1;
        self.changes.push_back(n);
        if self.changes.len() > CHANGES {
            self.changes.pop_front();
            self.changes_from += 1;
        }
    }

    /// The slots of `keys` that changed since the list's epoch was `epoch` (one may be there
    /// more than once); `None` where that is too long ago to say.
    pub fn changed_since(&self, epoch: u64) -> Option<impl Iterator<Item = usize> + '_> {
        let skip = epoch.checked_sub(self.changes_from)?;
        (skip <= self.changes.len() as u64).then(|| self.changes.iter().skip(skip as usize).copied())
    }

    /// Slot `n`, which held `key`, is free.
    fn freed(&mut self, n: usize, key: PairKey) {
        self.index.remove(&key);
        self.free.push(std::cmp::Reverse(n));
    }

    /// Pool `pool` was released: its pairs are free for other pools.
    /// Returns the 1-based pair indices that were cleared.
    pub fn release(&mut self, pool: usize) -> Vec<u32> {
        let mut freed = Vec::new();
        for idx in 0..self.keys.len() {
            if let Some(k) = self.keys[idx].filter(|k| k.pool == pool) {
                self.keys[idx] = None;
                self.freed(idx, k);
                self.changed(idx);
                freed.push(idx as u32 + 1);
            }
        }
        freed
    }

    /// Release an explicit set of keys without looking through the other
    /// slots. Duplicate and absent keys have no effect. The change log and
    /// 1-based results retain the ascending order of release_where.
    pub(super) fn release_keys(&mut self, keys: &[PairKey]) -> Vec<u32> {
        let mut freed: Vec<u32> = keys.iter().filter_map(|k| self.index.remove(k).map(|i| i as u32 + 1)).collect();
        freed.sort_unstable();
        for &slot in &freed {
            let i = slot as usize - 1;
            self.keys[i] = None;
            self.free.push(std::cmp::Reverse(i));
            self.changed(i);
        }
        freed
    }

    /// Frees the pairs `keep` does not keep (their chunks lost their views): the slots are for
    /// other chunks. `keep` is given a pair's key and the first and last chunk its view lies
    /// over ([`Self::chunks_of`]). Returns the 1-based pair indices that were cleared.
    pub fn release_where(&mut self, keep: impl Fn(&PairKey, u64, u64) -> bool) -> Vec<u32> {
        let mut freed = Vec::new();
        for idx in 0..self.keys.len() {
            let Some(k) = self.keys[idx] else { continue };
            let (first, last) = self.chunks_of(&k);
            if !keep(&k, first, last) {
                self.keys[idx] = None;
                self.freed(idx, k);
                self.changed(idx);
                freed.push(idx as u32 + 1);
            }
        }
        freed
    }

    /// The chunks (in units of [`Pairs::chunk`]) a pair's view lies over: one, or two for a
    /// pair that starts at a half chunk.
    pub fn chunks_of(&self, key: &PairKey) -> (u64, u64) {
        let from = self.start(key);
        let last = match Self::region(key) {
            Some((from, size)) => from + size.max(1) - 1,
            None => (from + self.chunk() - 1).min(key.len.saturating_sub(1)),
        };
        (from / self.chunk(), last / self.chunk())
    }

    /// The bytes of the pool a pair shows: from its start, a chunk and a page long, as far as
    /// the pool goes.
    pub fn span(&self, key: &PairKey) -> (u64, u32) {
        if let Some((from, size)) = Self::region(key) {
            return (from, size as u32);
        }
        let from = self.start(key);
        (from, (key.len - from).min(self.chunk() + PAGE) as u32)
    }
}

/// Heap index of the SRV of pair `n` in a heap whose pairs start at `first` (its title entries).
pub fn pair_index(first: u32, n: u32) -> u32 {
    first + 2 * n
}

/// The page table, in dwords: level 1, then the null block 0, then the blocks the mappings reach.
pub fn build(maps: &[Mapping], pairs: &mut Pairs, first: u32) -> Vec<u32> {
    build_live(maps, pairs, first, &|_, _| true)
}

/// [`build`] where only some chunks of the pools have a view: `live(pool, c)` says whether chunk
/// `c` (in units of [`Pairs::chunk`]) of pool `pool` does. A page of a chunk that is not live is
/// a null page, but for the chunk's first title page where the chunk before is live: that one is
/// inside the view of the chunk before (a view is a chunk and a page long), and is shown there.
pub fn build_live(maps: &[Mapping], pairs: &mut Pairs, first: u32, live: &dyn Fn(usize, u64) -> bool) -> Vec<u32> {
    let null = pair_index(first, 0);
    let chunk = pairs.chunk();
    let mut words = vec![0u32; LEVEL_1];
    for _ in 0..BLOCK / 2 {
        words.extend([null, 0]);
    }
    // The pages of a mapping share their pair a chunk (2 GiB) at a time: the last key's pair is
    // kept instead of searching the list again for every 64 KiB page (a rebuild walks every mapped
    // page; ~3.7 ms a world frame before). `Pairs::pair` changes nothing for a key it has.
    let mut last: Option<(PairKey, Option<u32>)> = None;
    // The same for whether a chunk is live: (pool, chunk, live).
    let mut asked: Option<(usize, u64, bool)> = None;
    let mut is_live = |pool: usize, c: u64| match asked {
        Some((p, at, l)) if p == pool && at == c => l,
        _ => {
            let l = live(pool, c);
            asked = Some((pool, c, l));
            l
        }
    };
    for m in maps {
        let from = m.at.next_multiple_of(PAGE);
        let end = (m.at + m.len) & !(PAGE - 1);
        for page in (from..end).step_by(PAGE as usize) {
            // Addresses of 40 bits only; the translator sends the rest to block 0.
            if page >> 40 != 0 {
                break;
            }
            let pool_at = m.offset + (page - m.at);
            if pool_at + PAGE > m.pool_len {
                continue;
            }
            // The chunk whose view shows the page: its own, or the one before for a first page.
            let c = pool_at / chunk;
            let shown_by = if is_live(m.pool, c) {
                c
            } else if c > 0 && pool_at % chunk == 0 && is_live(m.pool, c - 1) {
                c - 1
            } else {
                continue;
            };
            let key = pairs.table_key(m, shown_by * chunk);
            let pair = match last {
                Some((k, pair)) if k == key => pair,
                _ => {
                    let pair = pairs.pair(key);
                    last = Some((key, pair));
                    pair
                }
            };
            let Some(pair) = pair else { continue };
            let l1 = (page >> 28) as usize;
            if words[l1] == 0 {
                words[l1] = (words.len() - LEVEL_1) as u32 / BLOCK as u32;
                words.extend((0..BLOCK / 2).flat_map(|_| [null, 0]));
            }
            let at = LEVEL_1 + words[l1] as usize * BLOCK + 2 * ((page >> 16) as usize & 0xFFF);
            let in_view = pool_at - pairs.start(&key);
            words[at] = pair_index(first, pair);
            words[at + 1] = (page as u32).wrapping_sub(in_view as u32);
        }
    }
    words
}

/// [`build`] where a view is over a run of a pool's pages ([`super::regions`]): `run(pool, at)`
/// is the run `(from, size)` that holds the title page at byte `at` of pool `pool`, if one
/// does. A page in no run is a null page.
pub fn build_regions(maps: &[Mapping], pairs: &mut Pairs, first: u32, run: &dyn Fn(usize, u64) -> Option<(u64, u64)>) -> Vec<u32> {
    build_regions_keeping(maps, pairs, first, false, run)
}

/// [`build_regions`], where with `keep_blocks` the 256 MiB region of a page in no run has its
/// level-2 block all the same, as one with a page in a run has (`BAREMETAL_POOL_RUNS_IDLE=<frames>`,
/// `runs_idle`): a lookup there marks an entry that names the page (`use_marks::address_of`), not
/// one of the null block, so the page's run can be made again.
pub fn build_regions_keeping(maps: &[Mapping], pairs: &mut Pairs, first: u32, keep_blocks: bool, run: &dyn Fn(usize, u64) -> Option<(u64, u64)>) -> Vec<u32> {
    let null = pair_index(first, 0);
    let mut words = vec![0u32; LEVEL_1];
    for _ in 0..BLOCK / 2 {
        words.extend([null, 0]);
    }
    // The run the last page was in and its pair: the next page of a mapping is mostly in it.
    let mut last: Option<(usize, u64, u64, Option<u32>)> = None;
    for m in maps {
        let from = m.at.next_multiple_of(PAGE);
        let end = (m.at + m.len) & !(PAGE - 1);
        for page in (from..end).step_by(PAGE as usize) {
            if page >> 40 != 0 {
                break;
            }
            let pool_at = m.offset + (page - m.at);
            if pool_at + PAGE > m.pool_len {
                continue;
            }
            let held = match last {
                Some((pool, start, size, pair)) if pool == m.pool && pool_at >= start && pool_at + PAGE <= start + size => Some((start, pair)),
                // The whole page must be in the run: a view is as long as its run.
                _ => match run(m.pool, pool_at).filter(|&(start, size)| pool_at + PAGE <= start + size) {
                    Some((start, size)) => {
                        let pair = pairs.pair(Pairs::region_key(m.pool, m.base, m.pool_len, start, size));
                        last = Some((m.pool, start, size, pair));
                        Some((start, pair))
                    }
                    None => None,
                },
            };
            let entry = held.and_then(|(start, pair)| Some((start, pair?)));
            if entry.is_none() && !keep_blocks {
                continue;
            }
            let l1 = (page >> 28) as usize;
            if words[l1] == 0 {
                words[l1] = (words.len() - LEVEL_1) as u32 / BLOCK as u32;
                words.extend((0..BLOCK / 2).flat_map(|_| [null, 0]));
            }
            let Some((start, pair)) = entry else { continue };
            let at = LEVEL_1 + words[l1] as usize * BLOCK + 2 * ((page >> 16) as usize & 0xFFF);
            words[at] = pair_index(first, pair);
            words[at + 1] = (page as u32).wrapping_sub((pool_at - start) as u32);
        }
    }
    words
}

/// [`build_regions_keeping`], a run or a gap between runs at a time instead of a page at a time:
/// `next(pool, at)` is where the first run of pool `pool` that starts after byte `at` starts
/// (`None`: none does). The pages before it are in no run and are passed over at once (their
/// level-2 blocks made with `keep_blocks`, as the pages would make them); a run's pages all get
/// the same entry (a page and its bytes in the pool move together) and are filled at once. The
/// same words, and the same pairs asked for in the same order. A phone's rebuild, several a
/// frame, walked ~160,000 pages of its mappings for the GPU one by one.
pub fn build_regions_skipping(
    maps: &[Mapping],
    pairs: &mut Pairs,
    first: u32,
    keep_blocks: bool,
    run: &(impl Fn(usize, u64) -> Option<(u64, u64)> + ?Sized),
    next: &(impl Fn(usize, u64) -> Option<u64> + ?Sized),
) -> Vec<u32> {
    let mut words = Vec::new();
    build_regions_skipping_into(maps, pairs, first, keep_blocks, run, next, &mut words);
    words
}

/// The same full build into the host's reusable CPU scratch space. No words
/// from the old table survive, including the null block and its heap index.
pub(super) fn build_regions_skipping_into(
    maps: &[Mapping],
    pairs: &mut Pairs,
    first: u32,
    keep_blocks: bool,
    run: &(impl Fn(usize, u64) -> Option<(u64, u64)> + ?Sized),
    next: &(impl Fn(usize, u64) -> Option<u64> + ?Sized),
    words: &mut Vec<u32>,
) {
    words.clear();
    // Pre-size the first build. Subsequent builds reuse the allocation and
    // extend it as necessary without a preliminary walk over all mappings.
    if words.capacity() == 0 {
        let mut reached = [0u64; LEVEL_1 / 64];
        for m in maps {
            let end = ((m.at + m.len) & !(PAGE - 1)).min(1 << 40);
            let from = m.at.next_multiple_of(PAGE);
            if from < end {
                (from >> 28..=(end - PAGE) >> 28).for_each(|l1| reached[(l1 / 64) as usize] |= 1 << (l1 % 64));
            }
        }
        let blocks: usize = reached.iter().map(|w| w.count_ones() as usize).sum();
        words.reserve_exact(LEVEL_1 + (1 + blocks) * BLOCK);
    }
    words.resize(LEVEL_1 + BLOCK, 0);
    words[LEVEL_1..].as_chunks_mut::<2>().0.fill([pair_index(first, 0), 0]);
    let mut block = |words: &mut Vec<u32>, l1: usize| -> Option<usize> {
        if words[l1] == 0 {
            words[l1] = (words.len() - LEVEL_1) as u32 / BLOCK as u32;
            words.extend_from_within(LEVEL_1..LEVEL_1 + BLOCK);
        }
        Some(LEVEL_1 + words[l1] as usize * BLOCK)
    };
    walk_regions(maps, pairs, first, keep_blocks, run, next, (0, 1 << 40), words, &mut block);
}

/// The walk of [`build_regions_skipping`] over the pages of `maps` in `[lo, hi)` (`span`): the
/// whole table's, or a patch's 256 MiB regions ([`super::table_patch`]), which then passes only the
/// mappings that reach them. `block(words, l1)` is where the level-2 block of region `l1` starts in
/// `words`, made if the table has none; `None` stops the walk (a patch's table has no such block),
/// and the walk then returns `false`. Pairs are asked for in the order of the pages: a run's pair
/// is made at its first page, as in the whole table's walk.
#[allow(clippy::too_many_arguments)]
pub(super) fn walk_regions(
    maps: &[Mapping],
    pairs: &mut Pairs,
    first: u32,
    keep_blocks: bool,
    run: &(impl Fn(usize, u64) -> Option<(u64, u64)> + ?Sized),
    next: &(impl Fn(usize, u64) -> Option<u64> + ?Sized),
    (lo, hi): (u64, u64),
    words: &mut Vec<u32>,
    block: &mut impl FnMut(&mut Vec<u32>, usize) -> Option<usize>,
) -> bool {
    let mut last: Option<(usize, u64, u64, Option<u32>)> = None;
    let mut remaining = maps;
    while let Some((m, tail)) = remaining.split_first() {
        remaining = tail;
        // Adjacent mappings of contiguous bytes can share the walk. A split
        // inside a page must remain a split: neither side maps the full page.
        let mut end_at = m.at + m.len;
        while let Some((next, rest)) = remaining.split_first() {
            if next.at != end_at || end_at % PAGE != 0 || next.pool != m.pool || next.base != m.base
                || next.pool_len != m.pool_len || m.offset.checked_add(end_at - m.at) != Some(next.offset)
            {
                break;
            }
            end_at += next.len;
            remaining = rest;
        }
        // Addresses of 40 bits only, and pages wholly in the pool: the bytes in the pool grow
        // with the page, so the first page past either ends the mapping's pages.
        let end = (end_at & !(PAGE - 1)).min(1 << 40).min(hi);
        let mut page = m.at.next_multiple_of(PAGE).max(lo);
        while page < end {
            let pool_at = m.offset + (page - m.at);
            if pool_at + PAGE > m.pool_len {
                break;
            }
            let held = match last {
                Some((pool, start, size, pair)) if pool == m.pool && pool_at >= start && pool_at + PAGE <= start + size => Some((start, size, pair)),
                _ => run(m.pool, pool_at).filter(|&(start, size)| pool_at + PAGE <= start + size).map(|(start, size)| {
                    let pair = pairs.pair(Pairs::region_key(m.pool, m.base, m.pool_len, start, size));
                    last = Some((m.pool, start, size, pair));
                    (start, size, pair)
                }),
            };
            let in_pool = (m.pool_len - pool_at) / PAGE;
            let Some((start, size, pair)) = held else {
                // No run holds a page whose bytes start before the next run does (runs do not
                // overlap): the first that may be held is the first at or past that start.
                let stop = next(m.pool, pool_at)
                    .map_or(end, |s| page.saturating_add(s.saturating_sub(pool_at).max(1).next_multiple_of(PAGE)).min(end));
                if keep_blocks {
                    for l1 in page >> 28..=(stop - PAGE).min(page + (in_pool - 1) * PAGE) >> 28 {
                        if block(words, l1 as usize).is_none() {
                            return false;
                        }
                    }
                }
                page = stop;
                continue;
            };
            // The pages from here wholly in the run and in the pool, a level-2 block at a time.
            let stop = page.saturating_add(((start + size - pool_at) / PAGE).min(in_pool) * PAGE).min(end);
            let entry = [pair.map_or(0, |pair| pair_index(first, pair)), (page as u32).wrapping_sub((pool_at - start) as u32)];
            while page < stop {
                let l1 = (page >> 28) as usize;
                let to = (((page >> 28) + 1) << 28).min(stop);
                if pair.is_some() || keep_blocks {
                    let Some(at) = block(words, l1) else { return false };
                    if pair.is_some() {
                        let from = at + 2 * ((page >> 16) as usize & 0xFFF);
                        words[from..from + 2 * ((to - page) / PAGE) as usize].as_chunks_mut::<2>().0.fill(entry);
                    }
                }
                page = to;
            }
        }
    }
    true
}

/// A root view's pair and offset where a view is over a run of pages: the address is at byte
/// `pool_at` of the mapping's pool, in the run `(from, size)`.
pub fn region_root_view(m: &Mapping, pairs: &mut Pairs, first: u32, pool_at: u64, run: (u64, u64)) -> (u32, u32) {
    match pairs.pair(Pairs::region_key(m.pool, m.base, m.pool_len, run.0, run.1)) {
        Some(pair) => (pair_index(first, pair), (pool_at - run.0) as u32),
        None => (pair_index(first, 0), 0),
    }
}

/// Faster [`build`] that fills contiguous `(mapping, 2 GiB chunk, L1 block)` runs in a
/// single pre-reserved allocation without per-64-KiB-page hash-key setup or `PairKey` lookups.
pub fn build_fast(maps: &[Mapping], pairs: &mut Pairs, first: u32) -> Vec<u32> {
    let mut words = Vec::new();
    build_fast_into(maps, pairs, first, &mut words);
    words
}

/// [`build_fast`] writing into a caller-supplied scratch buffer so repeated rebuilds reuse
/// allocation capacity.
pub fn build_fast_into(maps: &[Mapping], pairs: &mut Pairs, first: u32, words: &mut Vec<u32>) {
    let null = pair_index(first, 0);
    let chunk_len = pairs.chunk();
    let mut l1_seen = [0u64; LEVEL_1 / 64];
    for m in maps {
        let from = m.at.next_multiple_of(PAGE);
        let end = (m.at + m.len) & !(PAGE - 1);
        if from >= end || (from >> 40) != 0 {
            continue;
        }
        let eff_end = end.min(1u64 << 40);
        let pool_avail = m.pool_len.saturating_sub(m.offset);
        if pool_avail < PAGE {
            continue;
        }
        let max_pool_end = m.at.saturating_add(pool_avail - PAGE) & !(PAGE - 1);
        let run_end = eff_end.min(max_pool_end.saturating_add(PAGE));
        if from >= run_end {
            continue;
        }
        let l1_lo = (from >> 28) as usize;
        let l1_hi = ((run_end - PAGE) >> 28) as usize;
        for l1 in l1_lo..=l1_hi {
            l1_seen[l1 >> 6] |= 1u64 << (l1 & 63);
        }
    }
    let l1_count: usize = l1_seen.iter().map(|w| w.count_ones() as usize).sum();
    let need = LEVEL_1 + (1 + l1_count) * BLOCK;
    words.clear();
    if words.capacity() < need {
        words.reserve(need - words.capacity());
    }
    words.resize(LEVEL_1 + BLOCK, 0);
    if null != 0 {
        for dst in words[LEVEL_1..].chunks_exact_mut(2) {
            dst[0] = null;
        }
    }

    let mut last: Option<(PairKey, Option<u32>)> = None;
    for m in maps {
        let from = m.at.next_multiple_of(PAGE);
        let end = (m.at + m.len) & !(PAGE - 1);
        if from >= end || (from >> 40) != 0 {
            continue;
        }
        let eff_end = end.min(1u64 << 40);
        let pool_avail = m.pool_len.saturating_sub(m.offset);
        if pool_avail < PAGE {
            continue;
        }
        let max_pool_end = m.at.saturating_add(pool_avail - PAGE) & !(PAGE - 1);
        let run_end = eff_end.min(max_pool_end.saturating_add(PAGE));
        let mut page = from;
        while page < run_end {
            let pool_at = m.offset + (page - m.at);
            let chunk = pool_at / chunk_len;
            let key = pairs.table_key(m, pool_at);
            let pair = match last {
                Some((k, pair)) if k == key => pair,
                _ => {
                    let pair = pairs.pair(key);
                    last = Some((key, pair));
                    pair
                }
            };
            let next_pool_chunk = (chunk + 1) * chunk_len;
            let pages_in_chunk = (next_pool_chunk - pool_at).div_ceil(PAGE);
            let chunk_end = page.saturating_add(pages_in_chunk.saturating_mul(PAGE)).min(run_end);
            let Some(pair) = pair else {
                page = chunk_end;
                continue;
            };
            let pair_word = pair_index(first, pair);
            let base_word = (m.at as u32)
                .wrapping_add((chunk * chunk_len) as u32)
                .wrapping_sub(m.offset as u32);
            while page < chunk_end {
                let l1 = (page >> 28) as usize;
                let l1_end = (((l1 as u64) + 1) << 28).min(chunk_end);
                if words[l1] == 0 {
                    words[l1] = (words.len() - LEVEL_1) as u32 / BLOCK as u32;
                    let start = words.len();
                    words.resize(start + BLOCK, 0);
                    if null != 0 {
                        for dst in words[start..].chunks_exact_mut(2) {
                            dst[0] = null;
                        }
                    }
                }
                let start_slot = (page >> 16) as usize & 0xFFF;
                let n_pages = ((l1_end - page) >> 16) as usize;
                let at = LEVEL_1 + words[l1] as usize * BLOCK + 2 * start_slot;
                for dst in words[at..at + 2 * n_pages].chunks_exact_mut(2) {
                    dst[0] = pair_word;
                    dst[1] = base_word;
                }
                page = l1_end;
            }
        }
    }
}

/// A root SRV or UAV address as the translator's root views want it (`emit`, "Root SRVs and root
/// UAVs"): the heap index of the view pair's SRV (the UAV is the next entry) and the byte offset of
/// the address in the view. The first containing mapping wins. An unmapped address gets the null
/// view at offset 0.
pub fn root_view(maps: &[Mapping], pairs: &mut Pairs, first: u32, address: u64) -> (u32, u32) {
    let mapping = maps.iter().find(|m| address >= m.at && address - m.at < m.len);
    mapped_root_view(mapping, pairs, first, address)
}

/// Root view in a pool-table snapshot: starts are strictly increasing and no range extends
/// past the next start, so only the last mapping starting at or before the address can contain it.
#[cfg(test)]
fn sorted_root_view(maps: &[Mapping], pairs: &mut Pairs, first: u32, address: u64) -> (u32, u32) {
    let end = maps.partition_point(|m| m.at <= address);
    let mapping = maps[..end].last().filter(|m| address - m.at < m.len);
    mapped_root_view(mapping, pairs, first, address)
}

pub(super) fn mapped_root_view(mapping: Option<&Mapping>, pairs: &mut Pairs, first: u32, address: u64) -> (u32, u32) {
    let null = (pair_index(first, 0), 0);
    let Some(m) = mapping else { return null };
    let pool_at = m.offset + (address - m.at);
    let key = pairs.root_key(m, pool_at);
    match pairs.pair(key) {
        Some(pair) => (pair_index(first, pair), (pool_at - pairs.start(&key)) as u32),
        None => null,
    }
}

/// `BAREMETAL_TRACE_ROOT_SPAN`: how far from `address` the title's range stays linear in the pool the
/// mapping holding it shows (the next mappings start where the last ended, in the same pool, at the
/// pool offset that follows), up to `limit` bytes; the mapping holding `address`, and the one the
/// title has at the end of the run (`None`: nothing mapped there). `None` if nothing holds `address`.
/// `sorted`: indices of `maps` by address.
pub fn linear_run(
    maps: &[Mapping],
    sorted: &[usize],
    address: u64,
    limit: u64,
) -> Option<(u64, Mapping, Option<Mapping>)> {
    let m = *maps.iter().find(|m| address >= m.at && address - m.at < m.len)?;
    let (mut end, mut pool_end) = (m.at + m.len, m.offset + m.len);
    loop {
        let from = sorted.partition_point(|&i| maps[i].at < end);
        let mut at_end = sorted[from..].iter().map(|&i| maps[i]).take_while(|n| n.at == end);
        let first = at_end.clone().next();
        match at_end.find(|n| n.pool == m.pool && n.offset == pool_end) {
            Some(n) if end - address < limit => (end, pool_end) = (end + n.len, pool_end + n.len),
            _ => return Some((end - address, m, first)),
        }
    }
}

/// What the translated shader does with `words` for the address `va` (the lookup of
/// `emit::lower::memory_entry`): the heap index of the view and the offset in it, or `None` for the
/// null view.
pub fn lookup(words: &[u32], va: u64) -> Option<(u32, u32)> {
    let block = if va >> 40 == 0 {
        words[(va >> 28) as usize] as usize
    } else {
        0
    };
    let at = LEVEL_1 + block * BLOCK + 2 * ((va >> 16) as usize & 0xFFF);
    let (view, start) = (words[at], words[at + 1]);
    (view != words[LEVEL_1]).then(|| (view, (va as u32).wrapping_sub(start)))
}

/// A zeroed GPU buffer of the host's own: the table, the null view. The backend owns its memory,
/// so work submitted with it keeps it after the host replaced it (a table is replaced whenever a
/// mapping changed, and the GPU may run work submitted with the old one much later: a queue held
/// behind a wait).
pub struct Pages<B: ComputeBackend> {
    pub buf: Rc<B::Buffer>,
    ptr: *mut u8,
    len: usize,
}

impl<B: ComputeBackend> Pages<B> {
    pub fn new(backend: &B, bytes: usize) -> Result<Pages<B>, String> {
        let len = bytes.max(1).next_multiple_of(1 << 14);
        let (buf, ptr) = backend.host_buffer(len)?;
        Ok(Pages {
            buf: Rc::new(buf),
            ptr,
            len,
        })
    }

    pub fn ptr(&self) -> *mut u8 { self.ptr }

    pub fn byte_len(&self) -> usize { self.len }

    /// Whether the leading `words.len()` dwords already stored in this shared GPU buffer match
    /// `words` bit-for-bit.
    pub fn words_equal(&self, words: &[u32]) -> bool {
        if words.len() * 4 > self.len {
            return false;
        }
        // SAFETY: `words.len() * 4 <= self.len` in the host shared buffer owned by `self.buf`.
        unsafe { std::slice::from_raw_parts(self.ptr.cast::<u32>(), words.len()) == words }
    }

    /// Writes `words` from dword `at` on. The GPU may be reading the buffer: a reader sees the old
    /// Writes `words` from dword `at` on. The GPU may be reading the buffer: a reader sees each
    /// dword old or new (one aligned store a dword), not the words all old or all new.
    /// Its size in bytes.
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn write_at(&self, at: usize, words: &[u32]) {
        assert!((at + words.len()) * 4 <= self.len);
        for (i, &w) in words.iter().enumerate() {
            // SAFETY: inside the buffer `buf` keeps, which is dword aligned.
            unsafe { self.ptr.cast::<u32>().add(at + i).write_volatile(w) };
        }
    }

    /// Compare an initialized subrange of the current read-only table.
    pub(super) fn table_range_equal(&self, at: usize, words: &[u32]) -> bool {
        assert!(at <= self.len / 4 && words.len() <= self.len / 4 - at);
        // SAFETY: the current table was filled before publication and is never
        // overwritten while bound. Its logical extent was checked by the caller.
        unsafe { std::slice::from_raw_parts(self.ptr.cast::<u32>().add(at), words.len()) == words }
    }

    /// A retired table only, after the same retirement and work checks as for
    /// a full rewrite. No readers remain and the patcher's words are distinct.
    pub(super) fn write_retired_range(&self, at: usize, words: &[u32]) {
        assert!(at <= self.len / 4 && words.len() <= self.len / 4 - at);
        // SAFETY: in bounds of this shared allocation and disjoint from words.
        unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), self.ptr.cast::<u32>().add(at), words.len()) };
    }

    /// Writes `words` from the start.
    pub fn write(&self, words: &[u32]) {
        assert!(words.len() * 4 <= self.len);
        // SAFETY: inside the buffer `buf` keeps; the GPU does not read a table before it is bound.
        unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), self.ptr.cast(), words.len()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_pair_releases_match_slot_order_for_duplicates_and_old_keys() {
        let key = |pool| PairKey { pool, base: 0, len: PAGE, chunk: 0 };
        let mut pairs = Pairs::default();
        for pool in 1..=6 { pairs.pair(key(pool)); }
        assert_eq!(pairs.release_keys(&[key(5), key(2), key(2), key(8)]), [2, 5]);
        assert_eq!(pairs.changed_since(0).unwrap().collect::<Vec<_>>(), [1, 4]);
        assert_eq!(pairs.pair(key(9)), Some(2));
        assert!(pairs.release_keys(&[key(5), key(2)]).is_empty());
        assert_eq!(pairs.pair(key(2)), Some(5));
        assert_eq!(pairs.keys[1], Some(key(9)));
    }

    #[test]
    fn a_root_view_is_a_pair_and_an_offset_in_it() {
        let maps = [
            map(0x10_0000_0000, 3 * CHUNK, 7, 3 * CHUNK, 0),
            map(0x20_0000_0000, PAGE, 8, PAGE, 0),
        ];
        let mut pairs = Pairs::default();
        let first = 1000;
        // The second chunk of pool 7, 0x123 bytes in.
        let a = 0x10_0000_0000 + CHUNK + 0x123;
        assert_eq!(root_view(&maps, &mut pairs, first, a), (pair_index(first, 1), 0x123));
        // The same pool and chunk is the same pair; another pool is the next.
        assert_eq!(root_view(&maps, &mut pairs, first, a + 8), (pair_index(first, 1), 0x12b));
        assert_eq!(root_view(&maps, &mut pairs, first, 0x20_0000_0010).0, pair_index(first, 2));
        // Nothing mapped: the null view.
        assert_eq!(root_view(&maps, &mut pairs, first, 0x30_0000_0000), (pair_index(first, 0), 0));
    }

    #[test]
    fn sorted_root_views_match_linear_lookup_at_mapping_and_chunk_boundaries() {
        let start = (1 << 32) + 100;
        let maps = [
            map(start, 0, 1, 16, 0),
            map(start + 2, 8, 2, CHUNK + 4, CHUNK - 4),
            map(start + 10, 3, 3, 32, 17),
            map(start + 14, 0, 4, 16, 0),
            map(start + 17, 2, 2, CHUNK + 4, 1),
        ];
        // Try every prefix so each mapping is also tested as the final entry, and the table can be empty.
        for len in 0..=maps.len() {
            let maps = &maps[..len];
            let (mut sorted, mut linear) = (Pairs::default(), Pairs::default());
            for address in (start - 1..=start + 20).chain([0, u64::MAX]) {
                assert_eq!(
                    sorted_root_view(maps, &mut sorted, FIRST, address),
                    root_view(maps, &mut linear, FIRST, address),
                    "len {len}, address {address:#x}"
                );
                assert_eq!(sorted.keys, linear.keys);
            }
        }
    }

    #[test]
    fn root_view_uses_the_first_match_in_an_unsorted_slice() {
        let maps = [map(12, 4, 1, 32, 23), map(10, 10, 2, 16, 0)];
        let mut pairs = Pairs::default();
        assert_eq!(root_view(&maps, &mut pairs, FIRST, 13), (pair_index(FIRST, 1), 24));
        assert_eq!(pairs.keys[0].unwrap().pool, 1);
    }

    #[test]
    fn a_linear_run_follows_mappings_that_continue_the_pool() {
        // 64 KiB of pool 10 at its offset 0x10000, the next 64 KiB continuing it, then a 64 KiB
        // that is pool 10 elsewhere (an alias), then pool 11.
        let maps = [
            map(0x8_0000_0000, PAGE, 10, 1 << 30, 0x1_0000),
            map(0x8_0002_0000, PAGE, 10, 1 << 30, 0x9_0000),
            map(0x8_0001_0000, PAGE, 10, 1 << 30, 0x2_0000),
            map(0x8_0003_0000, PAGE, 11, PAGE, 0),
        ];
        let mut sorted: Vec<usize> = (0..maps.len()).collect();
        sorted.sort_by_key(|&i| maps[i].at);
        let (run, m, next) = linear_run(&maps, &sorted, 0x8_0000_0100, 1 << 20).unwrap();
        assert_eq!((run, m.offset), (2 * PAGE - 0x100, 0x1_0000));
        assert_eq!(next.map(|n| n.offset), Some(0x9_0000));
        // Stops once the limit is reached; nothing mapped is None.
        assert_eq!(linear_run(&maps, &sorted, 0x8_0000_0100, 0x100).unwrap().0, PAGE - 0x100);
        let (run, _, next) = linear_run(&maps, &sorted, 0x8_0003_0000, 1 << 20).unwrap();
        assert_eq!((run, next.is_none()), (PAGE, true));
        assert!(linear_run(&maps, &sorted, 0x9_0000_0000, 1 << 20).is_none());
    }

    /// Where a heap of a thousand title entries has its pairs.
    const FIRST: u32 = 1000;

    fn map(at: u64, len: u64, pool: usize, pool_len: u64, offset: u64) -> Mapping {
        Mapping {
            at,
            len,
            pool,
            base: 0x1_0000_0000 * pool,
            pool_len,
            offset,
        }
    }

    /// What the lookup says an address of the title is: the pair's view and where in the pool.
    fn resolve(words: &[u32], pairs: &Pairs, va: u64) -> Option<(usize, u64)> {
        let (view, offset) = lookup(words, va)?;
        let key = pairs.keys[((view - FIRST) / 2 - 1) as usize].unwrap();
        Some((key.pool, pairs.start(&key) + u64::from(offset)))
    }

    /// A rebuild searches the pair list once a run of pages sharing a pair, not once a page, and
    /// resolves the same: across a chunk boundary, and back to an earlier chunk.
    #[test]
    fn the_table_searches_the_pairs_once_a_chunk_run() {
        let mut pairs = Pairs::default();
        let maps = [
            // 64 pages of chunk 0, then 2 pages either side of the 2 GiB boundary, then chunk 0 again.
            map(0x10_0000_0000, 64 * PAGE, 1, 0x1_0000_0000, 0),
            map(0x20_0000_0000, 2 * PAGE, 1, 0x1_0000_0000, CHUNK - PAGE),
            map(0x30_0000_0000, PAGE, 1, 0x1_0000_0000, 0x10_0000),
        ];
        let before = SEARCHES.with(|n| n.get());
        let words = build(&maps, &mut pairs, FIRST);
        assert_eq!(SEARCHES.with(|n| n.get()) - before, 3, "a search a run of one pair (67 pages)");
        assert_eq!(resolve(&words, &pairs, 0x10_0000_0000 + 63 * PAGE + 8), Some((1, 63 * PAGE + 8)));
        assert_eq!(resolve(&words, &pairs, 0x20_0000_0000 + 4), Some((1, CHUNK - PAGE + 4)));
        assert_eq!(resolve(&words, &pairs, 0x20_0000_0000 + PAGE + 4), Some((1, CHUNK + 4)));
        assert_eq!(resolve(&words, &pairs, 0x30_0000_0000), Some((1, 0x10_0000)));
    }

    #[test]
    fn a_page_resolves_to_its_pool_offset() {
        let mut pairs = Pairs::default();
        // A pool of 4 MiB shown at two addresses: one above 4 GiB, one below, at an offset.
        let maps = [
            map(0x12_3450_0000, 0x40_0000, 1, 0x40_0000, 0),
            map(0x7000_0000, 0x10_0000, 1, 0x40_0000, 0x2_0000),
            map(0x20_0000_0000, 0x2_0000, 2, 0x2_0000, 0),
        ];
        let words = build(&maps, &mut pairs, FIRST);
        assert_eq!(resolve(&words, &pairs, 0x12_3450_0000), Some((1, 0)));
        assert_eq!(resolve(&words, &pairs, 0x12_3450_1234), Some((1, 0x1234)));
        assert_eq!(resolve(&words, &pairs, 0x12_347F_FFFC), Some((1, 0x2F_FFFC)));
        assert_eq!(resolve(&words, &pairs, 0x7000_0010), Some((1, 0x2_0010)));
        assert_eq!(resolve(&words, &pairs, 0x7000_0000 + 0xF_FFFC), Some((1, 0x2_0000 + 0xF_FFFC)));
        assert_eq!(resolve(&words, &pairs, 0x20_0001_0000), Some((2, 0x1_0000)));
        // Nothing past the mappings, nor in another 256 MiB region, nor above 40 bits.
        for va in [0x12_3490_0000, 0x7010_0000, 0x6FFF_0000, 0x55_0000_0040, 1 << 41, 0] {
            assert_eq!(resolve(&words, &pairs, va), None, "{va:#x}");
        }
        // Two views of the pool: one pair.
        assert_eq!(pairs.keys.len(), 2);
    }

    #[test]
    fn a_pool_bigger_than_a_chunk_has_a_pair_per_chunk_and_offsets_stay_in_the_view() {
        let mut pairs = Pairs::default();
        let len = 3 * CHUNK + 0x3_0000;
        let at = 0x40_0000_0000u64;
        let words = build(&[map(at, len, 5, len, 0)], &mut pairs, FIRST);
        for off in [0, CHUNK - 4, CHUNK, CHUNK + 4, 2 * CHUNK + 0x1234, 3 * CHUNK + 0x2_FFFC] {
            let r = resolve(&words, &pairs, at + off).unwrap();
            assert_eq!(r, (5, off), "{off:#x}");
            // The offset is inside the view of that pair (a chunk and a page long, to the pool's end).
            let (view, o) = lookup(&words, at + off).unwrap();
            let key = pairs.keys[((view - FIRST) / 2 - 1) as usize].unwrap();
            let (_, size) = pairs.span(&key);
            assert!(u64::from(o) + 4 <= u64::from(size), "{off:#x}");
        }
        assert_eq!(pairs.keys.len(), 4);
    }

    #[test]
    fn mappings_off_the_64k_grid_leave_null_pages() {
        let mut pairs = Pairs::default();
        // From 16 KiB past a 64 KiB boundary, to a 16 KiB-aligned pool offset: the first partial
        // page is null, the four whole ones after it are not, and the last partial one is null.
        let words = build(&[map(0x1000_4000, 0x4_C000, 1, 0x10_0000, 0x4000)], &mut pairs, FIRST);
        assert_eq!(resolve(&words, &pairs, 0x1000_4000), None);
        for va in [0x1001_0000u64, 0x1004_FFFC] {
            assert_eq!(resolve(&words, &pairs, va), Some((1, 0x4000 + va - 0x1000_4000)));
        }
        assert_eq!(resolve(&words, &pairs, 0x1005_0000), None);
        assert_eq!(resolve(&words, &pairs, 0x1010_0000), None);
        // A mapping whose last page runs past the pool is null there.
        let mut pairs = Pairs::default();
        let words = build(&[map(0x2000_0000, 0x2_0000, 1, 0x1_8000, 0)], &mut pairs, FIRST);
        assert_eq!(resolve(&words, &pairs, 0x2000_0000), Some((1, 0)));
        assert_eq!(resolve(&words, &pairs, 0x2001_0000), None);
    }

    #[test]
    fn views_are_stable_and_bounded() {
        let mut pairs = Pairs::default();
        let a = map(0x1000_0000, 0x1_0000, 1, 0x1_0000, 0);
        build(&[a], &mut pairs, FIRST);
        let first = pairs.keys.clone();
        // The same pool at another address, and one more pool: earlier pairs keep their numbers.
        build(&[a, map(0x2000_0000, 0x1_0000, 2, 0x1_0000, 0)], &mut pairs, FIRST);
        assert_eq!(pairs.keys[..1], first[..]);
        assert_eq!(pairs.keys.len(), 2);
        // Past the heap's reserved entries pages are null, not another pair's.
        let many: Vec<Mapping> = (0..PAIRS as u64 * 2)
            .map(|i| map(0x10_0000_0000 + i * PAGE, PAGE, 100 + i as usize, PAGE, 0))
            .collect();
        let words = build(&many, &mut pairs, FIRST);
        assert_eq!(pairs.keys.len(), PAIRS - 1);
        assert_eq!(resolve(&words, &pairs, 0x10_0000_0000 + 2 * PAGE).unwrap().0, 102);
        assert_eq!(resolve(&words, &pairs, 0x10_0000_0000 + (PAIRS as u64 * 2 - 1) * PAGE), None);
        // The pairs and the translator's own null views fit below the clamp.
        assert!(fits(1_000_000) && !fits(baremetal_shader::emit::NULL_BUFFER_VIEW as usize));
        // The last pair's entry may be the one just below the host's null texture views, no further.
        let most = baremetal_shader::emit::NULL_TEXTURE_VIEWS as usize - reserved();
        assert!(fits(most) && !fits(most + 1));
    }

    #[test]
    fn recycled_pairs_take_the_lowest_slot_and_publish_in_order() {
        let mut pairs = Pairs::default();
        let key = |pool| Pairs::region_key(pool, 0x2000_0000, 16 * PAGE, PAGE, PAGE);
        for i in 1..=10 {
            assert_eq!(pairs.pair(key(i)), Some(i as u32));
        }
        let epoch = pairs.epoch;
        assert_eq!(pairs.release(8), vec![8]);
        assert_eq!(pairs.release_where(|k, _, _| k.pool % 3 != 0), vec![3, 6, 9]);
        assert_eq!(pairs.release(2), vec![2]);
        for (pool, slot) in (11..).zip([2, 3, 6, 8, 9]) {
            assert_eq!(pairs.pair(key(pool)), Some(slot));
            assert_eq!(pairs.pair(key(pool)), Some(slot));
        }
        assert_eq!(pairs.keys.len(), 10);
        assert_eq!(pairs.changed_since(epoch).unwrap().collect::<Vec<_>>(), [7, 2, 5, 8, 1, 1, 2, 5, 7, 8]);
    }

    #[test]
    fn a_released_pools_pairs_go_to_the_next_pools() {
        let mut pairs = Pairs::default();
        // Every pair taken.
        let many: Vec<Mapping> = (0..PAIRS as u64)
            .map(|i| map(0x10_0000_0000 + i * PAGE, PAGE, 100 + i as usize, PAGE, 0))
            .collect();
        build(&many, &mut pairs, FIRST);
        assert_eq!(pairs.keys.len(), PAIRS - 1);
        let fresh = map(0x20_0000_0000, PAGE, 999, PAGE, 0);
        assert_eq!(resolve(&build(&[fresh], &mut pairs, FIRST), &pairs, 0x20_0000_0000), None);
        // Pool 105 goes: its pair (6) is the new pool's, and heaps must write their pairs again.
        let epoch = pairs.epoch;
        pairs.release(105);
        assert_ne!(pairs.epoch, epoch);
        let words = build(&[fresh], &mut pairs, FIRST);
        assert_eq!(resolve(&words, &pairs, 0x20_0000_0010), Some((999, 0x10)));
        assert_eq!(lookup(&words, 0x20_0000_0000).unwrap().0, pair_index(FIRST, 6));
        assert_eq!(pairs.keys.len(), PAIRS - 1);
    }

    #[test]
    fn build_fast_matches_legacy_across_chunks_and_edges() {
        let maps = vec![
            // Unaligned start/end + truncated by pool_len
            map(0x1000_4000, 0x4_C000, 1, 0x3_0000, 0x4000),
            // Crossing a 2 GiB chunk boundary and an L1 boundary (256 MiB)
            map(0x2000_0000, 0x1800_0000, 2, 0x1_0000_0000, 0x7F00_0000),
            // Crossing 40-bit limit
            map(0xFF_F000_0000, 0x2000_0000, 3, 0x4000_0000, 0),
        ];
        let mut p_legacy = Pairs::default();
        let mut p_fast = Pairs::default();
        let legacy = build(&maps, &mut p_legacy, FIRST);
        let fast = build_fast(&maps, &mut p_fast, FIRST);
        assert_eq!(fast, legacy);
        assert_eq!(p_fast.keys, p_legacy.keys);
    }

    const SHORT: u64 = 64 << 20;

    /// With short chunks a page resolves to the same place in its pool, through the pair of its
    /// own chunk, and a read that starts in a chunk's last page reaches the next page.
    #[test]
    fn short_chunks_resolve_every_page_to_its_pool_offset() {
        let mut pairs = Pairs::chunked(SHORT);
        assert_eq!(pairs.chunk(), SHORT);
        // A pool of 200 MiB shown whole, and a second mapping into its third chunk.
        let len = 200 << 20;
        let maps = [map(0x10_0000_0000, len, 1, len, 0), map(0x20_0000_0000, 4 * PAGE, 1, len, 2 * SHORT + 3 * PAGE)];
        let words = build(&maps, &mut pairs, FIRST);
        for at in [0, 8, SHORT - 4, SHORT, SHORT + PAGE + 12, 3 * SHORT + 77, len - 8] {
            assert_eq!(resolve(&words, &pairs, 0x10_0000_0000 + at), Some((1, at)), "{at:#x}");
        }
        assert_eq!(resolve(&words, &pairs, 0x20_0000_0000 + PAGE + 4), Some((1, 2 * SHORT + 4 * PAGE + 4)));
        // Four chunks, four pairs, each a chunk and a page long but the last.
        let keys: Vec<PairKey> = pairs.keys.iter().flatten().copied().collect();
        assert_eq!(keys.iter().map(|k| k.chunk).collect::<Vec<_>>(), [0, 2, 4, 6]);
        assert_eq!(pairs.span(&keys[1]), (SHORT, (SHORT + PAGE) as u32));
        assert_eq!(pairs.span(&keys[3]), (3 * SHORT, (len - 3 * SHORT) as u32));
        // The offset in the view stays inside it at a chunk's last page.
        let (_, offset) = lookup(&words, 0x10_0000_0000 + SHORT - 4).unwrap();
        assert_eq!(u64::from(offset), SHORT - 4);
        // The fast builder makes the same table.
        let mut fast = Pairs::chunked(SHORT);
        assert_eq!(build_fast(&maps, &mut fast, FIRST), words);
        assert_eq!(fast.keys, pairs.keys);
    }

    /// A chunk that is not live has no pair and null pages; its first page is shown by the chunk
    /// before when that one is live.
    #[test]
    fn a_chunk_the_title_put_nothing_in_has_no_view() {
        let mut pairs = Pairs::chunked(SHORT);
        let len = 4 * SHORT;
        let maps = [map(0x10_0000_0000, len, 1, len, 0), map(0x30_0000_0000, 2 * SHORT, 2, 2 * SHORT, 0)];
        // Pool 1: chunks 1 and 3 live. Pool 2: nothing.
        let live = |pool: usize, c: u64| pool == 1 && (c == 1 || c == 3);
        let words = build_live(&maps, &mut pairs, FIRST, &live);
        let at = |o: u64| resolve(&words, &pairs, 0x10_0000_0000 + o);
        assert_eq!(at(0), None);
        assert_eq!(at(SHORT - 8), None);
        assert_eq!(at(SHORT), Some((1, SHORT)));
        assert_eq!(at(2 * SHORT - 8), Some((1, 2 * SHORT - 8)));
        // Chunk 2 is not live: its first page is inside chunk 1's view, the rest is null.
        assert_eq!(at(2 * SHORT + 100), Some((1, 2 * SHORT + 100)));
        let (view, offset) = lookup(&words, 0x10_0000_0000 + 2 * SHORT + 100).unwrap();
        assert_eq!((view, u64::from(offset)), (lookup(&words, 0x10_0000_0000 + SHORT).unwrap().0, SHORT + 100));
        assert_eq!(at(2 * SHORT + PAGE), None);
        assert_eq!(at(3 * SHORT + 5), Some((1, 3 * SHORT + 5)));
        assert_eq!(resolve(&words, &pairs, 0x30_0000_0000 + 16), None);
        // Two pairs in all: nothing was made for a chunk that is not live.
        assert_eq!(pairs.keys.iter().flatten().count(), 2);
        // Every chunk live is the plain table.
        let mut all = Pairs::chunked(SHORT);
        assert_eq!(build_live(&maps, &mut all, FIRST, &|_, _| true), build(&maps, &mut Pairs::chunked(SHORT), FIRST));
    }

    /// A root view's pair starts at or before its address and shows half a chunk or more from
    /// it; with long chunks it is the table's pair, as before.
    #[test]
    fn a_root_view_with_short_chunks_reaches_half_a_chunk() {
        let mut pairs = Pairs::chunked(SHORT);
        let len = 4 * SHORT;
        let maps = [map(0x10_0000_0000, len, 1, len, 0)];
        for o in [0, 5, SHORT / 2 - 1, SHORT / 2, SHORT - 1, SHORT, 3 * SHORT + SHORT / 2 + 9] {
            let (view, offset) = root_view(&maps, &mut pairs, FIRST, 0x10_0000_0000 + o);
            let key = pairs.keys[((view - FIRST) / 2 - 1) as usize].unwrap();
            let (from, size) = pairs.span(&key);
            assert_eq!(from + u64::from(offset), o);
            let reach = u64::from(size) - u64::from(offset);
            assert!(reach >= (len - o).min(SHORT / 2 + PAGE), "{o:#x}: reach {reach:#x}");
        }
        // An address in a chunk's second half has the pair that starts there, not the table's.
        let (view, _) = root_view(&maps, &mut pairs, FIRST, 0x10_0000_0000 + SHORT - 1);
        assert_eq!(pairs.keys[((view - FIRST) / 2 - 1) as usize].unwrap().chunk, 1);
        let mut long = Pairs::default();
        let (view, offset) = root_view(&maps, &mut long, FIRST, 0x10_0000_0000 + SHORT - 1);
        assert_eq!((long.keys[((view - FIRST) / 2 - 1) as usize].unwrap().chunk, u64::from(offset)), (0, SHORT - 1));
    }

    /// Pairs of chunks that lost their views are freed, the others keep their numbers, and a
    /// pair at a half chunk lies over two chunks.
    #[test]
    fn pairs_of_chunks_without_a_view_are_freed() {
        let mut pairs = Pairs::chunked(SHORT);
        let len = 4 * SHORT;
        let m = map(0x10_0000_0000, len, 1, len, 0);
        let keys = [pairs.table_key(&m, 0), pairs.root_key(&m, SHORT + SHORT / 2 + 1), pairs.table_key(&m, 3 * SHORT)];
        let numbers: Vec<u32> = keys.iter().map(|k| pairs.pair(*k).unwrap()).collect();
        assert_eq!(numbers, [1, 2, 3]);
        assert_eq!(pairs.chunks_of(&keys[0]), (0, 0));
        assert_eq!(pairs.chunks_of(&keys[1]), (1, 2));
        let epoch = pairs.epoch;
        // Chunk 2 keeps its view: the pair over chunks 1 and 2 stays, the others go.
        let freed = pairs.release_where(|_, first, last| (first..=last).any(|c| c == 2));
        assert_eq!(freed, [1, 3]);
        assert_eq!(pairs.keys, [None, Some(keys[1]), None]);
        assert_ne!(pairs.epoch, epoch);
        // A freed slot is the next pair's.
        assert_eq!(pairs.pair(keys[2]), Some(1));
    }

    /// The buffer a command is given for a range of a pool is, byte for byte, the buffer of the
    /// pair that shows the same place: the table's pair for a range inside a chunk, the pair a
    /// root view at the half chunk has for one across a chunk's end. So the host makes one
    /// buffer for both and the GPU counts the pool's pages once.
    #[test]
    fn a_commands_buffer_is_the_buffer_of_a_pair() {
        use baremetal_backend::backend::pool_chunk_window;
        let pairs = Pairs::chunked(SHORT);
        let len = 3 * SHORT + 5 * PAGE;
        let m = map(0x10_0000_0000, len, 1, len, 0);
        let window = |off: u64, size: u64| {
            pool_chunk_window(len as usize, SHORT as usize, PAGE as usize, off as usize, size as usize)
                .map(|(from, length)| (from as u64, length as u32))
        };
        // Inside a chunk, in either half: the table's pair.
        for (off, size) in [(0, 1), (SHORT - PAGE, PAGE), (SHORT + SHORT / 2 + 7, SHORT / 4), (3 * SHORT + PAGE, PAGE)] {
            assert_eq!(window(off, size), Some(pairs.span(&pairs.table_key(&m, off))), "{off:#x}");
        }
        // Across a chunk's end: the pair that starts at the half chunk before it.
        let off = 2 * SHORT - 3 * PAGE;
        assert_eq!(window(off, SHORT / 2), Some(pairs.span(&pairs.root_key(&m, off))));
        assert_eq!(pairs.root_key(&m, off).chunk, 3);
        // The last pair ends with the pool, and so does the command's buffer.
        assert_eq!(window(3 * SHORT + PAGE, PAGE), Some((3 * SHORT, 5 * PAGE as u32)));
    }

    /// With views over runs of pages: a page in a run reads through the run's pair at its place
    /// in the run, by whichever address the title mapped it at; a page in no run is a null
    /// page; a pair shows its run and nothing more.
    #[test]
    fn the_table_of_runs_shows_the_pages_in_them() {
        let mut pairs = Pairs::chunked(SHORT);
        let len = 40 * PAGE + 0x4000;
        // The pool at one address, and three of its pages again at another.
        let maps = [map(0x10_0000_0000, 40 * PAGE, 1, len, 0), map(0x20_0000_0000, 3 * PAGE, 1, len, 8 * PAGE)];
        let runs = [(2 * PAGE, 3 * PAGE), (8 * PAGE, 2 * PAGE), (39 * PAGE, PAGE + 0x4000)];
        let run = |pool: usize, at: u64| {
            (pool == 1).then(|| runs.iter().copied().find(|&(from, size)| at >= from && at < from + size)).flatten()
        };
        let words = build_regions(&maps, &mut pairs, FIRST, &run);
        assert_eq!(pairs.keys.len(), 3);
        assert_eq!(resolve(&words, &pairs, 0x10_0000_0000 + 3 * PAGE + 5), Some((1, 3 * PAGE + 5)));
        assert_eq!(resolve(&words, &pairs, 0x10_0000_0000 + 9 * PAGE), Some((1, 9 * PAGE)));
        assert_eq!(resolve(&words, &pairs, 0x20_0000_0000 + PAGE + 1), Some((1, 9 * PAGE + 1)));
        assert_eq!(resolve(&words, &pairs, 0x10_0000_0000 + 39 * PAGE + 7), Some((1, 39 * PAGE + 7)));
        assert_eq!(resolve(&words, &pairs, 0x10_0000_0000 + PAGE), None);
        assert_eq!(resolve(&words, &pairs, 0x10_0000_0000 + 5 * PAGE), None);
        assert_eq!(resolve(&words, &pairs, 0x20_0000_0000 + 2 * PAGE), None, "pool page 10 is in no run");
        let spans: Vec<(u64, u32)> = pairs.keys.iter().map(|k| pairs.span(&k.unwrap())).collect();
        assert_eq!(spans, [(2 * PAGE, 3 * PAGE as u32), (8 * PAGE, 2 * PAGE as u32), (39 * PAGE, (PAGE + 0x4000) as u32)]);
        // A root view in a run: the run's pair, and how far in.
        assert_eq!(region_root_view(&maps[0], &mut pairs, FIRST, 9 * PAGE + 3, runs[1]), (pair_index(FIRST, 2), PAGE as u32 + 3));
        // The same table again takes no new pair; a run that went leaves its slot to the next.
        let epoch = pairs.epoch;
        assert_eq!(build_regions(&maps, &mut pairs, FIRST, &run), words);
        assert_eq!((pairs.keys.len(), pairs.epoch), (3, epoch));
        assert_eq!(pairs.release_where(|k, _, _| Pairs::region(k) != Some(runs[1])), [2]);
        let other = Pairs::region_key(1, 0, len, 20 * PAGE, PAGE);
        assert_eq!(Pairs::region(&other), Some((20 * PAGE, PAGE)));
        assert_eq!(pairs.pair(other), Some(2));
        assert!(pairs.epoch > epoch, "a slot that changed hands");
        // A heap that wrote the pairs at `epoch` writes slot 1 (pair 2) again, twice over.
        assert_eq!(pairs.changed_since(epoch).unwrap().collect::<Vec<_>>(), [1, 1]);
        assert_eq!(pairs.changed_since(pairs.epoch).unwrap().count(), 0);
        assert!(pairs.changed_since(pairs.epoch + 1).is_none());
        // A chunk's key is not a run's.
        assert_eq!(Pairs::region(&pairs.table_key(&maps[0], 0)), None);
    }

    /// With idle runs let go (`BAREMETAL_POOL_RUNS_IDLE=<frames>`) a region whose mapped pages
    /// are in no run keeps its level-2 block: its pages read as null pages all the same, but a
    /// lookup's mark there names the page. Without, the table is as it was.
    #[test]
    fn a_region_without_runs_keeps_its_block_when_asked() {
        let len = 40 * PAGE;
        // Pool 1 at one region and pages 8-10 of it again at another; pool 2 at a third, no run.
        let maps = [
            map(0x10_0000_0000, len, 1, len, 0),
            map(0x20_0000_0000, 3 * PAGE, 1, len, 8 * PAGE),
            map(0x30_0000_0000, 8 * PAGE, 2, 8 * PAGE, 0),
        ];
        let run = |pool: usize, at: u64| (pool == 1 && (2 * PAGE..5 * PAGE).contains(&at)).then_some((2 * PAGE, 3 * PAGE));
        let (mut lean, mut kept) = (Pairs::chunked(SHORT), Pairs::chunked(SHORT));
        let without = build_regions(&maps, &mut lean, FIRST, &run);
        assert_eq!(build_regions_keeping(&maps, &mut lean, FIRST, false, &run), without);
        let with = build_regions_keeping(&maps, &mut kept, FIRST, true, &run);
        // The regions that have a block, by block (`use_marks::regions_of_blocks`).
        let blocks = |words: &[u32]| {
            let mut of: Vec<(u32, usize)> = (0..LEVEL_1).filter(|&l1| words[l1] != 0).map(|l1| (words[l1], l1)).collect();
            of.sort_unstable();
            of.into_iter().map(|(_, l1)| l1).collect::<Vec<_>>()
        };
        assert_eq!(blocks(&without), [0x100]);
        assert_eq!(blocks(&with), [0x100, 0x200, 0x300]);
        // Every address reads the same through either table.
        for at in [0x10_0000_0000, 0x10_0000_0000 + 3 * PAGE + 9, 0x20_0000_0000 + PAGE, 0x30_0000_0000 + 5 * PAGE, 0x40_0000_0000] {
            assert_eq!(resolve(&with, &kept, at), resolve(&without, &lean, at), "{at:#x}");
        }
        assert_eq!(resolve(&with, &kept, 0x10_0000_0000 + 3 * PAGE + 9), Some((1, 3 * PAGE + 9)));
        // A mark at a page in no run (`block × 4096 + page`) names it: its block is its region's.
        for page in [0x20_0000_0000 + PAGE, 0x30_0000_0000 + 5 * PAGE] {
            let block = with[(page >> 28) as usize] as usize;
            assert_ne!(block, 0, "{page:#x}");
            assert_eq!(blocks(&with)[block - 1] as u64, page >> 28);
        }
    }

    /// Of runs `(pool, from, size)`, in order and none over another as `regions::Regions` keeps
    /// them: the run of `pool` that holds byte `at`.
    fn find_in(runs: &[(usize, u64, u64)], pool: usize, at: u64) -> Option<(u64, u64)> {
        runs.iter().find(|r| r.0 == pool && r.1 <= at && at < r.1 + r.2).map(|r| (r.1, r.2))
    }

    /// Where the first run of `pool` after byte `at` starts.
    fn next_in(runs: &[(usize, u64, u64)], pool: usize, at: u64) -> Option<u64> {
        runs.iter().filter(|r| r.0 == pool && r.1 > at).map(|r| r.1).min()
    }

    /// Passing over the pages no run holds makes the table a page-by-page walk makes, and asks
    /// for the same pairs in the same order: random pools, mappings (some not on a page, some
    /// past their pool's end or past 40 bits, two over the same pages) and runs (some ending
    /// inside a page, one cut short by the pool's end), with and without kept blocks.
    #[test]
    fn skipping_the_pages_in_no_run_makes_the_same_table() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut rand = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n.max(1)
        };
        for round in 0..400 {
            let pools = 1 + rand(3) as usize;
            let mut runs = Vec::new();
            let mut lens = Vec::new();
            for pool in 1..=pools {
                let len = (1 + rand(600)) * PAGE + if rand(3) == 0 { rand(PAGE) } else { 0 };
                lens.push(len);
                let mut at = rand(8) * PAGE;
                while at < len {
                    let size = (1 + rand(40)) * PAGE - if rand(4) == 0 { 1 + rand(PAGE - 1) } else { 0 };
                    if rand(3) != 0 {
                        runs.push((pool, at, size.min(len - at)));
                    }
                    at += size.next_multiple_of(PAGE) + rand(30) * PAGE;
                }
            }
            let mut maps = Vec::new();
            for _ in 0..1 + rand(6) {
                let pool = 1 + rand(pools as u64) as usize;
                let len = lens[pool - 1];
                let offset = rand(len / PAGE + 4) * PAGE + if rand(4) == 0 { rand(PAGE) } else { 0 };
                let at = if rand(8) == 0 { (1 << 40) - rand(64) * PAGE } else { ((1 + rand(0x3F)) << 28) | (rand(0x800) * PAGE) };
                let at = at + if rand(5) == 0 { rand(PAGE) } else { 0 };
                maps.push(map(at, rand(len / PAGE + 64) * PAGE + rand(2) * 0x4000, pool, len, offset));
            }
            if rand(4) == 0 {
                maps.push(maps[0]);
            }
            let (find, next) = (|p, a| find_in(&runs, p, a), |p, a| next_in(&runs, p, a));
            for keep in [false, true] {
                let (mut walked, mut skipped) = (Pairs::chunked(SHORT), Pairs::chunked(SHORT));
                let want = build_regions_keeping(&maps, &mut walked, FIRST, keep, &find);
                let got = build_regions_skipping(&maps, &mut skipped, FIRST, keep, &find, &next);
                assert!(got == want, "round {round}, keep {keep}: {maps:x?} {runs:x?}");
                assert_eq!(skipped.keys, walked.keys, "round {round}, keep {keep}");
            }
        }
    }

    #[test]
    fn an_in_place_page_table_clears_old_blocks_and_respects_partial_page_splits() {
        let pool_len = 128 * PAGE;
        let title = (1 << 28) - 8 * PAGE;
        let contiguous: Vec<_> = (0..32).map(|i| map(title + i * PAGE, PAGE, 1, pool_len, i * PAGE)).collect();
        let edges = [
            map(title, PAGE / 2, 1, pool_len, 0),
            map(title + PAGE / 2, PAGE / 2, 1, pool_len, PAGE / 2),
            map(title + PAGE, PAGE, 1, pool_len, PAGE),
            map(title + 2 * PAGE, PAGE, 1, pool_len, 6 * PAGE),
            map(title + 3 * PAGE, PAGE, 2, pool_len, 7 * PAGE),
        ];
        let runs = [(1, 0, 4 * PAGE), (1, 9 * PAGE, 10 * PAGE), (2, 0, 20 * PAGE)];
        let find = |p, a| find_in(&runs, p, a);
        let next = |p, a| next_in(&runs, p, a);
        let mut scratch = Vec::new();
        let (mut old, mut new) = (Pairs::default(), Pairs::default());
        for (i, maps) in [&contiguous[..], &edges, &[], &contiguous[..8], &edges, &contiguous].into_iter().enumerate() {
            scratch.fill(0xDead_Beef);
            let first = FIRST + 16 * i as u32;
            let keep = i % 2 == 0;
            let reference = build_regions_keeping(maps, &mut old, first, keep, &find);
            build_regions_skipping_into(maps, &mut new, first, keep, &find, &next, &mut scratch);
            assert!(scratch == reference, "stale or merged word on iteration {i}");
            assert_eq!(old.keys, new.keys);
            assert_eq!(old.epoch, new.epoch);
            assert_eq!(old.release(1), new.release(1));
        }
    }

    /// A rebuild asks where runs are once a run or a gap between runs, not once a title page:
    /// 4 GiB of a pool mapped, two runs in it. The page-by-page walk asks 65,536 times.
    #[test]
    fn the_table_of_runs_asks_once_a_run_not_once_a_page() {
        let len = 1 << 32;
        let maps = [map(0x10_0000_0000, len, 1, len, 0)];
        let runs = [(1, 0x1000_0000, 3 * PAGE), (1, 0x9000_0000, 64 * PAGE)];
        let (find, next) = (|p, a| find_in(&runs, p, a), |p, a| next_in(&runs, p, a));
        let asked = std::cell::Cell::new(0);
        let counted_find = |pool, at| {
            asked.set(asked.get() + 1);
            find(pool, at)
        };
        let counted_next = |pool, at| {
            asked.set(asked.get() + 1);
            next(pool, at)
        };
        for keep in [false, true] {
            asked.set(0);
            let words = build_regions_skipping(&maps, &mut Pairs::chunked(SHORT), FIRST, keep, &counted_find, &counted_next);
            assert!(asked.get() <= 8, "{} lookups", asked.get());
            assert_eq!(words, build_regions_keeping(&maps, &mut Pairs::chunked(SHORT), FIRST, keep, &find));
        }
        asked.set(0);
        build_regions_keeping(&maps, &mut Pairs::chunked(SHORT), FIRST, true, &counted_find);
        assert!(asked.get() >= 65_000, "the walk asks once a page");
    }
}
