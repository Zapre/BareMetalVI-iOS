//! `BAREMETAL_WIRE_READY`: every page of a buffer over title memory is in memory before the driver
//! may wire it.
//!
//! The title's pools are files (`BAREMETAL_POOL_BACKING=file`), so the system may take their pages
//! at any time and read them back later. When the driver wires a buffer with such a page missing,
//! the kernel reads it back in the middle of the wiring, with the pages before it already held, and
//! waits for the file's lock. The system's own `sync()` (about every 30 s) holds that lock while it
//! waits for pages in use. On 23 December 2026 a start of the world stood in exactly that pair of
//! waits, no process on the phone could end it, and only a restart of the phone did.
//!
//! So nothing is left for the driver to read: before a buffer over title memory can be wired, each
//! of its pages that is not in memory is read once, one byte, by the thread that is about to give
//! the driver the work. Such a read waits for the same lock, but holds no page while it does. (A
//! page in memory that nobody used lately, the next the system would take, is read once as well.)
//!
//! Where the driver wires (all measured in the phone's recordings of 23 December: a command
//! buffer's commit on Metal's queue thread, and a residency set's commit on ours; making a no-copy
//! buffer wires nothing), and what asks here first:
//! - the queues' set takes a buffer a submission names: [`submission`];
//! - an encoder names one itself (spans, aliases, whatever the queues' set does not hold):
//!   [`submission`] too, whose list has every buffer the passes name. It also has those of draws the
//!   encoding leaves out, so only [`named`], where the encoder is told, counts one as wired; it
//!   looks at one that was not on the list, too, and counts it apart;
//! - a heap's set takes what the heap's entries name: [`heap_commit`];
//! - a pass names entries its heap's set does not hold: [`entries`], [`some_entries`];
//! - encoding stood for long after that (a pipeline to compile, say): [`commit`];
//! - nothing was committed for a while (a load, the app in the background), so the driver let go of
//!   everything the sets hold and wires it all again: before a set's commit ([`set_commit`]) and
//!   before any command buffer goes ([`commit`], [`present`]); a heap no command buffer used for a
//!   while: [`heap_used`].
//!
//! Assumed, not proven: a page just used stays in memory for a second ([`STAYS`]). What is wired
//! cannot go at all, so what the queues' set holds is not looked at.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::{AcqRel, Acquire, Relaxed, Release}};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock};

use baremetal_core::fast_hash::HashMap;

const MS: u64 = 1_000_000;
/// How long a page just used is taken to stay in memory, in nanoseconds: one read in or found used
/// here, or let go of by a command buffer. The system takes those behind all others it could take.
pub const STAYS: u64 = 1000 * MS;
/// How much of that must be left when a submission names a buffer: encoding comes first, then the
/// command buffer has it wired. Encoding that takes longer has the pages looked at again.
pub const ENCODES: u64 = 300 * MS;
/// Pages looked at this long ago are looked at again where that costs little.
pub const LOOKED_GOOD: u64 = 100 * MS;
/// With no command buffer committed for this long, the driver may have let go of what the sets hold
/// (seen after "a few seconds", `Metal::request`).
pub const LET_GO: u64 = 1000 * MS;
/// The least time between two log lines.
const LINE_EVERY: u64 = 10_000 * MS;
/// Looks at one list at most: again only when one took so long that its first pages may be gone.
const PASSES: usize = 3;
/// Pages asked about in one kernel call.
const AT_ONCE: usize = 128;
/// Ranges kept before the ones Metal let go of are first swept out.
const SWEEP_FROM: usize = 1024;

/// [`Pages::states`]: the page is in memory; it was used since the system last looked at it.
pub const IN_MEMORY: u8 = 1;
pub const USED: u8 = 2;

