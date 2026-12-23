//! Title memory for the native host: which physical-page pool a title address shows.
//!
//! On the native host a GPU buffer wraps a pool's own mapping (one `MTLBuffer` per pool, zero copy),
//! so title writes and GPU writes are the same bytes. There is no shadow copy, no write guard, no
//! copy-back: `shadow.rs`, `watch.rs` and the page bitmaps of `baremetal_shader::emit` are Windows
//! only and never reached from here. What is left is a table from title pages to
//! `(pool, offset)`, which the pool observer of `baremetal_hle::modules::xmem_physical` (branch
//! `native/host-mem`, merged by `native/xmem-rest`) keeps current. The types below have the
//! observer's shape, so the host implements `PoolObserver` for [`PoolTable`] with a one-line
//! forward per method; this crate does not depend on `baremetal-hle`.

use std::collections::BTreeMap;
use std::sync::Mutex;

/// The mapped prefix of `[addr, addr + len)` in [`PoolTable`].
#[derive(Debug, PartialEq, Eq)]
pub enum ResolvedPrefix {
    /// Every mapped byte of `[addr, addr + len)` up to `addr + len` (or the first unmapped gap)
    /// lies in one contiguous physical run of `PoolInfo`.
    Linear(PoolInfo, *const u8),
    /// The mapped prefix `[addr, addr + covered)` crosses non-adjacent pool pages or multiple
    /// pools without an unmapped gap.
    Scattered(u64),
}

/// `xmem_physical::PoolInfo`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolInfo {
    pub id: usize,
    /// The pool's own read-write mapping, 16 KiB aligned, never moved until `pool_released`.
    pub base: usize,
    pub len: usize,
    pub memory_entry: Option<u32>,
}

/// `xmem_physical::Observer`.
pub trait PoolObserver: Send + Sync {
    fn pool_created(&self, pool: &PoolInfo);
    fn pool_released(&self, pool: &PoolInfo);
    fn mapped(&self, at: usize, len: usize, pool: &PoolInfo, offset: usize);
    fn unmapped(&self, at: usize, len: usize);
}

/// Called with a released pool's id once the GPU work submitted before the host heard of the
/// release has finished: the runtime then unmaps the pool's own mapping, which it kept until now
/// (`xmem_physical::let_go_of_pool`). The runtime sets it with the pool observer; without one,
/// pools are unmapped when the title releases them.
static POOL_HOOK: std::sync::OnceLock<fn(usize)> = std::sync::OnceLock::new();

pub fn set_pool_release_hook(hook: fn(usize)) {
    let _ = POOL_HOOK.set(hook);
}

/// `BAREMETAL_TRACE_VALUE_WRITES=1`: the value writes the title asks of the GPU that touch
/// `[address, address + len)` of a pool's own mapping are logged from now on, with how each
/// was done (`baremetal_metal::value_trace`). For the system layer, which knows where the
/// title keeps what it wants watched.
pub fn watch_value_writes(address: usize, len: usize) {
    baremetal_metal::value_trace::watch(address, len);
}

/// `BAREMETAL_TRACE_VALUE_WRITES=1`: what of the GPU's has been set up over
/// `[address, address + len)` of a pool's own mapping since [`watch_value_writes`]: each buffer
/// view written into a descriptor heap (typed, and whether it can be written, or raw) and each
/// copy into a buffer that overlaps it, with its range, how often and when. One line of text
/// for the system layer's watch to print when it finds bytes written over; it takes one lock
/// of its own and calls nothing.
pub fn what_covers(address: usize, len: usize) -> String {
    baremetal_metal::value_trace::what_covers(address, len)
}

#[cfg(test)]
thread_local! {
    /// The pools let go on this thread, for tests.
    pub(crate) static LET_GO: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(crate) fn let_go_of_pool(id: usize) {
    #[cfg(test)]
    LET_GO.with(|l| l.borrow_mut().push(id));
    // The hook unmaps the pool's own mapping. A copy from it that began before the release (the
    // pool is out of the table, so no other can begin) lets go of it as it ends: the host thread
    // calling this does not wait for a copy on a thread of lower priority.
    {
        let mut c = copies();
        if c.running.iter().any(|r| r.0 == id) {
            c.let_go.push(id);
            return;
        }
    }
    unmap_pool(id);
}

fn unmap_pool(id: usize) {
    #[cfg(test)]
    UNMAPPED.lock().unwrap_or_else(|e| e.into_inner()).push(id);
    if let Some(hook) = POOL_HOOK.get() {
        hook(id);
    }
}

/// The pools whose own mapping went (the hook was called, or would have been), for tests.
#[cfg(test)]
static UNMAPPED: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// Copies running from pools' own mappings without the table's lock ([`PoolTable::read_plain`],
/// [`PoolTable::read_mapped_plain`]): `(pool id, how many)` (ids are never reused; a few at a
/// time, so a list that keeps its room); pools let go of while copies from them ran, whose
/// mapping goes when the last ends; and how many threads wait for copies to end.
struct Copies {
    running: Vec<(usize, usize)>,
    let_go: Vec<usize>,
    waiting: usize,
}

static COPIES: Mutex<Copies> = Mutex::new(Copies { running: Vec::new(), let_go: Vec::new(), waiting: 0 });
static COPIES_DONE: std::sync::Condvar = std::sync::Condvar::new();

fn copies() -> std::sync::MutexGuard<'static, Copies> {
    COPIES.lock().unwrap_or_else(|e| e.into_inner())
}

/// The most pools one [`Copying`] counts.
const COPYING_POOLS: usize = 4;

/// Copies from up to [`COPYING_POOLS`] pools under way (each pool once): counted while it lives.
#[derive(Default)]
struct Copying {
    ids: [usize; COPYING_POOLS],
    n: usize,
}

impl Copying {
    fn has(&self, id: usize) -> bool {
        self.ids[..self.n].contains(&id)
    }

    fn full(&self) -> bool {
        self.n == COPYING_POOLS
    }

    /// Adds pool `id` (not counted yet, and room left) to what [`Self::begin`] counts.
    fn add(&mut self, id: usize) {
        self.ids[self.n] = id;
        self.n += 1;
    }

    /// Counts the copies. Called with the table's lock held, so a pool it names cannot be
    /// released before it is counted.
    fn begin(self) -> Copying {
        if self.n > 0 {
            let mut c = copies();
            for &id in &self.ids[..self.n] {
                match c.running.iter_mut().find(|r| r.0 == id) {
                    Some(r) => r.1 += 1,
                    None => c.running.push((id, 1)),
                }
            }
        }
        self
    }
}

impl Drop for Copying {
    fn drop(&mut self) {
        if self.n == 0 {
            return;
        }
        let mut c = copies();
        let mut ended = false;
        let mut unmap = [None; COPYING_POOLS];
        for (k, &id) in self.ids[..self.n].iter().enumerate() {
            if let Some(i) = c.running.iter().position(|r| r.0 == id) {
                c.running[i].1 -= 1;
                if c.running[i].1 == 0 {
                    c.running.swap_remove(i);
                    ended = true;
                    if let Some(j) = c.let_go.iter().position(|&g| g == id) {
                        c.let_go.swap_remove(j);
                        unmap[k] = Some(id);
                    }
                }
            }
        }
        // Read under the lock a waiter counts itself under: no wake-up is lost, none is sent for nobody.
        let wake = ended && c.waiting > 0;
        drop(c);
        if wake {
            COPIES_DONE.notify_all();
        }
        for id in unmap.into_iter().flatten() {
            unmap_pool(id);
        }
    }
}

/// Returns once no copy from pool `id`'s own mapping is under way. A copy that starts later cannot
/// name the pool: the caller took it out of the table first.
fn wait_for_copies(id: usize) {
    let mut c = copies();
    while c.running.iter().any(|r| r.0 == id) {
        c.waiting += 1;
        c = COPIES_DONE.wait(c).unwrap_or_else(|e| e.into_inner());
        c.waiting -= 1;
    }
}

#[derive(Clone, Copy)]
struct Map {
    len: usize,
    pool: usize,
    offset: usize,
    mapped_at: u64,
}

/// The title ranges outside `[at, at + len)` that map the same pages of pool `pool` (offsets
/// `[offset, offset + len)`): each overlap's title address, length and pool offset.
fn other_mappings(maps: &BTreeMap<usize, Map>, at: usize, len: usize, pool: usize, offset: usize) -> Vec<(usize, usize, usize)> {
    let end = offset.saturating_add(len);
    maps.iter()
        .filter(|&(&a, m)| m.pool == pool && m.offset < end && offset < m.offset + m.len && !(a < at + len && at < a + m.len))
        .map(|(&a, m)| {
            let (from, to) = (m.offset.max(offset), (m.offset + m.len).min(end));
            (a + (from - m.offset), to - from, from)
        })
        .collect()
}

/// `BAREMETAL_TRACE_GPU_WRITES_SPAN`: a mapping that puts pool pages under the span while they
/// are still mapped at another title address, or puts pages the span shows under another
/// address: the title recycling physical pages (its old address is unmapped later, in batches).
/// Until then, the GPU's views of the other address write the span (said by `value_trace` as
/// "through another mapping"). The first 64 such lines.
fn say_shared_pages(maps: &BTreeMap<usize, Map>, at: usize, len: usize, pool: usize, offset: usize) {
    let Some(span) = baremetal_metal::value_trace::span() else { return };
    let in_span = |a: usize, l: usize| span.overlaps(a as u64, l as u64);
    static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if SAID.load(std::sync::atomic::Ordering::Relaxed) >= 64 {
        return;
    }
    // A mapping into the span is looked up against every other (rare); any other mapping only
    // against the span's own few, not the whole table each time the world streams.
    let found = if in_span(at, len) {
        other_mappings(maps, at, len, pool, offset)
    } else {
        let (start, end) = (span.start as usize, span.start.saturating_add(span.len) as usize);
        let first = maps.range(..start).next_back().map_or(start, |(&a, _)| a);
        let near: BTreeMap<usize, Map> = maps
            .range(first..end)
            .filter(|&(&a, m)| in_span(a, m.len))
            .map(|(&a, m)| (a, Map { len: m.len, pool: m.pool, offset: m.offset, mapped_at: m.mapped_at }))
            .collect();
        other_mappings(&near, at, len, pool, offset)
    };
    for (other, n, pool_offset) in found {
        if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 64 {
            return;
        }
        let new_at = at + (pool_offset - offset);
        tracing::info!(
            new = format_args!("{new_at:#x}"),
            also = format_args!("{other:#x}"),
            len = format_args!("{n:#x}"),
            pool,
            pool_offset = format_args!("{pool_offset:#x}"),
            frame = crate::frame::current(),
            "GPU writes span: the title mapped pages at a new address while they stay mapped at another; the GPU's views of either write both"
        );
    }
}

/// What the title maps at `[addr, end)`, whatever the cuts between mappings: per piece inside the
/// range, its start, end, pool and the offset of its start. Two that are equal say the same
/// pages; `None` where part of it is not mapped. For `range-verify` ([`SignatureCache`]).
fn clipped_signature(maps: &BTreeMap<usize, Map>, addr: usize, end: usize) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let (mut at, mut run): (usize, Option<(usize, usize, usize)>) = (addr, None);
    let mut flush = |run: (usize, usize, usize), to: usize| (run.0, to, run.1, run.2).hash(&mut h);
    while at < end {
        let (&start, m) = maps.range(..=at).next_back().filter(|e| at < *e.0 + e.1.len)?;
        let to = (start + m.len).min(end);
        let offset = m.offset + (at - start);
        // A piece that goes on from the last in the same pool joins it: cuts are not seen.
        run = match run {
            Some((from, pool, first)) if pool == m.pool && first + (at - from) == offset => Some((from, pool, first)),
            Some(prev) => {
                flush(prev, at);
                Some((at, m.pool, offset))
            }
            None => Some((at, m.pool, offset)),
        };
        at = to;
    }
    flush(run?, end);
    Some(h.finish())
}

fn hash_mapping(hash: &mut impl std::hash::Hasher, at: usize, len: usize, pool: usize, offset: usize) {
    use std::hash::Hash;
    (at, len, pool, offset).hash(hash);
}

#[derive(Default)]
struct Inner {
    pools: BTreeMap<usize, PoolInfo>,
    /// Title address of a mapping to what it shows; mappings never overlap.
    maps: BTreeMap<usize, Map>,
    /// Pools released since the last [`PoolTable::take_released`]: their GPU buffers must go.
    released: Vec<usize>,
    /// Counts every change to pools and mappings ([`PoolTable::generation`]).
    generation: u64,
    /// [`PoolTable::signature`]s by range, each with the generation it was last known good at
    /// (`.0`: the generation the map was last emptied at): a world frame asks for the same large
    /// views' signatures thousands of times between two changes of the table, and each walks
    /// every mapping the view spans (`mir_resolve` about 50 ms a frame). How a change of the table
    /// meets them is [`SignatureCache`].
    signatures: (u64, baremetal_core::fast_hash::HashMap<(usize, usize), (u64, Option<u64>)>),
    /// The title ranges mappings changed over, with the generation of each change, oldest first
    /// ([`PoolTable::changed_since`]); at most [`CHANGES_KEPT`]. `changes_floor`: the generation
    /// from which the log is whole.
    changes: std::collections::VecDeque<(u64, usize, usize)>,
    /// Empty cuts and pool metadata replacements also advance this floor.
    /// No half-open range can describe them for an incremental observer.
    changes_floor: u64,
    /// The idle observer may be skipped for longer than the shared change log.
    /// Only remember evictions newer than its last consumed snapshot.
    idle_spill: Option<IdleSpill>,
    /// `range-verify`: each range's [`clipped_signature`] as of its last walk.
    clipped: baremetal_core::fast_hash::HashMap<(usize, usize), Option<u64>>,
}

const CHANGES_KEPT: usize = 16_384;

/// The idle observer asks for the union of edits, irrespective of their
/// order. For any exact span the newest eviction is sufficient to decide
/// whether that span was touched after the requested generation. Do not
/// use this for historical snapshots or to approve reuse of a GPU table.
#[derive(Default)]
struct IdleSpill {
    floor: u64,
    latest: baremetal_core::fast_hash::HashMap<(usize, usize), u64>,
}

impl IdleSpill {
    const LIMIT: usize = 65_536;

    fn reset(&mut self, generation: u64) {
        self.floor = self.floor.max(generation);
        self.latest.clear();
    }

    fn evicted(&mut self, generation: u64, start: usize, end: usize) {
        if generation <= self.floor {
            return;
        }
        // A release can name many ranges at a single generation. If the
        // limit is exceeded discard the entire generation, never part of it.
        if start >= end || (self.latest.len() >= Self::LIMIT && !self.latest.contains_key(&(start, end))) {
            self.reset(generation);
        } else {
            self.latest.insert((start, end), generation);
        }
    }
}

/// The most logged changes [`Inner::unchanged_since`] tests a range against; past it the range is
/// taken as changed (its signature walked again, as before the log was used).
const RANGE_CHECK_MOST: usize = 64;

/// The most signatures kept; the cache is emptied when it is full.
const SIGNATURES_KEPT: usize = 1 << 16;

/// `BAREMETAL_POOL_MAP_SIGNATURE`'s values for [`PoolTable::signature`]'s cache (the host's own,
/// `1` and `verify`, leave it as `Generation`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SignatureCache {
    /// Every signature is walked again once the table changed anywhere.
    #[default]
    Generation,
    /// `range`: a signature stays while the change log says no change met its range, or it was
    /// cut or more than [`RANGE_CHECK_MOST`] changes are to be tested (walked again then). What a
    /// caller asks is whether the title's mappings under the range are the same; a change outside
    /// it can split a mapping the walk hashes whole (a new value, the same pages), so the value
    /// kept is the one of when it was walked.
    Range,
    /// `range-verify`: as `Range`, and a signature the log keeps is walked again: the walk's is
    /// used, and where the two say different pages ([`clipped_signature`]) it is counted.
    RangeVerify,
}

impl SignatureCache {
    pub(crate) fn parse(value: &str) -> SignatureCache {
        match value.trim() {
            "range" => SignatureCache::Range,
            "range-verify" => SignatureCache::RangeVerify,
            _ => SignatureCache::Generation,
        }
    }
}

