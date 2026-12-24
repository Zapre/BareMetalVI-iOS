//! Views of the pools by page (`BAREMETAL_POOL_PAIRS=pages`): which title pages of a pool the
//! GPU can reach, and the runs of them that get a buffer and a view pair each.
//!
//! A chunk of a pool ([`super::live`]) is 64 MiB, and a GPU counts a buffer by its length. The
//! title maps the pages of its streaming pool one at a time, some into the address space it
//! made for the CPU and some into the one it made for the GPU, so a chunk that holds one page
//! the GPU reads is all counted, with the CPU's pages in it: a phone refused command buffers
//! in the world with 102 chunks viewed (6.5 GiB), of which the title had mapped 1.9 GiB for
//! the CPU only. Here a view is over a run of pages the GPU can reach instead, as long as the
//! run is; the page table ([`super::addr::build_regions`]) names the run a page is in.
//!
//! A run is made for pages no run holds yet and is never moved or grown (a buffer over it is
//! in heap entries and in page tables that work in flight still reads), so what the title maps
//! and unmaps makes and drops runs and leaves the others alone. A run goes when none of its
//! pages is one the GPU can reach any more.
//! shortcut: a run whose pages were given to the CPU one by one stays whole until the last is,
//! so the runs of a pool that churns come to cover more than the GPU's pages; the memory trace
//! says by how much.
//!
//! A range a command names (a buffer view, a vertex buffer, a root view) that no run holds
//! whole gets a run of its own ([`Regions::hold`]): what the title said of a page is not
//! trusted over what it does with it. Where no run is in the way it is one of the pool's own,
//! which the page table shows too; it goes when no command asked for it for a while and none
//! of its pages is one the GPU can reach.

use baremetal_core::fast_hash::FxHashMap;

/// A title page: what the page table has an entry for.
pub const PAGE: u64 = 1 << 16;
/// The longest run one view shows (a view's size is 32 bits, and a buffer has a longest too).
pub const LONGEST: u64 = 1 << 30;
/// The longest run in a pool whose pages a pager of the title hands out and takes back
/// ([`super::give_back`]): a run lives until the last of its pages is let go, and its buffer
/// keeps them all in memory until then, so a short run goes soon after its resource does.
pub const LONGEST_PAGED: u64 = 1 << 20;
/// How far a root view is taken to reach ([`Regions::reach`]): its length is not known. With
/// chunks it reaches half a chunk at the least (32 MiB), which no buffer bound that way comes
/// near; this is also the grid the runs made for root views lie on.
pub const REACH: u64 = 8 << 20;
/// How much more specific a mapping for the CPU only must be than the shortest one for the GPU
/// over the same page to hide it: the pool's own mapping is thousands of pages long and a
/// piece mapped into the CPU's address space a few, while two pieces of like length over one
/// page say nothing of which the GPU uses.
pub(crate) const SPECIFIC: u64 = 64;

/// A mapping of a pool as the title made it: `len` bytes at `offset` of pool `pool`, and
/// whether it mapped them for the CPU only (`false` also where nothing is known).
#[derive(Clone, Copy, Debug)]
pub struct Piece {
    pub pool: usize,
    pub offset: u64,
    pub len: u64,
    pub cpu_only: bool,
}

/// Whether `bits` has the bit of `page`.
pub fn bit(bits: &[u64], page: u64) -> bool {
    bits.get((page / 64) as usize).is_some_and(|w| w >> (page % 64) & 1 != 0)
}

/// `BAREMETAL_POOL_PAGES_SHOW`: whether a page the GPU can reach gets its view as soon as it is
/// mapped (`mapped`), or only once a scan has found data in its chunk (`written`). Unset or
/// anything else: `default`.
///
/// The scan looks every 200 ms, and a table given out before it found a chunk shows no page of
/// that chunk: a shader that reads there reads zeros. A phone's census counted 26 of 75 chunks
/// found that way as late. A shader that reads zero where the title put an offset then works
/// at the start of whatever it was to work in; the title's one view over its command pages and
/// the two regions after them starts with the command pages.
pub fn by_mapping(value: Option<&str>, default: bool) -> bool {
    match value.map(str::trim) {
        Some("mapped") => true,
        Some("written") => false,
        _ => default,
    }
}

/// Which title pages of each pool the GPU can reach, a bit a page: those some mapping shows
/// that is not for the CPU only, but for a page a much shorter mapping gives to the CPU alone
/// (the title maps its streaming pool whole for the GPU, and pages of it again, one by one,
/// into the address space it made for the CPU).
pub fn reachable(pieces: &[Piece]) -> FxHashMap<usize, Vec<u64>> {
    // The pools by number, which keeps a span small: with 20,000 of them that halves the time.
    let (mut numbers, mut pools) = (FxHashMap::default(), Vec::new());
    let mut spans = Vec::with_capacity(pieces.len());
    for of in pieces.chunk_by(|a, b| a.pool == b.pool) {
        let pool = *numbers.entry(of[0].pool).or_insert_with(|| {
            pools.push(of[0].pool);
            pools.len() as u32 - 1
        });
        spans.extend(of.iter().filter(|p| p.len != 0).map(|p| Span::of(pool, p)));
    }
    spans.sort_unstable_by_key(|s| u64::from(s.pool) << 32 | u64::from(s.order));
    spans.chunk_by(|a, b| a.pool == b.pool).map(|of| (pools[of[0].pool as usize], shown(of))).collect()
}

/// The pages of a piece, and its place among those of its pool.
#[derive(Clone, Copy)]
pub(super) struct Span {
    pub(super) pool: u32,
    /// The shortest CPU-only piece over a page decides, so they come by length: twice that and one. A
    /// piece for the GPU counts over CPU-only ones of `pages / SPECIFIC + 1` pages and more, and comes
    /// right before those.
    order: u32,
    first: u32,
    last: u32,
}

impl Span {
    pub(super) fn of(pool: u32, p: &Piece) -> Self {
        // A pool has fewer than 2^31 pages: that would be 128 TiB.
        let (first, last) = ((p.offset / PAGE) as u32, ((p.offset + (p.len - 1)) / PAGE) as u32);
        let pages = last - first + 1;
        let order = if p.cpu_only { pages * 2 + 1 } else { (pages / SPECIFIC as u32 + 1) * 2 };
        Self { pool, order, first, last }
    }

    /// The next piece in order, over what those before it left.
    fn over(&self, seen: &mut [[u64; 2]], reach: &mut [u64]) {
        if self.order.is_multiple_of(2) {
            self.words().for_each(|(i, w)| seen[i][0] |= w);
        } else {
            for (i, w) in self.words() {
                let [gpu, cpu] = &mut seen[i];
                // The first CPU-only piece over a page: the GPU has it if it counts over this one.
                reach[i] |= w & !*cpu & *gpu;
                *cpu |= w;
            }
        }
    }

    /// The words of a pool's bits the pages are in, with their bits.
    pub(super) fn words(&self) -> impl Iterator<Item = (usize, u64)> {
        let (lo, hi) = ((self.first / 64) as usize, (self.last / 64) as usize);
        let (left, right) = (u64::MAX << (self.first % 64), u64::MAX >> (63 - self.last % 64));
        (lo..hi + 1).map(move |i| {
            let (from, to) = (if i == lo { left } else { u64::MAX }, if i == hi { right } else { u64::MAX });
            (i, from & to)
        })
    }
}