/// What the rule asks of the phone; the tests have a phone of their own.
pub trait Pages {
    /// Nanoseconds, the time the phone slept included.
    fn now(&self) -> u64;
    fn page_size(&self) -> usize;
    /// [`IN_MEMORY`] and [`USED`] for each page from `at` on. Nothing is brought in. `false`: the
    /// system does not say.
    fn states(&self, at: usize, out: &mut [u8]) -> bool;
    /// Reads one byte at `at`, which brings its page into memory. `false`: nothing is mapped there
    /// (any more), and nothing happened.
    fn read(&self, at: usize) -> bool;
}

/// A buffer over title memory: what the driver wires, and what is known of its pages.
pub struct Range {
    /// Where its pages are looked at, `(address, length)`: the buffer's own addresses, or the pools'
    /// for an alias of the title's mapping ([`places`]).
    places: Box<[(usize, usize)]>,
    /// Metal let go of the buffer (its deallocator ran); heaps may hold it longer than the host.
    gone: Arc<AtomicBool>,
    /// Nobody watches the deallocator: `gone` is the host letting go of the buffer.
    unwatched: bool,
    /// Until when its pages count as in memory ([`Pages::now`]).
    good_until: AtomicU64,
    in_queue_set: AtomicBool,
    /// Heaps' sets that hold it; too high after a heap is dropped, which costs a look after a pause.
    heap_sets: AtomicU32,
}

impl Range {
    fn good(&self, until: u64) -> bool {
        until <= self.good_until.load(Acquire)
    }

    /// An encoder names it, for a submission begun at `now`: whether its pages stay while that is
    /// encoded. Its command buffer then has them wired, so they stay for longer.
    fn good_as_named(&self, now: u64) -> bool {
        let good_until = self.good_until.load(Acquire);
        let good = now + ENCODES <= good_until;
        // Many draws name the same buffer: said again only when it says more.
        if good && good_until + LOOKED_GOOD <= now + STAYS {
            self.good_until.fetch_max(now + STAYS, AcqRel);
        }
        good
    }

    fn gone(&self) -> bool {
        self.gone.load(Acquire)
    }

    /// The queues' set took it: the driver keeps it wired ([`left`] ends that).
    pub fn joined(&self) {
        self.in_queue_set.store(true, Release);
    }

    /// The host let go of its buffer.
    pub fn dropped(&self) {
        if self.unwatched {
            self.gone.store(true, Release);
        }
    }
}

/// Why buffers were looked at.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Path {
    QueueSet,
    HeapSet,
    Named,
    Entry,
    Late,
    Pause,
    Unlisted,
}

const PATHS: [(Path, &str); 7] = [
    (Path::QueueSet, "joined the queues' set"),
    (Path::HeapSet, "joined a heap's set"),
    (Path::Named, "named by encoders"),
    (Path::Entry, "heap entries passes name"),
    (Path::Late, "again after long encoding"),
    (Path::Pause, "sets after a pause"),
    (Path::Unlisted, "NOT ON THE SUBMISSION'S LIST"),
];

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct Count {
    buffers: u64,
    pages: u64,
    /// Not in memory: the driver would have read them in.
    missing: u64,
    /// In memory, but not used lately: read as well, so that they stay.
    old: u64,
    /// Neither in memory nor readable: nothing is mapped there.
    unmapped: u64,
    ns: u64,
    longest: u64,
}

impl Count {
    fn add(&mut self, c: &Count) {
        self.buffers += c.buffers;
        self.pages += c.pages;
        self.missing += c.missing;
        self.old += c.old;
        self.unmapped += c.unmapped;
        self.ns += c.ns;
        self.longest = self.longest.max(c.longest);
    }
}

#[derive(Default)]
struct Tally {
    by: [Count; PATHS.len()],
    /// When the last line was written, or the counting began.
    line_at: u64,
}

