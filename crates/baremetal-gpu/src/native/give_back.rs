//! What the GPU side and the system layer tell each other about the pages of a pool that the
//! system layer gives back to the system (`BAREMETAL_STREAM_GIVE_BACK`, a hole in the pool's
//! file under pages the title's pager has let go).
//!
//! A GPU keeps every buffer a command buffer names in memory while the command buffer is in
//! flight, whichever of its bytes are read. So a buffer over a page the pager has let go
//! brings the page back as soon as it is named, and a hole made under a buffer that is in
//! flight is made under pages the GPU holds: a phone's run with both stopped for good, the GPU
//! never reporting on its command buffers again and the title waiting on it (which of the two
//! waited on the other the log does not say). Two rules keep them apart:
//!
//! * No buffer over a free page. The system layer says which view of the pool is the pager's
//!   own ([`pager_view`]): the title names it only as the source of page mappings, so a page
//!   that only it shows is free. The host gives such a page no view and no page-table page
//!   (`BAREMETAL_POOL_PAIRS=pages`, [`super::regions`]).
//! * No hole under a buffer. The host says of every buffer it wraps over a pool's pages where
//!   it lies ([`watch`]), and the backend says when the buffer is gone for good, the work in
//!   flight that named it included. The system layer asks before each hole
//!   ([`in_use_by_gpu`]) and leaves a page alone while the answer is yes.
//!
//! A hole is made without the title's page table locked, so a page under it can be given an
//! owner while it is made, and the host can hear of the mapping and wrap a buffer over the
//! page before the hole is done. [`start_hole`] and [`hole_done`] close that: the system layer
//! says which pages a hole is being made under, a buffer over them waits for it ([`watch`]),
//! and a hole is not started under a buffer that is there already. Each side says what it is
//! about to do before it looks at what the other has said, so one of the two always sees the
//! other.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// The ranges of title addresses that are a pager's own view of its pool.
static VIEWS: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());
static VIEWS_CHANGED: AtomicU64 = AtomicU64::new(0);

/// `[at, at + len)` of title addresses is the view a pager of the title mapped all of its
/// pool's pages in: the title names it only as the source of page mappings, and nothing reads
/// a page through it, on the CPU or the GPU.
pub fn pager_view(at: u64, len: u64) {
    let mut views = VIEWS.lock().unwrap_or_else(|e| e.into_inner());
    if len != 0 && !views.contains(&(at, len)) {
        views.push((at, len));
        VIEWS_CHANGED.fetch_add(1, Ordering::Release);
    }
}

/// Check a cached page view without locking and cloning the ranges on every draw.
/// A new range is published while still holding the snapshot lock.
pub(super) fn pager_generation() -> u64 {
    VIEWS_CHANGED.load(Ordering::Acquire)
}

/// The pagers' views ([`pager_view`]), and a number that changes when one is added.
pub fn pager_views() -> (u64, Vec<(u64, u64)>) {
    let views = VIEWS.lock().unwrap_or_else(|e| e.into_inner());
    (VIEWS_CHANGED.load(Ordering::Relaxed), views.clone())
}

/// Whether the mapping at title address `at` is part of one of `views`.
pub fn in_a_view(views: &[(u64, u64)], at: u64) -> bool {
    views.iter().any(|&(from, len)| at >= from && at - from < len)
}

/// What a page count is kept for: a kernel page of a phone, which every pool, run and hole is
/// made of whole ones of.
const UNIT: usize = 1 << 14;
/// Calls of [`Watched::in_use`] between two looks for buffers that are gone: the system layer
/// asks page by page, with the title's page table locked, and a look reads every buffer's flag.
const SWEEP_EVERY: u32 = 32;