/// The order of a piece for the GPU under [`SPECIFIC`] pages, which counts over every CPU-only one,
/// and of a CPU-only piece of one page, which counts over every other for the GPU.
pub(super) const SHORT: u32 = 2;
pub(super) const ONE_HIDDEN: u32 = 3;

impl Span {
    pub(super) fn order(&self) -> u32 {
        self.order
    }

    pub(super) fn word_range(&self) -> std::ops::RangeInclusive<usize> {
        (self.first / 64) as usize..=(self.last / 64) as usize
    }
}

/// [`shown`] where the pages of the [`SHORT`] and [`ONE_HIDDEN`] pieces are given as bits a word,
/// `[short, hidden]`, and `rest` holds the others, in any order.
pub(super) fn shown_of(mut words: Vec<[u64; 2]>, rest: &mut [Span]) -> Vec<u64> {
    let len = rest.iter().map(|s| s.last as usize / 64 + 1).max().unwrap_or(0).max(words.len());
    words.resize(len, [0; 2]);
    let mut reach: Vec<u64> = words.iter().map(|[short, hidden]| short & hidden).collect();
    rest.sort_unstable_by_key(|s| s.order);
    for s in rest {
        s.over(&mut words, &mut reach);
    }
    reach.iter_mut().zip(&words).for_each(|(reach, [gpu, cpu])| *reach |= gpu & !cpu);
    reach
}

/// The pages of one pool the GPU can reach, of its pieces in order.
fn shown(spans: &[Span]) -> Vec<u64> {
    let len = spans.iter().map(|s| s.last / 64 + 1).max().unwrap_or(0) as usize;
    // Of each word of pages: those of a piece for the GPU so far, and those of a CPU-only one.
    let (mut seen, mut reach) = (vec![[0u64; 2]; len], vec![0u64; len]);
    for s in spans {
        s.over(&mut seen, &mut reach);
    }
    reach.iter_mut().zip(&seen).for_each(|(reach, [gpu, cpu])| *reach |= gpu & !cpu);
    reach
}

/// [`reachable`] by its words, page by page.
#[cfg(test)]
fn reachable_by_length(pieces: &[Piece]) -> FxHashMap<usize, Vec<u64>> {
    // Per page: the pages of the shortest mapping for the GPU and for the CPU only (0: none).
    let mut least: FxHashMap<usize, Vec<[u32; 2]>> = FxHashMap::default();
    for p in pieces.iter().filter(|p| p.len != 0) {
        let (first, end) = (p.offset / PAGE, (p.offset + p.len).div_ceil(PAGE));
        let pages = least.entry(p.pool).or_default();
        if pages.len() < end as usize {
            pages.resize(end as usize, [0; 2]);
        }
        let len = (end - first).min(u64::from(u32::MAX)) as u32;
        for page in &mut pages[first as usize..end as usize] {
            let slot = &mut page[usize::from(p.cpu_only)];
            *slot = if *slot == 0 { len } else { (*slot).min(len) };
        }
    }
    least
        .into_iter()
        .map(|(pool, pages)| {
            let mut bits = vec![0u64; pages.len().div_ceil(64)];
            for (page, &[gpu, cpu]) in pages.iter().enumerate() {
                if gpu != 0 && (cpu == 0 || u64::from(gpu) < SPECIFIC * u64::from(cpu)) {
                    bits[page / 64] |= 1 << (page % 64);
                }
            }
            (pool, bits)
        })
        .collect()
}

/// For the memory trace: the bytes of `bits`' pages, and the bytes of the blocks of
/// `block` pages that hold one of them (what views of that length would have to show).
pub fn in_blocks(bits: &[u64], block: u64) -> (u64, u64) {
    let pages = bits.len() as u64 * 64;
    let (mut set_pages, mut blocks) = (0u64, 0u64);
    let mut at = 0;
    while at < pages {
        let n = (at..(at + block).min(pages)).filter(|&p| bit(bits, p)).count() as u64;
        set_pages += n;
        blocks += u64::from(n != 0);
        at += block;
    }
    (set_pages * PAGE, blocks * block * PAGE)
}

#[derive(Default)]
struct Pool {
    len: u64,
    /// The longest run [`Regions::cover`] makes in this pool (0: [`LONGEST`]).
    longest: u64,
    /// `(from, length)` in bytes of the pool, in order, none over another.
    main: Vec<(u64, u64)>,
    /// The runs of `main` made for a range a command named, by where they start: the frame
    /// each was last asked for.
    named: FxHashMap<u64, u64>,
    /// Runs for ranges commands named where runs of `main` were in the way, and the frame each
    /// was last asked for. They lie over runs of `main` and may lie over each other.
    extra: Vec<(u64, u64, u64)>,
}

/// What [`Regions`] holds, for the memory trace.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Census {
    pub runs: u64,
    pub bytes: u64,
    /// Of `runs`, those made for a range a command named.
    pub named_runs: u64,
    pub extra_runs: u64,
    pub extra_bytes: u64,
    pub made: u64,
    pub dropped: u64,
}

/// The runs of pools by page ([`Regions::by_page`]): per page, how many runs start at or before
/// it, so that the run a byte is in and the next run after it are found with no search. A pool
/// with a run that does not start on a page (none today) is searched.
pub struct ByPage<'a> {
    pools: baremetal_core::fast_hash::HashMap<usize, PoolPages<'a>>,
}

/// A pool's runs, and per page how many start at or before it (`None`: searched).
struct PoolPages<'a> {
    runs: &'a [(u64, u64)],
    starts: Option<Vec<u32>>,
}