impl Tally {
    /// The log line, if there is something to say; the counts start again.
    fn line(&mut self, now: u64) -> Option<String> {
        let mut all = Count::default();
        self.by.iter().for_each(|c| all.add(c));
        if all.buffers == 0 {
            return None;
        }
        let ms = |ns: u64| ns as f64 / MS as f64;
        let by: Vec<String> = PATHS
            .iter()
            .zip(&self.by)
            .filter(|(_, c)| c.buffers != 0)
            .map(|((_, name), c)| format!("{name} {} ({} missing, {:.1} ms)", c.buffers, c.missing, ms(c.ns)))
            .collect();
        let line = format!(
            "wiring: looked at {} buffers over title memory before the driver wires them ({} pages): {} pages were missing and read in, {} not used lately read too, {} not mapped; {:.1} ms in all, longest {:.1} ms; {}; {:.0} s (BAREMETAL_WIRE_READY)",
            all.buffers, all.pages, all.missing, all.old, all.unmapped, ms(all.ns), ms(all.longest), by.join(", "),
            ms(now.saturating_sub(self.line_at)) / 1000.0,
        );
        *self = Tally { line_at: now, ..Default::default() };
        Some(line)
    }
}

#[derive(Default)]
struct Ranges {
    /// By the Metal allocation ([`crate::backend`]'s buffer as heap entries and sets know it).
    by_key: HashMap<usize, Arc<Range>>,
    sweep_at: usize,
}

impl Ranges {
    fn get(&self, key: usize) -> Option<&Arc<Range>> {
        self.by_key.get(&key).filter(|r| !r.gone())
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The rule, over the phone's memory or a test's.
pub struct Ready<P> {
    pub pages: P,
    ranges: Mutex<Ranges>,
    tally: Mutex<Tally>,
    /// Something was counted since the last line.
    counted: AtomicBool,
    line_due: AtomicU64,
    last_commit: AtomicU64,
    /// When the last look at everything the sets hold began.
    whole_look: AtomicU64,
    /// When a buffer last left the queues' set.
    left_at: AtomicU64,
    encoding: Mutex<Encoding>,
    /// When the submission being encoded named its buffers (0: none is), for [`Self::named`], which
    /// every draw asks. What was good then is good at the end too: [`Self::commit`] sees to it.
    since: AtomicU64,
}

/// The submission being encoded (there is one at a time).
#[derive(Default)]
struct Encoding {
    /// When all it names was known to stay for [`ENCODES`]; 0: none is encoded.
    since: u64,
    /// Of the heaps it uses, when a command buffer last used the one longest unused.
    heaps_used: u64,
    /// What was looked at for it, and when the first of those looks began.
    looked: Vec<Arc<Range>>,
    looked_at: u64,
}

impl<P: Pages> Ready<P> {
    pub fn new(pages: P) -> Self {
        let now = pages.now();
        Ready {
            pages,
            ranges: Mutex::default(),
            tally: Mutex::new(Tally { line_at: now, ..Default::default() }),
            counted: AtomicBool::new(false),
            line_due: AtomicU64::new(now + LINE_EVERY),
            last_commit: AtomicU64::new(0),
            whole_look: AtomicU64::new(0),
            left_at: AtomicU64::new(0),
            encoding: Mutex::default(),
            since: AtomicU64::new(0),
        }
    }

    /// Metal made a no-copy buffer (`key`: its allocation) over title memory at `places`. `gone` is
    /// what its deallocator sets; without one the owner says so ([`Range::dropped`]).
    pub fn made(&self, key: usize, places: Box<[(usize, usize)]>, gone: Option<Arc<AtomicBool>>) -> Arc<Range> {
        let range = Arc::new(Range {
            places,
            unwatched: gone.is_none(),
            gone: gone.unwrap_or_default(),
            good_until: AtomicU64::new(0),
            in_queue_set: AtomicBool::new(false),
            heap_sets: AtomicU32::new(0),
        });
        let mut all = lock(&self.ranges);
        if all.by_key.len() >= all.sweep_at.max(SWEEP_FROM) {
            all.by_key.retain(|_, r| !r.gone());
            all.sweep_at = all.by_key.len() * 2;
        }
        all.by_key.insert(key, range.clone());
        range
    }

    /// A submission names `buffers`: each with whether it joins the queues' set now if that does not
    /// hold it (else its encoders name it). Before that set's commit and the command buffer's.
    pub fn submission<'a>(&self, buffers: impl Iterator<Item = (bool, &'a Arc<Range>)>) {
        let now = self.after_pause(self.pages.now());
        *lock(&self.encoding) = Encoding { since: now, heaps_used: now, ..Default::default() };
        self.since.store(now, Release);
        let mut old: [Vec<Arc<Range>>; 2] = Default::default();
        for (joins, r) in buffers {
            // Not `good_as_named`: a draw that is left out names it here as well.
            if !r.in_queue_set.load(Acquire) && !r.good(now + ENCODES) {
                old[usize::from(joins)].push(r.clone());
            }
        }
        // Many draws name the same buffer.
        for old in &mut old {
            old.sort_unstable_by_key(Arc::as_ptr);
            old.dedup_by_key(|r| Arc::as_ptr(r));
        }
        let [named, joining] = old;
        self.look_to_name(Path::Named, now, named);
        // Last: the set's commit comes next.
        self.look_at(Path::QueueSet, &joining);
    }