/// `range-verify`: signatures the log kept, those whose walk said other pages (a change the log
/// missed), and those whose walk differed only in how the mappings around it were cut.
static RANGE_VERIFY: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// `range-verify`'s counts so far: (kept by the log and walked again, other pages, other cuts only).
pub fn range_verify_counts() -> (u64, u64, u64) {
    use std::sync::atomic::Ordering::Relaxed;
    (RANGE_VERIFY[0].load(Relaxed), RANGE_VERIFY[1].load(Relaxed), RANGE_VERIFY[2].load(Relaxed))
}

/// A consumer's place in the change log ([`PoolTable::changes`]): the generation it has seen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor(u64);

impl Cursor {
    /// The generation of the pool table it stands at.
    pub(super) fn generation(self) -> u64 {
        self.0
    }
}

impl Inner {
    /// The clipped layout used both to build a span and to check one in place.
    fn covering(&self, start: usize, end: usize) -> impl Iterator<Item = (usize, usize, usize, usize)> + '_ {
        let first = self
            .maps
            .range(..start)
            .next_back()
            .filter(|&(&at, m)| at + m.len > start)
            .map(|(&at, _)| at)
            .unwrap_or(start);
        self.maps
            .range(first..end)
            .filter_map(move |(&at, m)| {
                let pool = self.pools.get(&m.pool)?;
                let (from, to) = (at.max(start), (at + m.len).min(end));
                (from < to).then(|| (from, to - from, m.pool, pool.base + m.offset + (from - at)))
            })
    }

    fn append_gpu_maps(
        &self, range: impl std::ops::RangeBounds<usize>, out: &mut Vec<super::addr::Mapping>,
    ) {
        let mut last: Option<&PoolInfo> = None;
        for (&at, m) in self.maps.range(range) {
            if last.is_none_or(|p| p.id != m.pool) {
                last = self.pools.get(&m.pool);
            }
            let Some(pool) = last else { continue };
            out.push(super::addr::Mapping {
                at: at as u64,
                len: m.len as u64,
                pool: pool.id,
                base: pool.base,
                pool_len: pool.len as u64,
                offset: m.offset as u64,
            });
        }
    }

    /// The title ranges whose mappings changed after generation `since` (merged, sorted), or
    /// `None` when the log no longer reaches back that far.
    fn changes_after(&self, since: u64) -> Option<Vec<(usize, usize)>> {
        self.changes_with(since, Vec::new())
    }

    fn changes_with(&self, since: u64, mut r: Vec<(usize, usize)>) -> Option<Vec<(usize, usize)>> {
        if since < self.changes_floor {
            return None;
        }
        let from = self.changes.partition_point(|c| c.0 <= since);
        r.extend(self.changes.range(from..).map(|c| (c.1, c.2)));
        r.sort_unstable();
        // Merge in the snapshot itself. dedup_by keeps its second argument, so a chain of
        // adjacent or overlapping changes extends the same range while the pool lock is held.
        r.dedup_by(|next, last| {
            if next.0 > last.1 { return false; }
            last.1 = last.1.max(next.1);
            true
        });
        Some(r)
    }

    /// Whether the log says no mapping over `[start, end)` changed after generation `since`:
    /// `false` also where it cannot say (cut, or more than [`RANGE_CHECK_MOST`] changes since).
    fn unchanged_since(&self, since: u64, start: usize, end: usize) -> bool {
        if since < self.changes_floor {
            return false;
        }
        let from = self.changes.partition_point(|c| c.0 <= since);
        self.changes.len() - from <= RANGE_CHECK_MOST && self.changes.range(from..).all(|&(_, a, b)| b <= start || a >= end)
    }

    fn note_change(&mut self, start: usize, end: usize) {
        if start >= end {
            self.changes_floor = self.generation;
            if let Some(s) = &mut self.idle_spill { s.reset(self.generation); }
        }
        if self.changes.len() == CHANGES_KEPT
            && let Some((g, a, b)) = self.changes.pop_front()
        {
            if let Some(s) = &mut self.idle_spill { s.evicted(g, a, b); }
            // An unlogged change can be newer than the entry aged out here.
            self.changes_floor = self.changes_floor.max(g);
        }
        self.changes.push_back((self.generation, start, end));
    }

    /// Removes `[at, at + len)` from the mappings, keeping what is left of any it cuts.
    fn cut(&mut self, at: usize, len: usize) {
        self.generation += 1;
        let end = at + len;
        // Only the immediate predecessor can overlap the start of the cut.
        let mut preceding = self
            .maps
            .range(..at)
            .next_back()
            .filter(|&(&a, m)| a + m.len > at)
            .map(|(&a, _)| a);
        while let Some(a) = preceding
            .take()
            .or_else(|| self.maps.range(at..end).next().map(|(&a, _)| a))
        {
            let m = self.maps.remove(&a).expect("overlapping mapping");
            if a < at {
                self.maps.insert(a, Map { len: at - a, ..m });
            }
            if a + m.len > end {
                let cut = end - a;
                self.maps.insert(
                    end,
                    Map {
                        len: m.len - cut,
                        offset: m.offset + cut,
                        ..m
                    },
                );
                break;
            }
        }
    }
}

/// The mappings touching the changes since a table was checked. The ranges,
/// generation and whole mappings are from one hold of the pool lock.
pub(super) struct ChangedMappings {
    pub generation: u64,
    pub ranges: Vec<(usize, usize)>,
    maps: Vec<super::addr::Mapping>,
}

impl ChangedMappings {
    /// Include a mapping starting exactly at the end of a cut. Its new start
    /// can change which CPU protection applies to it.
    pub fn over(&self, at: u64, end: u64) -> impl Iterator<Item = &super::addr::Mapping> {
        let first = self.maps.partition_point(|m| m.at + m.len <= at);
        self.maps[first..].iter().take_while(move |m| m.at <= end)
    }
}

/// A span layout is indexed by clipped bytes, so a change outside its half-open
/// range cannot change it, even if it splits a neighbouring mapping.
pub(super) struct SpanChanges<'a> {
    table: &'a PoolTable,
    since: u64,
    generation: u64,
    ranges: Option<Vec<(usize, usize)>>,
}

impl SpanChanges<'_> {
    pub(super) fn matches(
        &self,
        start: usize,
        end: usize,
        previous: u64,
        layout: &[(usize, usize, usize, usize)],
    ) -> bool {
        let g = self.table.lock();
        if previous == self.since && self.since < self.generation && self.generation == g.generation
            && let Some(ranges) = &self.ranges
        {
            let i = ranges.partition_point(|&(_, b)| b <= start);
            if ranges.get(i).is_none_or(|&(a, _)| a >= end) {
                return true;
            }
        }
        // Includes incomplete history, backing changes and concurrent remaps.
        g.covering(start, end).eq(layout.iter().copied())
    }

    /// The null-view retry pass used to query here. Include edits during the scan.
    pub(super) fn into_current(self) -> Option<Vec<(usize, usize)>> {
        let g = self.table.lock();
        if g.generation == self.generation { self.ranges } else { g.changes_after(self.since) }
    }
}

/// The title page to pool table. Thread safe: the observer is called from title threads.
#[derive(Default)]
pub struct PoolTable {
    inner: Mutex<Inner>,
    published_generation: std::sync::atomic::AtomicU64,
    /// How [`PoolTable::signature`]'s cache meets a change (the switch, read at first use).
    signature_cache: std::sync::OnceLock<SignatureCache>,
    #[cfg(target_vendor = "apple")]
    mapping_hull: [std::sync::atomic::AtomicUsize; 2],
}

