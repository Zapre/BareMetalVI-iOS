//! Which chunks of the title's pools hold data: what the page table of the pool-offset contract
//! (`addr`) gives a view, where pools are shown to the GPU a piece at a time
//! (`BAREMETAL_POOL_WINDOW_MB`).
//!
//! A GPU keeps a whole buffer in memory while a command names it, and a shader that reads title
//! memory at addresses it computes may read any of it, so every view of the table is named. With
//! one view over each pool that pins every pool whole: 7.7 GiB on a phone at the first such
//! shader of a story load, most of it pages the title had never written. A chunk nothing was
//! written to reads as zero either way, so it gets no view (the null one, which reads as zero).
//!
//! A chunk is live, for good, once
//! * a command was given a range in it (`mark`: the host wrapped it), or
//! * the kernel had one of its pages in memory when this module's thread asked (`scan`): the
//!   title wrote there. The thread goes over the chunks that are not live a few times a second.
//!
//! The second leaves a gap: a shader that reads, at an address it computes, what the title wrote
//! into a chunk since the last scan reads zeros once. It cannot be seen happening, so what can
//! is counted and said: a chunk found by scan after a table had been given out without it
//! (`late`). `BAREMETAL_POOL_PAIRS=all` makes every chunk live from the start, at the old cost.
//!
//! With views over runs of the pages the GPU can reach (`BAREMETAL_POOL_PAIRS=pages` with
//! `BAREMETAL_POOL_PAGES_SHOW=mapped`, the phone's settings) no view waits for data, so nothing
//! reads what a scan finds and the thread is not started ([`scan_shows_pages`]): over a phone's
//! pools it took 12 % of a core, and each chunk it found made every page table be looked at again.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// A title page of the table (`addr::PAGE`): what one chunk's view shows of the next chunk.
const PAGE: u64 = 1 << 16;

struct Pool {
    base: usize,
    len: u64,
    /// Bit c: chunk c is live.
    bits: Vec<u64>,
    /// A table has been built since this pool was known: a chunk found by scan now is late.
    in_a_table: bool,
    /// Per chunk, the frame after the one a command was last given a range of it; 0: never.
    used: Vec<u64>,
    /// With views by use ([`Live::by_use`]): the chunks that have a view now.
    shown: Vec<u64>,
}

impl Pool {
    fn new(base: usize, len: u64, chunk: u64, fill: u64) -> Pool {
        let chunks = len.div_ceil(chunk) as usize;
        let words = chunks.div_ceil(64);
        Pool { base, len, bits: vec![fill; words], in_a_table: false, used: vec![0; chunks], shown: vec![0; words] }
    }

    fn has_view(&self, c: u64) -> bool {
        self.shown.get((c / 64) as usize).is_some_and(|w| w >> (c % 64) & 1 != 0)
    }

    fn chunks(&self, chunk: u64) -> u64 {
        self.len.div_ceil(chunk)
    }

    fn is(&self, c: u64) -> bool {
        self.bits.get((c / 64) as usize).is_some_and(|w| w >> (c % 64) & 1 != 0)
    }

    /// Whether chunk `c` was not live before.
    fn set(&mut self, c: u64) -> bool {
        let Some(w) = self.bits.get_mut((c / 64) as usize) else { return false };
        let was = *w >> (c % 64) & 1 != 0;
        *w |= 1 << (c % 64);
        !was
    }
}

/// What [`Live::census`] says.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Census {
    pub chunks: u64,
    pub live: u64,
    /// Made live by a command's range.
    pub by_command: u64,
    /// Made live by the scan.
    pub by_scan: u64,
    /// Of `by_scan`: found after a table had been given out without them.
    pub late: u64,
    /// The last scan: chunks asked about, and how long it took, in ms.
    pub scanned: u64,
    pub scan_ms: u64,
    /// With views by use: chunks that have a view now, views taken away as idle, and views
    /// given again to a chunk that had lost its own.
    pub shown: u64,
    pub dropped: u64,
    pub again: u64,
}