    /// An encoder of the submission names a buffer now. The submission's list had it, so there is
    /// nothing to ask the system; if it had not, its pages are looked at here.
    pub fn named(&self, r: &Arc<Range>) {
        if r.in_queue_set.load(Acquire) {
            return;
        }
        let since = match self.since.load(Acquire) {
            0 => self.pages.now(),
            since => since,
        };
        if !r.good_as_named(since) {
            self.look_to_name(Path::Unlisted, self.pages.now(), vec![r.clone()]);
        }
    }

    fn look_to_name(&self, path: Path, now: u64, ranges: Vec<Arc<Range>>) {
        if ranges.is_empty() {
            return;
        }
        self.look_at(path, &ranges);
        let mut e = lock(&self.encoding);
        if e.looked.is_empty() {
            e.looked_at = now;
        }
        e.looked.extend(ranges);
    }

    /// The clock of a heap just made ([`Self::heap_used`]): the driver has wired nothing for it, so
    /// its first commit is not one after a pause.
    pub fn heap_made(&self) -> Cell<u64> {
        Cell::new(self.pages.now())
    }

    /// A heap's set is about to be committed with allocations `added` and `removed`; a submission
    /// last used the heap at `used`.
    pub fn heap_commit(&self, used: &Cell<u64>, added: &[usize], removed: &[usize]) {
        let now = self.after_pause(self.pages.now());
        self.heap_after_pause(now, used.get());
        let old: Vec<Arc<Range>> = {
            let all = lock(&self.ranges);
            for r in removed.iter().filter_map(|&k| all.get(k)) {
                let _ = r.heap_sets.fetch_update(AcqRel, Acquire, |n| n.checked_sub(1));
            }
            let added = added.iter().filter_map(|&k| all.get(k));
            added
                .inspect(|r| {
                    r.heap_sets.fetch_add(1, AcqRel);
                })
                .filter(|r| !r.in_queue_set.load(Acquire) && !r.good(now + LOOKED_GOOD))
                .cloned()
                .collect()
        };
        self.look_at(Path::HeapSet, &old);
    }

    /// A buffer leaves the queues' set, and passes may name it from now on, through a heap's
    /// entries. (When the driver last had it wired is not known: it may have let go of the set.)
    pub fn left(&self, r: &Range) {
        r.in_queue_set.store(false, Release);
        self.left_at.store(self.pages.now(), Release);
    }

    /// The queues' set is about to be committed without a buffer it held.
    pub fn set_commit(&self) {
        self.after_pause(self.pages.now());
    }

    /// A pass names the allocations `keys` a heap's set does not hold.
    pub fn some_entries(&self, keys: impl Iterator<Item = usize>) {
        let now = self.pages.now();
        let old: Vec<Arc<Range>> = {
            let all = lock(&self.ranges);
            keys.filter_map(|k| all.get(k))
                .filter(|r| !r.in_queue_set.load(Acquire) && !r.good_as_named(now))
                .cloned()
                .collect()
        };
        self.look_to_name(Path::Entry, now, old);
    }