impl PoolTable {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(target_vendor = "apple")]
    pub(super) fn may_intersect_mapping(&self, at: usize, len: usize) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        at < self.mapping_hull[1].load(Relaxed)
            && at.saturating_add(len) > !self.mapping_hull[0].load(Relaxed)
    }

    /// The pool `[addr, addr + len)` lies in, and the pool-mapping address of `addr`. The range may
    /// run over several mappings when each follows the one before it both in title memory and in
    /// the same pool (the pages of one allocation are reported one mapping at a time, and titles
    /// build buffer views across them). A range over a gap, over two pools, or over mappings that
    /// are not next to each other in the pool is refused: one pointer cannot show it.
    pub fn resolve(&self, addr: u64, len: u64) -> Option<(PoolInfo, *const u8)> {
        self.with_linear_mapping(addr, len, |pool, ptr, _| (pool.clone(), ptr))
    }

    /// Where address `addr` lies, without waiting: `None` while the table is busy (the stall
    /// reporter asks while a stuck thread may hold its lock); `Some(None)` outside every pool;
    /// else the pool and the byte offset of `addr` in it, whether `addr` is a title address a
    /// mapping shows or lies in the pool's own mapping (what the host's buffers wrap).
    pub fn try_resolve(&self, addr: u64) -> Option<Option<(PoolInfo, u64)>> {
        let g = match self.inner.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return None,
        };
        let Ok(addr) = usize::try_from(addr) else { return Some(None) };
        if let Some((&at, m)) = g.maps.range(..=addr).next_back()
            && addr - at < m.len
        {
            return Some(g.pools.get(&m.pool).map(|p| (p.clone(), (m.offset + (addr - at)) as u64)));
        }
        Some(g.pools.values().find(|p| addr >= p.base && addr - p.base < p.len).map(|p| (p.clone(), (addr - p.base) as u64)))
    }

    /// Runs with the mapped pool held stable against observer changes. The mapping version
    /// changes when any byte in the range is remapped, even to the same physical pages.
    pub(super) fn with_linear_mapping<T>(
        &self, addr: u64, len: u64, use_mapping: impl FnOnce(&PoolInfo, *const u8, u64) -> T,
    ) -> Option<T> {
        let (addr, len) = (
            usize::try_from(addr).ok()?,
            usize::try_from(len.max(1)).ok()?,
        );
        let g = self.lock();
        let (&at, m) = g.maps.range(..=addr).next_back()?;
        if addr >= at + m.len {
            return None;
        }
        let end = addr.checked_add(len)?;
        let (mut title_end, mut pool_end) = (at + m.len, m.offset + m.len);
        let mut mapped_at = m.mapped_at;
        if end > title_end {
            let mut following = g.maps.range(title_end..);
            while end > title_end {
                let (&start, next) = following.next()?;
                if start != title_end || next.len == 0 || next.pool != m.pool || next.offset != pool_end {
                    return None;
                }
                title_end += next.len;
                pool_end += next.len;
                mapped_at = mapped_at.max(next.mapped_at);
            }
        }
        let pool = g.pools.get(&m.pool)?;
        Some(use_mapping(pool, (pool.base + m.offset + (addr - at)) as *const u8, mapped_at))
    }

    /// The mappings over `[start, end)`, cut to it, in title order: `(title address, length,
    /// pool id, the address of those bytes in the pool's own mapping)`. Mappings of pools the
    /// table does not know are left out, as are empty ones.
    pub fn covering(&self, start: usize, end: usize) -> Vec<(usize, usize, usize, usize)> {
        self.lock().covering(start, end).collect()
    }

    /// Snapshot the ordinary change log without holding the lock across span checks.
    pub(super) fn span_changes(&self, since: u64) -> SpanChanges<'_> {
        let g = self.lock();
        SpanChanges { table: self, since, generation: g.generation, ranges: g.changes_after(since) }
    }

    /// Every mapping that meets title bytes `[start, end)`, whole (not cut to the range), in address
    /// order: `(address, length, pool id, offset in the pool)`, as [`Self::mappings`] lists them (a
    /// mapping of a pool not known is left out); none joined to the next, unlike [`Self::pool_ranges`].
    /// One touching the range only at an edge is not in it. For a caller that compares the mappings
    /// over a changed range with those a view had there (cpu-frame's early keep): a range unmapped
    /// and mapped again as it was.
    pub fn mappings_over(&self, start: usize, end: usize) -> Vec<(usize, usize, usize, usize)> {
        if start >= end {
            return Vec::new();
        }
        let g = self.lock();
        // Mappings do not overlap: only the last one that starts before `start` can reach into it.
        let before = g.maps.range(..start).next_back().filter(|&(&at, m)| at + m.len > start);
        before
            .into_iter()
            .chain(g.maps.range(start..end))
            .filter(|(_, m)| g.pools.contains_key(&m.pool))
            .map(|(&at, m)| (at, m.len, m.pool, m.offset))
            .collect()
    }

    /// Mapped `(pool.id, offset, len)` chunks covering `[addr, addr + len)`, coalescing adjacent
    /// contiguous chunks in the same pool. Unmapped gaps are skipped cleanly.
    pub fn pool_ranges(&self, addr: u64, len: u64) -> Vec<(usize, u64, u64)> {
        let Ok(addr) = usize::try_from(addr) else {
            return Vec::new();
        };
        let Ok(len) = usize::try_from(len) else {
            return Vec::new();
        };
        let Some(end) = addr.checked_add(len) else {
            return Vec::new();
        };
        if len == 0 {
            return Vec::new();
        }
        #[cfg(test)]
        POOL_RANGES_ASKED.with(|n| n.set(n.get() + 1));
        let g = self.lock();
        let start_map = g
            .maps
            .range(..addr)
            .next_back()
            .filter(|&(&a, m)| a + m.len > addr)
            .map(|(&a, _)| a)
            .unwrap_or(addr);
        let mut out: Vec<(usize, u64, u64)> = Vec::new();
        for (&a, m) in g.maps.range(start_map..end) {
            if !g.pools.contains_key(&m.pool) {
                continue;
            }
            let lo = addr.max(a);
            let hi = end.min(a + m.len);
            if lo < hi {
                let off = (m.offset + (lo - a)) as u64;
                let clen = (hi - lo) as u64;
                if let Some((pid, last_off, last_len)) = out.last_mut()
                    && *pid == m.pool
                    && *last_off + *last_len == off
                {
                    *last_len += clen;
                } else {
                    out.push((m.pool, off, clen));
                }
            }
        }
        out
    }

    /// Whether any byte in `[addr, addr + len)` is currently mapped in a pool.
    pub fn any_mapped(&self, addr: u64, len: u64) -> bool {
        let Ok(addr) = usize::try_from(addr) else {
            return false;
        };
        let Ok(len) = usize::try_from(len) else {
            return false;
        };
        let Some(end) = addr.checked_add(len) else {
            return false;
        };
        if len == 0 {
            return false;
        }
        let g = self.lock();
        if g.maps
            .range(..addr)
            .next_back()
            .is_some_and(|(&a, m)| a + m.len > addr && g.pools.contains_key(&m.pool))
        {
            return true;
        }
        g.maps
            .range(addr..end)
            .any(|(_, m)| g.pools.contains_key(&m.pool))
    }

    /// Resolves the contiguous mapped prefix of `[addr, addr + len)`: returns
    /// [`ResolvedPrefix::Linear`] when all mapped pages up to `addr + len` (or the first unmapped
    /// gap) follow linearly in one pool, or [`ResolvedPrefix::Scattered`] with the mapped prefix
    /// byte length when they cross non-adjacent pool offsets or multiple pools without a gap.
    pub fn resolve_prefix(&self, addr: u64, len: u64) -> Option<ResolvedPrefix> {
        let (addr, len) = (
            usize::try_from(addr).ok()?,
            usize::try_from(len.max(1)).ok()?,
        );
        let g = self.lock();
        let (&at, m) = g.maps.range(..=addr).next_back()?;
        if addr >= at + m.len {
            return None;
        }
        let pool = g.pools.get(&m.pool)?;
        let end = addr.saturating_add(len);
        let (mut title_end, mut pool_end) = (at + m.len, m.offset + m.len);
        let mut linear = true;
        if end > title_end {
            let mut following = g.maps.range(title_end..);
            while end > title_end {
                let Some((&start, next)) = following.next() else { break };
                if start != title_end || next.len == 0 || !g.pools.contains_key(&next.pool) {
                    break;
                }
                if next.pool != m.pool || next.offset != pool_end {
                    linear = false;
                }
                title_end += next.len;
                pool_end = next.offset + next.len;
            }
        }
        if linear {
            Some(ResolvedPrefix::Linear(
                pool.clone(),
                (pool.base + m.offset + (addr - at)) as *const u8,
            ))
        } else {
            Some(ResolvedPrefix::Scattered((title_end.min(end) - addr) as u64))
        }
    }

    /// What the title maps at `[addr, addr + len)`, as a number that changes when any mapping in
    /// it does: a hash of the mappings it crosses (title address, length, pool, offset), which
    /// must follow one another in title addresses. `None` where part of it is not mapped.
    pub fn signature(&self, addr: u64, len: u64) -> Option<u64> {
        use std::hash::Hasher;
        #[cfg(target_vendor = "apple")]
        let _timed = baremetal_metal::frame_time::Timer::counted(
            baremetal_metal::frame_time::Metric::Signature,
            baremetal_metal::frame_time::Metric::Signatures,
        );
        let (addr, len) = (usize::try_from(addr).ok()?, usize::try_from(len.max(1)).ok()?);
        let end = addr.checked_add(len)?;
        let mode = self.signature_cache();
        let mut g = self.lock();
        let generation = g.generation;
        if (mode == SignatureCache::Generation && g.signatures.0 != generation) || g.signatures.1.len() >= SIGNATURES_KEPT {
            g.signatures = (generation, Default::default());
            g.clipped.clear();
        }
        // `range-verify`: the value the log kept, walked again below.
        let mut kept = None;
        match g.signatures.1.get(&(addr, len)).copied() {
            Some((at, known)) if at == generation => return known,
            Some((at, known)) if mode != SignatureCache::Generation && g.unchanged_since(at, addr, end) => {
                if mode == SignatureCache::Range {
                    g.signatures.1.insert((addr, len), (generation, known));
                    return known;
                }
                kept = Some(known);
            }
            _ => {}
        }
        let walk = |g: &Inner| -> Option<u64> {
            let (&at, m) = g.maps.range(..=addr).next_back()?;
            if addr >= at + m.len {
                return None;
            }
            let mut h = std::collections::hash_map::DefaultHasher::new();
            hash_mapping(&mut h, at, m.len, m.pool, m.offset);
            let mut title_end = at + m.len;
            if end > title_end {
                // The next key in address order can be past a hole in the view.
                let mut following = g.maps.range(title_end..);
                while end > title_end {
                    let (&start, next) = following.next()?;
                    if start != title_end || next.len == 0 {
                        return None;
                    }
                    hash_mapping(&mut h, title_end, next.len, next.pool, next.offset);
                    title_end += next.len;
                }
            }
            Some(h.finish())
        };
        let signature = walk(&g);
        if let Some(known) = kept
            && known != signature
        {
            // Other pages, or the same pages under mappings cut otherwise: only the first is a miss.
            let missed = g.clipped.get(&(addr, len)) != Some(&clipped_signature(&g.maps, addr, end));
            RANGE_VERIFY[if missed { 1 } else { 2 }].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if missed {
                static LOGGED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                if LOGGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 16 {
                    tracing::warn!(addr = format_args!("{addr:#x}"), len, "BAREMETAL_POOL_MAP_SIGNATURE=range-verify: the change log kept a signature whose range now maps other pages");
                }
            }
        }
        if kept.is_some() {
            RANGE_VERIFY[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        if mode == SignatureCache::RangeVerify {
            let clipped = clipped_signature(&g.maps, addr, end);
            g.clipped.insert((addr, len), clipped);
        }
        g.signatures.1.insert((addr, len), (generation, signature));
        signature
    }

    /// The same hash as `signature` for a range wholly within this captured mapping.
    pub(super) fn single_mapping_signature(m: &super::addr::Mapping) -> u64 {
        use std::hash::Hasher;
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        hash_mapping(&mut hash, m.at as usize, m.len as usize, m.pool, m.offset as usize);
        hash.finish()
    }

    /// A number that changes whenever a pool or a mapping does: what a table built from
    /// [`PoolTable::mappings`] is current for.
    pub fn generation(&self) -> u64 {
        self.generation_published()
    }

    /// The title ranges whose mappings changed after generation `since` (merged, sorted), or
    /// `None` when the log no longer reaches back that far.
    pub fn changed_since(&self, since: u64) -> Option<Vec<(usize, usize)>> {
        self.lock().changes_after(since)
    }

    /// Whether the log says no mapping over `[start, end)` changed after generation `since`.
    pub(super) fn unchanged_since(&self, since: u64, start: usize, end: usize) -> bool {
        self.lock().unchanged_since(since, start, end)
    }

    /// Begin tracking at a known boundary. An earlier consumer of this
    /// table may already be watching it, so do not reset an active log.
    pub(super) fn track_idle_edits(&self) {
        let mut g = self.lock();
        let floor = g.generation;
        g.idle_spill.get_or_insert_with(|| IdleSpill { floor, ..Default::default() });
    }

    /// Like changed_since, including edits made after the mapping snapshot
    /// was taken. Retire no later than the observed snapshot: a concurrent
    /// writer's edits must still be reported at the next follow.
    pub(super) fn idle_changes(&self, since: u64, observed: u64) -> Option<Vec<(usize, usize)>> {
        let mut g = self.lock();
        if since > observed || observed > g.generation {
            return None;
        }
        let expired = since < g.changes_floor;
        let result = if expired {
            g.idle_spill.as_ref().filter(|s| since >= s.floor).map(|s| {
                // Include the retained part of a multi-range generation
                // even if its first ranges have already been evicted.
                s.latest.iter().filter_map(|(&span, &at)| (at > since).then_some(span))
                    .chain(g.changes.iter().filter_map(|&(at, a, b)| (at > since).then_some((a, b))))
                    .collect::<Vec<_>>()
            })
        } else {
            g.changes_after(since)
        };
        if observed >= g.changes_floor && let Some(s) = &mut g.idle_spill {
            s.reset(observed);
        }
        drop(g);
        let mut edits = result?;
        if expired {
            super::runs_idle::merge_edits(&mut edits);
            static RECOVERED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = RECOVERED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            if n <= 8 || n.is_power_of_two() {
                tracing::info!(n, since, observed, ranges = edits.len(), "idle pages: recovered evicted mapping changes");
            }
        }
        Some(edits)
    }

    /// Copy just the interval a fast table check already observed. A writer
    /// may have advanced the table since then. Keep later edits in the tail
    /// and do the idle observer's sorting after dropping the pool lock.
    pub(super) fn idle_edits(&self, since: u64, through: u64) -> Option<Vec<(usize, usize)>> {
        let g = self.lock();
        if since < g.changes_floor || since > through || through > g.generation {
            return None;
        }
        let first = g.changes.partition_point(|c| c.0 <= since);
        let last = g.changes.partition_point(|c| c.0 <= through);
        Some(g.changes.range(first..last).map(|c| (c.1, c.2)).collect())
    }

    /// A reused pool id can change the backing allocation without a range edit.
    pub(super) fn image_changes(&self, since: u64, target: u64) -> Option<Vec<(usize, usize)>> {
        let g = self.lock();
        if g.generation != target || since > target {
            return None;
        }
        g.changes_after(since)
    }

    /// The change log's place now, for [`Self::changes`]. What the log holds: every change of a
    /// mapping (map, unmap, a map over mappings, a pool's mappings at its release). Not in it:
    /// what pages hold (holes the pager's pages were given back as, stores), a new pool with no
    /// mappings yet, and the pool runs. Replacing a live pool's backing invalidates the log.
    pub fn cursor(&self) -> Cursor {
        Cursor(self.lock().generation)
    }

    /// The title ranges whose mappings changed since `since` (merged, sorted), and `since` moved
    /// to now, under one lock (a change made between a separate look at the generation and the log
    /// would be lost). `None`: the log does not reach back, so the caller does its whole pass.
    pub fn changes(&self, since: &mut Cursor) -> Option<Vec<(usize, usize)>> {
        let g = self.lock();
        let changed = g.changes_after(since.0);
        since.0 = g.generation;
        changed
    }

    /// Whether a mapping over `[start, end)` changed since `since`; `None` when the log does not
    /// reach back.
    pub fn changed_over(&self, since: Cursor, start: usize, end: usize) -> Option<bool> {
        let g = self.lock();
        if since.0 < g.changes_floor {
            return None;
        }
        let from = g.changes.partition_point(|c| c.0 <= since.0);
        Some(g.changes.range(from..).any(|&(_, a, b)| b > start && a < end))
    }

    /// [`SignatureCache`] as the switch asks, unless a test said otherwise first.
    fn signature_cache(&self) -> SignatureCache {
        *self.signature_cache.get_or_init(|| SignatureCache::parse(&baremetal_core::switches::POOL_MAP_SIGNATURE.value()))
    }

    #[cfg(test)]
    pub(crate) fn set_signature_cache(&self, mode: SignatureCache) {
        self.signature_cache.set(mode).expect("set before the first signature");
    }

    fn generation_published(&self) -> u64 {
        self.published_generation.load(std::sync::atomic::Ordering::Acquire)
    }

    /// The mapping containing title address `addr`, if any, without copying the table.
    pub(super) fn mapping_at(&self, addr: u64) -> Option<super::addr::Mapping> {
        let addr_usize = usize::try_from(addr).ok()?;
        let g = self.lock();
        let (&at, m) = g.maps.range(..=addr_usize).next_back()?;
        if addr_usize - at >= m.len {
            return None;
        }
        let pool = g.pools.get(&m.pool)?;
        Some(super::addr::Mapping {
            at: at as u64,
            len: m.len as u64,
            pool: pool.id,
            base: pool.base,
            pool_len: pool.len as u64,
            offset: m.offset as u64,
        })
    }

    /// Snapshot the log and its mappings together. A writer can otherwise map
    /// a second range back after changing the first, making a sequence of
    /// independent reads match a table which was never current during the check.
    /// Visibility checks run only after this has released the pool lock.
    pub(super) fn gpu_changes_since(&self, since: u64, protection: Vec<(usize, usize)>) -> Option<ChangedMappings> {
        let g = self.lock();
        let ranges = g.changes_with(since, protection)?;
        // Adjacent page remaps merge into one range. Reserve a bounded hint
        // for that case without sizing an allocation from an arbitrary span.
        let capacity = match ranges.as_slice() {
            [(start, end)] => ((end - start) / super::addr::PAGE as usize).clamp(1, 128),
            _ => ranges.len(),
        };
        let mut maps = Vec::with_capacity(capacity);
        let mut last = None;
        let mut backing: Option<&PoolInfo> = None;
        for &(at, end) in &ranges {
            let past = end.checked_add(1)?;
            let before = g.maps.range(..at).next_back().filter(|&(&s, m)| s + m.len > at);
            for (&start, m) in before.into_iter().chain(g.maps.range(at..past)) {
                // A long mapping can meet several changes. Ranges are sorted.
                if last == Some(start) { continue; }
                if backing.is_none_or(|p| p.id != m.pool) {
                    backing = g.pools.get(&m.pool);
                }
                let Some(pool) = backing else { continue };
                maps.push(super::addr::Mapping {
                    at: start as u64,
                    len: m.len as u64,
                    pool: pool.id,
                    base: pool.base,
                    pool_len: pool.len as u64,
                    offset: m.offset as u64,
                });
                last = Some(start);
            }
        }
        Some(ChangedMappings { generation: g.generation, ranges, maps })
    }

    /// Build the GPU's ordered snapshot in one allocation. Most consecutive virtual pages
    /// use the same pool. Its metadata is stable while the table is locked.
    pub(super) fn gpu_mappings(&self) -> (u64, Vec<super::addr::Mapping>) {
        let g = self.lock();
        let mut out = Vec::with_capacity(g.maps.len());
        g.append_gpu_maps(.., &mut out);
        (g.generation, out)
    }

    /// Refresh a previous gpu_mappings snapshot. A cut can change both ends of an
    /// existing entry, so replace the whole old entry even when only its middle moved.
    /// Capture the edits at one generation, then copy untouched spans outside the lock.
    pub(super) fn refresh_gpu_mappings(
        &self, since: u64, old: &mut Vec<super::addr::Mapping>,
    ) -> Option<u64> {
        let g = self.lock();
        let count = g.maps.len();
        // For a large sweep or a small table prefer one ordered walk. A release can
        // log many disjoint changes under a single generation.
        if since > g.generation || count < 256 || old.len() < 256
            || g.changes.iter().rev().nth(1024).is_some_and(|c| c.0 > since)
        {
            return None;
        }
        let mut windows = g.changes_after(since)?;
        for (a, b) in &mut windows {
            let start = old.partition_point(|m| m.at < *a as u64);
            if start != 0 {
                let left = old[start - 1];
                if left.at + left.len > *a as u64 {
                    *a = left.at as usize;
                }
            }
            let end = old.partition_point(|m| m.at < *b as u64);
            if end != 0 {
                let right = old[end - 1];
                *b = (*b).max((right.at + right.len) as usize);
            }
        }
        // Disjoint cuts through the same old entry now cover the same window.
        windows.dedup_by(|next, last| {
            if next.0 > last.1 { return false; }
            last.1 = last.1.max(next.1);
            true
        });
        struct Edit {
            // New entries and the contiguous old entries that follow them.
            incoming: std::ops::Range<usize>,
            keep: std::ops::Range<usize>,
            dest: usize,
        }
        let mut edits: Vec<Edit> = Vec::with_capacity(windows.len());
        let mut inserted = Vec::new();
        let mut removed = 0;
        for (a, b) in windows {
            let first = old.partition_point(|m| m.at < a as u64);
            let end = old.partition_point(|m| m.at < b as u64);
            if let Some(previous) = edits.last_mut() {
                previous.keep.end = first;
            }
            let start = inserted.len();
            let dest = first - removed + start;
            removed += end - first;
            // Each new mapping logged its entire range. Fragments of old mappings
            // are contained by the expansion above.
            g.append_gpu_maps(a..b, &mut inserted);
            edits.push(Edit { incoming: start..inserted.len(), keep: end..old.len(), dest });
        }
        if old.len() - removed + inserted.len() != count {
            return None;
        }
        let generation = g.generation;
        drop(g);
        if old.len() < count {
            if old.capacity() < count {
                old.reserve_exact(count - old.len() + 1024);
            }
            old.resize(count, old[0]);
        }
        // Kept spans have the same order in both lists. Left shifts cannot hit a
        // pending right shift: that span ends even earlier than its destination.
        // Shift left from the front, right from the back, then fill the holes.
        for e in &edits {
            let dest = e.dest + e.incoming.len();
            if dest < e.keep.start { old.copy_within(e.keep.clone(), dest); }
        }
        for e in edits.iter().rev() {
            let dest = e.dest + e.incoming.len();
            if dest > e.keep.start { old.copy_within(e.keep.clone(), dest); }
        }
        for e in edits {
            old[e.dest..e.dest + e.incoming.len()].copy_from_slice(&inserted[e.incoming]);
        }
        old.truncate(count);
        Some(generation)
    }

    /// Every mapping, by title address: `(at, len, pool, offset in the pool)`.
    pub fn mappings(&self) -> (u64, Vec<(usize, usize, PoolInfo, usize)>) {
        let g = self.lock();
        let maps = g
            .maps
            .iter()
            .filter_map(|(&at, m)| Some((at, m.len, g.pools.get(&m.pool)?.clone(), m.offset)))
            .collect();
        (g.generation, maps)
    }

    /// Pools released since the last call; the host drops their buffers.
    pub fn take_released(&self) -> Vec<usize> {
        std::mem::take(&mut self.lock().released)
    }

    /// Reads `[addr, addr + out.len())` across the title-address spans mapped in this table,
    /// coalescing adjacent mappings (even across different pools or out-of-order physical pages)
    /// into one `read_span` call each and zeroing unmapped gaps without calling `read_span` or
    /// querying VM regions. Returns `None` when no mapping overlaps `[addr, addr + out.len())`,
    /// `Some(true)` when the entire range was mapped and read cleanly, and `Some(false)` when part
    /// of the range was unmapped or `read_span` reported a partial/failed span.
    pub fn read_mapped_with(
        &self,
        addr: usize,
        out: &mut [u8],
        mut read_span: impl FnMut(usize, &mut [u8]) -> bool,
    ) -> Option<bool> {
        if out.is_empty() {
            return Some(true);
        }
        let end = addr.checked_add(out.len())?;
        let mut inline = [(0usize, 0usize); 8];
        let mut inline_len = 0usize;
        let mut extra: Vec<(usize, usize)> = Vec::new();
        {
            let g = self.lock();
            let before = g
                .maps
                .range(..addr)
                .next_back()
                .filter(|&(&a, m)| a.saturating_add(m.len) > addr);
            for (&a, m) in before.into_iter().chain(g.maps.range(addr..end)) {
                if m.len == 0 || !g.pools.contains_key(&m.pool) {
                    continue;
                }
                let start = addr.max(a);
                let stop = end.min(a.saturating_add(m.len));
                if start >= stop {
                    continue;
                }
                let merged = if !extra.is_empty() {
                    extra.last_mut()
                } else if inline_len > 0 {
                    Some(&mut inline[inline_len - 1])
                } else {
                    None
                };
                if let Some(last) = merged.filter(|last| last.1 == start) {
                    last.1 = stop;
                } else if inline_len < inline.len() {
                    inline[inline_len] = (start, stop);
                    inline_len += 1;
                } else {
                    extra.push((start, stop));
                }
            }
            if inline_len == 0 {
                return None;
            }
        }
        let mut cur = addr;
        let mut whole = true;
        for &(start, stop) in inline[..inline_len].iter().chain(extra.iter()) {
            if cur < start {
                out[cur - addr..start - addr].fill(0);
                whole = false;
            }
            if !read_span(start, &mut out[start - addr..stop - addr]) {
                whole = false;
            }
            cur = stop;
        }
        if cur < end {
            out[cur - addr..].fill(0);
            whole = false;
        }
        Some(whole)
    }

    /// Copies `[addr, addr + out.len())` of title memory out of the pool's own mapping when one
    /// pool shows all of it in one contiguous run ([`Self::with_linear_mapping`]); false when it
    /// does not (unmapped bytes, two pools, a gap), when `out` is empty or longer than
    /// [`PLAIN_READ_MAX`], or when the pool has no mapping of its own. The caller then reads the
    /// way it did before (`safe_read`'s kernel call), so a refusal changes nothing (and leaves
    /// `out` alone).
    ///
    /// Why it is safe without a kernel check: a pool's own mapping is never moved, protected or
    /// unmapped while the pool lives, and once it is released it goes only after the release took
    /// the pool out of the table (under `inner`) and the copies counted from it ([`Copying`])
    /// ended: the last of them unmaps it if `let_go_of_pool` came first, and `pool_released`
    /// without a hook waits for them. The run is found and its pool counted under `inner`, so the
    /// bytes stay mapped and readable for the whole copy, which runs without the lock (a page
    /// that must come in from a file or the compressor does not hold up title threads that map
    /// memory). The title's view of the pool at `addr` may change meanwhile; then the copy shows
    /// the bytes it showed a moment before, as a kernel read that ran a moment earlier would.
    ///
    /// What differs from the kernel read: a title view the title protected against reads (none is
    /// known) reads as its bytes here, which is what the GPU sees through the pool's buffer.
    pub fn read_plain(&self, addr: usize, out: &mut [u8]) -> bool {
        if out.is_empty() || out.len() > PLAIN_READ_MAX {
            return false;
        }
        let found = self.with_linear_mapping(addr as u64, out.len() as u64, |pool, src, _| {
            (pool.base != 0).then(|| {
                let mut copying = Copying::default();
                copying.add(pool.id);
                (src, copying.begin())
            })
        });
        let Some(Some((src, copying))) = found else { return false };
        // SAFETY: `src` points into the pool's own read-write mapping for `out.len()` bytes
        // (`with_linear_mapping` walked mappings covering the whole range in that pool), and the
        // mapping stays mapped while `copying` counts the pool (see above). Title threads and the
        // GPU may store into those bytes concurrently: volatile reads take whatever is there and
        // never let the compiler assume the memory is unchanged. `[u8; N]` has alignment 1.
        unsafe { copy_volatile(src, out) };
        drop(copying);
        true
    }

    /// [`Self::read_mapped_with`] with the reading done here: each piece of `[addr, addr +
    /// out.len())` a mapping shows is copied from its pool's own mapping (volatile loads, no kernel
    /// call), unmapped gaps are zeroed. A piece of a pool without a mapping of its own (`base`
    /// 0) goes to `fallback`, as `read_mapped_with` hands every span to its closure. The same
    /// answer: `None` when no mapping overlaps the range (`out` untouched), else whether every
    /// byte was mapped and read.
    ///
    /// As [`Self::read_plain`], the copies run without the table's lock: the pieces of up to
    /// [`PLAIN_SPAN`] bytes are found, and their pools counted ([`Copying`]), under it, then
    /// copied. The only difference from the kernel read is `read_plain`'s.
    pub fn read_mapped_plain(
        &self,
        addr: usize,
        out: &mut [u8],
        mut fallback: impl FnMut(usize, &mut [u8]) -> bool,
    ) -> Option<bool> {
        /// Pieces copied per hold of the lock (a step ends early at the next one past these).
        const PIECES: usize = 16;
        if out.is_empty() {
            return Some(true);
        }
        let end = addr.checked_add(out.len())?;
        // `(title address, length, address in the pool's own mapping or 0 for `fallback`)`.
        let mut pieces = [(0usize, 0usize, 0usize); PIECES];
        // `out` is written up to `cur`: gaps are zeroed once a later piece shows the range is
        // mapped somewhere, so a range no mapping overlaps leaves `out` alone.
        let (mut cur, mut any, mut whole) = (addr, false, true);
        let mut from = addr;
        while from < end {
            let mut to = from.saturating_add(PLAIN_SPAN).min(end);
            let mut n = 0;
            let copying = {
                let g = self.lock();
                let mut copying = Copying::default();
                let before = g.maps.range(..from).next_back().filter(|&(&a, m)| a.saturating_add(m.len) > from);
                for (&a, m) in before.into_iter().chain(g.maps.range(from..to)) {
                    let Some(pool) = g.pools.get(&m.pool) else { continue };
                    let (start, stop) = (from.max(a), to.min(a.saturating_add(m.len)));
                    if start >= stop {
                        continue;
                    }
                    let own = pool.base != 0;
                    // No room for this piece: the step ends where it starts (the first always fits).
                    if n == PIECES || (own && !copying.has(m.pool) && copying.full()) {
                        to = start;
                        break;
                    }
                    pieces[n] = (start, stop - start, if own { pool.base + m.offset + (start - a) } else { 0 });
                    n += 1;
                    if own && !copying.has(m.pool) {
                        copying.add(m.pool);
                    }
                }
                copying.begin()
            };
            for &(at, len, src) in &pieces[..n] {
                if cur < at {
                    out[cur - addr..at - addr].fill(0);
                    whole = false;
                }
                let dst = &mut out[at - addr..at - addr + len];
                if src == 0 {
                    whole &= fallback(at, dst);
                } else {
                    // SAFETY: `[src, src + len)` lies in the pool's own read-write mapping (the
                    // table placed this piece there), which stays mapped while `copying` counts
                    // the pool (see `read_plain`). Title threads and the GPU may store into those
                    // bytes meanwhile: volatile loads take whatever is there.
                    unsafe { copy_volatile(src as *const u8, dst) };
                }
                cur = at + len;
                any = true;
            }
            drop(copying);
            from = to;
        }
        if !any {
            return None;
        }
        if cur < end {
            out[cur - addr..].fill(0);
            whole = false;
        }
        Some(whole)
    }

    /// Bytes of `[addr, addr + len)` currently mapped in a live pool, coalescing adjacent
    /// mappings like [`Self::read_mapped_with`]. 0 when no mapping overlaps the range.
    pub fn mapped_len(&self, addr: usize, len: usize) -> usize {
        let Some(end) = addr.checked_add(len) else { return 0 };
        if len == 0 {
            return 0;
        }
        let g = self.lock();
        let before = g
            .maps
            .range(..addr)
            .next_back()
            .filter(|&(&a, m)| a.saturating_add(m.len) > addr);
        let mut total = 0usize;
        for (&a, m) in before.into_iter().chain(g.maps.range(addr..end)) {
            if m.len == 0 || !g.pools.contains_key(&m.pool) {
                continue;
            }
            let start = addr.max(a);
            let stop = end.min(a.saturating_add(m.len));
            if start < stop {
                total += stop - start;
            }
        }
        total
    }
}

/// The longest read [`PoolTable::read_plain`] serves (one pool, one run). Longer reads go piece by
/// piece through [`PoolTable::read_mapped_plain`] (`safe_read`, `BAREMETAL_PLAIN_READS`).
pub const PLAIN_READ_MAX: usize = 64 << 10;

/// The most of a [`PoolTable::read_mapped_plain`] read whose pieces are found under one hold of
/// the table's lock and copied under one count of their pools: what a pool's release may wait
/// for (a few pages to come in at worst).
const PLAIN_SPAN: usize = 256 << 10;

/// Copies `out.len()` bytes from `src` with volatile 8-byte (then 1-byte) loads.
///
/// # Safety
/// `src..src + out.len()` must be mapped and readable for the whole call.
unsafe fn copy_volatile(src: *const u8, out: &mut [u8]) {
    let (words, tail) = out.as_chunks_mut::<8>();
    for (i, dst) in words.iter_mut().enumerate() {
        // SAFETY: in range by the caller's contract; `[u8; 8]` has alignment 1.
        *dst = unsafe { src.add(i * 8).cast::<[u8; 8]>().read_volatile() };
    }
    let base = words.len() * 8;
    for (j, b) in tail.iter_mut().enumerate() {
        // SAFETY: in range by the caller's contract.
        *b = unsafe { src.add(base + j).read_volatile() };
    }
}

#[cfg(test)]
thread_local! {
    /// [`PoolTable::pool_ranges`] questions asked on this thread (tests: what a check costs).
    pub(crate) static POOL_RANGES_ASKED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

impl PoolObserver for PoolTable {
    fn pool_created(&self, pool: &PoolInfo) {
        let mut g = self.lock();
        g.generation += 1;
        if let Some(old) = g.pools.insert(pool.id, pool.clone())
            && (old.base != pool.base || old.len != pool.len)
        {
            g.changes_floor = g.generation;
            let generation = g.generation;
            if let Some(s) = &mut g.idle_spill { s.reset(generation); }
        }
        self.published_generation.store(g.generation, std::sync::atomic::Ordering::Release);
    }

    fn pool_released(&self, pool: &PoolInfo) {
        {
            let mut g = self.lock();
            g.generation += 1;
            g.pools.remove(&pool.id);
            let gone: Vec<(usize, usize)> = g.maps.iter().filter(|(_, m)| m.pool == pool.id).map(|(&at, m)| (at, at + m.len)).collect();
            for (a, b) in gone {
                g.note_change(a, b);
            }
            g.maps.retain(|_, m| m.pool != pool.id);
            g.released.push(pool.id);
            self.published_generation.store(g.generation, std::sync::atomic::Ordering::Release);
        }
        // Without a hook the runtime unmaps the pool's own mapping when this returns; with one,
        // at `let_go_of_pool`, which waits itself.
        if POOL_HOOK.get().is_none() {
            wait_for_copies(pool.id);
        }
    }

    fn mapped(&self, at: usize, len: usize, pool: &PoolInfo, offset: usize) {
        #[cfg(target_vendor = "apple")]
        if super::textures::write_watch::mode() != super::textures::write_watch::Mode::Off {
            use std::sync::atomic::Ordering::Relaxed;
            // Store the complemented lower bound so Default is an empty hull.
            self.mapping_hull[0].fetch_max(!at, Relaxed);
            self.mapping_hull[1].fetch_max(at.saturating_add(len), Relaxed);
        }
        let mut g = self.lock();
        g.pools.entry(pool.id).or_insert_with(|| pool.clone());
        g.cut(at, len);
        say_shared_pages(&g.maps, at, len, pool.id, offset);
        g.note_change(at, at + len);
        let mapped_at = g.generation;
        g.maps.insert(
            at,
            Map {
                len,
                pool: pool.id,
                offset,
                mapped_at,
            },
        );
        self.published_generation.store(g.generation, std::sync::atomic::Ordering::Release);
        drop(g);
        // `BAREMETAL_POOL_TRACE`: the title's mappings, for a replay to find writes into reused memory.
        super::pool_trace_sink::map(at as u64, len as u64, pool.id, offset as u64);
    }

    fn unmapped(&self, at: usize, len: usize) {
        let mut g = self.lock();
        g.cut(at, len);
        g.note_change(at, at + len);
        self.published_generation.store(g.generation, std::sync::atomic::Ordering::Release);
        drop(g);
        super::pool_trace_sink::unmap(at as u64, len as u64);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pool(id: usize) -> PoolInfo {
        PoolInfo {
            id,
            base: 0x1000_0000 * id,
            len: 0x100_0000,
            memory_entry: None,
        }
    }

    #[test]
    fn fast_span_checks_match_fresh_layouts_during_mapping_churn() {
        let t = PoolTable::default();
        let pools = [pool(1), pool(2)];
        let mut seed = 7u64;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 32) as usize
        };
        for round in 0..120 {
            let since = t.generation();
            let spans: Vec<_> = (0..160).map(|_| {
                let start = next() % 4096;
                let end = start + 1 + next() % 150;
                (start, end, t.covering(start, end))
            }).collect();
            for _ in 0..1 + next() % 32 {
                let a = next() % 4096;
                let n = 1 + next() % 160;
                if next() % 4 == 0 {
                    t.unmapped(a, n);
                } else {
                    t.mapped(a, n, &pools[next() % 2], next() % 1024);
                }
            }
            let edits = t.span_changes(since);
            for (i, (a, b, prior)) in spans.into_iter().enumerate() {
                if i == 80 && round % 3 == 0 {
                    t.unmapped(a, b - a);
                }
                assert_eq!(edits.matches(a, b, since, &prior), t.covering(a, b) == prior);
            }
            assert_eq!(edits.into_current(), t.changed_since(since));
        }
    }

    #[test]
    fn span_changes_recheck_a_live_edit_and_refresh_the_retry_ranges() {
        let t = PoolTable::default();
        let p = pool(1);
        t.mapped(100, 300, &p, 0);
        let before = t.generation();
        let layout = t.covering(150, 300);
        // Both cuts split the underlying mapping at a span boundary.
        t.unmapped(120, 30);
        t.unmapped(300, 30);
        let changes = t.span_changes(before);
        assert_eq!(layout, vec![(150, 150, p.id, p.base + 50)]);
        assert_eq!(layout, t.covering(150, 300));
        assert!(changes.matches(150, 300, before, &layout));
        t.unmapped(299, 1);
        assert!(!changes.matches(150, 300, before, &layout));
        assert_eq!(changes.into_current(), Some(vec![(120, 150), (299, 330)]));

        // A span can predate the host's last refresh. The newest edit alone misses the hole.
        let newer = t.generation();
        t.unmapped(500, 1);
        let changes = t.span_changes(newer);
        assert!(!changes.matches(150, 300, before, &layout));
        assert_eq!(changes.into_current(), t.changed_since(newer));
    }

    #[test]
    fn span_changes_compare_exact_clipped_pieces_after_remaps_and_history_loss() {
        let t = PoolTable::default();
        let p = pool(1);
        t.mapped(100, 100, &p, 0);
        t.mapped(200, 100, &p, 100);
        let before = t.generation();
        let layout = t.covering(110, 290);
        t.mapped(100, 100, &p, 0);
        assert!(t.span_changes(before).matches(110, 290, before, &layout));
        // Adjacent pieces becoming one matters even when the offsets are continuous.
        t.mapped(100, 200, &p, 0);
        assert!(!t.span_changes(before).matches(110, 290, before, &layout));
        let combined = t.covering(110, 290);
        for i in 0..=CHANGES_KEPT { t.unmapped(400 + i, 1); }
        let changes = t.span_changes(before);
        assert!(changes.matches(110, 290, before, &combined));
        assert!(!changes.matches(110, 290, before, &layout));
        assert!(changes.into_current().is_none());
        let newer = t.generation();
        t.pool_created(&PoolInfo { base: p.base + 16, ..p });
        let changes = t.span_changes(newer);
        assert!(!changes.matches(110, 290, newer, &combined));
        assert!(changes.into_current().is_none());
    }

    #[test]
    fn idle_spill_is_exact_across_multiple_evictions_and_concurrent_edits() {
        let t = PoolTable::default();
        t.track_idle_edits();
        let start = t.generation();
        t.unmapped(11, 1);
        let since = t.generation();
        let mut expected = Vec::new();
        for i in 0..(4 * CHANGES_KEPT) {
            let a = 128 + 16 * ((i * 113) % 2049);
            let len = 1 + (i * 5) % 20;
            expected.push((a, a + len));
            t.unmapped(a, len);
        }
        let snapshot = t.generation();
        t.unmapped(51, 3);
        expected.push((51, 54));
        super::super::runs_idle::merge_edits(&mut expected);
        assert!(t.changed_since(since).is_none());
        assert_eq!(t.idle_changes(since, snapshot), Some(expected));
        assert_eq!(t.idle_changes(snapshot, t.generation()), Some(vec![(51, 54)]));
        assert!(t.idle_changes(start, t.generation()).is_none());
        assert!(t.changed_since(since).is_none());
    }

    #[test]
    fn delayed_idle_follow_keeps_its_evicted_tail_for_the_next_observer() {
        let t = PoolTable::default();
        t.track_idle_edits();
        let before = t.generation();
        t.unmapped(100, 32);
        let snapshot = t.generation();
        for n in 0..(2 * CHANGES_KEPT) {
            t.unmapped(if n % 2 == 0 { 40 } else { 80 }, 1);
        }
        assert!(t.changed_since(snapshot).is_none());
        assert_eq!(t.idle_changes(before, snapshot), Some(vec![(40, 41), (80, 81), (100, 132)]));
        assert_eq!(t.idle_changes(snapshot, t.generation()), Some(vec![(40, 41), (80, 81)]));
        assert!(t.idle_edits(snapshot, t.generation()).is_none(), "intermediate checks still need exact history");
    }

    #[test]
    fn idle_spill_fails_closed_across_unknown_edits_and_capacity_loss() {
        let t = PoolTable::default();
        let p = pool(1);
        t.pool_created(&p);
        t.track_idle_edits();
        let first = t.generation();
        for i in 0..=CHANGES_KEPT {
            t.unmapped(128 + (i % 2049) * 16, 1);
        }
        t.pool_created(&PoolInfo { base: p.base + 16, ..p });
        assert!(t.idle_changes(first, t.generation()).is_none());
        let second = t.generation();
        t.unmapped(1, 0);
        assert!(t.idle_changes(second, t.generation()).is_none());
        let third = t.generation();
        for i in 0..=(CHANGES_KEPT + IdleSpill::LIMIT) {
            t.unmapped(2 * i, 1);
        }
        assert!(t.idle_changes(third, t.generation()).is_none());
        let fourth = t.generation();
        t.unmapped(77, 2);
        assert_eq!(t.idle_changes(fourth, t.generation()), Some(vec![(77, 79)]));
    }

    #[test]
    fn idle_spill_keeps_both_sides_of_a_partially_evicted_release() {
        let t = PoolTable::default();
        let p = pool(1);
        t.track_idle_edits();
        t.mapped(10, 1, &p, 0);
        t.mapped(90, 1, &p, 1);
        let since = t.generation();
        t.pool_released(&p);
        for _ in 0..CHANGES_KEPT - 1 {
            t.unmapped(70, 3);
        }
        assert!(t.changed_since(since).is_none());
        assert_eq!(t.idle_changes(since, t.generation()), Some(vec![(10, 11), (70, 73), (90, 91)]));
    }

    #[test]
    fn incremental_snapshots_preserve_splits_holes_and_pool_identity() {
        let t = PoolTable::default();
        let p = pool(1);
        let q = pool(2);
        for i in 0..512 {
            t.mapped(4096 * i, 4096, &p, 4096 * i);
        }
        let first = t.gpu_mappings();
        t.mapped(64, 128, &q, 70);
        t.unmapped(512, 500);
        t.mapped(1012, 8, &q, 700);
        t.unmapped(4100, 3 * 4096);
        t.mapped(512 * 4096, 4096, &p, 0);
        let mut maps = first.1.clone();
        let next = (t.refresh_gpu_mappings(first.0, &mut maps).unwrap(), maps);
        assert_eq!(next, t.gpu_mappings());
        assert_eq!((first.1[0].len, first.1.len()), (4096, 512));
        t.pool_released(&q);
        t.pool_created(&PoolInfo { base: q.base + 64, ..q.clone() });
        t.mapped(4100, 300, &q, 4);
        let mut maps = next.1;
        let third = (t.refresh_gpu_mappings(next.0, &mut maps).unwrap(), maps.clone());
        assert_eq!(third, t.gpu_mappings());
        t.pool_created(&PoolInfo { base: p.base + 32, ..p.clone() });
        assert!(t.refresh_gpu_mappings(third.0, &mut maps).is_none());
        let mut latest = t.gpu_mappings();
        t.unmapped(27, 0);
        assert!(t.refresh_gpu_mappings(latest.0, &mut latest.1).is_none());
        for i in 0..=CHANGES_KEPT {
            t.mapped(2048, 16, &p, i);
        }
        assert!(t.refresh_gpu_mappings(latest.0, &mut latest.1).is_none());
    }

    #[test]
    fn incremental_snapshots_match_full_walk_after_mixed_edits() {
        let t = PoolTable::default();
        let anchor = pool(1);
        for i in 0..300 {
            t.mapped(0x100_0000 + 1024 * i, 1024, &anchor, 1024 * i);
        }
        let mut state = 2317u32;
        let mut random = || {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            (state >> 8) as usize
        };
        let mut prior = t.gpu_mappings();
        for step in 0..600 {
            for _ in 0..1 + random() % 60 {
                let (at, len) = (random() % 0x10_0000, 1 + random() % 8192);
                let p = pool(2 + random() % 5);
                match random() % 128 {
                    0 => t.pool_released(&p),
                    1..=25 => t.unmapped(at, len),
                    _ => t.mapped(at, len, &p, random() % 0x10_0000),
                }
            }
            prior.0 = t.refresh_gpu_mappings(prior.0, &mut prior.1).unwrap();
            assert_eq!(prior, t.gpu_mappings(), "step {step}");
        }
    }

    #[test]
    fn incremental_snapshots_remain_coherent_during_remaps() {
        let t = PoolTable::default();
        let p = pool(1);
        for i in 0..512 { t.mapped(i * 1024, 1024, &p, 0); }
        let mut prior = t.gpu_mappings();
        std::thread::scope(|s| {
            s.spawn(|| {
                for offset in 1..=10000 { t.mapped(0, 1024, &p, offset); }
            });
            loop {
                if let Some(g) = t.refresh_gpu_mappings(prior.0, &mut prior.1) {
                    prior.0 = g;
                } else {
                    prior = t.gpu_mappings();
                }
                assert_eq!(prior.0, 512 + prior.1[0].offset);
                assert_eq!(prior.1.len(), 512);
                if prior.0 == 10512 { break; }
                std::thread::yield_now();
            }
        });
    }

    /// Replay the mapping events in recorder order. Follows are comparison points,
    /// independent of when any particular consumer requested the ordered list.
    #[test]
    #[ignore = "release comparison on BAREMETAL_POOL_REPLAY mapping metadata"]
    fn mapping_snapshots_on_pool_trace() {
        use super::super::pool_trace::{Record, read_cut};
        use std::time::Instant;
        let path = std::env::var("BAREMETAL_POOL_REPLAY").expect("set BAREMETAL_POOL_REPLAY");
        let (_, events, cut) = read_cut(std::fs::File::open(path).unwrap(), true).unwrap();
        let t = PoolTable::default();
        let mut prior = t.gpu_mappings();
        let (mut rebuilt, mut refreshed, mut same, mut peak) = (0, 0, 0, 0);
        let (mut full_ns, mut update_ns) = (0, 0);
        let mut order = 0;
        for event in events {
            match event {
                Record::Map { title_at, len, pool: Some(id), offset, .. } => {
                    let info = PoolInfo { id: id as usize, base: 0, len: 1 << 32, memory_entry: None };
                    t.mapped(title_at as usize, len as usize, &info, offset as usize);
                }
                Record::Unmap { title_at, len, .. } | Record::Map { title_at, len, pool: None, .. } => {
                    t.unmapped(title_at as usize, len as usize);
                }
                Record::Follow { .. } | Record::FollowSame { .. } => {
                    if t.generation() == prior.0 {
                        same += 1;
                        continue;
                    }
                    let full = || {
                        let start = Instant::now();
                        let result = t.gpu_mappings();
                        (result, start.elapsed().as_nanos())
                    };
                    let mut update = || {
                        let start = Instant::now();
                        let next = t.refresh_gpu_mappings(prior.0, &mut prior.1);
                        if let Some(g) = next {
                            prior.0 = g;
                        } else {
                            prior = t.gpu_mappings();
                        }
                        (start.elapsed().as_nanos(), next.is_some())
                    };
                    let ((expected, a), (b, hit)) = if order % 2 == 0 {
                        (full(), update())
                    } else {
                        let x = update();
                        (full(), x)
                    };
                    assert_eq!(prior, expected);
                    peak = peak.max(prior.1.len());
                    if hit { refreshed += 1; } else { rebuilt += 1; }
                    order += 1;
                    full_ns += a;
                    update_ns += b;
                }
                _ => {}
            }
        }
        assert!(refreshed > 0);
        println!("cut {cut} peak {peak} same {same} refresh {refreshed} rebuild {rebuilt} full ns {full_ns} update ns {update_ns}");
    }

    /// A cursor sees each change once: the ranges since it, merged, and nothing the next time; a
    /// pool made moves the generation and logs no range.
    #[test]
    fn a_cursor_reads_each_logged_change_once() {
        let t = PoolTable::default();
        let p = pool(2);
        t.pool_created(&p);
        let mut c = t.cursor();
        assert_eq!(t.changes(&mut c), Some(vec![]));
        t.mapped(0x7000_0000, 0x1_0000, &p, 0);
        t.mapped(0x7001_0000, 0x1_0000, &p, 0x1_0000);
        t.unmapped(0x9000_0000, 0x1_0000);
        let before = c;
        assert_eq!(t.changes(&mut c), Some(vec![(0x7000_0000, 0x7002_0000), (0x9000_0000, 0x9001_0000)]));
        assert_eq!(t.changes(&mut c), Some(vec![]), "moved past them");
        assert_eq!(t.changed_over(before, 0x7001_8000, 0x7001_9000), Some(true));
        assert_eq!(t.changed_over(before, 0x8000_0000, 0x8100_0000), Some(false));
        t.pool_created(&pool(3));
        assert_eq!(t.changes(&mut c), Some(vec![]), "a pool made has no mappings yet");
        // Past what the log keeps: the caller does its whole pass.
        for i in 0..CHANGES_KEPT + 1 {
            t.unmapped(0xA000_0000 + i * 0x1_0000, 0x1_0000);
        }
        assert_eq!(t.changes(&mut c), None);
        assert_eq!(t.changed_over(before, 0x7000_0000, 0x7000_1000), None);
    }

    /// `range`: a signature stays while no logged change met its range, also when a change beside
    /// it cut the mapping it lies in (the same pages, a new walk value); a change inside it, or
    /// more changes than are tested, walks it again.
    #[test]
    fn a_signature_stays_until_a_change_meets_its_range() {
        let views = |mode| {
            let t = PoolTable::default();
            t.set_signature_cache(mode);
            let p = pool(2);
            t.pool_created(&p);
            t.mapped(0x7000_0000, 0x10_0000, &p, 0);
            let first = t.signature(0x7004_0000, 0x1000);
            t.mapped(0x9000_0000, 0x1_0000, &p, 0x20_0000);
            let elsewhere = t.signature(0x7004_0000, 0x1000);
            t.unmapped(0x7000_0000, 0x1_0000);
            let cut_beside = t.signature(0x7004_0000, 0x1000);
            t.mapped(0x7004_0000, 0x1_0000, &p, 0x50_0000);
            let remapped = t.signature(0x7004_0000, 0x1000);
            for i in 0..RANGE_CHECK_MOST + 1 {
                t.unmapped(0xA000_0000 + i * 0x1_0000, 0x1_0000);
            }
            let after_burst = t.signature(0x7004_0000, 0x1000);
            (first, elsewhere, cut_beside, remapped, after_burst)
        };
        let (first, elsewhere, cut_beside, remapped, after_burst) = views(SignatureCache::Range);
        assert!(first.is_some());
        assert_eq!(elsewhere, first, "a change elsewhere");
        assert_eq!(cut_beside, first, "kept: the pages under it are the same");
        assert_ne!(remapped, first, "a change inside it");
        assert_eq!(after_burst, remapped, "walked again past the test's limit: the same pages, the same value");
        let walked = views(SignatureCache::Generation);
        assert_eq!(walked.0, first, "the same hash both ways");
        assert_ne!(walked.2, first, "a walk hashes the cut mapping anew");
        assert_eq!(walked.3, remapped);
    }

    /// `range-verify` walks every signature the log keeps: a cut beside it counts as another cut,
    /// never as a miss, and the walk's value is the one returned.
    #[test]
    fn range_verify_counts_cuts_apart_from_misses() {
        let t = PoolTable::default();
        t.set_signature_cache(SignatureCache::RangeVerify);
        let p = pool(2);
        t.pool_created(&p);
        t.mapped(0x7000_0000, 0x10_0000, &p, 0);
        let first = t.signature(0x7004_0000, 0x1000);
        let (kept, missed, cuts) = range_verify_counts();
        t.unmapped(0x7000_0000, 0x1_0000);
        let now = t.signature(0x7004_0000, 0x1000);
        let (kept2, missed2, cuts2) = range_verify_counts();
        assert!(kept2 > kept, "kept by the log and walked again");
        assert_eq!(missed2, missed, "the same pages: no miss");
        assert!(cuts2 > cuts, "another cut");
        assert_ne!(now, first, "the walk's value is used");
    }

    /// The clipped signature says pages, not cuts: equal across a split of the same pages, other
    /// for other pages, `None` over a gap.
    #[test]
    fn the_clipped_signature_sees_pages_not_cuts() {
        let whole = PoolTable::default();
        let split = PoolTable::default();
        let p = pool(2);
        for t in [&whole, &split] {
            t.pool_created(&p);
        }
        whole.mapped(0x7000_0000, 0x4_0000, &p, 0x10_0000);
        split.mapped(0x7000_0000, 0x2_0000, &p, 0x10_0000);
        split.mapped(0x7002_0000, 0x2_0000, &p, 0x12_0000);
        let clipped = |t: &PoolTable, a: usize, b: usize| clipped_signature(&t.lock().maps, a, b);
        assert_eq!(clipped(&whole, 0x7001_0000, 0x7003_0000), clipped(&split, 0x7001_0000, 0x7003_0000));
        assert!(clipped(&whole, 0x7001_0000, 0x7003_0000).is_some());
        split.mapped(0x7002_0000, 0x2_0000, &p, 0x30_0000);
        assert_ne!(clipped(&whole, 0x7001_0000, 0x7003_0000), clipped(&split, 0x7001_0000, 0x7003_0000));
        assert_eq!(clipped(&whole, 0x6fff_0000, 0x7001_0000), None, "a gap");
    }

    /// The stall reporter's lookup: a title address a mapping shows and an address in a pool's own
    /// mapping both give the pool and offset; anything else is no pool; a held table is busy.
    #[test]
    fn an_address_resolves_to_its_pool_without_waiting() {
        let t = PoolTable::default();
        let p = pool(2);
        t.pool_created(&p);
        t.mapped(0x7000_0000, 0x2_0000, &p, 0x4_0000);
        let at = |a: u64| t.try_resolve(a).expect("not busy").map(|(info, offset)| (info.id, offset));
        assert_eq!(at(0x7000_0000), Some((2, 0x4_0000)));
        assert_eq!(at(0x7001_fff8), Some((2, 0x5_fff8)));
        assert_eq!(at(0x7002_0000), None, "past the mapping");
        assert_eq!(at(0x6fff_fff8), None);
        assert_eq!(at(p.base as u64 + 0x123), Some((2, 0x123)), "the pool's own mapping");
        assert_eq!(at((p.base + p.len) as u64), None);
        let held = t.inner.lock().unwrap();
        assert!(t.try_resolve(0x7000_0000).is_none(), "busy: no wait");
        drop(held);
        assert!(t.try_resolve(0x7000_0000).is_some());
    }

    /// Pages of a pool mapped at a second title address are found with their overlap; the new
    /// mapping's own range and other pools' pages are not.
    #[test]
    fn pages_mapped_at_two_addresses_are_found() {
        let mut maps = BTreeMap::new();
        maps.insert(0x78fb_0000, Map { len: 0x2_0000, pool: 3, offset: 0x10_0000, mapped_at: 1 });
        maps.insert(0x7911_0000, Map { len: 0x1_0000, pool: 4, offset: 0x10_0000, mapped_at: 1 });
        maps.insert(0x7004_d4e0_00, Map { len: 0x1_0000, pool: 3, offset: 0x11_0000, mapped_at: 2 });
        // The heap's new pages (pool 3, offset 0x110000) are still the second half of 0x78fb0000.
        assert_eq!(other_mappings(&maps, 0x7004_d4e0_00, 0x1_0000, 3, 0x11_0000), [(0x78fc_0000, 0x1_0000, 0x11_0000)]);
        // Mapping 0x78fb0000 again finds the heap's overlap only.
        assert_eq!(other_mappings(&maps, 0x78fb_0000, 0x2_0000, 3, 0x10_0000), [(0x7004_d4e0_00, 0x1_0000, 0x11_0000)]);
        // Another pool's pages at the same offset are other pages.
        assert!(other_mappings(&maps, 0x5000_0000, 0x1000, 5, 0x10_0000).is_empty());
    }

    /// A cached signature is never served after the table changed: remapping or unmapping what a
    /// range shows gives a freshly walked value.
    #[test]
    fn linear_mapping_version_changes_only_for_remapped_bytes() {
        let table = PoolTable::default();
        let pool = PoolInfo { id: 1, base: 0x8000, len: 0x4000, memory_entry: None };
        table.pool_created(&pool);
        table.mapped(0x10000, 0x3000, &pool, 0);
        let version = || table.with_linear_mapping(0x11000, 0x2000, |_, _, mapped_at| mapped_at);
        let initial = version().unwrap();

        table.mapped(0x10000, 0x1000, &pool, 0);
        assert_eq!(version(), Some(initial), "remapping adjacent bytes preserves the version");

        table.unmapped(0x12000, 0x1000);
        assert_eq!(version(), None, "part of the range is unmapped");
        table.mapped(0x12000, 0x1000, &pool, 0x2000);
        assert_ne!(version().unwrap(), initial, "the same physical offset is a fresh mapping");
    }

    #[test]
    fn a_signature_follows_every_change_of_the_table() {
        let t = PoolTable::default();
        let (p, q) = (pool(1), pool(2));
        t.pool_created(&p);
        t.pool_created(&q);
        t.mapped(0x7000_0000, 0x20_0000, &p, 0);
        let first = t.signature(0x7000_0000, 0x20_0000);
        assert!(first.is_some());
        assert_eq!(t.signature(0x7000_0000, 0x20_0000), first, "unchanged table: the same value");
        // Another pool's pages under part of the range.
        t.mapped(0x7010_0000, 0x1000, &q, 0);
        let remapped = t.signature(0x7000_0000, 0x20_0000);
        assert!(remapped.is_some() && remapped != first, "a remap changes it");
        // The same pages again (now in three mappings, so a value of its own): not the stale
        // remapped one.
        t.mapped(0x7010_0000, 0x1000, &p, 0x10_0000);
        let back = t.signature(0x7000_0000, 0x20_0000);
        assert!(back.is_some() && back != remapped, "a cached value is not served after a change");
        t.unmapped(0x7010_0000, 0x1000);
        assert_eq!(t.signature(0x7000_0000, 0x20_0000), None, "a hole gives none");
    }

    #[test]
    fn every_observer_mutation_publishes_the_snapshot_generation() {
        let t = PoolTable::default();
        let p = pool(1);
        let check = |previous| {
            let generation = t.generation();
            assert!(generation > previous);
            assert_eq!(generation, t.mappings().0);
            generation
        };
        t.pool_created(&p);
        let generation = check(0);
        t.mapped(0x7000_0000, 65536, &p, 0);
        let generation = check(generation);
        t.unmapped(0x7000_0000, 32768);
        let generation = check(generation);
        t.pool_released(&p);
        check(generation);
    }

    #[test]
    fn maps_cut_and_resolve() {
        let t = PoolTable::default();
        let p = pool(1);
        t.pool_created(&p);
        t.mapped(0x7000_0000, 0x40_0000, &p, 0x1_0000);
        let (info, ptr) = t.resolve(0x7000_0100, 16).unwrap();
        assert_eq!((info.id, ptr as usize), (1, p.base + 0x1_0100));
        // Unmapping the middle leaves both ends, still showing the right offsets.
        t.unmapped(0x7010_0000, 0x10_0000);
        assert!(t.resolve(0x7010_0000, 1).is_none());
        let (_, ptr) = t.resolve(0x7020_0000, 4).unwrap();
        assert_eq!(ptr as usize, p.base + 0x1_0000 + 0x20_0000);
        // A range across the hole is refused; a remap over it replaces what it showed.
        assert!(t.resolve(0x700F_FFF0, 0x20).is_none());
        let q = pool(2);
        t.mapped(0x7000_0000, 0x1000, &q, 0);
        assert_eq!(t.resolve(0x7000_0010, 1).unwrap().0.id, 2);
        assert_eq!(t.resolve(0x7000_1000, 1).unwrap().0.id, 1);
        t.pool_released(&p);
        assert!(t.resolve(0x7000_1000, 1).is_none());
        assert_eq!(t.take_released(), vec![1]);
    }

    #[test]
    fn a_range_over_adjacent_mappings_resolves_when_the_pool_continues() {
        let t = PoolTable::default();
        let (p, q) = (pool(1), pool(2));
        t.pool_created(&p);
        t.pool_created(&q);
        // Three 64 KiB pages of one allocation, reported one at a time, in pool order.
        for i in 0..3 {
            t.mapped(0x7000_0000 + i * 0x1_0000, 0x1_0000, &p, 0x4_0000 + i * 0x1_0000);
        }
        // Over one boundary, and over all three.
        let (info, ptr) = t.resolve(0x7000_fff0, 0x20).unwrap();
        assert_eq!((info.id, ptr as usize), (1, p.base + 0x4_fff0));
        let (_, ptr) = t.resolve(0x7000_8000, 0x2_0000).unwrap();
        assert_eq!(ptr as usize, p.base + 0x4_8000);
        // Up to the last byte, not past it.
        assert!(t.resolve(0x7000_0000, 0x3_0000).is_some());
        assert!(t.resolve(0x7000_0000, 0x3_0001).is_none());
        // The next title page shows the same pool, but not the bytes that follow in it.
        t.mapped(0x7003_0000, 0x1_0000, &p, 0x9_0000);
        assert!(t.resolve(0x7002_fff0, 0x20).is_none());
        assert!(t.resolve(0x7003_0000, 0x10).is_some());
        // The next title page shows another pool at the offset that would follow.
        t.mapped(0x7003_0000, 0x1_0000, &q, 0x7_0000);
        assert!(t.resolve(0x7002_fff0, 0x20).is_none());
        // A length that wraps is refused, not followed.
        assert!(t.resolve(0x7000_0000, u64::MAX).is_none());
    }

    #[test]
    fn an_empty_mapping_ends_the_walk() {
        let t = PoolTable::default();
        let p = pool(1);
        t.pool_created(&p);
        t.mapped(0x7000_0000, 0x1_0000, &p, 0x4_0000);
        // Empty, at the next address, with the pool and offset that would continue the first.
        t.mapped(0x7001_0000, 0, &p, 0x5_0000);
        assert!(t.resolve(0x7000_fff0, 0x20).is_none());
        // What lies wholly in the first mapping still resolves.
        assert_eq!(t.resolve(0x7000_fff0, 0x10).unwrap().1 as usize, p.base + 0x4_fff0);
        // An address in the empty mapping is in no mapping.
        t.unmapped(0x7000_0000, 0x1_0000);
        assert!(t.resolve(0x7001_0000, 1).is_none());
    }

    #[test]
    fn changed_since_lists_the_ranges_changed_after_a_generation_merged() {
        let t = PoolTable::default();
        let pool = pool(1);
        t.mapped(0x10000, 0x1000, &pool, 0);
        let g = t.generation();
        t.mapped(0x20000, 0x1000, &pool, 0x1000);
        t.unmapped(0x20800, 0x1000);
        t.mapped(0x40000, 0x1000, &pool, 0x2000);
        assert_eq!(t.changed_since(g), Some(vec![(0x20000, 0x21800), (0x40000, 0x41000)]));
        assert_eq!(t.changed_since(t.generation()), Some(vec![]));
    }

    #[test]
    fn an_idle_checkpoint_stops_at_the_observed_generation() {
        let t = PoolTable::default();
        let p = pool(1);
        t.mapped(0x10000, 4096, &p, 0);
        let start = t.generation();
        t.unmapped(0x10000, 4096);
        let middle = t.generation();
        t.mapped(0x20000, 4096, &p, 0);
        let end = t.generation();
        assert_eq!(t.idle_edits(start, middle), Some(vec![(0x10000, 0x11000)]));
        assert_eq!(t.idle_edits(middle, end), Some(vec![(0x20000, 0x21000)]));
        assert_eq!(t.idle_edits(middle, start), None);
        assert_eq!(t.idle_edits(start, end + 1), None);
        t.pool_created(&PoolInfo { base: p.base + 4096, ..p });
        assert_eq!(t.idle_edits(start, middle), None);
    }

    #[test]
    fn a_replaced_backing_invalidates_all_incremental_mapping_observers() {
        let t = PoolTable::default();
        let p = pool(1);
        t.mapped(0x10000, 4096, &p, 0);
        let mut cursor = t.cursor();
        let generation = t.generation();
        t.pool_created(&PoolInfo { base: p.base + 0x1000, ..p });
        assert!(t.changed_since(generation).is_none());
        assert!(t.changed_over(cursor, 0x10000, 0x11000).is_none());
        assert!(t.gpu_changes_since(generation, Vec::new()).is_none());
        assert!(t.changes(&mut cursor).is_none());
        assert_eq!(t.changes(&mut cursor), Some(vec![]));
        // Expiring an entry older than the replacement must not lower the floor.
        for n in 0..CHANGES_KEPT {
            t.unmapped(0x20000 + n, 1);
        }
        assert!(t.changed_since(generation).is_none());
        assert_eq!(t.changes(&mut cursor), Some(vec![(0x20000, 0x20000 + CHANGES_KEPT)]));
    }

    #[test]
    fn changes_merge_duplicate_nested_and_bridging_ranges_without_losing_a_gap() {
        let t = PoolTable::default();
        let mut cursor = t.cursor();
        // Out of order, with one byte between the first two merged ranges.
        for (start, end) in [(8, 12), (21, 22), (3, 9), (3, 9), (4, 5), (12, 20), (2, 3), (25, 30), (25, 27)] {
            t.unmapped(start, end - start);
        }
        assert_eq!(t.changes(&mut cursor), Some(vec![(2, 20), (21, 22), (25, 30)]));
        t.unmapped(20, 1);
        assert_eq!(t.changes(&mut cursor), Some(vec![(20, 21)]));
    }

    #[test]
    fn cut_spans_multiple_mappings_and_keeps_their_edges() {
        let t = PoolTable::default();
        let p = pool(1);
        for (base, offset) in [(0x1000, 0), (0x3000, 0x4000), (0x6000, 0x8000)] {
            t.mapped(base, 0x2000, &p, offset);
        }
        let before = t.generation();
        t.unmapped(0x2000, 0x5000);
        assert_eq!(t.generation(), before + 1);
        assert_eq!(t.resolve(0x1fff, 1).unwrap().1 as usize, p.base + 0xfff);
        for addr in [0x2000, 0x3000, 0x6000, 0x6fff] {
            assert!(t.resolve(addr, 1).is_none());
        }
        assert_eq!(t.resolve(0x7000, 1).unwrap().1 as usize, p.base + 0x9000);
    }

    #[test]
    fn mapped_len_sums_overlaps_and_ignores_gaps_and_dead_pools() {
        let t = PoolTable::default();
        let (p, q) = (pool(1), pool(2));
        t.pool_created(&p);
        t.pool_created(&q);
        t.mapped(0x2000, 0x1000, &p, 0x400);
        t.mapped(0x5000, 0x2000, &q, 0x800);
        // Whole ranges, partial overlaps at both edges, the gap, and outside.
        assert_eq!(t.mapped_len(0x2000, 0x1000), 0x1000);
        assert_eq!(t.mapped_len(0x2800, 0x1000), 0x800);
        assert_eq!(t.mapped_len(0x1000, 0x1800), 0x800);
        assert_eq!(t.mapped_len(0x3000, 0x2000), 0);
        assert_eq!(t.mapped_len(0x5800, 0x1000), 0x1000);
        assert_eq!(t.mapped_len(0x1000, 0x6000), 0x3000);
        assert_eq!(t.mapped_len(0x9000, 0x1000), 0);
        assert_eq!(t.mapped_len(0x2000, 0), 0);
        // A mapping whose pool was released counts nothing.
        t.pool_released(&q);
        assert_eq!(t.mapped_len(0x5000, 0x2000), 0);
        assert_eq!(t.mapped_len(0x2000, 0x1000), 0x1000);
    }

    #[test]
    fn changed_mapping_snapshots_match_full_views_after_splits_and_joins() {
        const PAGE: usize = 1 << 16;
        let t = PoolTable::default();
        let base = 0x4000_0000;
        let pools = [pool(1), pool(2), pool(3)];
        t.mapped(base, 128 * PAGE, &pools[0], 0);
        let mut seed = 1u32;
        let mut pick = |n| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed as usize >> 8) % n
        };
        for _ in 0..200 {
            let prior = t.generation();
            for _ in 0..1 + pick(16) {
                let at = base + pick(120) * PAGE;
                let len = (1 + pick(8)) * PAGE;
                if pick(4) == 0 {
                    t.unmapped(at, len);
                } else {
                    t.mapped(at, len, &pools[pick(3)], pick(120) * PAGE);
                }
            }
            let changes = t.gpu_changes_since(prior, Vec::new()).unwrap();
            let (generation, full) = t.gpu_mappings();
            assert_eq!(changes.generation, generation);
            for &(at, end) in &changes.ranges {
                let (lo, hi) = (at as u64, end as u64);
                let expected = full.iter().filter(|m| m.at + m.len > lo && m.at <= hi);
                assert!(changes.over(lo, hi).eq(expected));
            }
        }
    }

    #[test]
    fn mapping_at_finds_single_address_without_snapshot() {
        let t = PoolTable::default();
        let (p, q) = (pool(1), pool(2));
        t.mapped(0x2000, 0x1000, &p, 0x400);
        t.mapped(0x5000, 0x2000, &q, 0x800);
        assert!(t.mapping_at(0x1fff).is_none());
        let first = t.mapping_at(0x2000).unwrap();
        assert_eq!((first.at, first.len, first.pool, first.offset), (0x2000, 0x1000, 1, 0x400));
        assert!(t.mapping_at(0x2fff).is_some());
        assert!(t.mapping_at(0x3000).is_none());
        let second = t.mapping_at(0x6fff).unwrap();
        assert_eq!((second.at, second.len, second.pool, second.offset), (0x5000, 0x2000, 2, 0x800));
        assert!(t.mapping_at(0x7000).is_none());
    }

    #[test]
    fn read_mapped_with_coalesces_adjacent_pages_across_pools_and_zeroes_gaps() {
        let t = PoolTable::default();
        let (pa, pb) = (pool(1), pool(2));
        t.pool_created(&pa);
        t.pool_created(&pb);

        // No mapping yet: returns None so callers can fall back to non-pool memory reads.
        let mut out = vec![0xffu8; 6 * 0x1_0000];
        assert_eq!(
            t.read_mapped_with(0x9000_0000, &mut out, |_, _| panic!("should not be called")),
            None
        );
        assert!(out.iter().all(|&b| b == 0xff));

        // Map scattered pages in descending pool order across two pools, leaving page 1 and pages
        // 4..6 unmapped (mip-streamed texture with an unmapped hole and unmapped fine mips).
        t.mapped(0x9000_0000, 0x1_0000, &pa, 5 * 0x1_0000);
        t.mapped(0x9002_0000, 0x1_0000, &pb, 2 * 0x1_0000);
        t.mapped(0x9003_0000, 0x1_0000, &pa, 0x1_0000);

        let mut spans_seen = Vec::new();
        assert_eq!(
            t.read_mapped_with(0x9000_0000, &mut out, |at, dst| {
                spans_seen.push((at, dst.len()));
                dst.fill(((at - 0x9000_0000) >> 16) as u8 + 0x21);
                true
            }),
            Some(false)
        );
        // Pages 2 and 3 come from different pools (`pb` then `pa`) at out-of-order pool offsets,
        // yet coalesce into one contiguous title-address span `(0x9002_0000, 0x2_0000)`.
        assert_eq!(
            spans_seen,
            vec![(0x9000_0000, 0x1_0000), (0x9002_0000, 0x2_0000)]
        );
        assert!(out[..0x1_0000].iter().all(|&b| b == 0x21));
        assert!(out[0x1_0000..0x2_0000].iter().all(|&b| b == 0));
        assert!(out[0x2_0000..0x4_0000].iter().all(|&b| b == 0x23));
        assert!(out[0x4_0000..].iter().all(|&b| b == 0));

        // Mapping the remaining pages coalesces all 6 pages into a single whole read (`Some(true)`).
        t.mapped(0x9001_0000, 0x1_0000, &pa, 7 * 0x1_0000);
        t.mapped(0x9004_0000, 0x2_0000, &pb, 0);
        out.fill(0xff);
        spans_seen.clear();
        assert_eq!(
            t.read_mapped_with(0x9000_0000, &mut out, |at, dst| {
                spans_seen.push((at, dst.len()));
                dst.fill(0x5a);
                true
            }),
            Some(true)
        );
        assert_eq!(spans_seen, vec![(0x9000_0000, 6 * 0x1_0000)]);
        assert!(out.iter().all(|&b| b == 0x5a));
    }

    #[test]
    fn resolve_prefix_handles_linear_descending_and_partially_mapped_spans() {
        let t = PoolTable::default();
        let (p, q) = (pool(1), pool(2));
        t.pool_created(&p);
        t.pool_created(&q);

        // Two contiguous pages in pool 1, then a descending page in pool 1, then a page in pool 2,
        // followed by an unmapped gap.
        t.mapped(0x7000_0000, 0x1_0000, &p, 0x4_0000);
        t.mapped(0x7001_0000, 0x1_0000, &p, 0x5_0000);
        t.mapped(0x7002_0000, 0x1_0000, &p, 0x2_0000);
        t.mapped(0x7003_0000, 0x1_0000, &q, 0x1_0000);

        // Linear span inside the first two pages stays on the pool buffer.
        assert_eq!(
            t.resolve_prefix(0x7000_8000, 0x1_8000),
            Some(ResolvedPrefix::Linear(p.clone(), (p.base + 0x4_8000) as *const u8))
        );
        // Crossing into the descending page reports Scattered with the requested length.
        assert_eq!(
            t.resolve_prefix(0x7001_FFF0, 0x40),
            Some(ResolvedPrefix::Scattered(0x40))
        );
        // Partially mapped reserved range stops cleanly at the unmapped gap (0x7004_0000).
        assert_eq!(
            t.resolve_prefix(0x7000_1000, 0x10_0000),
            Some(ResolvedPrefix::Scattered(0x3_F000))
        );
        // Partially mapped range whose mapped prefix is linear stays Linear.
        t.unmapped(0x7002_0000, 0x2_0000);
        assert_eq!(
            t.resolve_prefix(0x7000_1000, 0x10_0000),
            Some(ResolvedPrefix::Linear(p, (0x1000_0000 + 0x4_1000) as *const u8))
        );
        assert_eq!(t.resolve_prefix(0x7002_0000, 0x100), None);
    }
}