/// The buffers over pool pages that the GPU may still keep in memory.
#[derive(Default)]
pub struct Watched {
    /// The ranges of pool memory a buffer lies over (address, bytes), whether the buffer is gone
    /// for good, and when a sweep first saw it gone.
    buffers: Vec<(Vec<(usize, usize)>, Arc<AtomicBool>, Option<std::time::Instant>)>,
    /// How many of `buffers` lie over each unit of memory (address / [`UNIT`]); none: no entry.
    over: std::collections::HashMap<usize, u32>,
    /// How many there were when those that are gone were last dropped from the list.
    swept_at: usize,
    /// Calls of [`Self::in_use`] since.
    asked: u32,
    /// [`cleaner`]: the units no buffer lies over any more are kept in `freed` when sweeps find them.
    collect: bool,
    freed: Vec<usize>,
    /// How long a buffer's pages stay in use after Metal said it let it go ([`UNWIRED_AFTER`] for
    /// this process's list; none in tests that do not ask).
    grace: std::time::Duration,
}

/// The GPU's wiring of a no-copy buffer outlives the buffer by a little: the phone's probe (build
/// 1609) found a page Metal had let go (its deallocator run) still wired at once, and no longer
/// 100 ms later. A hole made in a file under a wired page, or a wired page killed, is what this
/// list is there to stop, so a buffer counts as in use until this long after it went.
pub const UNWIRED_AFTER: std::time::Duration = std::time::Duration::from_secs(1);

fn units(ranges: &[(usize, usize)]) -> impl Iterator<Item = usize> + '_ {
    ranges.iter().filter(|r| r.1 != 0).flat_map(|&(at, n)| at / UNIT..=(at.saturating_add(n) - 1) / UNIT)
}

impl Watched {
    /// A buffer is being made over `ranges` of pool memory (address, bytes). The flag it
    /// returns is to be set when nothing uses the buffer's memory any more, the GPU's work in
    /// flight included; until then [`Self::in_use`] says yes for every byte of the ranges.
    pub fn watch(&mut self, ranges: Vec<(usize, usize)>) -> Arc<AtomicBool> {
        // Nobody may be asking (no pages are given back): the list must not grow for ever.
        if self.buffers.len() >= 2 * self.swept_at.max(512) {
            self.sweep();
        }
        for unit in units(&ranges) {
            *self.over.entry(unit).or_insert(0) += 1;
        }
        let gone = Arc::new(AtomicBool::new(false));
        self.buffers.push((ranges, gone.clone(), None));
        gone
    }

    /// Drops the buffers that are gone for good from the list.
    pub fn sweep(&mut self) {
        let (over, freed, collect, grace) = (&mut self.over, &mut self.freed, self.collect, self.grace);
        let now = std::time::Instant::now();
        self.buffers.retain_mut(|(ranges, gone, seen)| {
            // Gone, and the grace since a sweep first saw it gone passed (none: at once).
            let stays = !gone.load(Ordering::Acquire) || (!grace.is_zero() && now.duration_since(*seen.get_or_insert(now)) < grace);
            if !stays {
                for unit in units(ranges) {
                    if let std::collections::hash_map::Entry::Occupied(mut e) = over.entry(unit) {
                        *e.get_mut() -= 1;
                        if *e.get() == 0 {
                            e.remove();
                            if collect {
                                freed.push(unit);
                            }
                        }
                    }
                }
            }
            stays
        });
        self.swept_at = self.buffers.len();
        self.asked = 0;
    }

    fn covered(&self, address: usize, len: usize) -> bool {
        if len == 0 {
            return false;
        }
        let units = address / UNIT..=(address.saturating_add(len) - 1) / UNIT;
        // By whichever is fewer: the units asked about, or those a buffer lies over.
        if units.end() - units.start() < self.over.len() {
            units.into_iter().any(|unit| self.over.contains_key(&unit))
        } else {
            self.over.keys().any(|unit| units.contains(unit))
        }
    }

    /// Whether a buffer lies over a byte of `[address, address + len)` (to the kernel page).
    /// A buffer that has just gone may still count for a few calls ([`SWEEP_EVERY`]): a yes
    /// too many leaves a page for the next time it is asked about, a no too many never happens.
    pub fn in_use(&mut self, address: usize, len: usize) -> bool {
        self.asked += 1;
        if !self.covered(address, len) {
            return false;
        }
        if self.asked < SWEEP_EVERY {
            return true;
        }
        self.sweep();
        self.covered(address, len)
    }