pub struct Live {
    /// A chunk's length in bytes.
    chunk: u64,
    /// Every chunk is live (`BAREMETAL_POOL_PAIRS=all`): nothing is scanned.
    all: bool,
    pools: Mutex<HashMap<usize, Pool>>,
    /// Changes whenever a chunk becomes live: tables made before are stale.
    generation: AtomicU64,
    counts: [AtomicU64; 7],
    /// Views by use: a chunk has a view while a command was given a range of it within `idle`
    /// frames (0: ever), whatever the scan finds.
    by_use: bool,
    idle: u64,
    now: AtomicU64,
}

const BY_COMMAND: usize = 0;
const BY_SCAN: usize = 1;
const LATE: usize = 2;
const SCANNED: usize = 3;
const SCAN_MS: usize = 4;
const DROPPED: usize = 5;
const AGAIN: usize = 6;

impl Live {
    pub fn new(chunk: u64, all: bool) -> Live {
        Live {
            chunk: chunk.max(PAGE),
            all,
            pools: Mutex::default(),
            generation: AtomicU64::new(0),
            counts: Default::default(),
            by_use: false,
            idle: 0,
            now: AtomicU64::new(0),
        }
    }

    /// Views by use: only the chunks commands are given ranges of have a view, and with `idle`
    /// not 0 only while one was within that many frames. A shader that computes an address
    /// into another chunk reads zeros there: the title's data that no command was handed is
    /// taken not to be what such shaders read.
    pub fn by_use(mut self, idle: u64) -> Live {
        self.by_use = !self.all;
        self.idle = idle;
        self
    }

    pub fn uses(&self) -> bool {
        self.by_use
    }

    /// The frame commands are being recorded for; `true` when it is another than before.
    pub fn set_frame(&self, frame: u64) -> bool {
        self.now.swap(frame, Relaxed) != frame
    }

    /// With views by use and an idle limit: takes the view from every chunk no command was
    /// given a range of within the limit. Returns how many lost theirs.
    pub fn expire(&self) -> u64 {
        if !self.by_use || self.idle == 0 {
            return 0;
        }
        let now = self.now.load(Relaxed) + 1;
        let mut dropped = 0;
        for p in self.pools().values_mut() {
            for c in 0..p.used.len() {
                let (w, bit) = (c / 64, 1u64 << (c % 64));
                if p.shown[w] & bit != 0 && now.saturating_sub(p.used[c]) > self.idle {
                    p.shown[w] &= !bit;
                    dropped += 1;
                }
            }
        }
        if dropped != 0 {
            self.counts[DROPPED].fetch_add(dropped, Relaxed);
            self.generation.fetch_add(1, Relaxed);
        }
        dropped
    }