/// A regression measure, run by hand (`cargo test --release -p baremetal-gpu --lib
/// signature_walks_of_a_follow_pass -- --ignored --nocapture`): `PoolTable::signature` over the
/// ranges `NativeHost::follow_title_pages` checks at each look, in a pool table laid out like the
/// world's (synthetic addresses and sizes, no title data). M5 Pro, 27 November: 36-78 us for the
/// 174 MiB view; a look over the entries a world run had (one range per entry) 2.7-3.1 ms; the
/// same look walking each distinct range once, as `follow_title_pages` does, 60-90 us.
#[cfg(test)]
mod signature_timing {
    use super::*;

    const PAGE: usize = 1 << 16;

    /// A table of `others` scattered one-page mappings, plus the world's three large views as
    /// one-page mappings from pools in descending page order (the 174 MiB one over three runs
    /// of pool pages apart).
    fn world(others: usize) -> (PoolTable, [(u64, u64); 3]) {
        let t = PoolTable::default();
        let pool = |id: usize, len: usize| PoolInfo { id, base: 0x1000_0000_0000 + id * (1 << 34), len, memory_entry: None };
        let views = [(0x2000_0000u64, 182_452_224u64), (0xd_0000_0000, 52_428_800), (0xd_4000_0000, 25_165_824)];
        for (k, &(at, len)) in views.iter().enumerate() {
            let pages = (len as usize).div_ceil(PAGE);
            let p = pool(1 + k, 4 * pages * PAGE);
            t.pool_created(&p);
            for n in 0..pages {
                // Three runs of descending pool pages, apart from one another.
                let run = n * 3 / pages;
                let offset = (run * 2 * pages + (pages - n)) * PAGE;
                t.mapped(at as usize + n * PAGE, PAGE, &p, offset);
            }
        }
        let p = pool(9, others * PAGE);
        t.pool_created(&p);
        for n in 0..others {
            t.mapped(0x8_0000_0000 + 2 * n * PAGE, PAGE, &p, n * PAGE);
        }
        (t, views)
    }