    /// [`Self::some_entries`] for the list every unbounded pass over a heap names: gone through
    /// again only when it `changed`, when the queues' set no longer holds something that may be on
    /// it, or at `next` (the heap's own clock for it).
    pub fn entries<I: Iterator<Item = usize>>(&self, next: &Cell<u64>, changed: bool, keys: impl FnOnce() -> I) {
        let now = self.pages.now();
        if changed || now >= next.get() || self.left_at.load(Acquire) + STAYS / 2 >= next.get() {
            next.set(now + STAYS / 2);
            self.some_entries(keys());
        }
    }

    /// A submission is about to use a heap that one last used at `used`.
    pub fn heap_used(&self, used: &Cell<u64>) {
        let now = self.pages.now();
        let last = used.replace(now);
        let last = if self.heap_after_pause(now, last) { now } else { last };
        let mut e = lock(&self.encoding);
        e.heaps_used = e.heaps_used.min(last);
    }

    /// Looks at what the heaps' sets hold if none of the command buffers used this one for
    /// [`LET_GO`], or none will have once this submission is encoded. Whether it did. (All the
    /// heaps': the title has one that matters.)
    fn heap_after_pause(&self, now: u64, used: u64) -> bool {
        if now.saturating_sub(used) <= LET_GO - ENCODES {
            return false;
        }
        let old = self.held(|r| r.heap_sets.load(Acquire) != 0 && !r.in_queue_set.load(Acquire) && !r.good(now + ENCODES));
        self.look_at(Path::Pause, &old);
        true
    }

    /// A command buffer of the submission is about to be committed (`more`: not its last).
    pub fn commit(&self, more: bool) {
        let now = self.pages.now();
        let mut e = lock(&self.encoding);
        if e.since != 0 {
            let let_go = now.saturating_sub(e.heaps_used) > LET_GO;
            if let_go || now.saturating_sub(e.since) >= ENCODES {
                // All it may name was good for this long when it began.
                let named = e.since + ENCODES;
                let old = self.held(|r| {
                    !r.in_queue_set.load(Acquire) && (r.good(named) || let_go && r.heap_sets.load(Acquire) != 0)
                });
                self.look_at(Path::Late, &old);
                (e.since, e.looked_at) = (now, now);
                if let_go {
                    e.heaps_used = now;
                }
            } else if !e.looked.is_empty() && now.saturating_sub(e.looked_at) >= LOOKED_GOOD {
                self.look_at(Path::Late, &e.looked);
                e.looked_at = now;
            }
            if !more {
                *e = Encoding::default();
                self.since.store(0, Release);
            }
        }
        drop(e);
        self.present();
    }

    /// A command buffer that names no title memory is about to be committed on a queue the queues'
    /// set is on.
    pub fn present(&self) {
        let now = self.after_pause(self.pages.now());
        self.last_commit.store(now, Release);
        if self.counted.load(Relaxed) && now >= self.line_due.load(Relaxed) {
            self.log(now);
        }
    }

    /// Looks at everything the sets hold if nothing was committed for [`LET_GO`], unless that was
    /// done lately (wiring it all may take as long as [`ENCODES`]). The time after it.
    fn after_pause(&self, now: u64) -> u64 {
        let since = |at: &AtomicU64| now.saturating_sub(at.load(Acquire));
        if since(&self.last_commit) <= LET_GO || since(&self.whole_look) <= STAYS - ENCODES {
            return now;
        }
        let all = self.held(|r| r.in_queue_set.load(Acquire) || r.heap_sets.load(Acquire) != 0);
        // Reading it all back may take seconds: the time counts from the last pass over it.
        let from = self.look_at(Path::Pause, &all).unwrap_or(now);
        self.whole_look.store(from, Release);
        self.pages.now()
    }

    fn held(&self, which: impl Fn(&Range) -> bool) -> Vec<Arc<Range>> {
        let all = lock(&self.ranges);
        all.by_key.values().filter(|r| !r.gone() && which(r)).cloned().collect()
    }