    /// The pool memory no buffer has lain over since the last call, in ranges (address, bytes),
    /// sorted and merged, less what a buffer made since lies over again ([`cleaner`]).
    pub fn take_freed(&mut self) -> Vec<(usize, usize)> {
        let mut units = std::mem::take(&mut self.freed);
        units.retain(|unit| !self.over.contains_key(unit));
        units.sort_unstable();
        units.dedup();
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        for unit in units {
            match ranges.last_mut() {
                Some((at, n)) if *at + *n == unit * UNIT => *n += UNIT,
                _ => ranges.push((unit * UNIT, UNIT)),
            }
        }
        ranges
    }

    /// The buffers that are not gone, and the bytes of their ranges (a page under two buffers
    /// counts twice).
    pub fn census(&mut self) -> (usize, u64) {
        self.sweep();
        (self.buffers.len(), self.buffers.iter().flat_map(|(ranges, _, _)| ranges.iter().map(|r| r.1 as u64)).sum())
    }
}

static WATCHED: std::sync::LazyLock<Mutex<Watched>> = std::sync::LazyLock::new(|| Mutex::new(Watched { grace: UNWIRED_AFTER, ..Watched::default() }));

/// The pool memory a hole is being made under now (address, bytes), and its end's signal.
static HOLE: Mutex<Option<(usize, usize)>> = Mutex::new(None);
static HOLE_DONE: std::sync::Condvar = std::sync::Condvar::new();
/// How long a buffer waits for a hole under its pages: as long as the system layer lets a
/// mapping wait for one.
const HOLE_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

fn overlaps(hole: Option<(usize, usize)>, ranges: &[(usize, usize)]) -> bool {
    hole.is_some_and(|(at, len)| ranges.iter().any(|&(from, n)| from < at.saturating_add(len) && at < from.saturating_add(n)))
}

/// [`Watched::watch`] for the buffers of this process: to be called before the buffer is
/// made. Where a hole is being made under one of the ranges ([`start_hole`]) it returns when
/// the hole is done, or after two seconds.
pub fn watch(ranges: Vec<(usize, usize)>) -> Arc<AtomicBool> {
    #[cfg(target_vendor = "apple")]
    cleaner::start();
    // Watched first, then the look for a hole: `start_hole` does the two the other way round.
    let gone = WATCHED.lock().unwrap_or_else(|e| e.into_inner()).watch(ranges.clone());
    let hole = HOLE.lock().unwrap_or_else(|e| e.into_inner());
    if overlaps(*hole, &ranges) {
        let (_hole, waited) = HOLE_DONE
            .wait_timeout_while(hole, HOLE_WAIT, |hole| overlaps(*hole, &ranges))
            .unwrap_or_else(|e| e.into_inner());
        if waited.timed_out() {
            tracing::warn!("a buffer over pool pages waited two seconds for a hole being made under them and goes on");
        }
    }
    gone
}

/// The system layer is about to make a hole under `[address, address + len)` of a pool's own
/// mapping. `false`: a buffer the GPU may still hold lies over it, and the hole is not to be
/// made. `true`: no buffer does, and one made from now on waits until [`hole_done`], which
/// the caller owes after the hole, made or failed. One hole at a time.
pub fn start_hole(address: usize, len: usize) -> bool {
    // Said first, then the look for buffers: `watch` does the two the other way round.
    *HOLE.lock().unwrap_or_else(|e| e.into_inner()) = Some((address, len));
    let in_use = WATCHED.lock().unwrap_or_else(|e| e.into_inner()).in_use(address, len);
    if in_use {
        hole_done();
    }
    !in_use
}

/// The hole [`start_hole`] allowed is made (or was given up): buffers over its pages go on.
pub fn hole_done() {
    *HOLE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    HOLE_DONE.notify_all();
}