    fn time(what: &str, n: u32, mut f: impl FnMut()) -> f64 {
        f();
        let start = std::time::Instant::now();
        for _ in 0..n {
            f();
        }
        let us = start.elapsed().as_secs_f64() * 1e6 / f64::from(n);
        println!("{what}: {us:.1} us");
        us
    }

    #[test]
    fn view_walks_preserve_page_order_gaps_and_remap_versions() {
        use std::hash::Hasher;

        const AT: usize = 0x1000_0000;
        let p = PoolInfo { id: 3, base: 0x2000_0000, len: 8 * PAGE, memory_entry: None };
        for mask in 0_u32..256 {
            let t = PoolTable::default();
            t.pool_created(&p);
            // A remap to identical bytes changes the version, even between two older pages.
            let mut versions = [0; 8];
            for i in (0..8).rev().chain([3]) {
                if mask & (1 << i) != 0 {
                    t.mapped(AT + i * PAGE, PAGE, &p, i * PAGE);
                    versions[i] = t.lock().generation;
                }
            }
            for first in 0..8 {
                for last in first..8 {
                    let offset = first * PAGE + PAGE / 2;
                    let a = (AT + offset) as u64;
                    let len = (last * PAGE + PAGE - offset) as u64;
                    let mut h = std::collections::hash_map::DefaultHasher::new();
                    let mut newest = 0;
                    let mut complete = true;
                    for (i, &v) in versions.iter().enumerate().take(last + 1).skip(first) {
                        if v == 0 {
                            complete = false;
                            break;
                        }
                        newest = newest.max(v);
                        hash_mapping(&mut h, AT + i * PAGE, PAGE, p.id, i * PAGE);
                    }
                    let ptr = (p.base + offset) as *const u8;
                    assert_eq!(t.signature(a, len), complete.then(|| h.finish()));
                    let view = t.with_linear_mapping(a, len, |pool, addr, rev| (pool.id, addr, rev));
                    assert_eq!(view, complete.then_some((p.id, ptr, newest)));
                    let prefix = (versions[first] > 0).then(|| ResolvedPrefix::Linear(p.clone(), ptr));
                    assert_eq!(t.resolve_prefix(a, len), prefix);
                }
            }
        }
    }