    /// The chunks a page table gives views of, per pool: those that hold data, or with views by
    /// use those commands use.
    pub fn views(&self) -> HashMap<usize, Vec<u64>> {
        self.pools().iter().map(|(&id, p)| (id, if self.by_use { p.shown.clone() } else { p.bits.clone() })).collect()
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Relaxed)
    }

    fn pools(&self) -> std::sync::MutexGuard<'_, HashMap<usize, Pool>> {
        self.pools.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The pools the title shows now, each `(id, base, length)`: one not known yet starts with
    /// no live chunk (every one, with `all`). A known one keeps what is live, also while the
    /// title shows none of it; only [`Self::forget`] drops a pool. Returns the pools that
    /// started anew (new, or another pool under a known id): what a caller remembers of having
    /// marked them no longer holds.
    pub fn sync(&self, now: impl Iterator<Item = (usize, usize, u64)>) -> Vec<usize> {
        let mut pools = self.pools();
        let mut anew = Vec::new();
        for (id, base, len) in now {
            let known = pools.get(&id).is_some_and(|p| p.base == base && p.len == len);
            if !known {
                pools.insert(id, Pool::new(base, len, self.chunk, if self.all { u64::MAX } else { 0 }));
                anew.push(id);
            }
        }
        anew
    }

    /// Pool `id` was released.
    pub fn forget(&self, id: usize) {
        self.pools().remove(&id);
    }

    /// A table is being built from the chunks live now.
    pub fn note_table(&self) {
        for p in self.pools().values_mut() {
            p.in_a_table = true;
        }
    }

    /// Whether chunk `c` of pool `id` is live. A pool not known is taken as live: its table
    /// entries are as they were before chunks.
    pub fn is_live(&self, id: usize, c: u64) -> bool {
        self.all || self.pools().get(&id).is_none_or(|p| p.is(c))
    }

    /// The live chunks of every pool, for a table build: `(pool, bits)`.
    pub fn snapshot(&self) -> HashMap<usize, Vec<u64>> {
        self.pools().iter().map(|(&id, p)| (id, p.bits.clone())).collect()
    }

    /// A command is given `[off, off + size)` of pool `id` (at `base`, `len` long): the chunks it
    /// meets are live. Whether any was not before.
    pub fn mark(&self, id: usize, base: usize, len: u64, off: u64, size: u64) -> bool {
        if self.all || off >= len {
            return false;
        }
        let mut pools = self.pools();
        let chunk = self.chunk;
        let p = pools.entry(id).or_insert_with(|| Pool::new(base, len, chunk, 0));
        let last = (off.saturating_add(size.max(1)).min(len) - 1) / chunk;
        let now = self.now.load(Relaxed) + 1;
        let (mut new, mut shown, mut again) = (0, 0, 0);
        for c in off / chunk..=last {
            new += u64::from(p.set(c));
            let Some(used) = p.used.get_mut(c as usize) else { continue };
            let before = std::mem::replace(used, now);
            if self.by_use && !p.has_view(c) {
                p.shown[(c / 64) as usize] |= 1 << (c % 64);
                shown += 1;
                again += u64::from(before != 0);
            }
        }
        if new != 0 {
            self.counts[BY_COMMAND].fetch_add(new, Relaxed);
        }
        if again != 0 {
            self.counts[AGAIN].fetch_add(again, Relaxed);
        }
        if new != 0 || shown != 0 {
            self.generation.fetch_add(1, Relaxed);
        }
        new != 0 || shown != 0
    }

    /// [`Self::mark`] for a pool this module knows already; one it does not know is left alone.
    pub fn mark_known(&self, id: usize, off: u64, size: u64) -> bool {
        let known = self.pools().get(&id).map(|p| (p.base, p.len));
        known.is_some_and(|(base, len)| self.mark(id, base, len, off, size))
    }

    /// One pass over the chunks that are not live: `in_memory(address, length)` says whether the
    /// kernel has a page of that range in memory (`None`: it could not say, the range is gone).
    /// A chunk after a live one is asked about from its second title page on: its first is shown
    /// by the live chunk's view, and what a command touched through that view is not the title's
    /// data. Returns the chunks made live, each `(pool, chunk, late)`.
    pub fn scan(&self, in_memory: &dyn Fn(usize, usize) -> Option<bool>) -> Vec<(usize, u64, bool)> {
        if self.all {
            return Vec::new();
        }
        let started = std::time::Instant::now();
        let chunk = self.chunk;
        // What to ask about, read under the lock; the asking itself is done without it.
        let ask: Vec<(usize, u64, usize, usize)> = {
            let pools = self.pools();
            let mut ask = Vec::new();
            for (&id, p) in pools.iter() {
                for c in 0..p.chunks(chunk) {
                    if p.is(c) {
                        continue;
                    }
                    let (mut from, to) = (c * chunk, ((c + 1) * chunk).min(p.len));
                    if c > 0 && p.is(c - 1) {
                        from += PAGE;
                    }
                    if from < to {
                        ask.push((id, c, p.base + from as usize, (to - from) as usize));
                    }
                }
            }
            ask
        };
        let found: Vec<(usize, u64)> =
            ask.iter().filter(|&&(_, _, at, len)| in_memory(at, len) == Some(true)).map(|&(id, c, _, _)| (id, c)).collect();
        let mut made = Vec::new();
        if !found.is_empty() {
            let mut pools = self.pools();
            for (id, c) in found {
                if let Some(p) = pools.get_mut(&id)
                    && p.set(c)
                {
                    made.push((id, c, p.in_a_table));
                }
            }
        }
        if !made.is_empty() {
            self.counts[BY_SCAN].fetch_add(made.len() as u64, Relaxed);
            self.counts[LATE].fetch_add(made.iter().filter(|m| m.2).count() as u64, Relaxed);
            self.generation.fetch_add(1, Relaxed);
        }
        self.counts[SCANNED].store(ask.len() as u64, Relaxed);
        self.counts[SCAN_MS].store(started.elapsed().as_millis() as u64, Relaxed);
        made
    }

    pub fn census(&self) -> Census {
        let pools = self.pools();
        let chunks: u64 = pools.values().map(|p| p.chunks(self.chunk)).sum();
        let live: u64 = pools.values().map(|p| (0..p.chunks(self.chunk)).filter(|&c| p.is(c)).count() as u64).sum();
        let n = |i: usize| self.counts[i].load(Relaxed);
        let shown: u64 = pools.values().map(|p| p.shown.iter().map(|w| u64::from(w.count_ones())).sum::<u64>()).sum();
        Census {
            chunks,
            live,
            by_command: n(BY_COMMAND),
            by_scan: n(BY_SCAN),
            late: n(LATE),
            scanned: n(SCANNED),
            scan_ms: n(SCAN_MS),
            shown,
            dropped: n(DROPPED),
            again: n(AGAIN),
        }
    }

    pub fn chunk(&self) -> u64 {
        self.chunk
    }

    pub fn all(&self) -> bool {
        self.all
    }
}