    /// Looks at every page of `ranges` and reads in what is missing. They count as good only once
    /// that is done: another thread may be about to have one of them wired. When the last pass over
    /// them began (`None`: there are none).
    fn look_at(&self, path: Path, ranges: &[Arc<Range>]) -> Option<u64> {
        if ranges.is_empty() {
            return None;
        }
        let begun = self.pages.now();
        let mut count = Count { buffers: ranges.len() as u64, ..Default::default() };
        // The last pass's start, which the first pages' time counts from, and its end.
        let (mut from, mut to) = (begun, begun);
        for _ in 0..PASSES {
            let missing = count.missing;
            from = to;
            for r in ranges {
                self.look(r, &mut count);
            }
            to = self.pages.now();
            if count.missing == missing || to.saturating_sub(from) < LOOKED_GOOD {
                break;
            }
        }
        for r in ranges {
            r.good_until.fetch_max(from + STAYS, AcqRel);
        }
        count.ns = to.saturating_sub(begun);
        count.longest = count.ns;
        lock(&self.tally).by[path as usize].add(&count);
        self.counted.store(true, Relaxed);
        Some(from)
    }

    fn look(&self, r: &Range, count: &mut Count) {
        for &(at, len) in &r.places {
            self.look_over(at, len, count);
        }
    }

    fn look_over(&self, at: usize, len: usize, count: &mut Count) {
        let page = self.pages.page_size();
        let end = at + len;
        let mut at = at / page * page;
        let mut states = [0u8; AT_ONCE];
        while at < end {
            let n = (end - at).div_ceil(page).min(AT_ONCE);
            let states = &mut states[..n];
            // Not told: every page is read, which costs more and is as good.
            if !self.pages.states(at, states) {
                states.fill(0);
            }
            for (i, &state) in states.iter().enumerate() {
                if state & (IN_MEMORY | USED) == IN_MEMORY | USED {
                    continue;
                }
                let read = self.pages.read(at + i * page);
                if state & IN_MEMORY != 0 {
                    count.old += 1;
                } else if read {
                    count.missing += 1;
                } else {
                    count.unmapped += 1;
                }
            }
            count.pages += n as u64;
            at += n * page;
        }
    }

    fn log(&self, now: u64) {
        let line = {
            let mut tally = lock(&self.tally);
            self.counted.store(false, Relaxed);
            self.line_due.store(now + LINE_EVERY, Relaxed);
            tally.line(now)
        };
        if let Some(line) = line {
            tracing::info!("{line}");
        }
    }
}

/// Where the pages of a buffer over `[at, at + len)` are looked at. For an alias of the title's own
/// mapping `in_pools` says where its pages lie in the pools: the title may map others at `at` while a
/// heap entry still holds the buffer, which keeps the ones it was made over. Not all of them known:
/// at `at`, as every other buffer.
pub fn places(at: usize, len: usize, in_pools: &[(usize, usize)]) -> Box<[(usize, usize)]> {
    if len != 0 && in_pools.iter().map(|p| p.1).sum::<usize>() >= len { in_pools.into() } else { Box::new([(at, len)]) }
}

/// `BAREMETAL_WIRE_READY`: on on a phone, off elsewhere (a Mac's `sync()` was never seen to stand).
fn asked(var: Option<&str>, phone: bool) -> bool {
    match var.map(str::trim) {
        None | Some("") => phone,
        Some(v) => v != "0",
    }
}

/// Whether the pages are looked at in this run; read once.
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = asked(baremetal_core::switches::WIRE_READY.var().ok().as_deref(), cfg!(target_os = "ios"));
        tracing::info!(on, "wiring: pages of title memory are brought in before the driver wires a buffer over them (BAREMETAL_WIRE_READY)");
        on
    })
}

/// This process's memory.
pub struct Process;