    // Force a new generation for each lookup so this measures the walk, not a cache hit.
    #[test]
    #[ignore]
    fn page_walk_costs() {
        let (t, [(base, big), mid, small]) = world(10_000);
        t.set_signature_cache(SignatureCache::Generation);
        let address = 0x1_0000_0000;
        let p = PoolInfo { id: 71, base: 0x1000_0000, len: big as usize, memory_entry: None };
        t.pool_created(&p);
        for at in (0..p.len).step_by(PAGE) {
            t.mapped(address+at, PAGE, &p, at);
        }
        let measure = |case: &str, n, (a, l): (u64, u64)| {
            time(case, n, || {
                t.lock().generation += 1;
                std::hint::black_box(t.signature(a, l));
            });
        };
        for _ in 0..4 {
            measure("174 MiB", 120, (base, big));
            measure("50 MiB", 400, mid);
            measure("24 MiB", 800, small);
            measure("gap", 120, (base, big+1));
            measure("32 pages", 6000, (base, 32*PAGE as u64));
            let repeated = |name: &str, k| time(name, 1000, || {
                for _ in 0..100 {
                    t.lock().generation += 1;
                    std::hint::black_box(t.signature(base, k * PAGE as u64));
                }
            });
            repeated("one x100", 1);
            repeated("two x100", 2);
            time("prefix", 150, || {
                std::hint::black_box(t.resolve_prefix(base, big));
            });
            time("linear", 150, || {
                std::hint::black_box(t.with_linear_mapping(address as u64, big, |_, _, rev| rev));
            });
        }
    }