/// The view pairs of chunks that lost their views, until they may be freed. A pair's heap
/// entries are read by the GPU when a draw runs, and a draw recorded before the chunk lost its
/// view goes by a page table that still names the pair: freed at once, the entries would read
/// as nothing for that draw, and once the slot had another chunk, as that chunk's bytes. So a
/// pair waits [`Idle::FRAMES`] frames (the lists recorded with the old table are submitted by
/// then), then for the work submitted until then to finish.
pub struct Idle<K> {
    /// The pair, the frame it was first seen without a view, and the mark of submitted work
    /// taken once it had waited its frames (`Some(None)`: the backend gives no mark).
    waiting: Vec<(K, u64, Option<Option<u64>>)>,
}

impl<K> Default for Idle<K> {
    fn default() -> Self {
        Idle { waiting: Vec::new() }
    }
}

impl<K: Copy + Eq + std::hash::Hash> Idle<K> {
    /// Frames a pair waits before the mark is taken.
    pub const FRAMES: u64 = 2;
    /// Frames more it waits where the backend cannot say when work has finished.
    pub const GRACE: u64 = 8;

    /// `gone`: the pairs whose chunks have no view now, in frame `frame`. `mark` gives the mark
    /// of the work submitted so far, `done` whether the work before a mark has finished.
    /// Returns the pairs to free now. A pair whose chunk has a view again is forgotten.
    pub fn step(&mut self, gone: &[K], frame: u64, mark: impl Fn() -> Option<u64>, done: impl Fn(u64) -> bool) -> Vec<K> {
        // A stable list still needs its work marks polled. Otherwise reconcile
        // in the old waiting order followed by first appearances in gone.
        if self.waiting.len() != gone.len() || !self.waiting.iter().map(|w| &w.0).eq(gone) {
            let mut added: baremetal_core::fast_hash::FxHashSet<K> = gone.iter().copied().collect();
            self.waiting.retain(|w| added.remove(&w.0));
            if !added.is_empty() {
                for k in gone {
                    if added.remove(k) {
                        self.waiting.push((*k, frame, None));
                    }
                }
            }
        }
        self.poll(frame, mark, done)
    }