impl Pages for Process {
    #[cfg(target_vendor = "apple")]
    fn now(&self) -> u64 {
        let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: the time is written into `t`. This clock runs on while the phone sleeps.
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC_RAW, &mut t) };
        t.tv_sec as u64 * 1000 * MS + t.tv_nsec as u64
    }

    #[cfg(not(target_vendor = "apple"))]
    fn now(&self) -> u64 {
        static START: LazyLock<std::time::Instant> = LazyLock::new(std::time::Instant::now);
        START.elapsed().as_nanos() as u64
    }

    #[cfg(target_vendor = "apple")]
    fn page_size(&self) -> usize {
        static PAGE: LazyLock<usize> = LazyLock::new(baremetal_platform::mem::page_size);
        *PAGE
    }

    #[cfg(not(target_vendor = "apple"))]
    fn page_size(&self) -> usize {
        16 << 10
    }

    #[cfg(target_vendor = "apple")]
    fn states(&self, at: usize, out: &mut [u8]) -> bool {
        use baremetal_platform::mem::{PAGE_IN_MEMORY, PAGE_USED, page_states};
        let told = page_states(at, out);
        for b in out.iter_mut() {
            *b = if *b & PAGE_IN_MEMORY != 0 { IN_MEMORY } else { 0 } | if *b & PAGE_USED != 0 { USED } else { 0 };
        }
        told
    }

    #[cfg(not(target_vendor = "apple"))]
    fn states(&self, _: usize, _: &mut [u8]) -> bool {
        false
    }

    #[cfg(target_vendor = "apple")]
    fn read(&self, at: usize) -> bool {
        baremetal_platform::mem::read_in(at)
    }

    #[cfg(not(target_vendor = "apple"))]
    fn read(&self, _: usize) -> bool {
        false
    }
}

static READY: LazyLock<Ready<Process>> = LazyLock::new(|| Ready::new(Process));

/// [`Ready::made`]; `None` with the switch off, and then nothing below does anything.
pub fn made(key: usize, places: impl FnOnce() -> Box<[(usize, usize)]>, gone: Option<Arc<AtomicBool>>) -> Option<Arc<Range>> {
    on().then(|| READY.made(key, places(), gone))
}

/// [`Ready::submission`].
pub fn submission<'a>(buffers: impl Iterator<Item = (bool, &'a Arc<Range>)>) {
    if on() {
        READY.submission(buffers);
    }
}

/// [`Ready::named`].
pub fn named(range: Option<&Arc<Range>>) {
    if let Some(r) = range {
        READY.named(r);
    }
}

/// [`Ready::heap_made`].
pub fn heap_made() -> Cell<u64> {
    if on() { READY.heap_made() } else { Cell::new(0) }
}

/// [`Ready::heap_commit`].
pub fn heap_commit(used: &Cell<u64>, added: &[usize], removed: &[usize]) {
    if on() {
        READY.heap_commit(used, added, removed);
    }
}

/// [`Ready::left`].
pub fn left(range: Option<&Arc<Range>>) {
    if let Some(r) = range {
        READY.left(r);
    }
}

/// [`Ready::set_commit`].
pub fn set_commit() {
    if on() {
        READY.set_commit();
    }
}

/// [`Ready::entries`].
pub fn entries<I: Iterator<Item = usize>>(next: &Cell<u64>, changed: bool, keys: impl FnOnce() -> I) {
    if on() {
        READY.entries(next, changed, keys);
    }
}

/// [`Ready::some_entries`].
pub fn some_entries(keys: impl ExactSizeIterator<Item = usize>) {
    if keys.len() != 0 && on() {
        READY.some_entries(keys);
    }
}

/// [`Ready::heap_used`].
pub fn heap_used(used: &Cell<u64>) {
    if on() {
        READY.heap_used(used);
    }
}

/// [`Ready::commit`].
pub fn commit(more: bool) {
    if on() {
        READY.commit(more);
    }
}

/// [`Ready::present`].
pub fn present() {
    if on() {
        READY.present();
    }
}

#[cfg(test)]
#[path = "wire_ready_tests.rs"]
mod tests;