    #[test]
    #[ignore]
    fn signature_walks_of_a_follow_pass() {
        for others in [1_000, 10_000, 100_000] {
            let (t, [big, mid, small]) = world(others);
            println!("-- {others} other mappings");
            let sig = |(a, l): (u64, u64)| std::hint::black_box(t.signature(a, l));
            time("174 MiB view", 200, || { sig(big); });
            time("50 MiB view", 200, || { sig(mid); });
            time("24 MiB view", 200, || { sig(small); });
            time("a range in no pool (host memory)", 2_000, || { sig((0x7f00_0000_0000, 21_045_760)); });
            // The entries a look at 1,000 checked in a world run: 54 of the 174 MiB range, 12 of
            // the 50 MiB one, 59 of the 24 MiB one, 571 outside every pool.
            time("a look, one walk per entry (54 + 12 + 59 + 571 entries)", 20, || {
                for _ in 0..54 { sig(big); }
                for _ in 0..12 { sig(mid); }
                for _ in 0..59 { sig(small); }
                for _ in 0..571 { sig((0x7f00_0000_0000, 21_045_760)); }
            });
            time("the same look, each distinct range walked once", 20, || {
                let mut walked = std::collections::HashMap::new();
                let entries = [(big, 54), (mid, 12), (small, 59), ((0x7f00_0000_0000, 21_045_760), 571)];
                for (range, copies) in entries {
                    for _ in 0..copies {
                        std::hint::black_box(*walked.entry(range).or_insert_with(|| sig(range)));
                    }
                }
            });
        }
    }

    #[test]
    fn pool_ranges_and_any_mapped_handle_coalescing_and_gaps() {
        let t = PoolTable::default();
        let p1 = PoolInfo { id: 1, base: 0x1000_0000, len: 4 * PAGE, memory_entry: None };
        let p2 = PoolInfo { id: 2, base: 0x2000_0000, len: 4 * PAGE, memory_entry: None };
        t.pool_created(&p1);
        t.pool_created(&p2);
        // Two contiguous mappings in p1 at [0x10_0000, 0x12_0000), a 1-page gap, then p2.
        t.mapped(0x10_0000, PAGE, &p1, 0);
        t.mapped(0x10_0000 + PAGE, PAGE, &p1, PAGE);
        t.mapped(0x10_0000 + 3 * PAGE, PAGE, &p2, 2 * PAGE);

        assert_eq!(t.pool_ranges(0x10_0000, 0), vec![]);
        assert!(!t.any_mapped(0x10_0000, 0));
        assert!(!t.any_mapped((0x10_0000 + 2 * PAGE) as u64, PAGE as u64));
        assert!(t.any_mapped((0x10_0000 + 2 * PAGE) as u64, (PAGE + 1) as u64));

        assert_eq!(
            t.pool_ranges((0x10_0000 + 0x1000) as u64, (4 * PAGE - 0x1000) as u64),
            vec![
                (1, 0x1000, (2 * PAGE - 0x1000) as u64),
                (2, (2 * PAGE) as u64, PAGE as u64),
            ]
        );
    }

    /// `mappings_over`: each mapping that meets the range, whole and not joined, in address order;
    /// one that only touches an edge is not; an empty range has none; a released pool's are gone.
    #[test]
    fn the_mappings_over_a_range_are_whole_and_apart() {
        let t = PoolTable::default();
        let p1 = PoolInfo { id: 1, base: 0x1000_0000, len: 4 * PAGE, memory_entry: None };
        let p2 = PoolInfo { id: 2, base: 0x2000_0000, len: 4 * PAGE, memory_entry: None };
        t.pool_created(&p1);
        t.pool_created(&p2);
        let at = 0x10_0000;
        t.mapped(at, PAGE, &p1, 0);
        t.mapped(at + PAGE, PAGE, &p1, PAGE);
        t.mapped(at + 3 * PAGE, PAGE, &p2, 2 * PAGE);
        let (a, b, c) = ((at, PAGE, 1, 0), (at + PAGE, PAGE, 1, PAGE), (at + 3 * PAGE, PAGE, 2, 2 * PAGE));
        assert_eq!(t.mappings_over(at + 0x1000, at + PAGE + 1), vec![a, b], "both, whole and apart");
        assert_eq!(t.mappings_over(at + 2 * PAGE, at + 3 * PAGE), vec![], "the gap, touching both edges");
        assert_eq!(t.mappings_over(at - PAGE, at + 5 * PAGE), vec![a, b, c]);
        assert_eq!(t.mappings_over(at + 3 * PAGE + PAGE - 1, at + 9 * PAGE), vec![c], "its last byte");
        assert_eq!(t.mappings_over(at + PAGE, at + PAGE), vec![], "an empty range");
        t.pool_released(&p2);
        assert_eq!(t.mappings_over(at, at + 5 * PAGE), vec![a, b], "a released pool's mapping is not listed");
    }
}

/// [`PoolTable::read_plain`]: what it serves from the pool's own mapping, and what it leaves to the
/// kernel read (FoxHound's lesson: no kernel call on the hot path where our own table already
/// knows the answer).
#[cfg(test)]
mod plain_read_tests {
    use super::*;

    /// A table with one pool over `pool_bytes`, whose first `len` bytes the title sees at
    /// `title_bytes` (a different buffer, so a read shows which one it came from).
    fn table_over(pool_bytes: &[u8], title_bytes: &[u8], len: usize) -> (PoolTable, PoolInfo) {
        let t = PoolTable::default();
        let pool = PoolInfo { id: 7, base: pool_bytes.as_ptr() as usize, len: pool_bytes.len(), memory_entry: None };
        t.pool_created(&pool);
        t.mapped(title_bytes.as_ptr() as usize, len, &pool, 0);
        (t, pool)
    }

    #[test]
    fn a_mapped_range_reads_the_pool_s_own_bytes() {
        let pool_bytes: Vec<u8> = (0..8192u32).map(|i| (i * 7 + 3) as u8).collect();
        let title_bytes = vec![0xAAu8; 8192];
        let (t, _) = table_over(&pool_bytes, &title_bytes, 8192);
        let at = title_bytes.as_ptr() as usize;
        // Lengths with and without a tail after the 8-byte words, at an odd offset.
        for (off, len) in [(0usize, 256usize), (5, 100), (4093, 13), (1, 8191)] {
            let mut out = vec![0u8; len];
            assert!(t.read_plain(at + off, &mut out), "offset {off}, length {len}");
            assert_eq!(out, pool_bytes[off..off + len], "offset {off}, length {len}");
        }
    }