/// Whether a buffer the GPU may still keep in memory lies over a byte of
/// `[address, address + len)` of a pool's own mapping. For the system layer, before it gives
/// those pages back: while this says yes they are to stay as they are. It takes one short
/// lock and calls nothing of the caller's.
pub fn in_use_by_gpu(address: usize, len: usize) -> bool {
    WATCHED.lock().unwrap_or_else(|e| e.into_inner()).in_use(address, len)
}

/// [`in_use_by_gpu`] without waiting for its lock (`None`: held), for a stall report's fault line,
/// which must not wait on a thread the kernel holds.
pub fn try_in_use_by_gpu(address: usize, len: usize) -> Option<bool> {
    match WATCHED.try_lock() {
        Ok(mut w) => Some(w.in_use(address, len)),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner().in_use(address, len)),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

/// For the memory trace: the buffers over pool pages that are not gone, and their bytes.
pub fn census() -> (usize, u64) {
    WATCHED.lock().unwrap_or_else(|e| e.into_inner()).census()
}

/// One cleaner thread writes these. Times measure the request to the kernel, not
/// completion of the asynchronous disk write. The clock starts with the cleaner.
#[cfg(any(target_vendor = "apple", test))]
struct FlushTimes {
    clock: std::time::Instant,
    active_us: AtomicU64,
    last_us: AtomicU64,
    max_us: AtomicU64,
}

#[cfg(any(target_vendor = "apple", test))]
impl FlushTimes {
    const IDLE: u64 = u64::MAX;

    fn new() -> Self {
        Self {
            clock: std::time::Instant::now(),
            active_us: AtomicU64::new(Self::IDLE),
            last_us: AtomicU64::new(0),
            max_us: AtomicU64::new(0),
        }
    }

    fn measure<T>(&self, at: usize, len: usize, flush: impl FnOnce() -> T) -> T {
        // The thread listing prints address, length and age even if an earlier
        // stall reporter times out. A cleaner return is not title progress.
        let note = baremetal_core::progress::waiting(&"pool-msync", at as u64, len as u64);
        let start = std::time::Instant::now();
        self.active_us.store(start.duration_since(self.clock).as_micros() as u64, Ordering::Release);
        let result = flush();
        let us = start.elapsed().as_micros() as u64;
        drop(note);
        self.returned(us);
        result
    }

    fn returned(&self, us: u64) {
        if us > self.max_us.load(Ordering::Relaxed) {
            self.max_us.store(us, Ordering::Relaxed);
        }
        self.last_us.store(us, Ordering::Release);
        self.active_us.store(Self::IDLE, Ordering::Release);
    }

    fn completed(&self) -> (u64, u64) {
        (self.last_us.load(Ordering::Acquire), self.max_us.load(Ordering::Relaxed))
    }

    fn report(&self, line: &mut dyn FnMut(&str)) {
        let start = self.active_us.load(Ordering::Acquire);
        let now = self.clock.elapsed().as_micros() as u64;
        let (last, peak) = self.completed();
        let state = if start != self.active_us.load(Ordering::Acquire) {
            "changed".to_owned()
        } else if start == Self::IDLE {
            "idle".to_owned()
        } else {
            format!("start_us={start} age_us={}", now.saturating_sub(start))
        };
        line(&format!("msync {state} last_us={last} max_us={peak}"));
    }
}

/// `BAREMETAL_POOL_BACKING=<backing>,clean`: pool pages flushed to their file once no buffer of
/// the GPU's holds them.
///
/// Metal wires every page of a buffer it is given without a copy, for writing, so a file-backed
/// pool's page the GPU only read is dirty all the same (the phone's probe, build 1344: through
/// today's read/write wrap, `-/-/M/M`). Before the system can take such a page back it writes it
/// to the file, and whatever waits for the page waits for that write: a world entry wrote 1.4 GB
/// back while title threads stood on stores into pool pages and the submit thread in the kernel
/// (launch 1797652699). Here, once the last buffer over a page is gone (Metal's deallocator ran,
/// [`watch`]'s flag), the page is flushed in the background (`msync(MS_ASYNC)`): the same bytes,
/// written earlier and off the paths that wait, so the system finds the page clean.
///
/// guess: pages the GPU just let go are the ones the system takes next; flushing pages that are
/// written again soon is wasted I/O. At most [`PER_TICK`] bytes are asked for every [`EVERY`],
/// so that the flushes cannot flood the storage queue the title's page-ins wait in.
#[cfg(target_vendor = "apple")]
mod cleaner {
    use super::{FlushTimes, WATCHED};
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    const EVERY: std::time::Duration = std::time::Duration::from_millis(250);
    const PER_TICK: usize = 64 << 20;
    const SAY_EVERY: std::time::Duration = std::time::Duration::from_secs(10);

    /// Bytes asked to be flushed, ranges, and flushes the system refused, since the last line.
    static DONE: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
    static TIMES: std::sync::OnceLock<FlushTimes> = std::sync::OnceLock::new();

    pub(super) fn start() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        if !baremetal_platform::mem::pools_cleaned() {
            return;
        }
        ONCE.call_once(|| {
            WATCHED.lock().unwrap_or_else(|e| e.into_inner()).collect = true;
            let times = TIMES.get_or_init(FlushTimes::new);
            baremetal_core::progress::add_reporter("pool-cleaner", |line| {
                if let Some(times) = TIMES.get() {
                    times.report(line);
                }
            });
            let started = std::thread::Builder::new().name("pool cleaner".into()).spawn(move || run(times));
            tracing::info!(ok = started.is_ok(), every_ms = EVERY.as_millis() as u64, per_tick_mib = PER_TICK >> 20, "pool cleaner: pool pages no GPU buffer holds any more are flushed to their file in the background (BAREMETAL_POOL_BACKING=...,clean)");
        });
    }

    fn run(times: &FlushTimes) {
        crate::native::title_reads::background_thread();
        let mut waiting: std::collections::VecDeque<(usize, usize)> = Default::default();
        let mut said = std::time::Instant::now();
        loop {
            std::thread::sleep(EVERY);
            {
                let mut w = WATCHED.lock().unwrap_or_else(|e| e.into_inner());
                w.sweep();
                waiting.extend(w.take_freed());
            }
            let mut budget = PER_TICK;
            while budget > 0 {
                let Some((at, n)) = waiting.pop_front() else { break };
                let now = n.min(budget);
                if now < n {
                    waiting.push_front((at + now, n - now));
                }
                budget -= now;
                let flushed = times.measure(at, now, || {
                    // SAFETY: a pool's own mapping, which stays mapped until the pool is let go; a
                    // range of a pool let go since is refused by the system, and counted.
                    unsafe { baremetal_platform::mem::flush_async(at as *mut u8, now) }
                });
                DONE[if flushed.is_ok() { 0 } else { 2 }].fetch_add(if flushed.is_ok() { now as u64 } else { 1 }, Relaxed);
                DONE[1].fetch_add(1, Relaxed);
            }
            if said.elapsed() >= SAY_EVERY && DONE.iter().any(|d| d.load(Relaxed) != 0) {
                said = std::time::Instant::now();
                let take = |i: usize| DONE[i].swap(0, Relaxed);
                let (bytes, ranges, refused) = (take(0), take(1), take(2));
                let left: usize = waiting.iter().map(|r| r.1).sum();
                let (last_us, max_us) = times.completed();
                tracing::info!(flushed_mib = bytes >> 20, ranges, refused, waiting_mib = left >> 20, last_us, max_us, "pool cleaner: pool pages no GPU buffer holds asked to be written to their file in the last ten seconds");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cleaner_line(times: &FlushTimes) -> String {
        let mut out = String::new();
        times.report(&mut |s| out.push_str(s));
        out
    }

    #[test]
    fn cleaner_reports_last_and_lifetime_peak_including_a_shorter_return() {
        let times = FlushTimes::new();
        assert_eq!(cleaner_line(&times), "msync idle last_us=0 max_us=0");
        times.returned(42);
        times.returned(5_432_100);
        times.returned(3);
        assert_eq!(cleaner_line(&times), "msync idle last_us=3 max_us=5432100");
    }

    #[test]
    fn cleaner_exposes_a_pending_range_before_return_and_clears_it_on_error() {
        use baremetal_core::progress;
        let times = FlushTimes::new();
        times.returned(25);
        let thread = progress::thread_key();
        let at = 0x7b_7422_c000;
        let len = 0xd_0000;
        let wait = || progress::waits().into_iter().find(|w| w.thread == thread && w.what == "pool-msync");
        let result = times.measure(at, len, || {
            std::thread::scope(|s| {
                s.spawn(|| {
                    let w = wait().expect("the thread listing can see the call");
                    assert_eq!((w.a, w.b), (at as u64, len as u64));
                    let line = cleaner_line(&times);
                    assert!(line.starts_with("msync start_us=") && line.contains(" age_us="));
                    assert!(line.ends_with(" last_us=25 max_us=25"));
                });
            });
            Err::<(), _>("refused")
        });
        assert_eq!(result, Err("refused"));
        assert!(wait().is_none());
        assert!(cleaner_line(&times).starts_with("msync idle "));
        let (last, peak) = times.completed();
        assert_eq!(peak, last.max(25));
    }

    /// With a grace, a buffer that went keeps its pages in use until the grace has passed since a
    /// sweep first saw it gone (the GPU's wiring outlives the buffer a little).
    #[test]
    fn a_buffer_that_went_keeps_its_pages_for_the_grace() {
        let mut w = Watched { grace: std::time::Duration::from_millis(40), ..Watched::default() };
        let a = w.watch(vec![(0x10_0000, UNIT)]);
        a.store(true, Ordering::Release);
        w.sweep();
        assert!(w.covered(0x10_0000, 1), "just went: still in use");
        std::thread::sleep(std::time::Duration::from_millis(60));
        w.sweep();
        assert!(!w.covered(0x10_0000, 1), "the grace passed");
    }

    /// The cleaner's units: those no buffer lies over once a sweep finds their last buffer gone,
    /// merged into ranges; not one another buffer still lies over, nor one a buffer made since
    /// lies over again; and nothing while nobody collects.
    #[test]
    fn units_no_buffer_holds_any_more_are_handed_out_once() {
        let mut w = Watched { collect: true, ..Watched::default() };
        let a = w.watch(vec![(0x10_0000, 4 * UNIT)]);
        let b = w.watch(vec![(0x10_0000 + 3 * UNIT, 2 * UNIT)]);
        a.store(true, Ordering::Release);
        w.sweep();
        assert_eq!(w.take_freed(), [(0x10_0000, 3 * UNIT)], "the unit under the other buffer stays");
        assert!(w.take_freed().is_empty(), "handed out once");
        let c = w.watch(vec![(0x10_0000 + 5 * UNIT, UNIT)]);
        b.store(true, Ordering::Release);
        w.sweep();
        let _again = w.watch(vec![(0x10_0000 + 3 * UNIT, UNIT)]);
        assert_eq!(w.take_freed(), [(0x10_0000 + 4 * UNIT, UNIT)], "a unit wrapped again is left");
        drop(c);

        let mut quiet = Watched::default();
        let d = quiet.watch(vec![(0x20_0000, UNIT)]);
        d.store(true, Ordering::Release);
        quiet.sweep();
        assert!(quiet.take_freed().is_empty(), "nobody collects");
    }

    /// A page is in use while a buffer over it is not gone for good, and not after.
    #[test]
    fn a_page_is_in_use_until_its_last_buffer_is_gone() {
        let mut w = Watched::default();
        assert!(!w.in_use(0x10_0000, 0x1_0000));
        let a = w.watch(vec![(0x10_0000, 0x4_0000)]);
        // A buffer of several pieces (a span), one of them over the first's last page.
        let b = w.watch(vec![(0x90_0000, 0x1_0000), (0x13_0000, 0x2_0000)]);
        assert!(w.in_use(0x10_0000, 0x1_0000));
        assert!(w.in_use(0x0f_0000, 0x1_0001), "one byte of it");
        assert!(!w.in_use(0x0f_0000, 0x1_0000) && !w.in_use(0x15_0000, 0x1_0000));
        assert!(w.in_use(0x14_0000, 0x1_0000) && w.in_use(0x90_8000, 1));
        assert_eq!(w.census(), (2, 0x7_0000));
        a.store(true, Ordering::Release);
        w.sweep();
        assert!(!w.in_use(0x10_0000, 0x3_0000));
        assert!(w.in_use(0x13_0000, 0x1_0000), "the second buffer's piece");
        b.store(true, Ordering::Release);
        w.sweep();
        assert!(!w.in_use(0, 1 << 40));
        assert_eq!(w.census(), (0, 0));
    }

    /// Asked page by page, as the system layer asks: a buffer that has gone is noticed within
    /// a few calls, without a look at every buffer for each.
    #[test]
    fn a_buffer_that_has_gone_is_noticed_after_a_few_calls() {
        let mut w = Watched::default();
        let gone = w.watch(vec![(0x40_0000, 0x40_0000)]);
        w.sweep();
        gone.store(true, Ordering::Release);
        let yes = (0..64usize).take_while(|&page| w.in_use(0x40_0000 + (page << 16), 1 << 16)).count();
        assert!(yes < SWEEP_EVERY as usize, "{yes}");
        assert!(!w.in_use(0x40_0000, 0x40_0000));
    }

    /// The list does not grow for ever when nobody asks.
    #[test]
    fn buffers_that_are_gone_leave_the_list_without_being_asked_about() {
        let mut w = Watched::default();
        for i in 0..5000usize {
            w.watch(vec![(i << 16, 1 << 16)]).store(true, Ordering::Release);
        }
        assert!(w.buffers.len() <= 1024, "{}", w.buffers.len());
    }

    /// A hole and a buffer over the same pages never both go ahead unseen: a hole is refused
    /// under a buffer, and a buffer waits for a hole that was started first. (The process's
    /// own lists: pages no other test names.)
    #[test]
    fn a_hole_and_a_buffer_over_the_same_pages_wait_for_each_other() {
        let at = 0x7f00_0000_0000usize;
        let buffer = watch(vec![(at, 0x4_0000)]);
        assert!(!start_hole(at + 0x1_0000, 0x1_0000), "under a buffer");
        assert!(start_hole(at + 0x4_0000, 0x1_0000), "beside it");
        // A buffer over the hole's pages waits until the hole is done.
        let began = std::time::Instant::now();
        let waiter = std::thread::spawn(move || {
            let gone = watch(vec![(at + 0x4_0000, 0x4000)]);
            gone.store(true, Ordering::Release);
            began.elapsed()
        });
        // One beside it does not wait.
        watch(vec![(at + 0x8_0000, 0x4000)]).store(true, Ordering::Release);
        std::thread::sleep(std::time::Duration::from_millis(60));
        hole_done();
        let waited = waiter.join().unwrap();
        assert!(waited >= std::time::Duration::from_millis(50) && waited < HOLE_WAIT, "{waited:?}");
        buffer.store(true, Ordering::Release);
    }

    #[test]
    fn pager_generation_identifies_the_locked_snapshot() {
        // Above any usable title address. The registry only grows.
        let at = u64::MAX - 0x1000;
        let before = pager_generation();
        pager_view(at, 0);
        assert_eq!(pager_generation(), before);
        pager_view(at, 0x1000);
        let published = pager_generation();
        assert_eq!(published, before + 1);
        let (generation, views) = pager_views();
        assert_eq!(generation, published);
        assert!(in_a_view(&views, at));
        pager_view(at, 0x1000);
        assert_eq!(pager_generation(), published);
    }

    #[test]
    fn a_mapping_in_a_pagers_view_is_known() {
        let views = [(0x7b_0000_0000u64, 0x1000_0000u64)];
        assert!(in_a_view(&views, 0x7b_0000_0000) && in_a_view(&views, 0x7b_0fff_ffff));
        assert!(!in_a_view(&views, 0x7b_1000_0000) && !in_a_view(&views, 0x7a_ffff_ffff));
        assert!(!in_a_view(&[], 0));
    }
}