    /// Continue waiting on exactly the same keys. The clock and GPU completion
    /// state can advance even if no pair or run changed since the last check.
    pub(super) fn poll(&mut self, frame: u64, mark: impl Fn() -> Option<u64>, done: impl Fn(u64) -> bool) -> Vec<K> {
        let mut free = Vec::new();
        self.waiting.retain_mut(|(k, seen, marked)| {
            if marked.is_none() && frame >= *seen + Self::FRAMES {
                *marked = Some(mark());
            }
            let may = match *marked {
                None => false,
                Some(Some(m)) => done(m),
                Some(None) => frame >= *seen + Self::FRAMES + Self::GRACE,
            };
            if may {
                free.push(*k);
            }
            !may
        });
        free
    }
}

/// Whether a page's `mincore` byte says the page holds data: it is in memory (bit 0) or went
/// from there to the compressor (0x20). Not "any bit": the kernel sets 0x80 on every page that
/// is not a file's, touched or not (xnu `bsd/kern/kern_mman.c`), which would make every chunk of
/// a pool that is not on a file live.
pub fn holds_data(state: u8) -> bool {
    state & (0x01 | 0x20) != 0
}

/// Whether the kernel has a page of `[at, at + len)` in memory, or had and moved it out
/// (`mincore`): any page the title wrote. `None` if the range is not mapped.
#[cfg(target_vendor = "apple")]
pub fn in_memory(at: usize, len: usize) -> Option<bool> {
    unsafe extern "C" {
        fn mincore(addr: *const std::ffi::c_void, len: usize, vec: *mut std::ffi::c_char) -> i32;
    }
    const HOST_PAGE: usize = 1 << 14;
    let from = at & !(HOST_PAGE - 1);
    let len = (at + len - from).next_multiple_of(HOST_PAGE);
    let mut pages = vec![0 as std::ffi::c_char; len / HOST_PAGE];
    // SAFETY: `pages` has a byte for each host page of the range; the kernel only reports on the
    // range and fails for one that is not mapped.
    if unsafe { mincore(from as *const _, len, pages.as_mut_ptr()) } != 0 {
        return None;
    }
    Some(pages.iter().any(|&p| holds_data(p as u8)))
}

/// Whether what a scan finds gives a page its view: not where views are over runs of pages
/// (`by_page`) that follow the mappings alone (`by_mapping`, [`super::regions::by_mapping`]).
pub fn scan_shows_pages(by_page: bool, by_mapping: bool) -> bool {
    !(by_page && by_mapping)
}