    #[test]
    fn what_one_pool_cannot_show_in_one_run_is_left_to_the_kernel_read() {
        let pool_bytes = vec![1u8; 0x4000];
        let title_bytes = vec![2u8; 0x4000];
        let (t, pool) = table_over(&pool_bytes, &title_bytes, 0x1000);
        let at = title_bytes.as_ptr() as usize;
        let mut out = [9u8; 64];
        // Past the mapped prefix.
        assert!(!t.read_plain(at + 0x1000, &mut out));
        // Over the end of the mapping.
        assert!(!t.read_plain(at + 0x1000 - 32, &mut out));
        assert_eq!(out, [9u8; 64], "a refused read leaves `out` alone");
        // The next mapping continues the pool: one run again.
        t.mapped(at + 0x1000, 0x1000, &pool, 0x1000);
        assert!(t.read_plain(at + 0x1000 - 32, &mut out));
        // A mapping that does not continue the pool's run: two runs, refused.
        t.mapped(at + 0x2000, 0x1000, &pool, 0x3000);
        assert!(!t.read_plain(at + 0x2000 - 32, &mut out));
        // Empty and over-long reads.
        assert!(!t.read_plain(at, &mut []));
        let mut long = vec![0u8; PLAIN_READ_MAX + 1];
        assert!(!t.read_plain(at, &mut long));
    }

    #[test]
    fn a_released_pool_is_not_read() {
        let pool_bytes = vec![3u8; 0x1000];
        let title_bytes = vec![4u8; 0x1000];
        let (t, pool) = table_over(&pool_bytes, &title_bytes, 0x1000);
        let at = title_bytes.as_ptr() as usize;
        let mut out = [0u8; 16];
        assert!(t.read_plain(at, &mut out));
        t.unmapped(at, 0x1000);
        assert!(!t.read_plain(at, &mut out), "unmapped");
        t.mapped(at, 0x1000, &pool, 0);
        t.pool_released(&pool);
        assert!(!t.read_plain(at, &mut out), "released");
    }

    const PAGE: usize = 0x1_0000;

    /// Two pools over `a` and `b`, with title pages at 0x9000_0000 + i * PAGE mapped as
    /// `(title page, pool 0 or 1, pool page)`.
    fn scattered(a: &[u8], b: &[u8], pages: &[(usize, usize, usize)]) -> PoolTable {
        let t = PoolTable::default();
        let pools = [
            PoolInfo { id: 11, base: a.as_ptr() as usize, len: a.len(), memory_entry: None },
            PoolInfo { id: 12, base: b.as_ptr() as usize, len: b.len(), memory_entry: None },
        ];
        for p in &pools {
            t.pool_created(p);
        }
        for &(page, pool, at) in pages {
            t.mapped(0x9000_0000 + page * PAGE, PAGE, &pools[pool], at * PAGE);
        }
        t
    }

    /// What a read of title pages `[0, n)` must give: each mapped page's pool bytes, zeros elsewhere.
    fn expected(a: &[u8], b: &[u8], pages: &[(usize, usize, usize)], n: usize) -> Vec<u8> {
        let mut out = vec![0u8; n * PAGE];
        for &(page, pool, at) in pages.iter().filter(|p| p.0 < n) {
            let src = if pool == 0 { a } else { b };
            out[page * PAGE..(page + 1) * PAGE].copy_from_slice(&src[at * PAGE..(at + 1) * PAGE]);
        }
        out
    }

    /// Scattered pages of two pools in descending pool order, a hole and unmapped fine mips (as
    /// `read_mapped_with_coalesces_adjacent_pages_across_pools_and_zeroes_gaps`): the same bytes
    /// as the pools hold, the same answer as `read_mapped_with`, at offsets inside pages and
    /// across the copy's 256 KiB steps.
    #[test]
    fn a_plain_span_read_gives_the_pools_bytes_and_zeros_for_holes() {
        let a: Vec<u8> = (0..8 * PAGE).map(|i| (i * 7 + i / PAGE) as u8).collect();
        let b: Vec<u8> = (0..8 * PAGE).map(|i| (i * 13 + 5) as u8).collect();
        let holes = [(0, 0, 5), (2, 1, 2), (3, 0, 1), (5, 1, 7), (6, 1, 6)];
        let t = scattered(&a, &b, &holes);
        let want = expected(&a, &b, &holes, 8);
        for (from, len) in [(0, 8 * PAGE), (0x123, 5 * PAGE + 77), (2 * PAGE, 2 * PAGE), (PAGE, PAGE), (7 * PAGE - 9, 9)] {
            let mut out = vec![0xeeu8; len];
            let got = t.read_mapped_plain(0x9000_0000 + from, &mut out, |_, _| panic!("every pool has its own mapping"));
            let mut with = vec![0xeeu8; len];
            let answer = t.read_mapped_with(0x9000_0000 + from, &mut with, |_, _| true);
            assert_eq!(got, answer, "from {from:#x}, length {len:#x}");
            if got.is_some() {
                assert!(out == want[from..from + len], "from {from:#x}, length {len:#x}");
            } else {
                assert!(out.iter().all(|&b| b == 0xee), "untouched");
            }
        }
        // Every page mapped: whole.
        let all = [(0, 0, 5), (1, 0, 0), (2, 1, 2), (3, 0, 1), (4, 1, 3), (5, 1, 7), (6, 1, 6), (7, 0, 4)];
        let t = scattered(&a, &b, &all);
        let mut out = vec![0u8; 8 * PAGE];
        assert_eq!(t.read_mapped_plain(0x9000_0000, &mut out, |_, _| unreachable!()), Some(true));
        assert!(out == expected(&a, &b, &all, 8));
    }

    #[test]
    fn a_plain_span_read_of_nothing_mapped_leaves_out_alone_and_refuses() {
        let a = vec![1u8; 4 * PAGE];
        let t = scattered(&a, &a, &[(5, 0, 0)]);
        // Past 256 KiB of nothing before the page: still `None` only when nothing at all is mapped.
        let mut out = vec![0xeeu8; 5 * PAGE];
        assert_eq!(t.read_mapped_plain(0x9000_0000, &mut out, |_, _| unreachable!()), None);
        assert!(out.iter().all(|&b| b == 0xee));
        let mut out = vec![0xeeu8; 6 * PAGE];
        assert_eq!(t.read_mapped_plain(0x9000_0000, &mut out, |_, _| unreachable!()), Some(false));
        assert!(out[..5 * PAGE].iter().all(|&b| b == 0) && out[5 * PAGE..].iter().all(|&b| b == 1));
        assert_eq!(t.read_mapped_plain(0x9000_0000, &mut [], |_, _| unreachable!()), Some(true));
    }

    /// A pool without a mapping of its own: its pieces go to the fallback, whose answer counts.
    #[test]
    fn a_plain_span_read_hands_pieces_of_a_pool_without_a_mapping_to_the_fallback() {
        let a = vec![3u8; 2 * PAGE];
        let t = PoolTable::default();
        let own = PoolInfo { id: 21, base: a.as_ptr() as usize, len: a.len(), memory_entry: None };
        let none = PoolInfo { id: 22, base: 0, len: 2 * PAGE, memory_entry: None };
        t.pool_created(&own);
        t.pool_created(&none);
        t.mapped(0x9000_0000, PAGE, &own, 0);
        t.mapped(0x9000_0000 + PAGE, PAGE, &none, PAGE);
        let mut asked = Vec::new();
        let mut out = vec![0u8; 2 * PAGE];
        let got = t.read_mapped_plain(0x9000_0000, &mut out, |at, dst| {
            asked.push((at, dst.len()));
            dst.fill(9);
            false
        });
        assert_eq!(got, Some(false), "the fallback could not read its piece");
        assert_eq!(asked, [(0x9000_0000 + PAGE, PAGE)]);
        assert!(out[..PAGE].iter().all(|&b| b == 3) && out[PAGE..].iter().all(|&b| b == 9));
    }

    /// A released pool's own mapping goes only after copies that found it in the table end: the
    /// last of them lets go of it, the caller of `let_go_of_pool` does not wait.
    #[test]
    fn a_pool_let_go_of_during_copies_goes_when_the_last_ends() {
        let counting = |id: usize| {
            let mut c = Copying::default();
            c.add(id);
            c.begin()
        };
        let gone = |id: usize| UNMAPPED.lock().unwrap_or_else(|e| e.into_inner()).contains(&id);
        let (first, second) = (counting(0x7a31), counting(0x7a31));
        let_go_of_pool(0x7a31);
        assert!(!gone(0x7a31), "went while copies ran");
        drop(first);
        assert!(!gone(0x7a31), "went while a copy ran");
        drop(second);
        assert!(gone(0x7a31), "the last copy lets go of it");
        // A pool nobody copies from goes at once; another pool's copy does not hold it up.
        let other = counting(0x7a32);
        let_go_of_pool(0x7a33);
        assert!(gone(0x7a33) && !gone(0x7a32));
        drop(other);
        assert!(!gone(0x7a32), "a pool not let go of stays");
        assert!(!copies().running.iter().any(|r| r.0 == 0x7a31 || r.0 == 0x7a32), "counts go when copies end");
        // From another thread: the copy's thread lets go of it.
        let copying = counting(0x7a34);
        std::thread::scope(|s| {
            s.spawn(|| let_go_of_pool(0x7a34)).join().unwrap();
        });
        assert!(!gone(0x7a34));
        drop(copying);
        assert!(gone(0x7a34));
    }

    /// Without a hook the runtime unmaps a pool as `pool_released` returns: it waits for copies.
    #[test]
    fn a_release_without_a_hook_waits_for_copies() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let bytes = vec![0u8; PAGE];
        let t = PoolTable::default();
        let p = PoolInfo { id: 0x7a35, base: bytes.as_ptr() as usize, len: PAGE, memory_entry: None };
        t.pool_created(&p);
        let ended = AtomicBool::new(false);
        let started = std::sync::Barrier::new(2);
        std::thread::scope(|s| {
            s.spawn(|| {
                let mut copying = Copying::default();
                copying.add(0x7a35);
                let copying = copying.begin();
                started.wait();
                std::thread::sleep(std::time::Duration::from_millis(50));
                ended.store(true, Ordering::SeqCst);
                drop(copying);
            });
            started.wait();
            t.pool_released(&p);
            assert!(ended.load(Ordering::SeqCst), "released while a copy ran");
        });
    }

    /// Many small mappings from more pools than one step counts: steps end early, the bytes are
    /// the same.
    #[test]
    fn a_plain_span_read_over_many_pieces_and_pools_takes_more_steps() {
        const SMALL: usize = 0x1000;
        let pools: Vec<Vec<u8>> = (0..6u8).map(|p| (0..16 * SMALL).map(|i| (i as u8) ^ (p * 37)).collect()).collect();
        let t = PoolTable::default();
        let infos: Vec<PoolInfo> = pools
            .iter()
            .enumerate()
            .map(|(i, v)| PoolInfo { id: 40 + i, base: v.as_ptr() as usize, len: v.len(), memory_entry: None })
            .collect();
        let mut want = vec![0u8; 80 * SMALL];
        for i in 0..80usize {
            if i % 13 == 5 {
                continue; // a hole
            }
            let (p, off) = (i % 6, (i / 6) * SMALL);
            t.mapped(0x9000_0000 + i * SMALL, SMALL, &infos[p], off);
            want[i * SMALL..(i + 1) * SMALL].copy_from_slice(&pools[p][off..off + SMALL]);
        }
        let mut out = vec![0xeeu8; 80 * SMALL - 3];
        assert_eq!(t.read_mapped_plain(0x9000_0000 + 3, &mut out, |_, _| unreachable!()), Some(false));
        assert!(out == want[3..]);
    }

    /// Copies racing releases and remaps: each sees the pool's bytes or zeros, never a fault.
    #[test]
    fn plain_span_reads_race_releases_safely() {
        let a = vec![6u8; 8 * PAGE];
        let t = PoolTable::default();
        std::thread::scope(|s| {
            s.spawn(|| {
                for i in 0..200usize {
                    let p = PoolInfo { id: 1000 + i, base: a.as_ptr() as usize, len: a.len(), memory_entry: None };
                    t.pool_created(&p);
                    t.mapped(0x9000_0000, 8 * PAGE, &p, 0);
                    t.pool_released(&p);
                    let_go_of_pool(p.id);
                }
            });
            let mut out = vec![0u8; 8 * PAGE];
            for _ in 0..2000 {
                if t.read_mapped_plain(0x9000_0000, &mut out, |_, _| unreachable!()).is_some() {
                    assert!(out.iter().all(|&b| b == 6 || b == 0));
                }
            }
        });
    }

    #[test]
    fn a_pool_without_its_own_mapping_is_not_read() {
        let title_bytes = vec![5u8; 0x1000];
        let t = PoolTable::default();
        let pool = PoolInfo { id: 9, base: 0, len: 0x1000, memory_entry: None };
        t.pool_created(&pool);
        t.mapped(title_bytes.as_ptr() as usize, 0x1000, &pool, 0);
        let mut out = [0u8; 16];
        assert!(!t.read_plain(title_bytes.as_ptr() as usize, &mut out));
    }

    /// Title threads map and unmap while the host reads: a read sees the bytes before or after
    /// a change, never a fault, and the table stays consistent.
    #[test]
    fn reads_race_mapping_changes_safely() {
        let pool_bytes = vec![6u8; 0x10000];
        let title_bytes = vec![0u8; 0x10000];
        let (t, pool) = table_over(&pool_bytes, &title_bytes, 0x10000);
        let at = title_bytes.as_ptr() as usize;
        std::thread::scope(|s| {
            s.spawn(|| {
                for i in 0..2000usize {
                    let page = (i % 16) * 0x1000;
                    t.unmapped(at + page, 0x1000);
                    t.mapped(at + page, 0x1000, &pool, page);
                }
            });
            let mut out = [0u8; 256];
            for i in 0..20_000usize {
                let off = (i * 4096 + 64) % (0x10000 - 256);
                if t.read_plain(at + off, &mut out) {
                    assert!(out.iter().all(|&b| b == 6));
                }
            }
        });
    }
}

/// A cost measure, run by hand (`cargo test --release -p baremetal-gpu --lib
/// plain_read_cost -- --ignored --nocapture`): 256-byte reads spread over 64 MiB of a pool, through
/// [`PoolTable::read_plain`] (table walk + copy) and through the kernel read `safe_read` makes
/// without `BAREMETAL_PLAIN_READS`.
#[cfg(all(test, target_vendor = "apple"))]
mod plain_read_cost {
    use super::*;

    #[test]
    #[ignore = "a timing, run by hand"]
    fn plain_read_cost() {
        const LEN: usize = 64 << 20;
        const PAGE: usize = 1 << 16;
        let pool_bytes = vec![1u8; LEN];
        let title_bytes = vec![0u8; LEN];
        let t = PoolTable::default();
        let pool = PoolInfo { id: 1, base: pool_bytes.as_ptr() as usize, len: LEN, memory_entry: None };
        t.pool_created(&pool);
        // One mapping a 64 KiB page, as the title maps them, in reverse pool order.
        for p in 0..LEN / PAGE {
            t.mapped(title_bytes.as_ptr() as usize + p * PAGE, PAGE, &pool, LEN - (p + 1) * PAGE);
        }
        let at = title_bytes.as_ptr() as usize;
        let n = 200_000usize;
        let mut out = [0u8; 256];
        let offset = |i: usize| (i * 4096 * 7) % LEN + 64;
        let started = std::time::Instant::now();
        for i in 0..n {
            assert!(t.read_plain(at + offset(i), &mut out));
        }
        let plain = started.elapsed();
        let started = std::time::Instant::now();
        for i in 0..n {
            assert!(super::super::kernel_read((at + offset(i)) as *const u8, &mut out));
        }
        let kernel = started.elapsed();
        println!(
            "256-byte reads: plain {:.3} us each, kernel {:.3} us each ({} mappings)",
            plain.as_secs_f64() * 1e6 / n as f64,
            kernel.as_secs_f64() * 1e6 / n as f64,
            LEN / PAGE,
        );
    }
}