impl<'a> ByPage<'a> {
    /// `(pool, its length, its runs in order, none over another)`.
    pub fn new(pools: impl Iterator<Item = (usize, u64, &'a [(u64, u64)])>) -> ByPage<'a> {
        let pools = pools
            .map(|(pool, len, runs)| {
                let pages = runs.last().map_or(0, |r| r.0 + r.1).max(len).div_ceil(PAGE);
                let paged = runs.iter().all(|r| r.0 % PAGE == 0) && runs.len() < u32::MAX as usize && pages < 1 << 32;
                let starts = paged.then(|| {
                    // Fill between successive starts. From the last start to the
                    // end of the pool, before() already defaults to runs.len().
                    let last = runs.last().map_or(0, |r| r.0 / PAGE);
                    let mut counts = Vec::with_capacity(last as usize);
                    for (i, &(start, _)) in runs.iter().enumerate() {
                        counts.resize((start / PAGE) as usize, i as u32);
                    }
                    counts
                });
                (pool, PoolPages { runs, starts })
            })
            .collect();
        ByPage { pools }
    }

    /// The runs of `pool`, and how many of them start at or before byte `at`.
    fn before(&self, pool: usize, at: u64) -> Option<(&'a [(u64, u64)], usize)> {
        let PoolPages { runs, starts } = self.pools.get(&pool)?;
        let n = match starts {
            // Runs start on pages: those at or before `at` are those at or before its page.
            Some(starts) => starts.get((at / PAGE) as usize).map_or(runs.len(), |&n| n as usize),
            None => runs.partition_point(|r| r.0 <= at),
        };
        Some((runs, n))
    }

    /// Each pool's runs, in order: what [`Self::find`] and [`Self::next_start`] answer from.
    pub fn runs(&self) -> impl Iterator<Item = (usize, &'a [(u64, u64)])> + '_ {
        self.pools.iter().map(|(&pool, p)| (pool, p.runs))
    }

    /// [`Regions::find`].
    pub fn find(&self, pool: usize, at: u64) -> Option<(u64, u64)> {
        let (runs, n) = self.before(pool, at)?;
        runs[..n].last().copied().filter(|&(from, len)| at < from + len)
    }

    /// [`Regions::next_start`].
    pub fn next_start(&self, pool: usize, at: u64) -> Option<u64> {
        let (runs, n) = self.before(pool, at)?;
        runs.get(n).map(|r| r.0)
    }
}

/// The runs of each pool's pages that have a view.
pub struct Regions {
    /// Pages the GPU cannot reach that a run goes over to hold the next ones it can.
    gap: u64,
    /// Frames a run made for a command's range stays after it was last asked for.
    idle: u64,
    pools: FxHashMap<usize, Pool>,
    generation: u64,
    made: u64,
    dropped: u64,
}

impl Regions {
    pub fn new(gap_bytes: u64, idle_frames: u64) -> Regions {
        Regions { gap: gap_bytes / PAGE, idle: idle_frames, pools: FxHashMap::default(), generation: 0, made: 0, dropped: 0 }
    }

    /// Changes when a run is made or dropped: a page table made before names other runs.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Makes runs for the pages of pool `pool` (`len` bytes) that `shown` says the GPU can
    /// reach and no run holds, none longer than `longest` bytes. Returns how many it made.
    pub fn cover(&mut self, pool: usize, len: u64, longest: u64, shown: &dyn Fn(u64) -> bool) -> usize {
        self.cover_selected(pool, len, longest, None, shown)
    }

    /// As `cover`, with the visibility bits the idle tracker just computed. A visible
    /// page still needs the current idle decision before it can get a run.
    pub(crate) fn cover_visible(&mut self, pool: usize, len: u64, longest: u64, words: &[u64], keep: impl Fn(u64) -> bool) -> usize {
        self.cover_selected(pool, len, longest, Some(words), keep)
    }

    fn cover_selected(&mut self, pool: usize, len: u64, longest: u64, words: Option<&[u64]>, keep: impl Fn(u64) -> bool) -> usize {
        let gap = self.gap;
        let longest = longest.clamp(PAGE, LONGEST);
        let p = self.pools.entry(pool).or_default();
        p.len = len;
        p.longest = longest;
        let pages = len.div_ceil(PAGE);
        let mut added: Vec<(u64, u64)> = Vec::new();
        // Each gap is independent. A held run always closes a pending run, even if
        // no visibility bit is set on the pages it holds.
        let mut cover_gap = |mut page: u64, stop: u64| {
            // The run being gathered: its first page and the page after its last.
            let mut run: Option<(u64, u64)> = None;
            let mut close = |run: &mut Option<(u64, u64)>| {
                if let Some((first, end)) = run.take() {
                    added.push((first * PAGE, (end * PAGE).min(len) - first * PAGE));
                }
            };
            let mut consider = |page: u64| {
                if !keep(page) {
                    return;
                }
                match run {
                    Some((first, end)) if page - end <= gap && (page + 1 - first) * PAGE <= longest => run = Some((first, page + 1)),
                    _ => {
                        close(&mut run);
                        run = Some((page, page + 1));
                    }
                }
            };
            if let Some(words) = words {
                // Fragmented pools often have just one hidden page between held runs.
                if page + 1 == stop && !bit(words, page) {
                    return;
                }
                // Mask off both ends of the gap and the final word's padding.
                while page < stop {
                    let base = page & !63;
                    let end = (base + 64).min(stop);
                    let mut candidates = words[(page / 64) as usize]
                        & (u64::MAX << (page % 64))
                        & (u64::MAX >> (base + 64 - end));
                    while candidates != 0 {
                        consider(base + u64::from(candidates.trailing_zeros()));
                        candidates &= candidates - 1;
                    }
                    page = end;
                }
            } else {
                while page < stop {
                    consider(page);
                    page += 1;
                }
            }
            close(&mut run);
        };
        let mut page = 0;
        for &(from, n) in &p.main {
            if page >= pages {
                break;
            }
            let first = (from / PAGE).min(pages);
            if page < first {
                cover_gap(page, first);
            }
            page = page.max((from + n).div_ceil(PAGE));
        }
        if page < pages {
            cover_gap(page, pages);
        }
        let made = added.len();
        if made != 0 {
            p.main.extend(added);
            p.main.sort_unstable();
            self.generation += 1;
            self.made += made as u64;
        }
        made
    }

    /// Drops the runs of pool `pool` none of whose pages `shown` says the GPU can reach, but
    /// for those made for a command's range that was asked for in the last frames. Returns
    /// them, `(from, length)`.
    pub fn collect(&mut self, pool: usize, shown: &dyn Fn(u64) -> bool, frame: u64) -> Vec<(u64, u64)> {
        let idle = self.idle;
        let Some(p) = self.pools.get_mut(&pool) else { return Vec::new() };
        let fresh = |last: u64| idle == 0 || frame.saturating_sub(last) <= idle;
        let mut gone = Vec::new();
        let named = &mut p.named;
        p.main.retain(|&(from, n)| {
            let keep = named.get(&from).is_some_and(|&last| fresh(last)) || (from / PAGE..(from + n).div_ceil(PAGE)).any(shown);
            if !keep {
                named.remove(&from);
                gone.push((from, n));
            }
            keep
        });
        p.extra.retain(|&(from, n, last)| {
            let keep = fresh(last);
            if !keep {
                gone.push((from, n));
            }
            keep
        });
        if !gone.is_empty() {
            self.generation += 1;
            self.dropped += gone.len() as u64;
        }
        gone
    }

    /// Drops the runs of pool `pool` that hold a page `excluded` says no view should show, but
    /// for those made for a command's range that was asked for in the last frames; [`Self::cover`]
    /// then makes runs of the pages left (`BAREMETAL_POOL_TEXTURE_PAGES`). Returns them,
    /// `(from, length)`.
    pub fn recut(&mut self, pool: usize, excluded: &dyn Fn(u64) -> bool, frame: u64) -> Vec<(u64, u64)> {
        let idle = self.idle;
        let Some(p) = self.pools.get_mut(&pool) else { return Vec::new() };
        let fresh = |last: u64| idle == 0 || frame.saturating_sub(last) <= idle;
        let mut gone = Vec::new();
        let named = &mut p.named;
        p.main.retain(|&(from, n)| {
            let keep = named.get(&from).is_some_and(|&last| fresh(last)) || !(from / PAGE..(from + n).div_ceil(PAGE)).any(excluded);
            if !keep {
                named.remove(&from);
                gone.push((from, n));
            }
            keep
        });
        if !gone.is_empty() {
            self.generation += 1;
            self.dropped += gone.len() as u64;
        }
        gone
    }

    /// The run that holds the page table's page at byte `at` of pool `pool`.
    pub fn find(&self, pool: usize, at: u64) -> Option<(u64, u64)> {
        let p = self.pools.get(&pool)?;
        let after = p.main.partition_point(|r| r.0 <= at);
        p.main[..after].last().copied().filter(|&(from, n)| at < from + n)
    }

    /// Where the first run of pool `pool` that starts after byte `at` starts: the pages from
    /// `at` up to there are in no run unless the one [`Self::find`] gives for `at` holds them.
    /// The reference [`ByPage::next_start`] is tested against; the host asks [`Self::by_page`].
    #[cfg(test)]
    pub fn next_start(&self, pool: usize, at: u64) -> Option<u64> {
        let p = self.pools.get(&pool)?;
        p.main.get(p.main.partition_point(|r| r.0 <= at)).map(|r| r.0)
    }

    /// [`Self::find`] and [`Self::next_start`] by page, for one page table: a phone's table
    /// asks them some 70,000 times (one of ~45,000 mappings a page or a few long).
    pub fn by_page(&self) -> ByPage<'_> {
        ByPage::new(self.pools.iter().map(|(&pool, p)| (pool, p.len, &p.main[..])))
    }

    /// The run of the pool's own that holds all of `[at, at + size)` of pool `pool`.
    pub fn held(&self, pool: usize, at: u64, size: u64) -> Option<(u64, u64)> {
        self.find(pool, at).filter(|&(from, n)| at.saturating_add(size.max(1)) <= from + n)
    }

    /// A run that holds all of `[at, at + size)` of pool `pool` (`len` bytes), for a command
    /// that names the range: one there is, or one made for the range's pages.
    pub fn hold(&mut self, pool: usize, len: u64, at: u64, size: u64, frame: u64) -> (u64, u64) {
        let end = at.saturating_add(size.max(1)).min(len.max(at + 1));
        let p = self.pools.entry(pool).or_default();
        p.len = len;
        let after = p.main.partition_point(|r| r.0 <= at);
        if let Some(&(from, n)) = p.main[..after].last()
            && end <= from + n
        {
            if let Some(last) = p.named.get_mut(&from) {
                *last = frame;
            }
            return (from, n);
        }
        if let Some(e) = p.extra.iter_mut().find(|e| e.0 <= at && end <= e.0 + e.1) {
            e.2 = frame;
            return (e.0, e.1);
        }
        let from = at / PAGE * PAGE;
        let to = end.next_multiple_of(PAGE).min(len.max(end));
        // The runs are in order and none lies over another, so only the last that starts
        // before the range's end can lie over it.
        let before = p.main.partition_point(|r| r.0 < to);
        let in_the_way = p.main[..before].last().is_some_and(|&(f, n)| from < f + n);
        if in_the_way || to - from > LONGEST {
            p.extra.push((from, to - from, frame));
        } else {
            p.main.insert(before, (from, to - from));
            p.named.insert(from, frame);
        }
        self.generation += 1;
        self.made += 1;
        (from, to - from)
    }

    /// An extra run of exactly `[from, to)` of pool `pool` (page multiples), made if there is none:
    /// a root view's run cut where the title's pages stop following the pool's
    /// (`BAREMETAL_GPU_WRITE_GUARD`, `write_guard::root_run`). It ages as the extra runs do.
    pub fn exact(&mut self, pool: usize, len: u64, from: u64, to: u64, frame: u64) -> (u64, u64) {
        let to = to.max(from + PAGE).min(len.max(from + PAGE));
        let p = self.pools.entry(pool).or_default();
        p.len = len;
        if let Some(e) = p.extra.iter_mut().find(|e| e.0 == from && e.1 == to - from) {
            e.2 = frame;
            return (e.0, e.1);
        }
        p.extra.push((from, to - from, frame));
        self.generation += 1;
        self.made += 1;
        (from, to - from)
    }

    /// A run for a root view at byte `at` of pool `pool`, which reads on from there no one
    /// knows how far: the pool's run that holds `at` (made, up to the next run, if there is
    /// none) where it also holds the `need` bytes from `at` (the caller's, as far as the title's
    /// mapping goes); else a run over the pool's that goes on as far as they do without a break,
    /// up to twice [`REACH`] from a multiple of it, so that the root views of one neighbourhood
    /// share it, and in any case over the `need` bytes: where the pool's runs stop short of them
    /// (pages the idle policy let go, `runs_idle`), a view cut there read zeros past the cut, a
    /// loading screen's draws black every other frame (build 202612162022), as a cut root view did
    /// in build 202612161757. In a pool of short runs ([`LONGEST_PAGED`]) it goes no further than
    /// `need`: a run over others keeps their pages in memory after they are let go.
    pub fn reach(&mut self, pool: usize, len: u64, at: u64, need: u64, frame: u64) -> (u64, u64) {
        let wanted = at.saturating_add(need.clamp(1, REACH)).min(len.max(at + 1));
        let p = self.pools.entry(pool).or_default();
        p.len = len;
        let after = p.main.partition_point(|r| r.0 <= at);
        let (from, n) = match p.main[..after].last().copied().filter(|&(from, n)| at < from + n) {
            Some(run) => run,
            None => {
                let from = at / PAGE * PAGE;
                let next = p.main.get(after).map_or(u64::MAX, |r| r.0);
                let to = wanted.next_multiple_of(PAGE).min(len.max(wanted)).min(next);
                p.main.insert(after, (from, to - from));
                self.generation += 1;
                self.made += 1;
                p.named.insert(from, frame);
                (from, to - from)
            }
        };
        if let Some(last) = p.named.get_mut(&from) {
            *last = frame;
        }
        if wanted <= from + n {
            return (from, n);
        }
        // How far the pool's runs go on from there without a break.
        let short = p.longest != 0 && p.longest < REACH;
        let start = if short { from } else { (at / REACH * REACH).max(from) };
        let limit = if short { wanted.next_multiple_of(PAGE) } else { start + 2 * REACH };
        let mut end = from + n;
        let mut next = p.main.partition_point(|r| r.0 < end);
        while end < limit
            && let Some(&(f, m)) = p.main.get(next)
            && f == end
        {
            end = f + m;
            next += 1;
        }
        let to = end.min(limit).max(wanted.next_multiple_of(PAGE).min(len.max(wanted)));
        if let Some(e) = p.extra.iter_mut().find(|e| e.0 <= at && wanted.min(to) <= e.0 + e.1) {
            e.2 = frame;
            return (e.0, e.1);
        }
        p.extra.push((start, to - start, frame));
        self.generation += 1;
        self.made += 1;
        (start, to - start)
    }

    /// Whether pool `pool` has the run `(from, length)`: a view pair over it is still good.
    pub fn has(&self, pool: usize, from: u64, len: u64) -> bool {
        self.pools.get(&pool).is_some_and(|p| {
            p.main.binary_search(&(from, len)).is_ok() || p.extra.iter().any(|e| (e.0, e.1) == (from, len))
        })
    }

    /// Pool `pool` was released.
    pub fn forget(&mut self, pool: usize) {
        if self.pools.remove(&pool).is_some() {
            self.generation += 1;
        }
    }

    pub fn census(&self) -> Census {
        let mut c = Census { made: self.made, dropped: self.dropped, ..Census::default() };
        for p in self.pools.values() {
            c.runs += p.main.len() as u64;
            c.bytes += p.main.iter().map(|r| r.1).sum::<u64>();
            c.named_runs += p.named.len() as u64;
            c.extra_runs += p.extra.len() as u64;
            c.extra_bytes += p.extra.iter().map(|r| r.1).sum::<u64>();
        }
        c
    }

    /// How many runs of its own pool `pool` has (those [`Self::find`] finds).
    pub fn runs_in(&self, pool: usize) -> usize {
        self.pools.get(&pool).map_or(0, |p| p.main.len())
    }

    /// Bytes of pool `pool`'s runs (its own, not those made over them for a named range).
    pub fn pool_bytes(&self, pool: usize) -> u64 {
        self.pools.get(&pool).map_or(0, |p| p.main.iter().map(|r| r.1).sum())
    }

    /// For the memory trace: the bytes of the runs' pages that `shown` does not say the GPU can
    /// reach (what the runs show beyond what is asked of them).
    pub fn beyond(&self, pool: usize, shown: &dyn Fn(u64) -> bool) -> u64 {
        self.pools.get(&pool).map_or(0, |p| {
            p.main.iter().flat_map(|&(from, n)| from / PAGE..(from + n).div_ceil(PAGE)).filter(|&page| !shown(page)).count() as u64 * PAGE
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The index by page answers as the runs' own search: bytes on and off pages, in runs, in
    /// gaps, past the last run and past the pool, for pools of random runs, and a pool with a
    /// run off a page (searched).
    #[test]
    fn the_index_by_page_finds_what_the_runs_do() {
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut rand = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n.max(1)
        };
        for _ in 0..200 {
            let mut regions = Regions::new(0, 600);
            let pools: Vec<(usize, u64)> = (1..=1 + rand(3) as usize).map(|p| (p, (1 + rand(200)) * PAGE + rand(2) * 0x4000)).collect();
            for &(pool, len) in &pools {
                for _ in 0..rand(30) {
                    let at = rand(len);
                    regions.hold(pool, len, at, 1 + rand(8 * PAGE), 1);
                }
            }
            let by_page = regions.by_page();
            for &(pool, len) in &pools {
                for _ in 0..300 {
                    let at = rand(len + 4 * PAGE);
                    assert_eq!(by_page.find(pool, at), regions.find(pool, at), "{at:#x}");
                    assert_eq!(by_page.next_start(pool, at), regions.next_start(pool, at), "{at:#x}");
                }
            }
            assert_eq!(by_page.find(99, 0), None);
        }
        let runs = [(0, PAGE), (3 * PAGE + 0x100, PAGE)];
        let off_page = ByPage::new([(7, 8 * PAGE, &runs[..])].into_iter());
        assert_eq!(off_page.find(7, 3 * PAGE + 0x80), None);
        assert_eq!(off_page.find(7, 3 * PAGE + 0x180), Some(runs[1]));
        assert_eq!(off_page.next_start(7, PAGE), Some(runs[1].0));
    }

    #[test]
    fn the_switch_says_whether_a_view_waits_for_data() {
        // Unset: the platform's way. Named: that way. Anything else: the platform's.
        assert!(by_mapping(None, true) && !by_mapping(None, false));
        assert!(by_mapping(Some(" mapped "), false));
        assert!(!by_mapping(Some("written"), true));
        assert!(by_mapping(Some("1"), true) && !by_mapping(Some("1"), false));
    }

    const MIB: u64 = 1 << 20;

    fn piece(pool: usize, offset: u64, len: u64, cpu_only: bool) -> Piece {
        Piece { pool, offset, len, cpu_only }
    }

    fn pages(bits: &[u64]) -> Vec<u64> {
        (0..bits.len() as u64 * 64).filter(|&p| bit(bits, p)).collect()
    }

    #[test]
    fn reach_masks_match_lengths_for_thresholds_word_edges_and_disjoint_groups() {
        let mut maps = vec![piece(9, 999 * PAGE, 0, true), piece(7, 5 * PAGE, 0, false)];
        assert_eq!(reachable(&maps), reachable_by_length(&maps));
        assert_eq!(reachable(&[]), reachable_by_length(&[]));
        for start in [0, 1, 62, 63, 64, 65, 126, 127, 128, 190] {
            for len in [1, 2, 62, 63, 64, 65, 127, 128, 129, 194] {
                for skip in [0, PAGE / 4, PAGE - 1] {
                    let at = start * PAGE + skip;
                    maps.truncate(2);
                    maps.push(piece(1, at, len * PAGE, false));
                    maps.push(piece(2, 256 * PAGE + 20, 3, true));
                    for page in [start, start + 1, start + len / 2, start + len - 1, start + len] {
                        maps.push(piece(1, page * PAGE + skip, PAGE - skip, true));
                    }
                    assert_eq!(reachable(&maps), reachable_by_length(&maps));
                    maps.push(piece(1, at, PAGE, false));
                    maps.reverse();
                    assert_eq!(reachable(&maps), reachable_by_length(&maps));
                    maps.reverse();
                    // A two-byte interval crossing a boundary is already two pages.
                    maps.push(piece(1, at - skip + PAGE - 1, 2, true));
                    assert_eq!(reachable(&maps), reachable_by_length(&maps));
                }
            }
        }
    }

    #[test]
    fn reach_masks_match_many_overlapping_mappings_in_arbitrary_order() {
        let mut seed = 1729u64;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            seed >> 24
        };
        for _ in 0..100 {
            let mut maps = Vec::new();
            for _ in 0..1024 {
                let pool = (next() % 9) as usize;
                let offset = next() % (2000 * PAGE);
                let cpu = next() % 3 != 0;
                let len = if cpu { next() % (PAGE - offset % PAGE + 1) } else { next() % (255 * PAGE) };
                maps.push(piece(pool, offset, len, cpu));
            }
            let expected = reachable_by_length(&maps);
            assert_eq!(reachable(&maps), expected);
            maps.sort_unstable_by_key(|m| m.pool);
            assert_eq!(reachable(&maps), expected);
        }
    }

    /// CPU-only pieces of several pages too, over each other and around the lengths that decide.
    #[test]
    fn reach_masks_match_with_cpu_pieces_of_any_length() {
        let mut seed = 0x02f6_e2b1u64;
        let mut next = |n: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 24) % n
        };
        let (mut hidden, mut kinds) = (0, 0);
        for round in 0..400 {
            let longest = [1, 2, 5, 90][round % 4];
            let mut maps = Vec::new();
            for _ in 0..next(300) {
                let cpu = next(3) != 0;
                let pages = match next(4) {
                    _ if cpu => 1 + next(longest),
                    0 => 1 + next(3),
                    1 => next(2000),
                    _ => (SPECIFIC * (1 + next(longest)) + next(3)).saturating_sub(1),
                };
                maps.push(piece(next(3) as usize, next(3000) * PAGE + next(2) * 0x4000, (pages * PAGE).saturating_sub(next(2) * 0x4000), cpu));
            }
            let expected = reachable_by_length(&maps);
            assert_eq!(reachable(&maps), expected, "round {round}");
            maps.sort_unstable_by_key(|m| m.pool);
            assert_eq!(reachable(&maps), expected, "round {round}");
            maps.retain(|m| !m.cpu_only);
            let pages = |of: &FxHashMap<usize, Vec<u64>>| of.values().flatten().map(|w| w.count_ones()).sum::<u32>();
            hidden += u32::from(pages(&reachable(&maps)) > pages(&expected));
            kinds += usize::from(longest == 90);
        }
        assert!(hidden > 200 && kinds > 50, "{hidden} worlds with hidden pages");
    }

    /// However many lengths the CPU-only pieces have, the words cost less than the pages one by one.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "says something about the speed of a release build only")]
    fn reach_costs_less_than_page_by_page_whatever_the_lengths() {
        let mut seed = 1729u64;
        let mut next = |n: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 24) % n
        };
        for (count, lengths) in [(7000, 1u64), (7000, 4), (7000, 16), (7000, 40), (7000, 60), (7000, 100), (7000, 200), (20_000, 4), (20_000, 100)] {
            let pools = [63_632u64, 20_432, 8_000, 5_000];
            let mut maps: Vec<Piece> = pools.iter().enumerate().map(|(i, &n)| piece(i + 1, 0, n * PAGE, false)).collect();
            for i in 0..count {
                let pool = if next(4) != 0 { 1 } else { 2 };
                maps.push(piece(pool, next(pools[pool - 1] - 200) * PAGE, (1 + next(lengths)) * PAGE, i % 26 != 0));
            }
            assert_eq!(reachable(&maps), reachable_by_length(&maps));
            let mut rows = [Vec::new(), Vec::new()];
            for _ in 0..60 {
                for (row, reach) in rows.iter_mut().zip([reachable, reachable_by_length]) {
                    let from = std::time::Instant::now();
                    std::hint::black_box(reach(&maps));
                    row.push(from.elapsed());
                }
            }
            rows.iter_mut().for_each(|row| row.sort_unstable());
            println!("{count} mappings, {lengths} lengths: {:?} by words, {:?} page by page (best {:?} and {:?})", rows[0][30], rows[1][30], rows[0][0], rows[1][0]);
            assert!(rows[0][0] < rows[1][0], "{count} mappings, {lengths} lengths");
        }
    }

    /// The title maps a pool whole for the GPU and single pages of it again for the CPU: those
    /// pages are the CPU's. A page two pieces of like length show is the GPU's.
    #[test]
    fn a_page_a_short_mapping_gives_the_cpu_is_not_the_gpus() {
        let whole = piece(1, 0, 64 * MIB, false);
        let reach = reachable(&[
            whole,
            piece(1, 2 * PAGE, PAGE, true),
            piece(1, 5 * PAGE, 2 * PAGE, true),
            // Mapped into the GPU's address space too, by a piece as short: the GPU's.
            piece(1, 6 * PAGE, PAGE, false),
            // A pool the title mapped for the CPU only.
            piece(2, 0, 4 * PAGE, true),
            // One it said nothing of.
            piece(3, PAGE, 2 * PAGE, false),
        ]);
        let of_1 = pages(&reach[&1]);
        assert_eq!(of_1.len(), 1024 - 2);
        assert!(!of_1.contains(&2) && !of_1.contains(&5) && of_1.contains(&6) && of_1.contains(&7));
        assert!(pages(&reach[&2]).is_empty());
        assert_eq!(pages(&reach[&3]), [1, 2]);
        // 16 KiB mappings: a page any of them touches.
        let part = reachable(&[piece(4, PAGE - 0x4000, 0x8000, false)]);
        assert_eq!(pages(&part[&4]), [0, 1]);
    }

    /// Runs are made for the pages no run holds, go over a short gap and stop at a long one;
    /// what was made stays as it is when more pages come.
    #[test]
    fn runs_hold_the_reachable_pages_and_stay_where_they_are() {
        let mut r = Regions::new(2 * PAGE, 600);
        let len = 64 * PAGE;
        let first = |p: u64| matches!(p, 1 | 2 | 4 | 9 | 10 | 63);
        assert_eq!(r.cover(7, len, LONGEST, &first), 3);
        // 1-2 and 4 are a page apart (one run over the gap), 9 is four pages on.
        assert_eq!(r.find(7, PAGE), Some((PAGE, 4 * PAGE)));
        assert_eq!(r.find(7, 3 * PAGE + 5), Some((PAGE, 4 * PAGE)), "the gap is in the run");
        assert_eq!(r.find(7, 9 * PAGE), Some((9 * PAGE, 2 * PAGE)));
        assert_eq!(r.find(7, 63 * PAGE + 9), Some((63 * PAGE, PAGE)));
        assert_eq!(r.find(7, 0), None);
        assert_eq!(r.find(7, 5 * PAGE), None);
        assert_eq!(r.find(8, PAGE), None);
        let before = r.generation();
        assert_eq!(r.cover(7, len, LONGEST, &first), 0, "nothing new");
        assert_eq!(r.generation(), before);
        // Pages 5-8 come: a run between the two, which stay.
        let second = |p: u64| first(p) || (5..=8).contains(&p);
        assert_eq!(r.cover(7, len, LONGEST, &second), 1);
        assert_eq!(r.find(7, 5 * PAGE), Some((5 * PAGE, 4 * PAGE)));
        assert_eq!(r.find(7, PAGE), Some((PAGE, 4 * PAGE)));
        assert_eq!(r.find(7, 9 * PAGE), Some((9 * PAGE, 2 * PAGE)));
        assert!(r.generation() > before);
        let c = r.census();
        assert_eq!((c.runs, c.bytes), (4, 11 * PAGE));
        assert_eq!(r.beyond(7, &second), PAGE, "page 3, in the first run's gap");
    }

    #[test]
    fn visible_pages_skip_hidden_and_held_bits_without_bridging_existing_runs() {
        let len = 130 * PAGE + 9;
        let mut r = Regions::new(128 * PAGE, 600);
        r.hold(7, len, 64 * PAGE, 2 * PAGE, 1);
        // Visible at 63, already held at 65, idle at 66, visible at 127 and 130.
        // The top bit of the last word is padding. The large gap allowance must
        // never let the two additions cross the existing run.
        let words = [1 << 63, (1 << 63) | 6, (1 << 63) | 4];
        let asked = std::cell::RefCell::new(Vec::new());
        assert_eq!(r.cover_visible(7, len, LONGEST, &words, |page| {
            asked.borrow_mut().push(page);
            page != 66
        }), 2);
        assert_eq!(asked.take(), [63, 66, 127, 130]);
        assert_eq!(r.pools[&7].main, [(63 * PAGE, PAGE), (64 * PAGE, 2 * PAGE), (127 * PAGE, 3 * PAGE + 9)]);
        assert_eq!(r.cover_visible(7, len, LONGEST, &[0; 3], |_| panic!()), 0);
    }

    #[test]
    fn bitmap_and_scalar_coverage_agree_across_word_boundaries() {
        let mut seed = 0x1234_5678_9abc_def0u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for pages in [0u64, 1, 2, 63, 64, 65, 127, 128, 129, 511] {
            for _ in 0..32 {
                let len = (pages * PAGE).saturating_sub(next() % PAGE);
                let gap = (next() % 10) * PAGE;
                let mut scalar = Regions::new(gap, 5);
                let mut masked = Regions::new(gap, 5);
                for frame in 0..8 {
                    let longest = (next() % 80) * PAGE;
                    let words: Vec<_> = (0..pages.div_ceil(64)).map(|_| next()).collect();
                    let keep = |page: u64| !(page + frame).is_multiple_of(3);
                    let shown = |page| bit(&words, page) && keep(page);
                    if len > 0 {
                        let at = next() % len;
                        let n = 1 + next() % (5 * PAGE);
                        assert_eq!(scalar.hold(7, len, at, n, frame), masked.hold(7, len, at, n, frame));
                    }
                    assert_eq!(scalar.collect(7, &shown, frame), masked.collect(7, &shown, frame));
                    let added = scalar.cover(7, len, longest, &shown);
                    assert_eq!(masked.cover_visible(7, len, longest, &words, keep), added);
                    assert_eq!(scalar.pools[&7].main, masked.pools[&7].main);
                    assert_eq!(scalar.census(), masked.census());
                    assert_eq!(scalar.generation(), masked.generation());
                }
            }
        }
    }

    /// A pool's bytes in runs are its own runs' and no other pool's.
    #[test]
    fn a_pools_bytes_in_runs_are_its_runs() {
        let mut r = Regions::new(0, 600);
        let len = 16 * PAGE;
        r.cover(1, len, LONGEST, &|p| (2..6).contains(&p) || p == 9);
        r.cover(2, len, LONGEST, &|p| p == 0);
        assert_eq!(r.pool_bytes(1), 5 * PAGE);
        assert_eq!(r.pool_bytes(2), PAGE);
        assert_eq!(r.pool_bytes(3), 0);
        assert_eq!(r.census().bytes, 6 * PAGE);
    }

    /// A run goes when the last of its pages does, not before.
    #[test]
    fn a_run_goes_with_the_last_of_its_pages() {
        let mut r = Regions::new(0, 600);
        let len = 16 * PAGE;
        r.cover(1, len, LONGEST, &|p| (2..6).contains(&p) || p == 9);
        assert!(r.has(1, 2 * PAGE, 4 * PAGE) && r.has(1, 9 * PAGE, PAGE));
        assert!(r.collect(1, &|p| p == 3, 0) == [(9 * PAGE, PAGE)]);
        assert!(r.has(1, 2 * PAGE, 4 * PAGE) && !r.has(1, 9 * PAGE, PAGE));
        assert_eq!(r.find(1, 5 * PAGE), Some((2 * PAGE, 4 * PAGE)), "whole while a page of it is reachable");
        assert_eq!(r.collect(1, &|_| false, 0), [(2 * PAGE, 4 * PAGE)]);
        assert_eq!(r.census().runs, 0);
        r.cover(1, len, LONGEST, &|p| p == 9);
        r.forget(1);
        assert_eq!(r.find(1, 9 * PAGE), None);
    }

    /// A range a command names is held whole by one run: one there is, else one made for it,
    /// among the pool's own where none is in the way. Such a run goes when no command asked for
    /// it for a while, unless the GPU can reach one of its pages.
    #[test]
    fn a_commands_range_has_a_run_that_holds_it_whole() {
        let mut r = Regions::new(0, 10);
        let len = 32 * PAGE;
        let shown = |p: u64| (4..8).contains(&p);
        r.cover(1, len, LONGEST, &shown);
        assert_eq!(r.held(1, 4 * PAGE + 16, 100), Some((4 * PAGE, 4 * PAGE)));
        assert_eq!(r.hold(1, len, 4 * PAGE + 16, 100, 0), (4 * PAGE, 4 * PAGE));
        let before = r.generation();
        // Past the run's end: a run of the range's own, over the pool's.
        assert_eq!(r.held(1, 7 * PAGE + 100, 2 * PAGE), None);
        assert_eq!(r.hold(1, len, 7 * PAGE + 100, 2 * PAGE, 3), (7 * PAGE, 3 * PAGE));
        assert!(r.generation() > before);
        assert!(r.has(1, 7 * PAGE, 3 * PAGE));
        assert_eq!(r.find(1, 9 * PAGE), None, "not one the table shows");
        assert_eq!(r.hold(1, len, 8 * PAGE, 16, 5), (7 * PAGE, 3 * PAGE), "the same run again");
        // On pages no run holds: one of the pool's own, which the table shows.
        assert_eq!(r.hold(1, len, 20 * PAGE + 7, PAGE, 5), (20 * PAGE, 2 * PAGE));
        assert_eq!(r.find(1, 21 * PAGE), Some((20 * PAGE, 2 * PAGE)));
        assert_eq!(r.held(1, 20 * PAGE, 2 * PAGE), Some((20 * PAGE, 2 * PAGE)));
        assert_eq!(r.hold(1, len, 24 * PAGE, 1, 5), (24 * PAGE, PAGE));
        assert_eq!(r.cover(1, len, LONGEST, &shown), 0);
        assert_eq!(r.census().named_runs, 2);
        // They go when no command asked for them for a while: not the one asked for again,
        // and not one the GPU can reach a page of.
        assert!(r.collect(1, &shown, 15).is_empty());
        assert_eq!(r.hold(1, len, 21 * PAGE, 8, 15), (20 * PAGE, 2 * PAGE));
        let reaches_24 = |p: u64| shown(p) || p == 24;
        assert_eq!(r.collect(1, &reaches_24, 16), [(7 * PAGE, 3 * PAGE)]);
        assert_eq!(r.collect(1, &reaches_24, 26), [(20 * PAGE, 2 * PAGE)]);
        assert!(r.has(1, 24 * PAGE, PAGE) && r.has(1, 4 * PAGE, 4 * PAGE));
        // The end of the pool, and a pool not seen before.
        assert_eq!(r.hold(1, len, len - 8, 64, 20), (31 * PAGE, PAGE));
        assert_eq!(r.hold(9, 3 * PAGE + 0x4000, 3 * PAGE, 0x4000, 20), (3 * PAGE, 0x4000));
        assert_eq!(r.census().extra_runs, 0);
    }

    /// A root view reads on from its address: its run is the pool's where that holds what it
    /// needs or nothing follows, else one over the pool's runs as far as they go on, shared by
    /// the root views near it.
    #[test]
    fn a_root_views_run_goes_on_as_far_as_the_pools_runs_do() {
        let mut r = Regions::new(0, 10);
        let len = 64 * REACH;
        let page = |at: u64| at / PAGE;
        // Two runs with nothing between them (made one after the other), then a gap, then one.
        r.cover(1, len, LONGEST, &|p| p < page(REACH));
        r.cover(1, len, LONGEST, &|p| p < page(3 * REACH));
        r.cover(1, len, LONGEST, &|p| p < page(3 * REACH) || (page(5 * REACH)..page(5 * REACH) + 2).contains(&p));
        assert_eq!(r.census().runs, 3);
        // Well inside a run: the run.
        assert_eq!(r.reach(1, len, PAGE + 9, REACH / 2, 0), (0, REACH));
        // Near its end, with a run after it: one over both, from the grid.
        let near = REACH - PAGE + 9;
        assert_eq!(r.reach(1, len, near, REACH, 0), (0, 2 * REACH));
        assert_eq!(r.census().extra_runs, 1);
        assert_eq!(r.reach(1, len, near - 5 * PAGE, REACH, 1), (0, 2 * REACH), "shared");
        assert_eq!(r.census().extra_runs, 1);
        // In the second run, whose end nothing follows: a run on over what it needs, from the
        // grid, though no run holds the pages after it (let go, or never shown).
        assert_eq!(r.reach(1, len, 3 * REACH - 16, REACH, 1), (2 * REACH, 2 * REACH));
        // In the short one: from its start, as far as it needs.
        assert_eq!(r.reach(1, len, 5 * REACH + PAGE, REACH, 1), (5 * REACH, REACH + PAGE));
        assert_eq!(r.census().extra_runs, 3);
        // On a page no run holds: a run for it among the pool's, as far as asked or to the next.
        assert_eq!(r.reach(1, len, 10 * REACH + 7, 3 * PAGE, 2), (10 * REACH, 4 * PAGE));
        // The same just before a run: a run for the page, and one on over the pool's after it
        // and on to what it needs.
        assert_eq!(r.reach(1, len, 5 * REACH - PAGE, REACH, 2), (5 * REACH - PAGE, REACH));
        assert_eq!(r.find(1, 5 * REACH - PAGE), Some((5 * REACH - PAGE, PAGE)));
        // A byte further on, it needs a page more: a run of its own.
        assert_eq!(r.reach(1, len, 5 * REACH - PAGE + 1, REACH, 2), (5 * REACH - PAGE, REACH + PAGE));
        assert_eq!(r.census().extra_runs, 5);
        assert_eq!(r.find(1, 10 * REACH + 2 * PAGE), Some((10 * REACH, 4 * PAGE)));
        // The end of the pool.
        assert_eq!(r.reach(1, len, len - 8, REACH, 2), (len - PAGE, PAGE));
    }

    /// A root view next to pages the idle policy let go (a gap between the pool's runs) gets a run
    /// over all it needs, not one cut at the gap: past such a cut it read zeros.
    #[test]
    fn a_root_view_by_a_gap_gets_all_it_needs() {
        let mut r = Regions::new(0, 10);
        let len = 64 * REACH;
        let page = |at: u64| at / PAGE;
        // Runs of 4 MiB, as with BAREMETAL_POOL_RUNS_LONGEST_MB=4, and the second let go.
        let mib4 = 4 << 20;
        r.cover(1, len, mib4, &|p| p < page(3 * mib4));
        assert_eq!(r.collect(1, &|p| p < page(mib4) || p >= page(2 * mib4) && p < page(3 * mib4), 0), [(mib4, mib4)]);
        let at = mib4 - 64;
        let (from, n) = r.reach(1, len, at, REACH, 1);
        assert!(from <= at && at + REACH <= from + n, "({from:#x}, {n:#x}) holds all it needs");
    }

    /// In a pool whose pages a pager hands out and takes back, runs are short, so that each
    /// goes soon after its pages are let go; a root view across two of them gets a run over
    /// just what it needs.
    #[test]
    fn a_paged_pools_runs_are_short() {
        let mut r = Regions::new(0, 10);
        let len = 64 * LONGEST_PAGED;
        let pages = LONGEST_PAGED / PAGE;
        assert_eq!(r.cover(1, len, LONGEST_PAGED, &|p| p < 3 * pages + 2), 4);
        assert_eq!(r.find(1, LONGEST_PAGED + 5), Some((LONGEST_PAGED, LONGEST_PAGED)));
        assert_eq!(r.find(1, 3 * LONGEST_PAGED), Some((3 * LONGEST_PAGED, 2 * PAGE)));
        // The second megabyte is let go: its run goes, the others stay.
        let later = |p: u64| p < pages || (2 * pages..3 * pages + 2).contains(&p);
        assert_eq!(r.collect(1, &later, 0), [(LONGEST_PAGED, LONGEST_PAGED)]);
        assert_eq!(r.census().runs, 3);
        // A root view near the end of the third run, reading into the fourth.
        let at = 3 * LONGEST_PAGED - PAGE + 8;
        assert_eq!(r.reach(1, len, at, 2 * PAGE, 0), (2 * LONGEST_PAGED, LONGEST_PAGED + 2 * PAGE));
        assert_eq!(r.census().extra_bytes, LONGEST_PAGED + 2 * PAGE);
    }

    /// No run is longer than a view can show.
    #[test]
    fn a_long_run_is_cut() {
        let mut r = Regions::new(0, 0);
        let len = 3 * LONGEST / 2;
        assert_eq!(r.cover(1, len, LONGEST, &|_| true), 2);
        assert_eq!(r.find(1, 0), Some((0, LONGEST)));
        assert_eq!(r.find(1, LONGEST), Some((LONGEST, LONGEST / 2)));
    }

    /// What views of a fixed length would have to show of the same pages.
    /// A run that holds a page only sampled textures lie on is dropped and its other pages are
    /// A root view's run cut where the title's pages stop following the pool's
    /// (`BAREMETAL_GPU_WRITE_GUARD`) is an extra run of exactly that range, made once and found
    /// again, at least a page and not past the pool; it leaves the pool's own runs as they are.
    #[test]
    fn an_exact_run_is_made_once_and_kept_as_asked() {
        let len = 16 * PAGE;
        let mut r = Regions::new(0, 600);
        r.cover(1, len, LONGEST, &|p| p != 5);
        assert_eq!(r.find(1, 2 * PAGE), Some((0, 5 * PAGE)));
        let g = r.generation();
        assert_eq!(r.exact(1, len, PAGE, 3 * PAGE, 10), (PAGE, 2 * PAGE));
        assert_eq!(r.generation(), g + 1);
        assert_eq!(r.exact(1, len, PAGE, 3 * PAGE, 11), (PAGE, 2 * PAGE), "found again");
        assert_eq!(r.generation(), g + 1);
        // At least a page, and not past the pool.
        assert_eq!(r.exact(1, len, 15 * PAGE, 15 * PAGE, 12), (15 * PAGE, PAGE));
        assert_eq!(r.find(1, 5 * PAGE), None, "page 5 still has no run of the pool's own");
    }

    /// covered again without it; one a command asked for lately stays.
    #[test]
    fn a_run_over_a_texture_only_page_is_cut_around_it() {
        let len = 16 * PAGE;
        let mut r = Regions::new(0, 10);
        r.cover(1, len, LONGEST, &|p| p < 8);
        assert_eq!(r.find(1, 3 * PAGE), Some((0, 8 * PAGE)));
        let texture = |p: u64| (3..5).contains(&p);
        assert_eq!(r.recut(1, &texture, 100), [(0, 8 * PAGE)]);
        r.cover(1, len, LONGEST, &|p| p < 8 && !texture(p));
        assert_eq!(r.find(1, 3 * PAGE), None, "the texture's pages have no run");
        assert_eq!(r.find(1, 0), Some((0, 3 * PAGE)));
        assert_eq!(r.find(1, 6 * PAGE), Some((5 * PAGE, 3 * PAGE)));
        // A command's run over a texture page, asked for in the last frames, stays.
        let named = r.hold(1, len, 3 * PAGE, PAGE, 100);
        assert!(r.recut(1, &texture, 105).is_empty());
        assert_eq!(r.find(1, 3 * PAGE), Some(named));
        assert_eq!(r.recut(1, &texture, 200), [named], "not once it was idle");
    }

    #[test]
    fn blocks_that_hold_a_page() {
        let mut bits = vec![0u64; 4];
        for p in [0u64, 1, 17, 200] {
            bits[(p / 64) as usize] |= 1 << (p % 64);
        }
        assert_eq!(in_blocks(&bits, 1), (4 * PAGE, 4 * PAGE));
        assert_eq!(in_blocks(&bits, 16), (4 * PAGE, 3 * 16 * PAGE));
        assert_eq!(in_blocks(&bits, 256), (4 * PAGE, 256 * PAGE));
    }
}