/// The thread that scans `live` until the host that made it is gone: a pass, then a rest of
/// `REST`. Each chunk it finds is said (the first 16, then every power of two), with whether a
/// table had been given out without it.
#[cfg(target_vendor = "apple")]
pub fn start_scanning(live: &std::sync::Arc<Live>) {
    const REST: std::time::Duration = std::time::Duration::from_millis(200);
    if live.all {
        return;
    }
    let weak = std::sync::Arc::downgrade(live);
    let _ = std::thread::Builder::new().name("title-memory-scan".into()).spawn(move || {
        super::title_reads::background_thread();
        let mut said = 0u64;
        loop {
            std::thread::sleep(REST);
            let Some(live) = weak.upgrade() else { return };
            for (pool, chunk, late) in live.scan(&in_memory) {
                said += 1;
                if said <= 16 || said.is_power_of_two() {
                    let c = live.census();
                    tracing::info!(
                        pool,
                        chunk,
                        late,
                        live = c.live,
                        of = c.chunks,
                        late_so_far = c.late,
                        scan_ms = c.scan_ms,
                        "title memory: a chunk the title wrote to gets its view (late: a page table was out without it, and a shader that read it meanwhile read zeros; BAREMETAL_POOL_PAIRS=all gives every chunk a view)"
                    );
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;
    const CHUNK: u64 = 64 * MIB;

    /// Only runs of pages that follow the mappings alone wait for nothing a scan could find: a
    /// view by chunk, and a run that is made once its chunk holds data, do.
    #[test]
    fn a_scan_is_made_only_where_a_view_waits_for_data() {
        assert!(!scan_shows_pages(true, true), "the phone: pages, mapped");
        assert!(scan_shows_pages(true, false), "pages, written");
        assert!(scan_shows_pages(false, true) && scan_shows_pages(false, false), "views by chunk");
    }

    #[test]
    fn a_range_a_command_is_given_makes_its_chunks_live() {
        let live = Live::new(CHUNK, false);
        live.sync([(7, 0x1000_0000, 300 * MIB)].into_iter());
        assert!(!live.is_live(7, 0) && !live.is_live(7, 4));
        let g = live.generation();
        // A range across the end of chunk 1.
        assert!(live.mark(7, 0x1000_0000, 300 * MIB, 127 * MIB, 2 * MIB));
        assert!(!live.is_live(7, 0) && live.is_live(7, 1) && live.is_live(7, 2) && !live.is_live(7, 3));
        assert_ne!(live.generation(), g);
        let g = live.generation();
        assert!(!live.mark(7, 0x1000_0000, 300 * MIB, 100 * MIB, 16), "live already");
        assert_eq!(live.generation(), g);
        // The last chunk is the short one; a range past the pool's end marks nothing.
        assert!(live.mark(7, 0x1000_0000, 300 * MIB, 299 * MIB, 5 * MIB));
        assert!(live.is_live(7, 4));
        assert!(!live.mark(7, 0x1000_0000, 300 * MIB, 300 * MIB, 1));
        let c = live.census();
        assert_eq!((c.chunks, c.live, c.by_command, c.by_scan), (5, 3, 3, 0));
    }

    #[test]
    fn the_scan_finds_what_the_title_wrote_and_says_what_was_late() {
        let live = Live::new(CHUNK, false);
        let base = 0x4000_0000usize;
        live.sync([(1, base, 4 * CHUNK)].into_iter());
        // The title wrote one page in chunk 2.
        let written = base + 2 * CHUNK as usize + 5 * (1 << 14);
        let in_memory = |at: usize, len: usize| Some(at <= written && written < at + len);
        assert_eq!(live.scan(&in_memory), [(1, 2, false)]);
        assert!(live.is_live(1, 2));
        assert_eq!(live.scan(&in_memory), [], "found once");
        // After a table was built without chunk 0, data there is late.
        live.note_table();
        let in_memory = |at: usize, _: usize| Some(at == base);
        assert_eq!(live.scan(&in_memory), [(1, 0, true)]);
        let c = live.census();
        assert_eq!((c.live, c.by_scan, c.late), (2, 2, 1));
    }

    /// Views by use: what the scan finds gets no view, what a command is given does, and with
    /// an idle limit a chunk loses its view when no command used it for that long and has it
    /// back at its next use.
    #[test]
    fn with_views_by_use_a_chunk_has_a_view_while_commands_use_it() {
        let live = Live::new(CHUNK, false).by_use(10);
        let base = 0x4000_0000usize;
        live.sync([(1, base, 4 * CHUNK)].into_iter());
        let shown = |c: u64| live.views()[&1][0] >> c & 1 != 0;
        // The title wrote into chunk 2: live, and without a view.
        let written = base + 2 * CHUNK as usize + 5;
        live.scan(&|at: usize, len: usize| Some(at <= written && written < at + len));
        assert!(live.is_live(1, 2) && !shown(2));
        // A command is given a range of chunk 1 in frame 3.
        live.set_frame(3);
        let before = live.generation();
        assert!(live.mark(1, base, 4 * CHUNK, CHUNK + 7, 100));
        assert!(shown(1) && live.generation() != before);
        // Used again in frame 9: nothing changes but the time.
        live.set_frame(9);
        let before = live.generation();
        assert!(!live.mark(1, base, 4 * CHUNK, CHUNK + 7, 100));
        assert_eq!((live.expire(), live.generation()), (0, before));
        // Ten frames on it still has its view, eleven on it does not.
        live.set_frame(19);
        assert_eq!(live.expire(), 0);
        live.set_frame(20);
        assert_eq!(live.expire(), 1);
        assert!(!shown(1) && live.generation() != before && live.is_live(1, 1));
        // The next command that is given it brings the view back.
        assert!(live.mark(1, base, 4 * CHUNK, CHUNK, 1));
        let c = live.census();
        assert!(shown(1));
        assert_eq!((c.shown, c.dropped, c.again), (1, 1, 1));
        // Without a limit nothing is taken away, and without views by use the scan's finds show.
        let ever = Live::new(CHUNK, false).by_use(0);
        ever.mark(1, base, 4 * CHUNK, 0, 1);
        ever.set_frame(1_000_000);
        assert_eq!(ever.expire(), 0);
        assert_eq!(ever.views()[&1][0], 1);
        assert_eq!(live.snapshot()[&1][0] & 0b110, 0b110);
    }

    /// A pair is freed only after it has waited its frames and the work submitted until then
    /// has finished; one whose chunk has a view again meanwhile is kept.
    #[test]
    fn a_pair_without_a_view_is_freed_only_when_no_work_can_name_it() {
        let mut idle = Idle::<u32>::default();
        let finished = std::cell::Cell::new(0u64);
        let step = |idle: &mut Idle<u32>, gone: &[u32], frame: u64| idle.step(gone, frame, || Some(frame * 10), |m| finished.get() >= m);
        // Seen without a view in frame 5: nothing for two frames.
        assert_eq!(step(&mut idle, &[7, 8], 5), []);
        assert_eq!(step(&mut idle, &[7, 8], 6), []);
        // Frame 7: the mark is taken (70); the work before it has not finished.
        assert_eq!(step(&mut idle, &[7, 8], 7), []);
        // Pair 8's chunk has a view again: forgotten. Pair 7 waits for the work.
        finished.set(69);
        assert_eq!(step(&mut idle, &[7], 9), []);
        finished.set(70);
        assert_eq!(step(&mut idle, &[7], 10), [7]);
        assert_eq!(step(&mut idle, &[], 11), []);
        // Pair 8 goes again: it starts over.
        assert_eq!(step(&mut idle, &[8], 12), []);
        assert_eq!(step(&mut idle, &[8], 13), []);
        finished.set(1000);
        assert_eq!(step(&mut idle, &[8], 14), [8]);
        // A backend without marks: the frames and the grace.
        let mut idle = Idle::<u32>::default();
        let none = |idle: &mut Idle<u32>, frame: u64| idle.step(&[1], frame, || None, |_| panic!("no mark to ask about"));
        assert_eq!(none(&mut idle, 0), []);
        assert_eq!(none(&mut idle, Idle::<u32>::FRAMES + Idle::<u32>::GRACE - 1), []);
        assert_eq!(none(&mut idle, Idle::<u32>::FRAMES + Idle::<u32>::GRACE), [1]);
    }

    /// Stepped at the start of every submission (several a frame) and not only when a table is
    /// made: a pair is still freed only once the work submitted before its mark has finished. The
    /// mark is taken once, at the first step after its frames; work submitted after it cannot name
    /// the pair (a table made since leaves a gone run out), however many steps come meanwhile.
    #[test]
    fn a_pair_stepped_at_every_submission_still_waits_for_the_work_before_its_mark() {
        let mut idle = Idle::<u32>::default();
        let (submitted, finished) = (std::cell::Cell::new(0u64), std::cell::Cell::new(0u64));
        let mut step = |frame: u64| {
            submitted.set(submitted.get() + 1);
            idle.step(&[3], frame, || Some(submitted.get()), |m| finished.get() >= m)
        };
        for frame in 10..12 {
            for _ in 0..3 {
                assert_eq!(step(frame), [], "within its frames");
            }
        }
        assert_eq!(step(12), [], "the mark is taken now");
        let mark = submitted.get();
        finished.set(mark - 1);
        for _ in 0..5 {
            assert_eq!(step(12), [], "work before the mark still running, later submissions coming");
        }
        finished.set(mark);
        assert_eq!(step(13), [3]);
        assert_eq!(step(13), [], "freed once");
    }

    #[test]
    fn a_page_holds_data_when_it_is_in_memory_or_compressed_not_when_it_is_only_not_a_files() {
        assert!(holds_data(0x01) && holds_data(0x07) && holds_data(0x20) && holds_data(0x81));
        assert!(!holds_data(0) && !holds_data(0x80) && !holds_data(0x40));
    }

    #[test]
    fn the_first_title_page_after_a_live_chunk_does_not_make_the_next_one_live() {
        let live = Live::new(CHUNK, false);
        let base = 0x4000_0000usize;
        live.sync([(1, base, 4 * CHUNK)].into_iter());
        live.mark(1, base, 4 * CHUNK, 10, 10);
        // Chunk 0's view reaches a title page into chunk 1, and the GPU brought that page in.
        let touched = base + CHUNK as usize;
        let asked = std::cell::RefCell::new(Vec::new());
        let in_memory = |at: usize, len: usize| {
            asked.borrow_mut().push((at, len));
            Some(at <= touched && touched < at + len)
        };
        assert_eq!(live.scan(&in_memory), []);
        assert!(asked.borrow().contains(&(base + CHUNK as usize + PAGE as usize, (CHUNK - PAGE) as usize)));
        // Chunk 2 has no live chunk before it: asked about whole.
        assert!(asked.borrow().contains(&(base + 2 * CHUNK as usize, CHUNK as usize)));
    }

    #[test]
    fn a_range_that_is_gone_or_a_released_pool_makes_nothing_live() {
        let live = Live::new(CHUNK, false);
        live.sync([(1, 0x1000, CHUNK), (2, 0x9000_0000, CHUNK)].into_iter());
        assert_eq!(live.scan(&|_, _| None), []);
        live.forget(2);
        assert_eq!(live.scan(&|_, _| Some(true)), [(1, 0, false)]);
        // A pool the table does not know yet is read as before chunks.
        assert!(live.is_live(99, 3));
        // Syncing adds the pools not known and keeps what is live, also of one not listed.
        assert_eq!(live.sync([(3, 0x5000, 2 * CHUNK)].into_iter()), [3]);
        assert!(live.is_live(1, 0) && !live.is_live(3, 0));
        assert_eq!(live.sync([(1, 0x1000, CHUNK), (3, 0x5000, 2 * CHUNK)].into_iter()), []);
        // The same id at another place is another pool, and starts anew.
        assert_eq!(live.sync([(1, 0x2000, CHUNK)].into_iter()), [1]);
        assert!(!live.is_live(1, 0));
    }

    #[test]
    fn with_all_every_chunk_is_live_and_nothing_is_scanned() {
        let live = Live::new(CHUNK, true);
        live.sync([(1, 0x1000, 3 * CHUNK)].into_iter());
        assert!(live.is_live(1, 0) && live.is_live(1, 2));
        assert_eq!(live.scan(&|_, _| panic!("asked")), []);
        assert!(!live.mark(1, 0x1000, 3 * CHUNK, 0, 1));
        assert_eq!(live.snapshot()[&1], [u64::MAX]);
    }
}
