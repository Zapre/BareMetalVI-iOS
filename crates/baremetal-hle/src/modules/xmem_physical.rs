//! `xmem.dll`'s physical pages, over `baremetal-platform`'s [`PagePool`]; on
//! Windows and on macOS.
//!
//! On the console a title allocates 64 KiB physical pages and maps them into
//! its own reservations, at more than one address if it likes. Here each
//! allocation is one pool, its pages are 64 KiB slices of it, and a mapping
//! is a view of consecutive slices in place of what the title's reservation
//! holds there:
//!
//! * macOS: the pool is one Mach memory entry, mapped at title addresses
//!   with `mach_vm_map` (one call for a run, however many pages), and once,
//!   for good, at [`PoolInfo::base`], where our own writes (DirectStorage)
//!   go and a GPU backend wraps the pool as one buffer. Nothing is ever a
//!   placeholder; an unmapped title page is no access.
//! * Windows (and Wine): the pool is a section, and a mapping is one view
//!   of a run of consecutive slices in place of a placeholder, which is what
//!   the title's reservation of 64 KiB pages is.
//!
//! The GPU side hears of mappings and pools through an [`Observer`] (on
//! Windows it is also told through `baremetal_gpu`'s change tracking, as
//! before).
#![allow(non_snake_case)]
// Title code calls these through its import table, passing pointers the real
// API would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::{BTreeMap, BTreeSet, HashMap, hash_map::Entry};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

use baremetal_platform::mem::{self, PagePool, Protect, Window};

pub(super) const PAGE: usize = 64 << 10;

/// Page numbers count 4 KiB frames, so a 64 KiB page's is a multiple of
/// 16: the title keeps them as 21-bit `number >> 4` and rebuilds
/// them with `<< 4` (128 GiB of pages at most).
const FRAMES: usize = PAGE >> 12;

/// What a GPU backend needs to know of a pool: where the whole of it is
/// mapped, for good while the pool lives, and what stands behind it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PoolInfo {
    /// A number for the pool, never reused.
    pub id: usize,
    /// The pool's own mapping of all of it, read-write, 16 KiB aligned, which
    /// is never moved, protected or unmapped until [`Observer::pool_released`]
    /// (0 on Windows when the host would not map it).
    pub base: usize,
    pub len: usize,
    /// macOS: the Mach memory entry (a send right the pool owns), which
    /// `mach_vm_map` can map elsewhere too.
    pub memory_entry: Option<u32>,
    /// Its pages are a file's (`BAREMETAL_POOL_BACKING`), not anonymous memory.
    pub file_backed: bool,
}

/// Told, synchronously and with the title's page table locked (so it must
/// not call back into `xmem`), of what happens to pools and their mappings.
/// The GPU layer keeps its `title page -> (pool buffer, offset)` table from
/// these (what `title_memory_remapped` is on Windows).
pub trait Observer: Send + Sync {
    /// A pool was allocated (`XMemAllocatePhysicalPages`), before any page of
    /// it is handed out.
    fn pool_created(&self, _pool: &PoolInfo) {}
    /// Every page of the pool is freed and unmapped. The pool's own mapping stays live through
    /// this call unless a holding observer releases it with [`let_go_of_pool`].
    fn pool_released(&self, _pool: &PoolInfo) {}
    /// `[at, at + len)` of title memory now shows `[offset, offset + len)` of
    /// the pool (what it showed before is gone, see `unmapped`), before the
    /// title can use the address.
    fn mapped(&self, _at: usize, _len: usize, _pool: &PoolInfo, _offset: usize) {}
    /// `[at, at + len)` of title memory shows no pool any more.
    fn unmapped(&self, _at: usize, _len: usize) {}
    /// `[at, at + len)` is the view in which the title's pager mapped every page of `pool`, to
    /// name the pages as the source of its page mappings (`stream_give_back`). It shows a page
    /// whether or not the pager has handed the page out: a page of this pool holds something
    /// only while a mapping outside this view shows it, and one that none shows is given back
    /// to the system a few seconds later and reads as zeros. Told once, right after the view's
    /// own [`Self::mapped`]; [`pager_view`] says it later.
    fn pager_view(&self, _pool: &PoolInfo, _at: usize, _len: usize) {}
    /// Whether a released pool's own mapping stays until [`let_go_of_pool`] is called with its
    /// id, rather than going when [`Self::pool_released`] returns: for a GPU backend whose queued
    /// work may still reach the pool through a buffer over that mapping.
    fn holds_released_pools(&self) -> bool {
        false
    }
}

/// Released pools whose own mapping an observer holds ([`Observer::holds_released_pools`]).
static HELD: Mutex<BTreeMap<usize, PagePool>> = Mutex::new(BTreeMap::new());

/// Unmaps the own mapping of released pool `id`, which the observer held until now
/// ([`Observer::holds_released_pools`]). Nothing for a pool not held.
pub fn let_go_of_pool(id: usize) {
    let gone = HELD.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    drop(gone);
}

/// Released pools whose mapping is still held, and their bytes.
pub fn held_pools() -> (usize, usize) {
    let held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    (held.len(), held.values().map(PagePool::len).sum())
}

static OBSERVER: Mutex<Option<Arc<dyn Observer>>> = Mutex::new(None);

/// Sets who hears of pools and mappings (`None`: nobody), returning who did.
pub fn set_observer(observer: Option<Arc<dyn Observer>>) -> Option<Arc<dyn Observer>> {
    std::mem::replace(
        &mut *OBSERVER.lock().unwrap_or_else(|e| e.into_inner()),
        observer,
    )
}

fn observer() -> Option<Arc<dyn Observer>> {
    OBSERVER.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The pools that exist.
static POOLS: Mutex<BTreeMap<usize, PoolInfo>> = Mutex::new(BTreeMap::new());

/// Every pool that exists now, oldest first: a backend that starts late
/// wraps these, then hears of the rest.
pub fn pools() -> Vec<PoolInfo> {
    POOLS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .copied()
        .collect()
}

/// One allocation of physical pages.
struct Pool {
    /// Given up in `drop`, or handed to [`HELD`].
    pool: std::mem::ManuallyDrop<PagePool>,
    info: PoolInfo,
    /// Who allocated it (`BAREMETAL_TRACE_OWNERS`).
    owner: Option<Owner>,
    /// Committed `XMemVirtualAlloc` memory ([`back_with_pool`]): no page numbers reach it.
    #[cfg(target_vendor = "apple")]
    backs: bool,
}

impl Pool {
    fn new(size: usize) -> std::io::Result<Pool> {
        // Pages are committed when first mapped or written (`commit`) where
        // the host can be asked to (the title asks for 6.1 GiB at
        // once, which a busy Windows host often cannot commit: error 1450).
        // Under Wine a committed section is a sparse file, free until
        // touched, and committing a reserved one page by page costs a
        // wineserver request each that scans every range committed so far:
        // it is committed whole there. On macOS pages are committed when
        // first touched whichever way.
        let pool = PagePool::new(size)?;
        // `BAREMETAL_STREAM_BUDGET_MIB`: the title's pager asks for its pool right after the title has set
        // its streaming budgets.
        super::stream_budget::pool_asked(size);
        #[cfg(target_vendor = "apple")]
        {
            tracing::info!(mib = size >> 20, backing = pool.backing().name(), "page pool made");
            if let Some(result) = mem::split_pool_status(size) {
                tracing::info!(%result, "stream file layout");
            }
            static SAID: std::sync::Once = std::sync::Once::new();
            if let Some(why) = mem::backing_not_understood() {
                SAID.call_once(|| tracing::error!("{why}: this build does not know that value; every pool is a file instead (BAREMETAL_POOL_BACKING=file)"));
            }
            if let Some((why, 1)) = mem::file_pool_failure()
                && pool.backing() == mem::PoolBacking::Anonymous
            {
                tracing::error!(
                    "BAREMETAL_POOL_BACKING=file: a file-backed pool could not be made ({why}); this pool and the ones after it that fail are anonymous memory and count in the footprint"
                );
            }
        }
        static IDS: AtomicUsize = AtomicUsize::new(1);
        let info = PoolInfo {
            id: IDS.fetch_add(1, Ordering::Relaxed),
            base: pool.base().map_or(0, |b| b as usize),
            len: pool.len(),
            #[cfg(target_vendor = "apple")]
            memory_entry: Some(pool.memory_entry()),
            #[cfg(not(target_vendor = "apple"))]
            memory_entry: None,
            #[cfg(target_vendor = "apple")]
            file_backed: pool.backing() == mem::PoolBacking::File,
            #[cfg(not(target_vendor = "apple"))]
            file_backed: false,
        };
        POOLS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(info.id, info);
        if let Some(observer) = observer() {
            observer.pool_created(&info);
        }
        Ok(Pool {
            pool: std::mem::ManuallyDrop::new(pool),
            info,
            owner: tracing_owners().then(Owner::now),
            #[cfg(target_vendor = "apple")]
            backs: false,
        })
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        POOLS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.info.id);
        // SAFETY: this drop takes the only owner and never accesses the field again.
        let pool = unsafe { std::mem::ManuallyDrop::take(&mut self.pool) };
        {
            let mut view = PAGER_VIEW.lock().unwrap_or_else(|e| e.into_inner());
            if view.is_some_and(|(info, _, _)| info.id == self.info.id) {
                *view = None;
                baremetal_core::pool_runs::set_stream_pool(None);
            }
        }
        if let Some(observer) = observer() {
            if observer.holds_released_pools() {
                // The consumer can acknowledge the release as soon as the callback publishes it.
                HELD.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(self.info.id, pool);
            }
            observer.pool_released(&self.info);
        }
    }
}

/// Where a page lives, or what a view starts with: a pool and a page index
/// in it.
#[derive(Clone)]
struct Slice {
    pool: Arc<Pool>,
    index: usize,
}

#[derive(Default)]
struct Physical {
    next_page: usize,
    pages: HashMap<usize, Slice>,
    /// Freed page numbers no view shows, given again lowest first: numbers stay as low as the
    /// pages live at once allow (the title keeps them in 25 bits, [`FRAMES`]).
    free: BTreeSet<usize>,
    /// Freed page numbers a view still shows, by the key of their slice in `shown`: free once
    /// the last view showing it goes (`unmap`).
    pinned: HashMap<(usize, usize), usize>,
    /// Mapped views by address: their length and what they show.
    views: BTreeMap<usize, (usize, Slice)>,
    /// Where each slice (pool, page index) is mapped: the addresses of
    /// its page in every view showing it (the GPU side's change tracking
    /// follows writes through one view to the others, `aliases`).
    shown: HashMap<(usize, usize), Addresses>,
    /// Who made each view, by address (`BAREMETAL_TRACE_OWNERS` only).
    owners: BTreeMap<usize, Owner>,
    /// The title's pager's pool, once known (`BAREMETAL_STREAM_GIVE_BACK`).
    #[cfg(target_vendor = "apple")]
    pager: Option<Pager>,
    /// Whoever holds the page table now gave an owner to a page a hole is being made under, and
    /// waits for the hole when it lets go ([`Table`]).
    #[cfg(target_vendor = "apple")]
    met_hole: bool,
    /// Holes made so far.
    #[cfg(target_vendor = "apple")]
    holes: u64,
}

/// The pool of the title's pager and the pages of it the pager has let go (`stream_give_back`).
#[cfg(target_vendor = "apple")]
struct Pager {
    pool: Arc<Pool>,
    /// The view the pager mapped all of the pool's pages in (address, bytes): an address in it shows a
    /// page whether or not the pager has handed the page out.
    view: (usize, usize),
    let_go: super::stream_give_back::LetGo,
    /// The pages a hole is being made under right now, without the page table (first index, pages).
    giving: Option<(usize, usize)>,
}

#[cfg(target_vendor = "apple")]
impl Pager {
    fn in_view(&self, at: usize) -> bool {
        (self.view.0..self.view.0 + self.view.1).contains(&at)
    }

    /// Pages `[index, index + n)` have an owner again. Returns whether a hole is being made under one
    /// of them: the owner then waits for it ([`Table`]).
    fn taken(&mut self, index: usize, n: usize) -> bool {
        for k in 0..n {
            self.let_go.taken(index + k);
        }
        self.giving.is_some_and(|(first, pages)| index < first + pages && first < index + n)
    }
}

/// Whether pages the title's pager lets go are followed: not known yet, yes, no.
#[cfg(target_vendor = "apple")]
static GIVE_BACK: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(GIVE_BACK_UNKNOWN);
#[cfg(target_vendor = "apple")]
const GIVE_BACK_UNKNOWN: u8 = 0;
#[cfg(target_vendor = "apple")]
const GIVE_BACK_ON: u8 = 1;
#[cfg(target_vendor = "apple")]
const GIVE_BACK_OFF: u8 = 2;

/// Finds the pager's pool the first time a page loses an address while the pager is up, and starts
/// the thread that gives pages back. False while there is no pager to follow, and for good when the
/// switch is off, the title is another build, the pool is not a file or the system does not drop the
/// pages of a hole.
#[cfg(target_vendor = "apple")]
fn pager_found(physical: &mut Physical) -> bool {
    use super::stream_give_back as give_back;
    match GIVE_BACK.load(Ordering::Relaxed) {
        GIVE_BACK_ON => return true,
        GIVE_BACK_OFF => return false,
        _ => {}
    }
    let off = |why: &str| {
        GIVE_BACK.store(GIVE_BACK_OFF, Ordering::Relaxed);
        if !why.is_empty() {
            tracing::info!(
                "streamed memory: pages the title's pager lets go stay in memory (BAREMETAL_STREAM_GIVE_BACK): {why}"
            );
        }
        false
    };
    let Some(asked) = give_back::asked() else {
        return off("");
    };
    let (base, len) = match super::stream_budget::pager_view() {
        None => return false,
        Some(None) => return off("the title is not the build whose pager is known"),
        Some(Some(view)) => view,
    };
    let Some((size, slice)) = physical.views.get(&base) else {
        return off("the pager's view of its pool is not a view of physical pages");
    };
    if *size != len || slice.index != 0 || slice.pool.info.len < len || slice.pool.backs {
        return off("the pager's view does not show one whole pool of physical pages");
    }
    // A file pool's pages go as holes in its file; an anonymous one's (`file-below`) are killed,
    // where a small anonymous pool showed that takes them out of the footprint.
    let tried = if slice.pool.info.file_backed { mem::give_back_works() } else { mem::give_back_works_anon() };
    if let Err(seen) = &tried
        && !asked.forced
    {
        let kind = if slice.pool.info.file_backed { "pool" } else { "anonymous pool" };
        return off(&format!("tried on a small {kind}, {seen}"));
    }
    physical.pager = Some(Pager {
        pool: slice.pool.clone(),
        view: (base, len),
        let_go: give_back::LetGo::default(),
        giving: None,
    });
    let spawned = std::thread::Builder::new()
        .name("pool give-back".into())
        .spawn(move || give_back_loop(asked.grace_ms));
    if let Err(error) = spawned {
        physical.pager = None;
        return off(&format!("no thread to give them back: {error}"));
    }
    GIVE_BACK.store(GIVE_BACK_ON, Ordering::Relaxed);
    give_back::started();
    tracing::info!(
        "streamed memory: pages the title's pager lets go are given back to the system {} s later, as holes in the pool's file or, for an anonymous pool, killed (BAREMETAL_STREAM_GIVE_BACK; 0 = they stay); pool of {} MiB; tried on a small pool: {}",
        asked.grace_ms / 1000,
        len >> 20,
        match &tried {
            Ok(seen) | Err(seen) => seen.as_str(),
        },
    );
    true
}

/// Pages that lost an address and are left with one: (the page's key in `shown`, the address left, the
/// address gone). Those of the pager's pool whose address left is the pool's own view have been let go.
#[cfg(target_vendor = "apple")]
fn let_go(physical: &mut Physical, left: &[((usize, usize), usize, usize)]) {
    if !pager_found(physical) {
        return;
    }
    let Some(pager) = physical.pager.as_mut() else {
        return;
    };
    let (pool, now) = (Arc::as_ptr(&pager.pool) as usize, super::stream_give_back::now_ms());
    for &((of, index), only, gone) in left {
        if of == pool && pager.in_view(only) && !pager.in_view(gone) {
            pager.let_go.let_go(index, now);
        }
    }
    super::stream_give_back::waiting(pager.let_go.len());
}

/// What a pass of [`give_back_due`] found.
#[cfg(target_vendor = "apple")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pass {
    /// Nothing more is due now.
    Idle,
    /// More is due; the page table was let go of for the title's own calls.
    More,
    /// Giving back is off for the rest of the run.
    Off,
}

/// Gives back pages of the pager's pool that were let go at least `grace_ms` ago and that still nothing
/// but the pool's own view shows, one run at a time. A run is chosen and marked with the page table
/// locked ([`Pager::giving`]) and its hole is made without it: a hole under pages something holds can
/// take long (290 ms on a phone under pages a GPU buffer had wired), and the title's mapping calls must
/// not wait for it. Whoever gives a page of the marked run an owner meanwhile (a mapping under a window,
/// a storage read) waits for that hole when it lets go of the page table ([`Table`]), so the owner's
/// bytes land after the hole and not under it.
#[cfg(target_vendor = "apple")]
fn give_back_due(grace_ms: u64) -> Pass {
    use super::stream_give_back as give_back;
    /// Holes this slow are counted; after [`SLOW_MOST`] of them giving back stops for the run.
    const SLOW: std::time::Duration = std::time::Duration::from_millis(250);
    const SLOW_MOST: u64 = 3;
    const FAILED_MOST: u64 = 8;
    static SLOW_CALLS: AtomicU64 = AtomicU64::new(0);
    static FAILED_RUNNING: AtomicU64 = AtomicU64::new(0);
    // Nothing has waited long enough while the run is younger than the wait.
    let Some(until) = give_back::now_ms().checked_sub(grace_ms) else {
        return Pass::Idle;
    };
    for _ in 0..GIVE_BACK_RUNS {
        // The next run that nothing covers, marked as the one a hole is being made under.
        let (pool, first, n) = {
            let mut guard = physical();
            let Physical { shown, pager, .. } = &mut *guard;
            let Some(pager) = pager.as_mut() else {
                return Pass::Off;
            };
            let Some(&(first, n)) = pager.let_go.due(until, 1, GIVE_BACK_RUN_PAGES).first() else {
                give_back::waiting(pager.let_go.len());
                return Pass::Idle;
            };
            let key = Arc::as_ptr(&pager.pool) as usize;
            // Kept true by `record` and `runs`; a page that something shows after all keeps its bytes.
            let free = (first..first + n).all(|index| {
                shown
                    .get(&(key, index))
                    .is_some_and(|a| matches!(a.as_slice(), [only] if pager.in_view(*only)))
            });
            if !free {
                pager.let_go.done(first, n);
                continue;
            }
            // A page a GPU buffer still covers stays as it is and waits again: a hole under a buffer in
            // flight is a hole under pages the GPU holds. The first run around such pages goes now, the
            // others at the next turns.
            let base = pager.pool.info.base;
            let held = |index: usize, pages: usize| {
                GIVE_BACK_VETO.get().is_some_and(|veto| veto(base + index * PAGE, pages * PAGE))
            };
            let (first, n) = if held(first, n) {
                let (clear, covered) = give_back::around(first, n, &held);
                // Not due again in this pass.
                let again = give_back::now_ms().max(until + 1);
                for &index in &covered {
                    pager.let_go.let_go(index, again);
                }
                give_back::held(covered.len());
                match clear.first() {
                    Some(&run) => run,
                    None => continue,
                }
            } else {
                (first, n)
            };
            // The last word before the hole: from a yes on, a buffer over these pages waits for it.
            if let Some((start, _)) = GIVE_BACK_HOLE.get()
                && !start(base + first * PAGE, n * PAGE)
            {
                let again = give_back::now_ms().max(until + 1);
                for index in first..first + n {
                    pager.let_go.let_go(index, again);
                }
                give_back::held(n);
                continue;
            }
            pager.let_go.done(first, n);
            pager.giving = Some((first, n));
            (pager.pool.clone(), first, n)
        };
        let call = std::time::Instant::now();
        let result = pool.pool.give_back(first * PAGE, n * PAGE);
        let took = call.elapsed();
        if let Some((_, done)) = GIVE_BACK_HOLE.get() {
            done();
        }
        let sampled = CALLS_SAMPLED.fetch_add(1, Ordering::Relaxed) < give_back::SAMPLED;
        let kept = (sampled && result.is_ok())
            .then(|| mem::touched(pool.info.base + first * PAGE, n * PAGE).map(|t| t.resident))
            .flatten();
        give_back::gave(n, took.as_micros() as u64, result.is_ok(), kept);
        let mut off = false;
        match result {
            Ok(()) => FAILED_RUNNING.store(0, Ordering::Relaxed),
            Err(error) => {
                if FAILED_RUNNING.fetch_add(1, Ordering::Relaxed) + 1 >= FAILED_MOST {
                    tracing::warn!(
                        %error,
                        "streamed memory: giving pages back failed {FAILED_MOST} times in a row; they stay in memory from here on"
                    );
                    off = true;
                }
            }
        }
        if took > SLOW && SLOW_CALLS.fetch_add(1, Ordering::Relaxed) + 1 >= SLOW_MOST {
            tracing::warn!(
                ms = took.as_millis() as u64,
                kib = (n * PAGE) >> 10,
                "streamed memory: a hole took this long for the third time (pages something still holds?); pages the pager lets go stay in memory from here on (BAREMETAL_STREAM_GIVE_BACK)"
            );
            off = true;
        }
        // The hole is made: whoever waited for it goes on.
        let mut guard = physical();
        guard.holes += 1;
        match guard.pager.as_mut() {
            Some(pager) => {
                pager.giving = None;
                give_back::waiting(pager.let_go.len());
            }
            None => off = true,
        }
        if off {
            GIVE_BACK.store(GIVE_BACK_OFF, Ordering::Relaxed);
            guard.pager = None;
        }
        HOLE_DONE.notify_all();
        if off {
            return Pass::Off;
        }
    }
    Pass::More
}

/// How many holes one pass makes at most and how long one is (64 MiB).
#[cfg(target_vendor = "apple")]
const GIVE_BACK_RUNS: usize = 256;
#[cfg(target_vendor = "apple")]
const GIVE_BACK_RUN_PAGES: usize = 1024;
#[cfg(target_vendor = "apple")]
static CALLS_SAMPLED: AtomicU64 = AtomicU64::new(0);

/// Signalled, with the page table, when a hole has been made ([`Table`]).
#[cfg(target_vendor = "apple")]
static HOLE_DONE: std::sync::Condvar = std::sync::Condvar::new();

/// The thread that gives pages back: four passes a second, more while pages are due.
#[cfg(target_vendor = "apple")]
fn give_back_loop(grace_ms: u64) {
    loop {
        std::thread::sleep(std::time::Duration::from_millis(250));
        loop {
            match give_back_due(grace_ms) {
                Pass::Idle => break,
                Pass::More => std::thread::sleep(std::time::Duration::from_millis(2)),
                Pass::Off => return,
            }
        }
    }
}

enum Addresses {
    One(usize),
    Two([usize; 2]),
    // shortcut: three or more mappings use a Vec, use shared storage if that becomes common.
    Many(Vec<usize>),
}

impl Addresses {
    fn as_slice(&self) -> &[usize] {
        match self {
            Self::One(at) => std::slice::from_ref(at),
            Self::Two(addresses) => addresses,
            Self::Many(addresses) => addresses,
        }
    }

    fn push(&mut self, at: usize) {
        match self {
            Self::One(first) => *self = Self::Two([*first, at]),
            Self::Two([first, second]) => *self = Self::Many(vec![*first, *second, at]),
            Self::Many(addresses) => addresses.push(at),
        }
    }

    /// Returns whether this was the last address.
    fn remove(&mut self, at: usize) -> bool {
        match self {
            Self::One(first) => *first == at,
            Self::Two([first, second]) => {
                if *first == at {
                    *self = Self::One(*second);
                } else if *second == at {
                    *self = Self::One(*first);
                }
                false
            }
            Self::Many(addresses) => {
                addresses.retain(|&shown| shown != at);
                addresses.is_empty()
            }
        }
    }
}

impl Physical {
    /// Numbers the first `n` pages of `pool`: freed numbers first, then new ones.
    fn number(&mut self, pool: &Arc<Pool>, n: usize) -> Vec<usize> {
        (0..n)
            .map(|index| {
                let number = self.free.pop_first().unwrap_or_else(|| {
                    self.next_page += FRAMES;
                    self.next_page - FRAMES
                });
                let pool = pool.clone();
                self.pages.insert(number, Slice { pool, index });
                number
            })
            .collect()
    }

    /// Forgets page `number`; the number is free once no view shows the page.
    fn free_number(&mut self, number: usize) {
        if let Some(slice) = self.pages.remove(&number) {
            if self.shown.contains_key(&slice.key(0)) {
                self.pinned.insert(slice.key(0), number);
            } else {
                self.free.insert(number);
            }
        }
    }
}

impl Slice {
    /// The key of page `k` of the slices from this one on in `shown`.
    fn key(&self, k: usize) -> (usize, usize) {
        (Arc::as_ptr(&self.pool) as usize, self.index + k)
    }
}

/// Where a pool's own mapping has title memory `[at, at + len)`: the address there of its first byte, if
/// physical-page views show all of it and one pool's pages in order. `None` for memory that is no pool's,
/// or that is pieces of several. For what is told to a GPU side in the pools' own addresses.
pub fn in_pool(at: usize, len: usize) -> Option<usize> {
    let physical = physical();
    let (&base, (size, first)) = physical.views.range(..=at).next_back()?;
    if at >= base + size {
        return None;
    }
    let pool = &first.pool;
    let start = first.index * PAGE + (at - base);
    // The views after the first go on where it ends, in the title's addresses and in the pool.
    let (mut shown, mut next) = (base + size, first.index * PAGE + size);
    while shown < at + len {
        let (size, slice) = physical.views.get(&shown)?;
        if !Arc::ptr_eq(&slice.pool, pool) || slice.index * PAGE != next {
            return None;
        }
        (shown, next) = (shown + size, next + size);
    }
    Some(pool.info.base + start)
}

/// Whether a physical-page view shows any of title memory `[at, at + len)`: pool-backed memory (committed
/// `XMemVirtualAlloc` memory and mapped physical pages), which the GPU backend wraps in Metal buffers. A page
/// made read-only there loses the GPU's writes into the buffers that wrap it (build 202612151500: the title's
/// GPU sync slots never advanced while a write watch held a page of the same chunk read-only).
pub fn pool_backed(at: usize, len: usize) -> bool {
    let physical = physical();
    let end = at.saturating_add(len);
    // Views do not overlap: the last one starting before `end` is the only one that can reach past `at`.
    physical.views.range(..end).next_back().is_some_and(|(&base, (size, _))| base + size > at)
}

/// [`pool_backed`] without waiting for the page table: `None` if another thread holds it (a thread making
/// its guest stack may be inside a call that holds it).
pub fn try_pool_backed(at: usize, len: usize) -> Option<bool> {
    let physical = match PHYSICAL.try_lock() {
        Ok(p) => p,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return None,
    };
    let end = at.saturating_add(len);
    Some(physical.views.range(..end).next_back().is_some_and(|(&base, (size, _))| base + size > at))
}

/// Where an address is, for a stall report's fault line ([`try_place`]).
#[cfg(target_vendor = "apple")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// Title memory a physical-page view shows: byte `offset` of pool `pool`, at `own` in the pool's own
    /// mapping (`None` for a pool without one); `stream` for the title pager's pool.
    View { pool: usize, offset: usize, own: Option<usize>, stream: bool },
    /// The pool's own mapping itself (what Metal's buffers wrap).
    Own { pool: usize, offset: usize, stream: bool },
    Neither,
}

/// Where `at` is, without waiting for a lock (`None`: one is held). A stall report asks this about the address a
/// stuck thread faulted on: a thread that holds the page table may be the stuck one.
#[cfg(target_vendor = "apple")]
pub(crate) fn try_place(at: usize) -> Option<Place> {
    fn now<T>(m: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
        match m.try_lock() {
            Ok(g) => Some(g),
            Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => None,
        }
    }
    let stream = now(&PAGER_VIEW)?.as_ref().map(|(p, _, _)| p.id);
    {
        let physical = now(&PHYSICAL)?;
        if let Some((&base, (size, slice))) = physical.views.range(..=at).next_back()
            && at < base + size
        {
            let (info, offset) = (&slice.pool.info, slice.index * PAGE + (at - base));
            let own = (info.base != 0).then_some(info.base + offset);
            return Some(Place::View { pool: info.id, offset, own, stream: stream == Some(info.id) });
        }
    }
    let pools = now(&POOLS)?;
    Some(pools.values().find(|p| p.base != 0 && (p.base..p.base + p.len).contains(&at)).map_or(Place::Neither, |p| {
        Place::Own { pool: p.id, offset: at - p.base, stream: stream == Some(p.id) }
    }))
}

/// The view of the title's pager over its whole pool, once the title has mapped it
/// ([`Observer::pager_view`]): the pool, the view's address and its length.
pub fn pager_view() -> Option<(PoolInfo, usize, usize)> {
    *PAGER_VIEW.lock().unwrap_or_else(|e| e.into_inner())
}

static PAGER_VIEW: Mutex<Option<(PoolInfo, usize, usize)>> = Mutex::new(None);

/// Asked before pages of a pool are given back to the system (`stream_give_back`): whether something
/// still keeps a byte of `[address, address + len)` of the pool's own mapping in memory, as a GPU does
/// with every buffer a command buffer in flight names. While it says yes the pages stay as they are and
/// are asked about again later. It is called with the page table locked and must not call back into
/// `xmem`.
pub fn set_give_back_veto(veto: fn(usize, usize) -> bool) {
    let _ = GIVE_BACK_VETO.set(veto);
}

static GIVE_BACK_VETO: std::sync::OnceLock<fn(usize, usize) -> bool> = std::sync::OnceLock::new();

/// Told of each hole (`stream_give_back`). `start` is called with the page table locked, as the last
/// thing before a hole is made under `[address, address + len)` of the pool's own mapping: `false` says
/// something came to cover the pages since [`set_give_back_veto`]'s answer and the hole is not made;
/// `true` that whoever would cover them from now on waits until `done`, which is called once the hole
/// is made or has failed, without the page table. One hole at a time. A GPU side needs it because a
/// buffer can be made over a page between the question and the hole: the mapping that gives the page an
/// owner is told to the observer at once, and only the mapping's caller waits for the hole.
pub fn set_give_back_hole(start: fn(usize, usize) -> bool, done: fn()) {
    let _ = GIVE_BACK_HOLE.set((start, done));
}

/// [`set_give_back_hole`]'s `start` and `done`.
type HoleCalls = (fn(usize, usize) -> bool, fn());
static GIVE_BACK_HOLE: std::sync::OnceLock<HoleCalls> = std::sync::OnceLock::new();

/// A view of at least this many bytes is asked about ([`note_pager_view`]): the pager's pool is
/// gigabytes, and the title maps single pages all the time.
#[cfg(target_vendor = "apple")]
const PAGER_VIEW_LEAST: usize = 64 << 20;

/// The title mapped physical pages at `[base, base + len)`: if that is the view its pager keeps of its
/// whole pool (the title's own words say where that is, `stream_budget::pager_view`), the observer is
/// told and [`pager_view`] answers from here on.
#[cfg(target_vendor = "apple")]
fn note_pager_view(physical: &Physical, base: usize, len: usize) {
    if len < PAGER_VIEW_LEAST || super::stream_budget::pager_view() != Some(Some((base, len))) {
        return;
    }
    let Some((size, slice)) = physical.views.get(&base) else {
        return;
    };
    if *size != len || slice.index != 0 || slice.pool.backs {
        return;
    }
    let info = slice.pool.info;
    *PAGER_VIEW.lock().unwrap_or_else(|e| e.into_inner()) = Some((info, base, len));
    // For the GPU side's share of its runs over this pool (`BAREMETAL_POOL_RUNS_IDLE=measure`).
    baremetal_core::pool_runs::set_stream_pool(Some(baremetal_core::pool_runs::StreamPool {
        pool: info.id,
        base: info.base,
        len: info.len,
        view: base,
        view_len: len,
    }));
    tracing::info!(
        pool = info.id,
        view = format_args!("{base:#x}"),
        mib = len >> 20,
        "title pager: this view shows every page of its pool, in use or not; a page is in use while another mapping shows it"
    );
    if let Some(observer) = observer() {
        observer.pager_view(&info, base, len);
    }
}

/// Every address of a title view showing a page that title memory at
/// `[at, at + len)` shows, except the page's own address: pushed to `out`
/// as (page address, other address). The GPU side's change tracking
/// (`baremetal_gpu::watch`) marks writes there too.
pub fn aliases(at: usize, len: usize, out: &mut Vec<(usize, usize)>) {
    if len == 0 {
        return;
    }
    let physical = physical();
    let end = at.saturating_add(len);
    let first = physical
        .views
        .range(..at)
        .next_back()
        .filter(|(base, (size, _))| *base + size > at);
    for (&base, (size, slice)) in first.into_iter().chain(physical.views.range(at..end)) {
        let (from, to) = (at.max(base), end.min(base + size));
        for page in (from / PAGE..to.div_ceil(PAGE)).map(|p| p * PAGE) {
            let k = (page - base) / PAGE;
            if let Some(addresses) = physical.shown.get(&slice.key(k)) {
                out.extend(
                    addresses
                        .as_slice()
                        .iter()
                        .copied()
                        .filter(|&a| a != page)
                        .map(|a| (page, a)),
                );
            }
        }
    }
}

/// The addresses of title views showing `pages` (page numbers): writes into
/// them through our own views must be reported there.
fn shown_at(pages: &[usize]) -> Vec<usize> {
    let physical = physical();
    pages
        .iter()
        .filter_map(|p| physical.pages.get(p))
        .filter_map(|slice| physical.shown.get(&slice.key(0)).map(Addresses::as_slice))
        .flatten()
        .copied()
        .collect()
}

/// Reports writes into physical pages through our own views at every title
/// view showing them (DirectStorage's page destinations).
fn report_written(shown: &[usize]) {
    for &page in shown {
        report(page, PAGE);
    }
}

fn report(at: usize, len: usize) {
    #[cfg(test)]
    tests::REPORTED.with(|r| r.borrow_mut().push(at));
    #[cfg(target_vendor = "apple")]
    baremetal_gpu::native::note_texture_write(at, len);
    #[cfg(not(target_vendor = "apple"))]
    let _ = (at, len);
}

/// Reports title bytes `[at, at + len)` that a finished file or storage read wrote. With
/// `BAREMETAL_TEXTURE_MARKS`, which knows textures by their address, at every other address that
/// shows them too: the title may read a page in through one view and sample it through another.
#[cfg(any(target_vendor = "apple", test))]
pub fn report_bytes(at: usize, len: usize) {
    report(at, len);
    #[cfg(target_vendor = "apple")]
    if !baremetal_gpu::native::texture_marks_on() {
        return;
    }
    let mut others = Vec::new();
    aliases(at, len, &mut others);
    for (page, other) in others {
        let (from, to) = (at.max(page), (at + len).min(page + PAGE));
        report(other + (from - page), to - from);
    }
}

static PHYSICAL: LazyLock<Mutex<Physical>> = LazyLock::new(|| {
    Mutex::new(Physical {
        // Page numbers are opaque to titles; 0 stays unused.
        next_page: 0x10_0000,
        ..Default::default()
    })
});

/// The page table, locked. Letting go of it waits for the hole that is being made under a page this
/// holder gave an owner (`give_back_due`), so that the owner's bytes are written after the hole.
struct Table(Option<MutexGuard<'static, Physical>>);

impl std::ops::Deref for Table {
    type Target = Physical;
    fn deref(&self) -> &Physical {
        self.0.as_deref().expect("held until dropped")
    }
}

impl std::ops::DerefMut for Table {
    fn deref_mut(&mut self) -> &mut Physical {
        self.0.as_deref_mut().expect("held until dropped")
    }
}

#[cfg(target_vendor = "apple")]
impl Drop for Table {
    fn drop(&mut self) {
        /// The longest a mapping call waits for a hole: one that has not returned by then is not
        /// coming back soon, and a title that stands still is the worse of the two outcomes.
        const LONGEST: std::time::Duration = std::time::Duration::from_secs(2);
        let Some(mut table) = self.0.take() else {
            return;
        };
        if !std::mem::take(&mut table.met_hole) {
            return;
        }
        let (hole, began) = (table.holes, std::time::Instant::now());
        while table.holes == hole && table.pager.as_ref().is_some_and(|p| p.giving.is_some()) {
            let Some(left) = LONGEST.checked_sub(began.elapsed()) else {
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| {
                    tracing::warn!(
                        "streamed memory: a page was given an owner while a hole under it had not returned after 2 s; the owner goes on, and what it writes there may be lost to the hole (said once)"
                    )
                });
                break;
            };
            table = HOLE_DONE.wait_timeout(table, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

fn physical() -> Table {
    // shortcut: fixed-address VM changes and observer updates share this lock, use range locks if
    // unrelated concurrent mappings contend. Readers must not see stale mappings after a change.
    Table(Some(PHYSICAL.lock().unwrap_or_else(|e| e.into_inner())))
}

// `BAREMETAL_TRACE_OWNERS=1` (docs/native-host.md, "Bring-up diagnostics"): who made the views,
// pools and regions that come to share pages, logged when they do (#15).

/// Whether owners are kept and conflicts logged: the switch, and always in this crate's tests.
pub(crate) fn tracing_owners() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| baremetal_core::switches::TRACE_OWNERS.on());
    cfg!(test) || *ON
}

thread_local! {
    /// The outermost public call this thread is in, for [`Owner::now`].
    static CALL: std::cell::Cell<&'static str> = const { std::cell::Cell::new("") };
}

/// Names the public call owners made on this thread come from, while it lives.
pub(crate) struct Entered(bool);

/// Whether calls are named: for owners, and for the releases `BAREMETAL_FAULT_STACK` keeps.
fn naming_calls() -> bool {
    #[cfg(target_vendor = "apple")]
    let releases = super::xmem_released::on();
    #[cfg(not(target_vendor = "apple"))]
    let releases = false;
    tracing_owners() || releases || super::xmem_moves::on()
}

/// The outermost public call this thread is in (empty outside one, or when calls are not named).
#[cfg(target_vendor = "apple")]
pub(crate) fn current_call() -> &'static str {
    CALL.with(std::cell::Cell::get)
}

/// Enters `call` (an outer call keeps its name).
pub(crate) fn enter(call: &'static str) -> Entered {
    Entered(
        naming_calls()
            && CALL.with(|c| {
                let outermost = c.get().is_empty();
                if outermost {
                    c.set(call);
                }
                outermost
            }),
    )
}

impl Drop for Entered {
    fn drop(&mut self) {
        if self.0 {
            CALL.with(|c| c.set(""));
        }
    }
}

/// Who made a view, a pool or a region.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Owner {
    call: &'static str,
    /// Order of making, over all owners.
    seq: u64,
    /// The title's return address from the host call (0 if none).
    ret: usize,
}

impl Owner {
    pub(crate) fn now() -> Owner {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        Owner {
            call: CALL.with(std::cell::Cell::get),
            seq: SEQ.fetch_add(1, Ordering::Relaxed),
            ret: title_return(),
        }
    }
}

/// Where title code called the host call this thread is in, as the bridge left it.
pub(crate) fn title_return() -> usize {
    0
}

/// One side of a conflict: `[base, base + len)` (for pages: the first number and the count),
/// what holds it and who made that.
pub(crate) struct Held {
    pub(crate) what: &'static str,
    pub(crate) owner: Option<Owner>,
    pub(crate) base: usize,
    pub(crate) len: usize,
    /// [`PoolInfo::id`], 0 for none.
    pub(crate) pool: usize,
    pub(crate) index: usize,
}

impl Held {
    fn view(owner: Option<Owner>, base: usize, len: usize, slice: &Slice) -> Held {
        Held {
            what: "view",
            owner,
            base,
            len,
            pool: slice.pool.info.id,
            index: slice.index,
        }
    }
}

impl std::fmt::Display for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} [{:#x}, +{:#x})", self.what, self.base, self.len)?;
        if self.pool != 0 {
            write!(f, " pool {} page {}", self.pool, self.index)?;
        }
        match self.owner {
            Some(o) => {
                write!(f, " made by {} #{}", if o.call.is_empty() { "?" } else { o.call }, o.seq)?;
                #[cfg(target_vendor = "apple")]
                if let Some(image) = baremetal_loader::native::seh::unwind::image_base_of(o.ret) {
                    return write!(f, " from {image:#x}+{:#x}", o.ret - image);
                }
                write!(f, " from {:#x}", o.ret)
            }
            None if self.len == 0 => Ok(()),
            None => write!(f, " made before tracing"),
        }
    }
}

#[cfg(test)]
thread_local! {
    /// The conflicts this thread logged: case, and the pools of both sides.
    pub(crate) static TRIPS: std::cell::RefCell<Vec<(&'static str, usize, usize)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// The pool of a page (tests compare pools, not addresses other tests may reuse).
#[cfg(test)]
pub(crate) fn pool_of(page: usize) -> usize {
    physical().pages[&page].pool.info.id
}

/// Logs two owners that come to share pages.
pub(crate) fn conflict(case: &'static str, first: &Held, second: &Held) {
    #[cfg(test)]
    TRIPS.with(|t| t.borrow_mut().push((case, first.pool, second.pool)));
    tracing::warn!(case, %first, %second, "BAREMETAL_TRACE_OWNERS: two owners share pages");
}

/// The first view overlapping `[base, base + len)`.
fn overlapping(physical: &Physical, base: usize, len: usize) -> Option<(usize, usize, &Slice)> {
    let end = base.saturating_add(len);
    physical
        .views
        .range(..base)
        .next_back()
        .filter(|(at, (size, _))| *at + size > base)
        .or_else(|| physical.views.range(base..end).next())
        .map(|(&at, (size, slice))| (at, *size, slice))
}

/// The page number the title rebuilds from `number` (21 bits of `number >> 4`, then
/// `<< 4`, see [`FRAMES`]) when that is another number.
fn number_kept(number: usize) -> Option<usize> {
    let kept = number & ((1 << 25) - 1);
    (kept != number).then_some(kept)
}

/// `VirtualFree` of `region` (`case` says how): logs the first view still in it.
#[cfg(target_vendor = "apple")]
pub(crate) fn freeing(case: &'static str, region: &Held) {
    let physical = physical();
    if let Some((at, size, slice)) = overlapping(&physical, region.base, region.len) {
        let view = Held::view(physical.owners.get(&at).copied(), at, size, slice);
        conflict(case, region, &view);
    }
}

/// A title mapping of `slice` at `[base, base + len)` outside every region `VirtualAlloc` or
/// `XMemVirtualAlloc` made: logs it and the nearest region below.
fn check_region(base: usize, len: usize, slice: &Slice) {
    #[cfg(target_vendor = "apple")]
    if tracing_owners()
        && let Err(near) = crate::host_posix::region_of(base, len)
    {
        let view = Held::view(Some(Owner::now()), base, len, slice);
        conflict("a mapping outside every region", &view, &near);
    }
    #[cfg(not(target_vendor = "apple"))]
    let _ = (base, len, slice);
}

/// Whether title pages may be mapped over `[base, base + len)`: a range in one region
/// `VirtualAlloc` or `XMemVirtualAlloc` made, or whose pages are each a view of ours or free.
/// macOS maps with `VM_FLAGS_OVERWRITE`, so anything else there (the host's heap, a library, a
/// thread's stack) would be replaced without a word; such a mapping is refused, logged once.
fn may_map(physical: &Physical, base: usize, len: usize) -> bool {
    #[cfg(target_vendor = "apple")]
    {
        static LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if crate::host_posix::region_of(base, len).is_ok() {
            return true;
        }
        let ours = |at: usize| {
            view_at(physical, at).is_some()
                || mem::next_region(at).is_none_or(|r| r.base >= at + PAGE)
        };
        if (base..base.saturating_add(len)).step_by(PAGE).all(ours) {
            // The free pages are claimed with the kernel before the mapping overwrites them: between the look
            // above and the mapping, another thread may have been given them (a thread's stack, a heap block),
            // and the mapping would replace that without a word. A fixed reservation fails instead.
            let free: Vec<usize> = (base..base.saturating_add(len))
                .step_by(PAGE)
                .filter(|&at| view_at(physical, at).is_none())
                .collect();
            let mut claimed = Vec::new();
            for &at in &free {
                // SAFETY: fresh address space at a fixed address, which fails if anything is there.
                if unsafe { mem::reserve(Some(at), PAGE) }.is_err() {
                    for &mine in &claimed {
                        // SAFETY: the reservation just made.
                        let _ = unsafe { mem::release(mine as *mut u8, PAGE) };
                    }
                    let there = mem::query(at).map(|r| format!("{:#x}+{:#x}", r.base, r.len));
                    tracing::error!(
                        address = format_args!("{at:#x}"),
                        there = there.as_deref().unwrap_or("-"),
                        "refused to map physical pages: a page that was free when looked at was taken before the mapping"
                    );
                    return false;
                }
                claimed.push(at);
            }
            return true;
        }
        if !LOGGED.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                address = format_args!("{base:#x}"),
                len,
                "refused to map physical pages over memory that is not the title's (logged once)"
            );
        }
        false
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        // Windows maps only into a placeholder, and fails anywhere else.
        let _ = (physical, base, len);
        true
    }
}

/// `count` is in and out (pages wanted, pages given); all or nothing here.
pub extern "system" fn XMemAllocatePhysicalPages(
    flags: u64,
    count: *mut usize,
    pages: *mut usize,
) -> i32 {
    crate::footprint::milestone("first physical pages");
    if count.is_null() || pages.is_null() {
        return 0;
    }
    let _call = enter("XMemAllocatePhysicalPages");
    // SAFETY: checked non-null.
    let n = unsafe { *count };
    let Some(size) = n.checked_mul(PAGE).filter(|&s| s > 0) else {
        return 0;
    };
    let pool = match Pool::new(size) {
        Ok(pool) => Arc::new(pool),
        Err(error) => {
            tracing::warn!(n, %error, "XMemAllocatePhysicalPages failed");
            // SAFETY: checked non-null.
            unsafe { count.write(0) };
            return 0;
        }
    };
    tracing::debug!(
        n,
        flags = format_args!("{flags:#x}"),
        "XMemAllocatePhysicalPages"
    );
    let mut physical = physical();
    let numbers = physical.number(&pool, n);
    if tracing_owners()
        && let Some((index, number, kept)) = numbers
            .iter()
            .enumerate()
            .find_map(|(i, &number)| number_kept(number).map(|kept| (i, number, kept)))
    {
        let new = Held {
            what: "page numbers",
            owner: pool.owner,
            base: number,
            len: n - index,
            pool: pool.info.id,
            index,
        };
        let old = physical.pages.get(&kept);
        let old = Held {
            what: "the page number kept",
            owner: old.and_then(|s| s.pool.owner),
            base: kept,
            len: 1,
            pool: old.map_or(0, |s| s.pool.info.id),
            index: old.map_or(0, |s| s.index),
        };
        conflict("a page number past 25 bits", &new, &old);
    }
    // SAFETY: the title passes room for `n` page numbers.
    unsafe { pages.copy_from_nonoverlapping(numbers.as_ptr(), n) };
    1
}

/// How many of `pages` are no allocated page (diagnostics: a DirectStorage
/// destination that could not be written).
pub fn unknown_pages(pages: &[usize]) -> usize {
    let physical = physical();
    pages
        .iter()
        .filter(|p| !physical.pages.contains_key(p))
        .count()
}

/// Pages still mapped stay readable through their views until unmapped, and their numbers
/// are given again only then.
pub extern "system" fn XMemFreePhysicalPages(n: usize, pages: *const usize) -> i32 {
    if pages.is_null() {
        return 0;
    }
    let mut physical = physical();
    for i in 0..n {
        // SAFETY: the title passes `n` page numbers.
        physical.free_number(unsafe { *pages.add(i) });
    }
    1
}

/// Backs the reserved `[base, base + len)` (a multiple of the page size) with
/// a pool of its own, as committed `XMemVirtualAlloc` memory is on the
/// console: physical pages the GPU reaches, here through the pool table.
/// macOS: the GPU backend resolves title addresses by pool only.
pub(super) fn back_with_pool(base: usize, len: usize) -> bool {
    #[cfg_attr(not(target_vendor = "apple"), allow(unused_mut))]
    let Ok(mut pool) = Pool::new(len) else {
        return false;
    };
    #[cfg(target_vendor = "apple")]
    {
        pool.backs = true;
    }
    let slice = Slice {
        pool: Arc::new(pool),
        index: 0,
    };
    map(&mut physical(), base, len, slice)
}

/// Gives back what [`back_with_pool`] mapped, before the range is released.
pub(super) fn release_pool_backing(base: usize, len: usize) {
    unmap(&mut physical(), base, len);
}

/// Sub-ranges of `[base, end)` (both multiples of `PAGE`) where no physical-page
/// view is mapped yet.
pub(super) fn unbacked_ranges(base: usize, end: usize) -> Vec<(usize, usize)> {
    let physical = physical();
    let mut gaps = Vec::new();
    let mut cur = base;
    let first = physical
        .views
        .range(..base)
        .next_back()
        .filter(|(at, (size, _))| *at + size > base);
    for (&at, &(size, _)) in first.into_iter().chain(physical.views.range(base..end)) {
        if cur < at {
            gaps.push((cur, at.min(end)));
        }
        cur = cur.max(at + size);
        if cur >= end {
            return gaps;
        }
    }
    if cur < end {
        gaps.push((cur, end));
    }
    gaps
}

/// Bytes of decommitted pool pages so far: given to the system to zero and take back, left alone
/// because never written, zeroed by writing (`mem::Zeroed`).
#[cfg(target_vendor = "apple")]
static DECOMMIT_ZEROED: [AtomicU64; 3] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];

/// [`DECOMMIT_ZEROED`]: dropped, untouched, written.
#[cfg(target_vendor = "apple")]
pub fn decommit_zeroed() -> (u64, u64, u64) {
    let get = |i: usize| DECOMMIT_ZEROED[i].load(Ordering::Relaxed);
    (get(0), get(1), get(2))
}

/// `VirtualFree(MEM_DECOMMIT)` of `[base, base + len)`: the physical-page views there stay, so the
/// GPU's pool table and the aliases keep showing what the title address shows, and are made no
/// access; the rest of the range is decommitted. Decommitting over the views put anonymous pages
/// in their place while the pool stayed in the books (issue #15).
///
/// Windows only promises that a page committed again reads zeros. A page is zeroed only if it is
/// `XMemVirtualAlloc`'s pool backing and no other address shows it, so only this address could
/// read it again. Other pages keep their bytes: a page shown elsewhere (aliases, `map_alias`) is
/// still read there, and pages `XMemAllocatePhysicalPages` made outlive their mappings, since
/// the title may map them again. Guess: the console keeps those pages' contents too; what it does
/// is unknown, and `BAREMETAL_TRACE_OWNERS` names such a decommit.
/// Whether `[base, base + len)` reaches a live guest stack, which a call on the title's behalf must never map
/// over, decommit or release: logged (the first few, then each power of two) and refused.
pub(crate) fn refuse_over_stack(what: &str, base: usize, len: usize) -> bool {
    #[cfg(target_vendor = "apple")]
    if let Some(stack) = baremetal_loader::native::teb::stack_overlapping(base, len) {
        static SEEN: AtomicU64 = AtomicU64::new(0);
        let n = SEEN.fetch_add(1, Ordering::Relaxed) + 1;
        if n <= 8 || n.is_power_of_two() {
            tracing::error!(
                "refused {what} over {base:#x}+{len:#x}: it reaches {stack} ({n} refused so far)"
            );
        }
        return true;
    }
    let _ = (what, base, len);
    false
}

#[cfg(target_vendor = "apple")]
pub(crate) fn decommit(base: usize, len: usize) -> bool {
    if refuse_over_stack("a decommit", base, len) {
        return false;
    }
    let decommit = |at: usize, len| {
        // SAFETY: the title decommits inside its own reservation.
        len == 0 || unsafe { mem::decommit(at as *mut u8, len) }.is_ok()
    };
    let physical = physical();
    let end = base + len;
    let first = physical
        .views
        .range(..base)
        .next_back()
        .filter(|(at, (size, _))| *at + size > base);
    let (mut done, mut ok) = (base, true);
    for (&at, (size, slice)) in first.into_iter().chain(physical.views.range(base..end)) {
        let (from, to) = (at.max(base), (at + size).min(end));
        ok &= decommit(done, from - done);
        done = to;
        // SAFETY: a view in the title's own reservation, which it gives up.
        if unsafe { mem::protect(from as *mut u8, to - from, Protect::READ_WRITE) }.is_err() {
            ok = false;
            continue;
        }
        // The pages to zero, as runs: the host drops whole runs instead of writing them where it can
        // (`mem::zero_range`). Writing zeros put every page of a decommitted range in the footprint, also
        // pages the title never used, and kept it there: memory a title gives back has to leave the footprint.
        let mut run: Option<(usize, usize)> = None;
        let zero = |run: (usize, usize)| {
            // SAFETY: read-write just above, inside the view.
            let z = unsafe { mem::zero_range(run.0 as *mut u8, run.1 - run.0) };
            DECOMMIT_ZEROED[0].fetch_add(z.dropped as u64, Ordering::Relaxed);
            DECOMMIT_ZEROED[1].fetch_add(z.untouched as u64, Ordering::Relaxed);
            DECOMMIT_ZEROED[2].fetch_add(z.written as u64, Ordering::Relaxed);
        };
        for k in (from - at) / PAGE..(to - at).div_ceil(PAGE) {
            let alone = |a: &Addresses| a.as_slice().len() == 1;
            if slice.pool.backs && physical.shown.get(&slice.key(k)).is_some_and(alone) {
                let (a, b) = ((at + k * PAGE).max(from), (at + (k + 1) * PAGE).min(to));
                run = match run {
                    Some((start, end)) if end == a => Some((start, b)),
                    Some(done) => {
                        zero(done);
                        Some((a, b))
                    }
                    None => Some((a, b)),
                };
            }
        }
        if let Some(done) = run {
            zero(done);
        }
        // SAFETY: as above.
        ok &= unsafe { mem::protect(from as *mut u8, to - from, Protect::NO_ACCESS) }.is_ok();
    }
    ok && decommit(done, end - done)
}

/// Zeroes `[at, at + len)`: the title's own 4 KiB pages in a host page that a decommit covers only in part. The
/// host page stays committed and keeps its protection, since the rest of it may be live (a heap block next to the
/// one the title gave back); a decommit used to give the whole host page back and zero it. In a view of physical
/// pages the bytes are zeroed only if `XMemVirtualAlloc`'s pool backs the page and no other address shows it, as
/// [`decommit`] does; elsewhere only if the memory is writable now (a page never committed has nothing to zero).
#[cfg(target_vendor = "apple")]
pub(crate) fn zero_title_pages(at: usize, len: usize) -> bool {
    if len == 0 {
        return true;
    }
    if refuse_over_stack("a decommit", at, len) {
        return false;
    }
    let physical = physical();
    let view = physical.views.range(..=at).next_back().filter(|(base, (size, _))| *base + size > at);
    if let Some((&base, (_, slice))) = view {
        let alone = |a: &Addresses| a.as_slice().len() == 1;
        if !(slice.pool.backs && physical.shown.get(&slice.key((at - base) / PAGE)).is_some_and(alone)) {
            return true;
        }
    }
    let writable = mem::query(at).is_some_and(|r| {
        r.protect.0 & Protect::READ_WRITE.0 == Protect::READ_WRITE.0 && r.base + r.len >= at + len
    });
    if writable {
        // SAFETY: the title's own pages, mapped read-write, which it gives up.
        unsafe { std::ptr::write_bytes(at as *mut u8, 0, len) };
        DECOMMIT_ZEROED[2].fetch_add(len as u64, Ordering::Relaxed);
    }
    true
}

/// What the page table says of a byte of a pool's own mapping, for a fault report (`fault_scan`).
#[cfg(target_vendor = "apple")]
pub(crate) struct PoolByte {
    /// The pool's id and the byte's offset in it.
    pub pool: usize,
    pub offset: usize,
    /// The title addresses that show the byte; `None` if the page table was busy.
    pub shown: Option<Vec<usize>>,
    /// Whether a buffer of the GPU's covers the byte's page; `None` if no GPU side says.
    pub gpu_buffer: Option<bool>,
}

/// The page table for a fault report: read-only, and not waited for long. A thread that faults in title code
/// holds no host lock, but another thread may be in a long mapping call.
#[cfg(target_vendor = "apple")]
fn physical_soon() -> Option<MutexGuard<'static, Physical>> {
    for _ in 0..200 {
        match PHYSICAL.try_lock() {
            Ok(guard) => return Some(guard),
            Err(std::sync::TryLockError::Poisoned(e)) => return Some(e.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => std::thread::sleep(std::time::Duration::from_millis(1)),
        }
    }
    None
}

/// [`PoolByte`] for each of `addresses` (`None` for one in no pool's own mapping), with one look at the page table.
#[cfg(target_vendor = "apple")]
pub(crate) fn pool_bytes(addresses: &[usize]) -> Vec<Option<PoolByte>> {
    let pools = pools();
    let table = physical_soon();
    // The key of each pool in `shown`, from the views and pages that name it.
    let keys: HashMap<usize, usize> = table.as_ref().map_or_else(HashMap::new, |t| {
        t.views
            .values()
            .map(|(_, slice)| slice)
            .chain(t.pages.values())
            .map(|slice| (slice.pool.info.id, Arc::as_ptr(&slice.pool) as usize))
            .collect()
    });
    addresses
        .iter()
        .map(|&at| {
            let pool = pools.iter().find(|p| p.base != 0 && (p.base..p.base + p.len).contains(&at))?;
            let offset = at - pool.base;
            let shown = table.as_ref().map(|t| {
                keys.get(&pool.id)
                    .and_then(|&key| t.shown.get(&(key, offset / PAGE)))
                    .map_or_else(Vec::new, |a| a.as_slice().iter().map(|page| page + offset % PAGE).collect())
            });
            let gpu_buffer = GIVE_BACK_VETO.get().map(|veto| veto(at & !7, 8));
            Some(PoolByte { pool: pool.id, offset, shown, gpu_buffer })
        })
        .collect()
}

/// The parts of `regions` (base, length) that no view of physical pages covers, for a fault report; all of them
/// if the page table is busy (a pool's pages are then searched twice, which costs time only).
#[cfg(target_vendor = "apple")]
pub(crate) fn not_views(regions: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let Some(table) = physical_soon() else { return regions.to_vec() };
    let mut out = Vec::new();
    for &(base, len) in regions {
        let end = base + len;
        let mut at = base;
        let first = table.views.range(..base).next_back().filter(|(v, (size, _))| *v + size > base);
        for (&view, &(size, _)) in first.into_iter().chain(table.views.range(base..end)) {
            if at < view {
                out.push((at, view.min(end) - at));
            }
            at = at.max(view + size);
            if at >= end {
                break;
            }
        }
        if at < end {
            out.push((at, end - at));
        }
    }
    out
}

/// The pool a physical-page view shows at `at`, if any (its id: a new pool never has an old one's).
#[cfg(test)]
pub(crate) fn pool_shown_at(at: usize) -> Option<usize> {
    let physical = physical();
    let (&base, (len, slice)) = physical.views.range(..=at).next_back()?;
    (at < base + len).then_some(slice.pool.info.id)
}

/// Consecutive slices of one pool, committed and writable: through the
/// pool's own mapping of all of it, or a view of their own if the host would
/// not map all of it.
struct View {
    window: Window,
    len: usize,
    /// Keeps the pool, and with it the mapping, while this lives.
    _pool: Arc<Pool>,
}

impl View {
    /// `n` slices from `slice` on.
    fn map(slice: &Slice, n: usize) -> Option<View> {
        let (offset, len) = (slice.index * PAGE, n * PAGE);
        let pool = slice.pool.clone();
        let window = pool.pool.window(offset, len).ok()?;
        let view = View {
            window,
            len,
            _pool: pool,
        };
        commit(view.at(), len).then_some(view)
    }

    fn at(&self) -> usize {
        self.window.as_mut_ptr() as usize
    }

    fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: the view holds `len` committed read-write bytes, ours
        // alone while `self` lives (other views of the slices only alias
        // them, as the console's do).
        unsafe { std::slice::from_raw_parts_mut(self.at() as *mut u8, self.len) }
    }
}

/// The pages behind bytes `[offset, offset + len)` of `pages` (64 KiB
/// each), as runs of consecutive slices of one pool: each run's first
/// slice and its length in pages. One look at the page table, which the
/// title's own mapping calls share with every DirectStorage worker. `None`
/// if a page is unknown or `pages` ends early.
fn runs(pages: &[usize], offset: usize, len: usize) -> Option<Vec<(Slice, usize)>> {
    let end = offset.checked_add(len)?;
    let pages = pages.get(offset / PAGE..end.div_ceil(PAGE))?;
    #[cfg_attr(not(target_vendor = "apple"), allow(unused_mut))]
    let mut physical = physical();
    let mut runs: Vec<(Slice, usize)> = Vec::new();
    for page in pages {
        let slice = physical.pages.get(page)?;
        match runs.last_mut() {
            Some((first, n))
                if Arc::ptr_eq(&first.pool, &slice.pool) && slice.index == first.index + *n =>
            {
                *n += 1;
            }
            _ => runs.push((slice.clone(), 1)),
        }
    }
    // A read the title pointed at pages its pager took from the free ones may land before the
    // pages are mapped: they are not to be given back (`stream_give_back`).
    #[cfg(target_vendor = "apple")]
    if let Some(pager) = physical.pager.as_mut() {
        let mut met = false;
        for (slice, n) in &runs {
            if Arc::ptr_eq(&pager.pool, &slice.pool) {
                met |= pager.taken(slice.index, *n);
            }
        }
        physical.met_hole |= met;
    }
    Some(runs)
}

/// Copies `data` into physical pages, from `offset` bytes into the first,
/// whether or not they are mapped anywhere (DirectStorage destinations).
/// Through each pool's own mapping ([`View`]), one run of consecutive
/// pages at a time. False if a page is unknown or the host fails.
pub fn write_physical(pages: &[usize], offset: usize, data: &[u8]) -> bool {
    let Some(runs) = runs(pages, offset, data.len()) else {
        return false;
    };
    let (mut within, mut done) = (offset % PAGE, 0);
    for (slice, n) in &runs {
        let Some(mut view) = View::map(slice, *n) else {
            return false;
        };
        let k = (n * PAGE - within).min(data.len() - done);
        view.bytes()[within..within + k].copy_from_slice(&data[done..done + k]);
        (within, done) = (0, done + k);
    }
    // Where the pages show once written (see `PageWindow`).
    report_written(&shown_at(
        pages
            .get(offset / PAGE..(offset + data.len()).div_ceil(PAGE))
            .unwrap_or(&[]),
    ));
    true
}

/// Bytes `[offset, offset + len)` of physical pages, writable in place
/// until dropped: DirectStorage decodes into it instead of a buffer it
/// would then copy.
pub struct PageWindow {
    view: View,
    within: usize,
    len: usize,
    /// The pages (page numbers) the bytes reach: the title views showing
    /// them when the window is done are told. Looked up then, not when the
    /// window opens: a decode takes milliseconds, and the title may map a
    /// page at another address meanwhile (its GPU heap); a copy that took
    /// the page there before the bytes landed would never hear of them. An
    /// address that stops showing a page meanwhile was told by the unmap.
    pages: Vec<usize>,
}

impl Drop for PageWindow {
    fn drop(&mut self) {
        report_written(&shown_at(&self.pages));
    }
}

impl PageWindow {
    pub fn bytes(&mut self) -> &mut [u8] {
        let (within, len) = (self.within, self.len);
        &mut self.view.bytes()[within..within + len]
    }
}

/// A window on bytes `[offset, offset + len)` of `pages` when they are
/// consecutive pages of one allocation (how titles usually hand them out);
/// `None` otherwise (pages of several allocations, out of order, or
/// unknown, or a host failure), which `write_physical` then handles or
/// reports.
pub fn page_window(pages: &[usize], offset: usize, len: usize) -> Option<PageWindow> {
    let runs = runs(pages, offset, len)?;
    let [(slice, n)] = runs.as_slice() else {
        return None;
    };
    Some(PageWindow {
        view: View::map(slice, *n)?,
        within: offset % PAGE,
        len,
        pages: pages
            .get(offset / PAGE..(offset + len).div_ceil(PAGE))
            .unwrap_or(&[])
            .to_vec(),
    })
}

/// Maps `n` pages at `address`, in place of what is mapped there; null
/// `pages` unmaps. Returns `address`, or null if a page or the host fails.
pub extern "system" fn XMemMapPhysicalPages(
    address: *mut c_void,
    n: usize,
    pages: *const usize,
) -> *mut c_void {
    let _call = enter("XMemMapPhysicalPages");
    let base = address as usize;
    // A title reserves 64 KiB pages on 64 KiB boundaries (Windows insists).
    if !base.is_multiple_of(PAGE) {
        return std::ptr::null_mut();
    }
    let mut physical = physical();
    if !pages.is_null() {
        // SAFETY: the title passes `n` page numbers.
        let pages = unsafe { std::slice::from_raw_parts(pages, n) };
        if pages.iter().zip((base..).step_by(PAGE)).all(|(page, at)| {
            physical
                .pages
                .get(page)
                .is_some_and(|slice| shows(&physical, at, slice))
        }) {
            return address;
        }
        if !may_map(&physical, base, n * PAGE) {
            return std::ptr::null_mut();
        }
    }
    let mut gone = Gone::new();
    cut_views(&mut physical, base, n * PAGE, &mut gone);
    if pages.is_null() {
        return address;
    }
    // SAFETY: the title passes `n` page numbers.
    let pages = unsafe { std::slice::from_raw_parts(pages, n) };
    let mut i = 0;
    while i < n {
        let Some(first) = physical.pages.get(&pages[i]).cloned() else {
            tracing::warn!(page = pages[i], "XMemMapPhysicalPages: unknown page");
            return std::ptr::null_mut();
        };
        // One view per run of consecutive slices of one pool.
        let run = 1 + pages[i + 1..]
            .iter()
            .zip(1..)
            .take_while(|&(page, k)| {
                physical.pages.get(page).is_some_and(|s| {
                    Arc::ptr_eq(&s.pool, &first.pool) && s.index == first.index + k
                })
            })
            .count();
        check_region(base + i * PAGE, run * PAGE, &first);
        if !map(&mut physical, base + i * PAGE, run * PAGE, first) {
            return std::ptr::null_mut();
        }
        gone.replaced(base + i * PAGE, run * PAGE);
        i += run;
    }
    #[cfg(target_vendor = "apple")]
    note_pager_view(&physical, base, n * PAGE);
    address
}

/// One page at each address; null `pages`, or a page number 0, unmaps
/// (the title passes 0 for addresses to clear).
pub extern "system" fn XMemMapPhysicalPagesScatter(
    addresses: *const *mut c_void,
    n: usize,
    pages: *const usize,
) -> i32 {
    if addresses.is_null() {
        return 0;
    }
    let _call = enter("XMemMapPhysicalPagesScatter");
    let mut i = 0;
    while i < n {
        // SAFETY: the title passes `n` addresses and, unless null, `n` page numbers.
        let (address, page) = unsafe {
            (
                *addresses.add(i),
                if pages.is_null() || *pages.add(i) == 0 {
                    std::ptr::null()
                } else {
                    pages.add(i)
                },
            )
        };
        // shortcut: keep Windows scatter views separate, batch if the destination is known to
        // be one placeholder. Even contiguous addresses can be separate placeholders today.
        #[cfg(target_vendor = "apple")]
        if !address.is_null()
            && (address as usize).is_multiple_of(PAGE)
            && !page.is_null()
            && i + 1 < n
        {
            // SAFETY: both lists have `n - i` entries remaining.
            let (destinations, numbers) = unsafe {
                (
                    std::slice::from_raw_parts(addresses.add(i), n - i),
                    std::slice::from_raw_parts(page, n - i),
                )
            };
            if let Some((run, mapped)) = map_fresh_scatter(destinations, numbers) {
                if !mapped {
                    return 0;
                }
                i += run;
                continue;
            }
        }
        if XMemMapPhysicalPages(address, 1, page).is_null() {
            return 0;
        }
        i += 1;
    }
    1
}

/// Maps consecutive, previously unbacked scatter destinations with one Mach call.
#[cfg(target_vendor = "apple")]
fn map_fresh_scatter(addresses: &[*mut c_void], pages: &[usize]) -> Option<(usize, bool)> {
    let base = addresses[0] as usize;
    // shortcut: replacements and clears stay page by page, batch them if we can preserve
    // unchanged protection and the scatter call's ordered partial results on failure.
    // Pages are told apart by their slices: freed numbers come back in any order.
    if base.checked_add(PAGE) != Some(addresses[1] as usize) {
        return None;
    }
    let mut physical = physical();
    if view_at(&physical, base).is_some() {
        return None;
    }
    let next_view = physical
        .views
        .range(base..)
        .next()
        .map_or(usize::MAX, |(&at, _)| at);
    let first = physical.pages.get(&pages[0])?;
    let run = 1 + addresses[1..]
        .iter()
        .zip(&pages[1..])
        .zip(1..)
        .take_while(|&((&at, page), k)| {
            let at = at as usize;
            base.checked_add(k * PAGE) == Some(at)
                && at.checked_add(PAGE).is_some_and(|end| end <= next_view)
                && *page != 0
                && physical.pages.get(page).is_some_and(|s| {
                    Arc::ptr_eq(&s.pool, &first.pool) && s.index == first.index + k
                })
        })
        .count();
    if run < 2 {
        return None;
    }
    // Keep reading one entry at a time if the operation itself replaces either input list.
    let end = base.checked_add(run * PAGE)?;
    let inputs = [addresses.as_ptr() as usize, pages.as_ptr() as usize];
    if inputs
        .into_iter()
        .any(|start| start < end && base < start + std::mem::size_of_val(pages))
    {
        return None;
    }
    // A refused run (a page not the title's, or two reservations) batches its longest accepted
    // prefix, as page by page would map it; a prefix under 2 goes page by page (#528).
    // Every prefix of an accepted range is accepted, so a binary search finds it.
    let mut run = run;
    if !may_map(&physical, base, run * PAGE) {
        let (mut accepted, mut refused) = (0, run);
        while refused - accepted > 1 {
            let mid = (accepted + refused) / 2;
            if may_map(&physical, base, mid * PAGE) {
                accepted = mid;
            } else {
                refused = mid;
            }
        }
        if accepted < 2 {
            return None;
        }
        run = accepted;
    }
    let first = first.clone();
    let slice_at = |k| Slice {
        pool: first.pool.clone(),
        index: first.index + k,
    };
    check_region(base, run * PAGE, &first);
    // If the host rejects the run, retry one page at a time so a failing scatter keeps
    // its successful prefix. Each destination retains its own view and observer events.
    if host_map(base, run * PAGE, &first).is_err() {
        let mapped = (0..run).all(|k| map(&mut physical, base + k * PAGE, PAGE, slice_at(k)));
        return Some((run, mapped));
    }
    for k in 0..run {
        finish_map(&mut physical, base + k * PAGE, PAGE, slice_at(k));
    }
    Some((run, true))
}

/// Maps the physical pages shown at `[from, from + len)` at `to` as well,
/// in place of what `to` shows; `from` 0 unmaps. The GPU's page-mapping
/// copies (`baremetal_gpu`, queue `CopyPageMappingsBatchX`): the
/// title maps pages into a pool view, then has the GPU map them into its tiled
/// heap. Page by page; false if a source page is not mapped physical memory.
pub fn map_alias(to: u64, from: u64, len: u64) -> bool {
    let _call = enter("map_alias");
    let (to, from, len) = (to as usize, from as usize, len as usize);
    let mut physical = physical();
    if from != 0
        && (0..len).step_by(PAGE).all(|k| {
            slice_at(&physical, from + k).is_some_and(|slice| shows(&physical, to + k, &slice))
        })
    {
        return true;
    }
    if from != 0 && !may_map(&physical, to, len) {
        return false;
    }
    let mut gone = Gone::new();
    cut_views(&mut physical, to, len, &mut gone);
    if from == 0 {
        return true;
    }
    // `BAREMETAL_MAP_FAST`: consecutive pages of one pool go in one call. Not where the two ranges
    // meet: there a mapping can change what a later source page shows.
    let mut in_runs = gone.fast && (to.saturating_add(len) <= from || from.saturating_add(len) <= to);
    let mut k = 0;
    while k < len {
        let Some(slice) = slice_at(&physical, from + k) else {
            return false;
        };
        let run = if in_runs { run_from(&physical, &slice, from + k, len - k) } else { PAGE };
        if run > PAGE {
            // The kernel replaces all of the run or none of it; refused, the pages go one by one, so
            // that a failing call keeps the pages before the failing one.
            in_runs = !refuse_over_stack("mapping physical pages", to + k, run)
                && host_map(to + k, run, &slice).is_ok();
            if in_runs {
                gone.replaced(to + k, run);
                // Each page keeps a view and observer events of its own.
                for n in 0..run / PAGE {
                    let page = Slice { pool: slice.pool.clone(), index: slice.index + n };
                    check_region(to + k + n * PAGE, PAGE, &page);
                    finish_map(&mut physical, to + k + n * PAGE, PAGE, page);
                }
                k += run;
            }
            continue;
        }
        check_region(to + k, PAGE, &slice);
        if !map(&mut physical, to + k, PAGE, slice) {
            return false;
        }
        gone.replaced(to + k, PAGE);
        k += PAGE;
    }
    true
}

/// How many bytes from `at` on, `len` at most, show `first` and the slices after it.
fn run_from(physical: &Physical, first: &Slice, at: usize, len: usize) -> usize {
    let next = |n: usize| {
        view_at(physical, at + n * PAGE)
            .is_some_and(|(index, s)| index == first.index + n && Arc::ptr_eq(&s.pool, &first.pool))
    };
    PAGE * (1 + (1..len.div_ceil(PAGE)).take_while(|&n| next(n)).count())
}

/// The page a title view shows at `at`, if any.
fn slice_at(physical: &Physical, at: usize) -> Option<Slice> {
    let (index, s) = view_at(physical, at)?;
    Some(Slice {
        index,
        pool: s.pool.clone(),
    })
}

fn view_at(physical: &Physical, at: usize) -> Option<(usize, &Slice)> {
    physical
        .views
        .range(..=at)
        .next_back()
        .filter(|(base, (size, _))| at < *base + size)
        .map(|(base, (_, s))| (s.index + (at - base) / PAGE, s))
}

/// Whether a title view shows `slice` at `at` already. Mapping it there
/// again would change nothing, and would cost an unmap and a map, which
/// under Wine each hold the process's one virtual-memory lock across a
/// wineserver request: every page fault and protection change on other
/// threads waits for them (#50).
fn shows(physical: &Physical, at: usize, slice: &Slice) -> bool {
    view_at(physical, at)
        .is_some_and(|(index, s)| index == slice.index && Arc::ptr_eq(&s.pool, &slice.pool))
}

/// Records `slice` and the slices after it as the view at `[base, base + len)`
/// and where each page shows.
fn record(physical: &mut Physical, base: usize, len: usize, slice: Slice) {
    if tracing_owners() {
        let owner = Owner::now();
        if let Some((at, size, other)) = overlapping(physical, base, len) {
            let old = Held::view(physical.owners.get(&at).copied(), at, size, other);
            conflict("a view over another", &Held::view(Some(owner), base, len, &slice), &old);
        }
        physical.owners.insert(base, owner);
    }
    #[cfg(target_vendor = "apple")]
    if let Some(pager) = physical.pager.as_mut()
        && Arc::ptr_eq(&pager.pool, &slice.pool)
        && !pager.in_view(base)
    {
        // The pager handed these out again.
        if pager.taken(slice.index, len / PAGE) {
            physical.met_hole = true;
        }
    }
    let moves = super::xmem_moves::on();
    for k in 0..len / PAGE {
        let at = base + k * PAGE;
        match physical.shown.entry(slice.key(k)) {
            Entry::Vacant(entry) => {
                entry.insert(Addresses::One(at));
                if moves {
                    super::xmem_moves::came(moved_page(&slice, k), at, &[], current_call());
                }
            }
            Entry::Occupied(mut entry) => {
                let shown = entry.get_mut();
                shown.push(at);
                if moves {
                    let others: Vec<usize> = shown
                        .as_slice()
                        .iter()
                        .copied()
                        .filter(|&a| a != at)
                        .collect();
                    super::xmem_moves::came(moved_page(&slice, k), at, &others, current_call());
                }
            }
        }
    }
    physical.views.insert(base, (len, slice));
}

/// The physical page that shows at title address `at` now, as `BAREMETAL_TRACE_PAGE_MOVES` names it; `None`
/// where no physical-page view shows it.
pub(super) fn page_under(at: usize) -> Option<super::xmem_moves::Page> {
    let physical = physical();
    let (&base, (size, slice)) = physical.views.range(..=at).next_back()?;
    (at < base + size).then(|| moved_page(slice, (at - base) / PAGE))
}

/// Page `k` of the slices from `slice` on, as `BAREMETAL_TRACE_PAGE_MOVES` names it.
fn moved_page(slice: &Slice, k: usize) -> super::xmem_moves::Page {
    super::xmem_moves::Page {
        key: slice.key(k),
        pool: slice.pool.info.id,
        index: slice.index + k,
        pool_at: slice.pool.info.base + (slice.index + k) * PAGE,
    }
}

/// Maps `slice` and the slices after it over `[base, base + len)`, which
/// must lie in the title's reservation (on Windows, one placeholder).
fn map(physical: &mut Physical, base: usize, len: usize, slice: Slice) -> bool {
    if refuse_over_stack("mapping physical pages", base, len) {
        return false;
    }
    if let Err(error) = host_map(base, len, &slice) {
        tracing::warn!(
            address = format_args!("{base:#x}"),
            len,
            %error,
            "mapping physical pages failed (not a placeholder?)"
        );
        return false;
    }
    if !commit(base, len) {
        // SAFETY: the view just mapped, back to a placeholder.
        let _ = unsafe { mem::unmap_over(base as *mut u8, len) };
        return false;
    }
    finish_map(physical, base, len, slice);
    true
}

fn host_map(base: usize, len: usize, slice: &Slice) -> std::io::Result<()> {
    #[cfg(test)]
    tests::MAPS.with(|m| m.set(m.get() + 1));
    // SAFETY: the title's own reservation; the range is its to give.
    unsafe {
        slice
            .pool
            .pool
            .map_over(slice.index * PAGE, len, base, Protect::READ_WRITE)
    }
}

fn finish_map(physical: &mut Physical, base: usize, len: usize, slice: Slice) {
    if let Some(observer) = observer() {
        observer.mapped(base, len, &slice.pool.info, slice.index * PAGE);
    }
    record(physical, base, len, slice);
}

/// Commits the pool pages a view shows (once per page, whichever view).
/// Only a Windows host that was asked for reserved pages needs it.
fn commit(base: usize, len: usize) -> bool {
    {
        let _ = (base, len);
        true
    }
}

/// Views cut from the page table whose mappings the host still has (`BAREMETAL_MAP_FAST`). A
/// mapping put over one replaces it there in one step, where taking it away first costs three
/// kernel calls more. Dropping this takes what nothing replaced, so whoever cuts drops it before
/// it lets go of the page table, on every path: in the books and in the host, the end is the same
/// as with the switch off, where nothing is ever put off.
struct Gone {
    fast: bool,
    cut: mem::Cut,
}

impl Gone {
    fn new() -> Gone {
        Gone { fast: mem::map_fast(), cut: mem::Cut::default() }
    }

    /// The view at `[from, to)` is out of the books.
    fn cut(&mut self, from: usize, to: usize) {
        if self.fast {
            self.cut.cut(from, to);
        } else {
            // SAFETY: a view we mapped; it becomes a placeholder, or no access,
            // again.
            let _ = unsafe { mem::unmap_over(from as *mut u8, to - from) };
        }
    }

    /// The host mapped `[base, base + len)` anew.
    fn replaced(&mut self, base: usize, len: usize) {
        if self.fast {
            self.cut.replaced(base, base + len);
        }
    }
}

impl Drop for Gone {
    fn drop(&mut self) {
        if self.cut.is_empty() {
            return;
        }
        for ((from, to), parts) in self.cut.left() {
            // SAFETY: views we mapped, which the page table no longer has.
            let whole = unsafe { mem::unmap_over(from as *mut u8, to - from) };
            if whole.is_err() && parts.len() > 1 {
                for (a, b) in parts {
                    // SAFETY: as above.
                    let _ = unsafe { mem::unmap_over(a as *mut u8, b - a) };
                }
            }
        }
    }
}

/// Returns `[base, base + len)` to what a reservation is (a placeholder on
/// Windows); views reaching past it keep the rest of their mapping.
fn unmap(physical: &mut Physical, base: usize, len: usize) {
    cut_views(physical, base, len, &mut Gone::new());
}

/// [`unmap`], with the host's part of it left to `gone`.
fn cut_views(physical: &mut Physical, base: usize, len: usize, gone: &mut Gone) {
    // A zero-length unmap must not split the view containing `base`.
    if len == 0 {
        return;
    }
    let end = base + len;
    // Pinned page numbers whose page went from `shown` (Windows may show it again, `remap`).
    let mut unpinned = Vec::new();
    // Pages left with one address (`let_go`).
    #[cfg(target_vendor = "apple")]
    let mut left = Vec::new();
    #[cfg(target_vendor = "apple")]
    let following = GIVE_BACK.load(Ordering::Relaxed) != GIVE_BACK_OFF;
    // Views do not overlap: the one holding `base`, then those starting
    // inside (the GPU's page mappings make one view per page).
    let mut preceding = physical
        .views
        .range(..base)
        .next_back()
        .filter(|(at, (size, _))| *at + size > base)
        .map(|(at, _)| *at);
    while let Some(at) = preceding
        .take()
        .or_else(|| physical.views.range(base..end).next().map(|(&at, _)| at))
    {
        let (size, slice) = physical.views.remove(&at).expect("overlapping view");
        let owner = if tracing_owners() {
            physical.owners.remove(&at)
        } else {
            None
        };
        // A Mach mapping is cut where the range is.
        let (from, to) = (at.max(base), (at + size).min(end));
        for k in (from - at) / PAGE..(to - at) / PAGE {
            if let Entry::Occupied(mut entry) = physical.shown.entry(slice.key(k)) {
                let last = entry.get_mut().remove(at + k * PAGE);
                if super::xmem_moves::on() {
                    let rest = if last {
                        &[][..]
                    } else {
                        entry.get().as_slice()
                    };
                    super::xmem_moves::left(
                        moved_page(&slice, k),
                        at + k * PAGE,
                        rest,
                        current_call(),
                    );
                }
                if last {
                    entry.remove();
                    if physical.pinned.contains_key(&slice.key(k)) {
                        unpinned.push(slice.key(k));
                    }
                } else {
                    #[cfg(target_vendor = "apple")]
                    if following && let [only] = entry.get().as_slice() {
                        left.push((slice.key(k), *only, at + k * PAGE));
                    }
                }
            }
        }
        if let Some(observer) = observer() {
            observer.unmapped(from, to - from);
        }
        #[cfg(target_vendor = "apple")]
        super::xmem_released::note("view unmapped", from, to - from);
        gone.cut(from, to);
        if at < base {
            let left = (at, base - at, slice.clone());
            remap(physical, left);
        }
        if at + size > end {
            let index = slice.index + (end - at) / PAGE;
            remap(physical, (end, at + size - end, Slice { index, ..slice }));
        }
        // What stays of the view keeps its owner.
        for (keep, from) in [(at < base, at), (at + size > end, end)] {
            if let Some(owner) = owner.filter(|_| keep) {
                physical.owners.insert(from, owner);
            }
        }
    }
    for key in unpinned {
        if !physical.shown.contains_key(&key)
            && let Some(number) = physical.pinned.remove(&key)
        {
            physical.free.insert(number);
        }
    }
    #[cfg(target_vendor = "apple")]
    if !left.is_empty() {
        let_go(physical, &left);
    }
}

/// What lies outside an unmapped range of a view, mapped again on Windows
/// and merely recorded under its own address on macOS (it never went).
fn remap(physical: &mut Physical, (at, len, slice): (usize, usize, Slice)) {
    {
        // The cut kept the pages' own entries in `shown`; only the view is
        // new.
        physical.views.insert(at, (len, slice));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        /// Views this thread mapped for the title (`map`).
        pub(super) static MAPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        /// The title addresses this thread's writes into physical pages reported.
        pub(super) static REPORTED: std::cell::RefCell<Vec<usize>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    /// A reservation of `n` 64 KiB pages, as titles make them for mapping (a region of ours, so
    /// physical pages may be mapped there).
    fn reserve(n: usize) -> *mut c_void {
        reserve_at(std::ptr::null_mut(), n)
    }

    /// [`reserve`] at `base` (null if taken), or anywhere for a null `base`.
    fn reserve_at(base: *mut c_void, n: usize) -> *mut c_void {
        use super::super::xmem::{PAGES_64K, XMemVirtualAlloc};
        use super::super::xmem_posix::{MEM_RESERVE, PAGE_READWRITE};
        XMemVirtualAlloc(
            base,
            n * PAGE,
            MEM_RESERVE | PAGES_64K,
            0,
            PAGE_READWRITE,
        )
    }

    /// Whether a page is mapped (a placeholder, or a reservation, is not).
    fn mapped(p: *mut c_void) -> bool {
        mem::query(p as usize).is_some_and(|r| r.protect == Protect::READ_WRITE)
    }

    fn at(p: *mut c_void, page: usize) -> *mut c_void {
        p.wrapping_byte_add(page * PAGE)
    }

    /// `n` pages of one new allocation.
    fn allocate(n: usize) -> Vec<usize> {
        let (mut pages, mut given) = (vec![0; n], n);
        assert_eq!(
            XMemAllocatePhysicalPages(0, &mut given, pages.as_mut_ptr()),
            1
        );
        assert_eq!(given, n);
        pages
    }

    /// The bytes of one page, through the pool's mapping.
    fn page_bytes(page: usize) -> Vec<u8> {
        let slice = physical().pages.get(&page).cloned().expect("known page");
        View::map(&slice, 1).expect("mapped").bytes().to_vec()
    }

    #[cfg(target_vendor = "apple")]
    #[test]
    #[ignore = "synthetic release benchmark; run with --release --ignored --nocapture"]
    fn physical_mapping_timing() {
        use std::time::{Duration, Instant};
        use baremetal_gpu::native::memory::{PoolObserver, PoolTable};

        #[derive(Default)]
        struct Feed(PoolTable);

        impl Observer for Feed {
            fn mapped(&self, at: usize, len: usize, pool: &PoolInfo, offset: usize) {
                self.0.mapped(
                    at,
                    len,
                    &baremetal_gpu::native::memory::PoolInfo {
                        id: pool.id,
                        base: pool.base,
                        len: pool.len,
                        memory_entry: pool.memory_entry,
                    },
                    offset,
                );
            }

            fn unmapped(&self, at: usize, len: usize) {
                self.0.unmapped(at, len);
            }
        }

        const BACKGROUND: usize = 29_000;
        const SAMPLES: u32 = 500;
        let feed = Arc::new(Feed::default());
        let old_observer = set_observer(Some(feed.clone()));
        let base = reserve(BACKGROUND + 64);
        let pages = allocate(BACKGROUND + 64);
        // Put the measured range above a populated GPU table, as during boot.
        for (i, page) in pages[..BACKGROUND].iter().enumerate() {
            let address = at(base, i);
            assert_eq!(XMemMapPhysicalPages(address, 1, page), address);
        }
        let base_under_test = at(base, BACKGROUND);
        let contiguous = &pages[BACKGROUND..];
        let scattered: Vec<_> = contiguous.iter().step_by(2).copied().collect();
        let dense_va: Vec<_> = (0..32).map(|i| at(base_under_test, i)).collect();
        let sparse_va: Vec<_> = (0..32).map(|i| at(base_under_test, 2 * i)).collect();

        for with_gpu in [true, false] {
            if !with_gpu {
                set_observer(None);
            }
            for (label, pages, addresses) in [
                ("64 KiB contiguous", &contiguous[..1], None),
                ("64 KiB scatter", &scattered[..1], Some(&sparse_va[..1])),
                ("2 MiB contiguous", &contiguous[..32], None),
                ("2 MiB scattered physical", &scattered[..], None),
                (
                    "2 MiB scatter, dense run",
                    &contiguous[..32],
                    Some(&dense_va[..]),
                ),
                (
                    "2 MiB scatter, sparse VAs",
                    &scattered[..],
                    Some(&sparse_va[..]),
                ),
            ] {
                let change = |numbers| match addresses {
                    Some(addresses) => assert_eq!(
                        XMemMapPhysicalPagesScatter(addresses.as_ptr(), pages.len(), numbers),
                        1
                    ),
                    None => assert_eq!(
                        XMemMapPhysicalPages(base_under_test, pages.len(), numbers),
                        base_under_test
                    ),
                };
                let (mut map_time, mut unmap_time) = (Duration::ZERO, Duration::ZERO);
                for i in 0..SAMPLES + 50 {
                    let start = Instant::now();
                    change(pages.as_ptr());
                    let mapped = Instant::now();
                    change(std::ptr::null());
                    let end = Instant::now();
                    if i >= 50 {
                        map_time += mapped - start;
                        unmap_time += end - mapped;
                    }
                }
                eprintln!(
                    "GPU={with_gpu:<5} {label:<25} map {:8.2} us  unmap {:8.2} us",
                    map_time.as_secs_f64() * 1e6 / f64::from(SAMPLES),
                    unmap_time.as_secs_f64() * 1e6 / f64::from(SAMPLES),
                );
            }
        }
        set_observer(old_observer);
        assert_eq!(
            XMemMapPhysicalPages(base, BACKGROUND, std::ptr::null()),
            base
        );
        assert_eq!(XMemFreePhysicalPages(pages.len(), pages.as_ptr()), 1);
    }

    #[test]
    fn mapping_what_shows_already_maps_nothing() {
        let pages = allocate(2);
        let (a, b) = (reserve(2), reserve(2));
        assert!(!a.is_null() && !b.is_null());
        let maps = || MAPS.with(std::cell::Cell::get);
        assert_eq!(XMemMapPhysicalPages(a, 2, pages.as_ptr()), a);
        let before = maps();
        // The same pages at the same address: nothing to do.
        assert_eq!(XMemMapPhysicalPages(a, 2, pages.as_ptr()), a);
        let scattered = [a, at(a, 1)];
        assert_eq!(
            XMemMapPhysicalPagesScatter(scattered.as_ptr(), 2, pages.as_ptr()),
            1
        );
        assert_eq!(maps(), before);
        // The GPU's page-mapping copy, made twice: the second maps nothing.
        assert!(map_alias(b as u64, a as u64, 2 * PAGE as u64));
        assert_eq!(maps(), before + 2);
        assert!(map_alias(b as u64, a as u64, 2 * PAGE as u64));
        assert!(map_alias(at(b, 1) as u64, at(a, 1) as u64, PAGE as u64));
        assert_eq!(maps(), before + 2);
        // Another page, or one page of the range changed, maps again.
        assert!(map_alias(b as u64, at(a, 1) as u64, PAGE as u64));
        assert_eq!(maps(), before + 3);
        // SAFETY: both mapped read-write, showing the second page.
        unsafe {
            at(a, 1).cast::<u8>().write(6);
            assert_eq!(b.cast::<u8>().read(), 6);
        }
        // Pages swapped at `a`: both differ, so both map again.
        let swapped = [pages[1], pages[0]];
        assert_eq!(XMemMapPhysicalPages(a, 2, swapped.as_ptr()), a);
        assert_eq!(maps(), before + 5);
        // SAFETY: mapped read-write; `a` shows the second page now.
        assert_eq!(unsafe { a.cast::<u8>().read() }, 6);
        for p in [a, b] {
            assert_eq!(XMemMapPhysicalPages(p, 2, std::ptr::null()), p);
        }
        assert_eq!(XMemFreePhysicalPages(2, pages.as_ptr()), 1);
    }

    #[test]
    fn physical_pages_map_alias_and_unmap() {
        let mut pages = [0usize; 3];
        let mut n = 3;
        assert_eq!(XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        assert_eq!(n, 3);
        // Packed into 21 bits as `number >> 4`, as the title keeps them.
        for p in pages {
            assert_eq!((p >> 4 & 0x1f_ffff) << 4, p);
        }
        let (a, b) = (reserve(3), reserve(3));
        assert!(!a.is_null() && !b.is_null());
        assert_eq!(XMemMapPhysicalPages(a, 3, pages.as_ptr()), a);

        // The same page at a second address shows the same bytes.
        assert_eq!(
            XMemMapPhysicalPages(at(b, 1), 1, pages[2..].as_ptr()),
            at(b, 1)
        );
        // SAFETY: both pages are mapped read-write.
        unsafe {
            at(a, 2).cast::<u8>().write(7);
            assert_eq!(at(b, 1).cast::<u8>().read(), 7);
            a.cast::<u8>().write(1);
        }
        // Each mapping knows the other (the GPU side's change tracking).
        let others = |p: *mut c_void| {
            let mut out = Vec::new();
            aliases(p as usize, PAGE, &mut out);
            out.into_iter().map(|(_, a)| a).collect::<Vec<_>>()
        };
        assert_eq!(others(at(a, 2)), [at(b, 1) as usize]);
        assert_eq!(others(at(b, 1)), [at(a, 2) as usize]);
        assert!(others(a).is_empty());
        // Writes into pages (DirectStorage's) show through their views.
        assert!(write_physical(&pages[2..], 1, &[9]));
        // SAFETY: mapped read-write.
        assert_eq!(unsafe { at(b, 1).cast::<u8>().add(1).read() }, 9);

        // Unmapping the middle page keeps its neighbours.
        assert_eq!(
            XMemMapPhysicalPages(at(a, 1), 1, std::ptr::null()),
            at(a, 1)
        );
        assert!(!mapped(at(a, 1)));
        assert!(mapped(a));
        assert!(mapped(at(a, 2)));
        // SAFETY: still mapped.
        assert_eq!(unsafe { at(a, 2).cast::<u8>().read() }, 7);
        assert_eq!(
            others(at(a, 2)),
            [at(b, 1) as usize],
            "the kept pages still alias"
        );

        // A scattered page lands in the hole.
        let addresses = [at(a, 1)];
        assert_eq!(
            XMemMapPhysicalPagesScatter(addresses.as_ptr(), 1, pages.as_ptr()),
            1
        );
        // SAFETY: page 0 is now mapped at both `a` and `a + PAGE`.
        assert_eq!(unsafe { at(a, 1).cast::<u8>().read() }, 1);
        // Page number 0 unmaps.
        assert_eq!(
            XMemMapPhysicalPagesScatter(addresses.as_ptr(), 1, [0usize].as_ptr()),
            1
        );
        assert!(!mapped(at(a, 1)));
        // The GPU's page-mapping copy: what `a + 2 pages` shows, at `b`.
        assert!(map_alias(b as u64, at(a, 2) as u64, PAGE as u64));
        // SAFETY: mapped read-write.
        assert_eq!(unsafe { b.cast::<u8>().read() }, 7);
        let mut both = others(at(a, 2));
        both.sort_unstable();
        assert_eq!(both, [b as usize, at(b, 1) as usize]);
        assert!(map_alias(b as u64, 0, PAGE as u64));
        assert_eq!(
            others(at(a, 2)),
            [at(b, 1) as usize],
            "unmapped views are forgotten"
        );
        assert!(!mapped(b));
        assert!(!map_alias(b as u64, at(a, 1) as u64, PAGE as u64));
        assert_eq!(XMemFreePhysicalPages(3, pages.as_ptr()), 1);
    }

    #[test]
    fn mapping_no_pages_changes_nothing() {
        let pages = allocate(2);
        let a = reserve(2);
        assert!(!a.is_null());
        assert_eq!(XMemMapPhysicalPages(a, 2, pages.as_ptr()), a);
        // SAFETY: both pages are mapped read-write.
        unsafe { a.cast::<u8>().write(5) };
        let second = at(a, 1);

        // A count of 0 at the start of a view, inside it and past it: with
        // pages, without (an unmap), and as the GPU's page-mapping copy.
        for p in [a, second, at(a, 2)] {
            assert_eq!(XMemMapPhysicalPages(p, 0, pages.as_ptr()), p);
            assert_eq!(XMemMapPhysicalPages(p, 0, std::ptr::null()), p);
            assert!(map_alias(p as u64, a as u64, 0));
            assert!(map_alias(p as u64, 0, 0));
        }

        // The view is still the one view it was.
        let view = physical().views.get(&(a as usize)).map(|v| v.0);
        assert_eq!(view, Some(2 * PAGE));
        assert!(mapped(a) && mapped(second));
        // SAFETY: still mapped.
        assert_eq!(unsafe { a.cast::<u8>().read() }, 5);

        // A count of 1 still unmaps that page alone.
        assert_eq!(XMemMapPhysicalPages(second, 1, std::ptr::null()), second);
        assert!(!mapped(second));
        assert!(mapped(a));
        assert_eq!(XMemMapPhysicalPages(a, 1, std::ptr::null()), a);
        assert_eq!(XMemFreePhysicalPages(2, pages.as_ptr()), 1);
    }

    /// `BAREMETAL_MAP_FAST`: the same calls end the same, and the GPU's copy of a run of pages is one
    /// mapping, over what the destination showed before, with a view for each page.
    #[cfg(target_vendor = "apple")]
    #[test]
    fn the_fast_ways_end_in_the_same_mappings() {
        use std::sync::atomic::AtomicU32;
        // SAFETY: the word is a static's, only ever used as an atomic.
        let fast = unsafe { &*(mem::map_fast_word() as *const AtomicU32) };
        struct Off(&'static AtomicU32);
        impl Drop for Off {
            fn drop(&mut self) {
                self.0.store(0, Ordering::Relaxed);
            }
        }
        let _off = Off(fast);
        fast.store(1, Ordering::Relaxed);
        physical_pages_map_alias_and_unmap();
        scatter_batches_fresh_runs_and_keeps_page_views();
        mapping_errors_keep_the_successful_prefix();
        refused_scatter_run_keeps_the_successful_prefix();

        for (on, calls) in [(0, 4), (1, 2)] {
            fast.store(on, Ordering::Relaxed);
            let pages = allocate(4);
            let (a, b) = (reserve(4), reserve(4));
            // Pages 0 to 2 follow each other; the last shown is page 0 again.
            let shown = [pages[0], pages[1], pages[2], pages[0]];
            assert_eq!(XMemMapPhysicalPages(a, 4, shown.as_ptr()), a);
            assert_eq!(XMemMapPhysicalPages(b, 4, [pages[3]; 4].as_ptr()), b);
            for (k, value) in [(0, 10u8), (1, 11), (2, 12)] {
                // SAFETY: mapped read-write.
                unsafe { at(a, k).cast::<u8>().write(value) };
            }
            let before = MAPS.with(std::cell::Cell::get);
            assert!(map_alias(b as u64, a as u64, 4 * PAGE as u64));
            assert_eq!(MAPS.with(std::cell::Cell::get) - before, calls);
            for (k, value) in [(0, 10u8), (1, 11), (2, 12), (3, 10)] {
                // SAFETY: mapped read-write.
                assert_eq!(unsafe { at(b, k).cast::<u8>().read() }, value);
                assert_eq!(physical().views[&(at(b, k) as usize)].0, PAGE, "a view for each page");
            }
            assert!(map_alias(b as u64, 0, 4 * PAGE as u64));
            assert!((0..4).all(|k| !mapped(at(b, k)) && mapped(at(a, k))));
            assert_eq!(XMemMapPhysicalPages(a, 4, std::ptr::null()), a);
            assert_eq!(XMemFreePhysicalPages(4, pages.as_ptr()), 1);
            for p in [a, b] {
                super::super::xmem_posix::release_reservation(p as usize);
            }
        }
    }

    #[cfg(target_vendor = "apple")]
    #[test]
    fn scatter_batches_fresh_runs_and_keeps_page_views() {
        let pages = allocate(6);
        let (a, b) = (reserve(6), reserve(6));
        assert_eq!(XMemMapPhysicalPages(a, 6, pages.as_ptr()), a);
        let addresses = [0, 1, 3, 4, 5].map(|i| at(b, i));
        let scattered = [pages[0], pages[1], pages[4], pages[5], pages[2]];
        let before = MAPS.with(std::cell::Cell::get);
        assert_eq!(
            XMemMapPhysicalPagesScatter(addresses.as_ptr(), 5, scattered.as_ptr()),
            1
        );
        assert_eq!(MAPS.with(std::cell::Cell::get) - before, 3);
        assert!(!mapped(at(b, 2)));
        // SAFETY: `a` and every destination in `addresses` are mapped read-write.
        unsafe {
            for (i, &p) in [0, 1, 4, 5, 2].iter().zip(&addresses) {
                p.cast::<u8>().write(*i as u8 + 1);
                assert_eq!(at(a, *i).cast::<u8>().read(), *i as u8 + 1);
            }
            mem::protect(b.cast(), PAGE, Protect::READ).unwrap();
        }

        // The first entry is unchanged, the second replaces an existing mapping and
        // the third writes the second destination again. Keep order and protection.
        let addresses = [b, at(b, 1), at(b, 1)];
        let replacements = [pages[0], pages[2], pages[3]];
        assert_eq!(
            XMemMapPhysicalPagesScatter(addresses.as_ptr(), 3, replacements.as_ptr()),
            1
        );
        assert_eq!(mem::query(b as usize).unwrap().protect, Protect::READ);
        // SAFETY: both destinations remain mapped and readable.
        unsafe {
            at(a, 3).cast::<u8>().write(0x42);
            assert_eq!(at(b, 1).cast::<u8>().read(), 0x42);
        }
        assert_eq!(
            XMemMapPhysicalPages(at(b, 1), 1, std::ptr::null()),
            at(b, 1)
        );
        assert_eq!(
            mem::query(at(b, 1) as usize).unwrap().protect,
            Protect::NO_ACCESS
        );
        assert_eq!(mem::query(b as usize).unwrap().protect, Protect::READ);
        assert!(mapped(at(b, 3)));
        for p in [a, b] {
            assert_eq!(XMemMapPhysicalPages(p, 6, std::ptr::null()), p);
        }
        assert_eq!(XMemFreePhysicalPages(6, pages.as_ptr()), 1);
    }

    #[test]
    fn mapping_errors_keep_the_successful_prefix() {
        let pages = allocate(3);
        let a = reserve(3);
        assert_eq!(XMemMapPhysicalPages(a, 3, pages.as_ptr()), a);
        assert!(XMemMapPhysicalPages(a.wrapping_byte_add(1), 1, pages.as_ptr()).is_null());
        assert_eq!(
            XMemMapPhysicalPagesScatter(std::ptr::null(), 0, std::ptr::null()),
            0
        );
        // The contiguous call clears its entire destination before mapping the prefix.
        let unknown = [pages[0], 0x10, pages[2]];
        assert!(XMemMapPhysicalPages(a, 3, unknown.as_ptr()).is_null());
        assert!(mapped(a) && !mapped(at(a, 1)) && !mapped(at(a, 2)));
        assert_eq!(
            XMemMapPhysicalPages(at(a, 2), 1, pages[2..].as_ptr()),
            at(a, 2)
        );

        // Scatter clears the failing destination, then stops without touching later entries.
        let addresses = [at(a, 1), a, at(a, 2)];
        assert_eq!(
            XMemMapPhysicalPagesScatter(addresses.as_ptr(), 3, unknown.as_ptr()),
            0
        );
        assert!(!mapped(a) && mapped(at(a, 1)) && mapped(at(a, 2)));
        // The kernel rejects a fixed mapping outside user address space.
        let addresses = [a, (1usize << 63) as *mut c_void, at(a, 2)];
        assert_eq!(
            XMemMapPhysicalPagesScatter(addresses.as_ptr(), 3, pages.as_ptr()),
            0
        );
        assert!(mapped(a) && mapped(at(a, 2)));
        assert_eq!(XMemMapPhysicalPages(a, 3, std::ptr::null()), a);
        assert_eq!(XMemFreePhysicalPages(3, pages.as_ptr()), 1);
    }

    /// A batched scatter run refused over host memory keeps the pages before the refused one,
    /// as the page-by-page path does (#528, was #499).
    #[cfg(target_vendor = "apple")]
    #[test]
    fn refused_scatter_run_keeps_the_successful_prefix() {
        use super::super::xmem_posix::release_reservation;
        let pages = allocate(2);
        // Unmaps what is left of the host mapping: around the hole, never in it.
        let unmap_host = |host: *mut c_void, hole: *mut c_void| {
            // SAFETY: the parts of our own mapping before and after the hole.
            unsafe {
                if hole != host {
                    assert_eq!(libc::munmap(host, hole as usize - host as usize), 0);
                }
                let end = host as usize + 4 * PAGE;
                assert_eq!(libc::munmap(at(hole, 1), end - at(hole, 1) as usize), 0);
            }
        };
        // A 64 KiB reservation of ours followed directly by a host mapping that is not the
        // title's. The hole is reserved at once: another test may map there otherwise.
        let (host, hole) = (0..8)
            .find_map(|_| {
                // SAFETY: a fresh anonymous mapping of our own.
                let host = unsafe {
                    libc::mmap(
                        std::ptr::null_mut(),
                        4 * PAGE,
                        libc::PROT_READ | libc::PROT_WRITE,
                        libc::MAP_PRIVATE | libc::MAP_ANON,
                        -1,
                        0,
                    )
                };
                assert_ne!(host, libc::MAP_FAILED);
                let hole = (host as usize).next_multiple_of(PAGE) as *mut c_void;
                // SAFETY: inside the mapping above; the page after it stays mapped.
                assert_eq!(unsafe { libc::munmap(hole, PAGE) }, 0);
                if reserve_at(hole, 1) == hole {
                    return Some((host, hole));
                }
                unmap_host(host, hole);
                None
            })
            .expect("a reservation next to a host mapping");
        // SAFETY: the host page after the hole is mapped read-write.
        unsafe { at(hole, 1).cast::<u8>().write(0x5a) };

        // Both pages are consecutive slices of one pool at consecutive addresses: one batch.
        let addresses = [hole, at(hole, 1)];
        assert_eq!(
            XMemMapPhysicalPagesScatter(addresses.as_ptr(), 2, pages.as_ptr()),
            0
        );
        assert!(mapped(hole), "the page before the refused one is mapped");
        assert!(view_at(&physical(), hole as usize).is_some());
        assert!(view_at(&physical(), at(hole, 1) as usize).is_none());
        // SAFETY: the host mapping is untouched.
        assert_eq!(unsafe { at(hole, 1).cast::<u8>().read() }, 0x5a);

        assert_eq!(XMemMapPhysicalPages(hole, 1, std::ptr::null()), hole);
        release_reservation(hole as usize);
        unmap_host(host, hole);
        assert_eq!(XMemFreePhysicalPages(2, pages.as_ptr()), 1);
    }

    /// A batched scatter run across two adjacent reservations maps both, one batch for each
    /// (#528, was #499): one region must hold a run for it to be accepted whole.
    #[cfg(target_vendor = "apple")]
    #[test]
    fn scatter_runs_cross_adjacent_reservations() {
        use super::super::xmem_posix::release_reservation;
        let pages = allocate(4);
        let (a, b) = (0..8)
            .find_map(|_| {
                let p = reserve(4);
                release_reservation(p as usize);
                let a = reserve_at(p, 2);
                if a.is_null() {
                    return None;
                }
                let b = reserve_at(at(p, 2), 2);
                if b.is_null() {
                    release_reservation(a as usize);
                    return None;
                }
                Some((a, b))
            })
            .expect("two adjacent reservations");
        let addresses = [0, 1, 2, 3].map(|k| at(a, k));
        let before = MAPS.with(std::cell::Cell::get);
        assert_eq!(
            XMemMapPhysicalPagesScatter(addresses.as_ptr(), 4, pages.as_ptr()),
            1
        );
        assert!(addresses.iter().all(|&p| mapped(p)));
        assert_eq!(MAPS.with(std::cell::Cell::get) - before, 2);
        // SAFETY: both views are mapped read-write; each shows its own page.
        unsafe {
            at(a, 3).cast::<u8>().write(7);
            assert_eq!(at(b, 1).cast::<u8>().read(), 7);
        }

        for p in [a, b] {
            assert_eq!(XMemMapPhysicalPages(p, 2, std::ptr::null()), p);
            release_reservation(p as usize);
        }
        assert_eq!(XMemFreePhysicalPages(4, pages.as_ptr()), 1);
    }

    #[test]
    fn runs_group_consecutive_pages_of_one_allocation() {
        let (a, b) = (allocate(3), allocate(1));
        let lengths = |pages: &[usize], offset, len| {
            runs(pages, offset, len).map(|r| r.iter().map(|&(_, n)| n).collect::<Vec<_>>())
        };
        assert_eq!(lengths(&a, 0, 3 * PAGE), Some(vec![3]));
        // Only the pages the bytes reach.
        assert_eq!(lengths(&a, PAGE + 5, 10), Some(vec![1]));
        assert_eq!(lengths(&a, PAGE - 1, 2), Some(vec![2]));
        assert_eq!(lengths(&a, 0, 0), Some(vec![]));
        // Out of order, or across allocations: one run each.
        assert_eq!(
            lengths(&[a[0], a[2], a[1]], 0, 3 * PAGE),
            Some(vec![1, 1, 1])
        );
        assert_eq!(lengths(&[a[1], a[2], b[0]], 0, 3 * PAGE), Some(vec![2, 1]));
        // A slice that follows on in another pool starts a run.
        assert_eq!(lengths(&[b[0], a[1]], 0, 2 * PAGE), Some(vec![1, 1]));
        // Too few pages for the bytes, or an unknown one.
        assert_eq!(lengths(&a, 0, 3 * PAGE + 1), None);
        assert_eq!(lengths(&[a[0], 0x10], 0, 2 * PAGE), None);
        assert_eq!(lengths(&a, usize::MAX, 2), None);
        assert_eq!(XMemFreePhysicalPages(3, a.as_ptr()), 1);
        assert_eq!(XMemFreePhysicalPages(1, b.as_ptr()), 1);
    }

    #[test]
    fn writes_cross_runs_and_allocations() {
        let (a, b) = (allocate(2), allocate(1));
        let pages = [a[0], a[1], b[0]];
        let data: Vec<u8> = (0..2 * PAGE + 64).map(|i| (i * 7 % 251) as u8).collect();
        let offset = PAGE - 32;
        // Past the third page: the second run is too short.
        assert!(!write_physical(&pages, offset, &data));
        assert!(write_physical(&pages, offset, &data[..2 * PAGE]));
        let seen: Vec<u8> = pages.iter().flat_map(|&p| page_bytes(p)).collect();
        assert!(seen[..offset].iter().all(|&b| b == 0), "before the offset");
        assert_eq!(seen[offset..offset + 2 * PAGE], data[..2 * PAGE]);
        assert!(seen[offset + 2 * PAGE..].iter().all(|&b| b == 0), "after");
        assert!(
            !write_physical(&[a[0], 0x10], 0, &data[..PAGE + 1]),
            "unknown page"
        );
        assert_eq!(XMemFreePhysicalPages(2, a.as_ptr()), 1);
        assert_eq!(XMemFreePhysicalPages(1, b.as_ptr()), 1);
    }

    /// A page mapped at a second address while a window writes it is
    /// reported there too when the window is done (the title maps streamed
    /// pages into its GPU heap while their reads decode); an address that
    /// stopped showing it meanwhile is not.
    #[test]
    fn page_windows_report_where_the_pages_show_when_done() {
        let pages = allocate(1);
        let (a, b) = (reserve(1), reserve(1));
        assert!(!a.is_null() && !b.is_null());
        assert_eq!(XMemMapPhysicalPages(a, 1, pages.as_ptr()), a);
        REPORTED.with(|r| r.borrow_mut().clear());
        let mut window = page_window(&pages, 0, 16).expect("one run");
        // Mapped at `b`, unmapped from `a`, while the bytes are written.
        assert_eq!(XMemMapPhysicalPages(b, 1, pages.as_ptr()), b);
        assert_eq!(XMemMapPhysicalPages(a, 1, std::ptr::null()), a);
        window.bytes().fill(3);
        drop(window);
        assert_eq!(REPORTED.with(|r| r.borrow().clone()), [b as usize]);
        // SAFETY: mapped read-write.
        assert_eq!(unsafe { b.cast::<u8>().read() }, 3);
        // `write_physical` the same way.
        REPORTED.with(|r| r.borrow_mut().clear());
        assert!(write_physical(&pages, 0, &[4]));
        assert_eq!(REPORTED.with(|r| r.borrow().clone()), [b as usize]);
        assert_eq!(XMemMapPhysicalPages(b, 1, std::ptr::null()), b);
        assert_eq!(XMemFreePhysicalPages(1, pages.as_ptr()), 1);
    }

    /// The title reads a file in through one view of a page and samples a texture through another:
    /// the bytes written are reported at both addresses.
    #[test]
    fn written_bytes_are_reported_at_every_view_of_their_page() {
        let pages = allocate(2);
        let (a, b) = (reserve(2), reserve(1));
        assert_eq!(XMemMapPhysicalPages(a, 2, pages.as_ptr()), a);
        assert_eq!(XMemMapPhysicalPages(b, 1, &pages[1]), b);
        let (from, other) = (a as usize, b as usize);
        for (at, len, seen) in [
            (from, 64, vec![from]),
            (from + PAGE - 16, 48, vec![from + PAGE - 16, other]),
            (from + PAGE + 100, 8, vec![from + PAGE + 100, other + 100]),
            (other + 100, 8, vec![other + 100, from + PAGE + 100]),
        ] {
            REPORTED.with(|r| r.borrow_mut().clear());
            report_bytes(at, len);
            assert_eq!(REPORTED.with(|r| r.borrow().clone()), seen);
        }
        assert_eq!(XMemMapPhysicalPages(a, 2, std::ptr::null()), a);
        assert_eq!(XMemMapPhysicalPages(b, 1, std::ptr::null()), b);
        assert_eq!(XMemFreePhysicalPages(2, pages.as_ptr()), 1);
    }

    #[test]
    fn page_windows_cover_one_run_in_place() {
        let (a, b) = (allocate(3), allocate(1));
        let mut window = page_window(&a, PAGE + 3, PAGE).expect("one run");
        assert_eq!(window.bytes().len(), PAGE);
        window.bytes().fill(0x5a);
        drop(window);
        let (second, third) = (page_bytes(a[1]), page_bytes(a[2]));
        assert!(second[..3].iter().all(|&b| b == 0));
        assert!(second[3..].iter().all(|&b| b == 0x5a));
        assert!(third[..3].iter().all(|&b| b == 0x5a));
        assert!(third[3..].iter().all(|&b| b == 0));
        // Several runs, or an unknown page: no window.
        assert!(page_window(&[a[0], b[0]], 0, PAGE + 1).is_none());
        assert!(page_window(&[a[1], a[0]], 0, PAGE + 1).is_none());
        assert!(page_window(&[0x10], 0, 1).is_none());
        // One page of several is still one run.
        assert!(page_window(&[a[0], b[0]], 0, PAGE).is_some());
        assert_eq!(XMemFreePhysicalPages(3, a.as_ptr()), 1);
        assert_eq!(XMemFreePhysicalPages(1, b.as_ptr()), 1);
    }

    #[test]
    fn page_writes_share_one_view_of_their_pool() {
        let a = allocate(3);
        let slice = |p| physical().pages.get(&p).cloned().expect("known page");
        let pool = Arc::downgrade(&slice(a[0]).pool);
        // Every request on the pool goes through the same mapping, each
        // page at its place in it, with no view of its own to map and unmap.
        let (first, third) = (
            View::map(&slice(a[0]), 1).expect("mapped"),
            View::map(&slice(a[2]), 1).expect("mapped"),
        );
        assert_eq!(third.at() - first.at(), 2 * PAGE);
        let at = first.at();
        drop((first, third));
        assert_eq!(View::map(&slice(a[1]), 2).expect("mapped").at(), at + PAGE);
        assert!(write_physical(&a, 2 * PAGE + 3, &[4, 5]));
        assert_eq!(page_bytes(a[2])[3..5], [4, 5]);
        // The mapping lives as long as the pool: until its pages are freed.
        assert_eq!(XMemFreePhysicalPages(3, a.as_ptr()), 1);
        assert!(pool.upgrade().is_none());
    }

    /// macOS: the pool's own mapping shows what the title writes at any of
    /// its addresses, whatever is mapped and unmapped (a GPU buffer over it
    /// stays valid), and a cut of a view leaves the rest in place.
    #[cfg(target_vendor = "apple")]
    #[test]
    fn the_pool_base_follows_title_mappings() {
        let pages = allocate(4);
        let info = physical().pages[&pages[0]].pool.info;
        let (a, b) = (reserve(4), reserve(4));
        assert_eq!(XMemMapPhysicalPages(a, 4, pages.as_ptr()), a);
        // Pages 1 and 2, scattered at `b`.
        let to = [b, at(b, 3)];
        let which = [pages[1], pages[2]];
        assert_eq!(
            XMemMapPhysicalPagesScatter(to.as_ptr(), 2, which.as_ptr()),
            1
        );
        // SAFETY: all mapped read-write; the base is the pool's whole.
        unsafe {
            at(a, 2).cast::<u8>().write(0x42);
            assert_eq!(at(b, 3).cast::<u8>().read(), 0x42);
            assert_eq!((info.base as *const u8).add(2 * PAGE).read(), 0x42);
            (info.base as *mut u8).add(PAGE + 9).write(0x24);
            assert_eq!(b.cast::<u8>().add(9).read(), 0x24);
            assert_eq!(at(a, 1).cast::<u8>().add(9).read(), 0x24);
        }
        // Cut the middle of `a`; the ends stay, and so does the pool.
        assert_eq!(
            XMemMapPhysicalPages(at(a, 1), 2, std::ptr::null()),
            at(a, 1)
        );
        assert!(mapped(a) && mapped(at(a, 3)));
        assert!(!mapped(at(a, 1)) && !mapped(at(a, 2)));
        assert_eq!(pools().iter().find(|p| p.id == info.id), Some(&info));
        // Mapped again, in the other order.
        let swapped = [pages[2], pages[1]];
        assert_eq!(
            XMemMapPhysicalPages(at(a, 1), 2, swapped.as_ptr()),
            at(a, 1)
        );
        // SAFETY: mapped read-write.
        unsafe {
            assert_eq!(at(a, 1).cast::<u8>().read(), 0x42);
            assert_eq!(at(a, 2).cast::<u8>().add(9).read(), 0x24);
        }
        for p in [a, b] {
            assert_eq!(XMemMapPhysicalPages(p, 4, std::ptr::null()), p);
        }
        assert_eq!(XMemFreePhysicalPages(4, pages.as_ptr()), 1);
    }

    /// Records what an observer is told on this thread, per test.
    #[derive(Default)]
    struct Log;

    thread_local! {
        static EVENTS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
        /// Acknowledge the next release immediately, as a GPU consumer with no outstanding work.
        static ACK_ON_RELEASE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// Whether [`Log`] holds released pools on this thread.
        static HOLD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    /// Makes [`Log`] the observer (once for every test).
    fn log_observer() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            set_observer(Some(Arc::new(Log)));
        });
    }

    impl Observer for Log {
        fn pool_created(&self, pool: &PoolInfo) {
            EVENTS.with(|e| e.borrow_mut().push(format!("created {}", pool.len)));
        }
        fn pool_released(&self, pool: &PoolInfo) {
            EVENTS.with(|e| e.borrow_mut().push(format!("released {}", pool.len)));
            if ACK_ON_RELEASE.with(|ack| ack.replace(false)) {
                let_go_of_pool(pool.id);
            }
        }
        fn mapped(&self, at: usize, len: usize, pool: &PoolInfo, offset: usize) {
            EVENTS.with(|e| {
                e.borrow_mut()
                    .push(format!("mapped {at:#x} {len:#x} {} {offset:#x}", pool.id));
            });
        }
        fn unmapped(&self, at: usize, len: usize) {
            EVENTS.with(|e| e.borrow_mut().push(format!("unmapped {at:#x} {len:#x}")));
        }
        fn holds_released_pools(&self) -> bool {
            HOLD.with(std::cell::Cell::get)
        }
    }

    #[test]
    fn an_immediate_release_acknowledgement_leaves_no_held_pool() {
        log_observer();
        let pool = Pool::new(PAGE).unwrap();
        let id = pool.info.id;
        HOLD.with(|hold| hold.set(true));
        ACK_ON_RELEASE.with(|ack| ack.set(true));
        drop(pool);
        HOLD.with(|hold| hold.set(false));
        assert!(!ACK_ON_RELEASE.with(std::cell::Cell::get), "observer saw the release");
        assert!(!HELD.lock().unwrap().contains_key(&id), "acknowledged pool still held");
    }

    /// An observer that holds released pools keeps a pool's own mapping, and its bytes, after the
    /// title frees it, until it lets go of the pool: GPU work queued before the release may still
    /// write the pool through a buffer over that mapping (docs/hang-notes.md).
    #[test]
    fn a_held_pool_stays_mapped_until_let_go() {
        log_observer();
        HOLD.with(|h| h.set(true));
        // A size no other test uses, to find the pool.
        let pages = allocate(11);
        let info = pools()
            .into_iter()
            .find(|p| p.len == 11 * PAGE)
            .expect("the pool is listed");
        let a = reserve(11);
        assert_eq!(XMemMapPhysicalPages(a, 11, pages.as_ptr()), a);
        // SAFETY: mapped just above.
        unsafe { (a as *mut u8).add(5).write(0x5a) };
        assert_eq!(XMemMapPhysicalPages(a, 11, std::ptr::null()), a);
        assert_eq!(XMemFreePhysicalPages(11, pages.as_ptr()), 1);
        HOLD.with(|h| h.set(false));
        assert!(pools().iter().all(|p| p.id != info.id), "released");
        assert!(HELD.lock().unwrap().contains_key(&info.id), "but held");
        if info.base != 0 {
            // SAFETY: the held pool's own mapping is still there.
            assert_eq!(unsafe { (info.base as *const u8).add(5).read() }, 0x5a);
        }
        let_go_of_pool(info.id);
        assert!(!HELD.lock().unwrap().contains_key(&info.id), "let go");
    }

    #[test]
    fn the_observer_hears_of_pools_and_mappings() {
        log_observer();
        EVENTS.with(|e| e.borrow_mut().clear());
        // A size no other test uses, to find the pool.
        let pages = allocate(7);
        let info = pools()
            .into_iter()
            .find(|p| p.len == 7 * PAGE)
            .expect("the pool is listed");
        assert_ne!(info.id, 0);
        #[cfg(target_vendor = "apple")]
        {
            assert_ne!(info.base, 0);
            assert_eq!(info.base % 0x4000, 0);
            assert!(info.memory_entry.is_some());
        }
        let a = reserve(7);
        assert_eq!(XMemMapPhysicalPages(a, 7, pages.as_ptr()), a);
        // One run, one mapping.
        assert_eq!(
            XMemMapPhysicalPages(at(a, 1), 1, std::ptr::null()),
            at(a, 1)
        );
        let (x, id) = (a as usize, info.id);
        let events = EVENTS.with(|e| e.borrow().clone());
        let mut want = vec![
            format!("created {}", 7 * PAGE),
            format!("mapped {x:#x} {:#x} {id} 0x0", 7 * PAGE),
        ];
        want.push(format!("unmapped {:#x} {PAGE:#x}", at(a, 1) as usize));
        assert_eq!(events, want);
        assert_eq!(XMemMapPhysicalPages(a, 7, std::ptr::null()), a);
        EVENTS.with(|e| e.borrow_mut().clear());
        assert_eq!(XMemFreePhysicalPages(7, pages.as_ptr()), 1);
        assert_eq!(
            EVENTS.with(|e| e.borrow().clone()),
            [format!("released {}", 7 * PAGE)]
        );
        assert!(pools().iter().all(|p| p.id != info.id));
    }

    /// The conflicts of `case` this thread logged: the pools of both sides.
    fn trips(case: &str) -> Vec<(usize, usize)> {
        TRIPS.with(|t| {
            t.borrow()
                .iter()
                .filter(|(c, ..)| *c == case)
                .map(|&(_, first, second)| (first, second))
                .collect()
        })
    }

    // Windows maps only over a placeholder: a view over another fails there before any bookkeeping.
    #[test]
    fn owners_name_a_view_mapped_over_another() {
        let p = reserve(2) as usize;
        let (a, b) = (allocate(2), allocate(1));
        let (first, second) = (pool_of(a[0]), pool_of(b[0]));
        {
            let mut physical = physical();
            let slice = |page| physical.pages[&page].clone();
            let (old, new) = (slice(a[0]), slice(b[0]));
            assert!(map(&mut physical, p, 2 * PAGE, old));
            assert!(trips("a view over another").is_empty());
            // Over the second page of the first view: the mapping paths unmap first, this does not.
            assert!(map(&mut physical, p + PAGE, PAGE, new));
            unmap(&mut physical, p, 2 * PAGE);
        }
        assert_eq!(trips("a view over another"), [(second, first)]);
        assert_eq!(XMemFreePhysicalPages(2, a.as_ptr()), 1);
        assert_eq!(XMemFreePhysicalPages(1, b.as_ptr()), 1);
    }

    #[test]
    fn title_memory_is_found_in_its_pools_own_mapping() {
        let (a, b) = (allocate(3), allocate(1));
        let r = reserve(5);
        // Pages 1 and 2 of the first allocation, then its page 0, then the second allocation's page.
        assert_eq!(XMemMapPhysicalPages(r, 2, a[1..].as_ptr()), r);
        assert_eq!(XMemMapPhysicalPages(at(r, 2), 1, a.as_ptr()), at(r, 2));
        assert_eq!(XMemMapPhysicalPages(at(r, 3), 1, b.as_ptr()), at(r, 3));
        let base = |page: usize| physical().pages.get(&page).expect("known page").pool.info.base;
        let r = r as usize;
        assert_eq!(in_pool(r + 5, 2 * PAGE - 5), Some(base(a[0]) + PAGE + 5));
        assert_eq!(in_pool(r + 2 * PAGE, PAGE), Some(base(a[0])));
        assert_eq!(in_pool(r + 3 * PAGE + 8, 16), Some(base(b[0]) + 8));
        // Not in the pool's order, of two pools, past what is mapped, and no pool's at all.
        assert_eq!(in_pool(r + PAGE, 2 * PAGE), None);
        assert_eq!(in_pool(r + 2 * PAGE, 2 * PAGE), None);
        assert_eq!(in_pool(r + 3 * PAGE, 2 * PAGE), None);
        assert_eq!(in_pool(r + 4 * PAGE, 8), None);
        assert_eq!(XMemMapPhysicalPages(r as *mut c_void, 5, std::ptr::null()), r as *mut c_void);
        assert_eq!(XMemFreePhysicalPages(3, a.as_ptr()), 1);
        assert_eq!(XMemFreePhysicalPages(1, b.as_ptr()), 1);
    }

    /// Pages mapped where nothing is (outside every region) are claimed with a fixed reservation first, so a
    /// mapping another thread got there meanwhile would be refused, not replaced; a free hole still maps.
    #[cfg(target_vendor = "apple")]
    #[test]
    fn pages_map_into_a_free_hole_after_claiming_it() {
        let a = allocate(1);
        // A hole, 64 KiB aligned, outside every region: address space reserved and given back at once.
        // SAFETY: fresh address space, given back right away.
        let raw = unsafe { mem::reserve(None, 2 * PAGE) }.expect("reserved");
        // SAFETY: the reservation just made.
        unsafe { mem::release(raw, 2 * PAGE) }.expect("released");
        let hole = (raw as usize).next_multiple_of(PAGE) as *mut c_void;
        assert!(mem::query(hole as usize).is_none_or(|r| r.base >= hole as usize + PAGE));
        assert_eq!(XMemMapPhysicalPages(hole, 1, a.as_ptr()), hole);
        assert!(pool_backed(hole as usize, PAGE));
        assert_eq!(XMemMapPhysicalPages(hole, 1, std::ptr::null()), hole);
        // SAFETY: what the unmap left (a reservation of ours).
        let _ = unsafe { mem::release(hole.cast(), PAGE) };
        assert_eq!(XMemFreePhysicalPages(1, a.as_ptr()), 1);
    }

    #[test]
    fn pool_backed_memory_is_where_a_view_shows() {
        let a = allocate(1);
        let r = reserve(3);
        assert_eq!(XMemMapPhysicalPages(at(r, 1), 1, a.as_ptr()), at(r, 1));
        let base = r as usize;
        assert!(!pool_backed(base, PAGE));
        assert!(pool_backed(base + PAGE - 1, 2));
        assert!(pool_backed(base + PAGE + 8, 8));
        assert!(!pool_backed(base + 2 * PAGE, PAGE));
        assert!(pool_backed(base, 3 * PAGE));
        assert_eq!(XMemMapPhysicalPages(at(r, 1), 1, std::ptr::null()), at(r, 1));
        assert!(!pool_backed(base, 3 * PAGE));
        assert_eq!(XMemFreePhysicalPages(1, a.as_ptr()), 1);
    }

    #[cfg(target_vendor = "apple")]
    #[test]
    fn pages_the_pager_lets_go_are_given_back() {
        let tmp = std::env::temp_dir();
        // A pool as the title's pager makes it: a file here, all its pages in one view.
        let file = PagePool::new_file_backed(8 * PAGE, &tmp).expect("file pool");
        let info = PoolInfo {
            id: usize::MAX - 90,
            base: file.base().expect("mapped") as usize,
            len: file.len(),
            memory_entry: Some(file.memory_entry()),
            file_backed: true,
        };
        let pool = Arc::new(Pool {
            pool: std::mem::ManuallyDrop::new(file),
            info,
            owner: None,
            backs: false,
        });
        let pages = physical().number(&pool, 8);
        let (view, window) = (reserve(8), reserve(8));
        assert_eq!(XMemMapPhysicalPages(view, 8, pages.as_ptr()), view);
        physical().pager = Some(Pager {
            pool: pool.clone(),
            view: (view as usize, 8 * PAGE),
            let_go: Default::default(),
            giving: None,
        });
        GIVE_BACK.store(GIVE_BACK_ON, Ordering::Relaxed);
        let waiting = || physical().pager.as_ref().map(|p| p.let_go.due(u64::MAX, 64, 64));
        // Pages 2, 3, 5 and 6 go under the window, as the pager's flush maps them, and are written.
        assert_eq!(XMemMapPhysicalPages(window, 2, pages[2..].as_ptr()), window);
        assert!(map_alias(at(window, 4) as u64, at(view, 5) as u64, 2 * PAGE as u64));
        for k in [0, 1, 4, 5] {
            // SAFETY: mapped read-write just above.
            unsafe { at(window, k).cast::<u8>().write(0x44) };
        }
        assert_eq!(waiting(), Some(vec![]));
        // The pager unmaps three of them: those are let go.
        assert_eq!(XMemMapPhysicalPages(window, 2, std::ptr::null()), window);
        assert!(map_alias(at(window, 5) as u64, 0, PAGE as u64));
        assert_eq!(waiting(), Some(vec![(2, 2), (6, 1)]));
        // One is handed out again and a storage read is pointed at another: both have owners.
        assert_eq!(XMemMapPhysicalPages(at(window, 7), 1, pages[3..].as_ptr()), at(window, 7));
        assert!(write_physical(&pages[6..7], 0, &[9]));
        assert_eq!(waiting(), Some(vec![(2, 1)]));
        // The last is given back, but not before it has waited.
        assert!(give_back_due(u64::MAX) == Pass::Idle);
        assert_eq!(waiting(), Some(vec![(2, 1)]));
        // Nor while a GPU buffer covers it: it keeps its bytes and is asked about again.
        static COVERED: AtomicUsize = AtomicUsize::new(0);
        set_give_back_veto(|address, len| (address..address + len).contains(&COVERED.load(Ordering::Relaxed)));
        COVERED.store(pool.info.base + 2 * PAGE + 5, Ordering::Relaxed);
        assert!(give_back_due(0) == Pass::Idle);
        assert_eq!(waiting(), Some(vec![(2, 1)]));
        // SAFETY: the view shows all eight pages read-write.
        assert_eq!(unsafe { at(view, 2).cast::<u8>().read() }, 0x44);
        COVERED.store(0, Ordering::Relaxed);
        // (A page that waits again is not due in the pass that asked, nor in the same millisecond.)
        let tick = || std::thread::sleep(std::time::Duration::from_millis(3));
        tick();
        // Nor when something comes to cover it between the question and the hole.
        static STARTS: AtomicUsize = AtomicUsize::new(0);
        static DONE: AtomicUsize = AtomicUsize::new(0);
        set_give_back_hole(
            |_, _| STARTS.fetch_add(1, Ordering::Relaxed) != 0,
            || {
                DONE.fetch_add(1, Ordering::Relaxed);
            },
        );
        assert!(give_back_due(0) == Pass::Idle);
        assert_eq!(waiting(), Some(vec![(2, 1)]));
        assert_eq!((STARTS.load(Ordering::Relaxed), DONE.load(Ordering::Relaxed)), (1, 0));
        // SAFETY: the view shows all eight pages read-write.
        assert_eq!(unsafe { at(view, 2).cast::<u8>().read() }, 0x44);
        tick();
        assert!(give_back_due(0) == Pass::Idle);
        assert_eq!(waiting(), Some(vec![]));
        assert_eq!((STARTS.load(Ordering::Relaxed), DONE.load(Ordering::Relaxed)), (2, 1));
        // It reads as zeros where the file system makes holes; the others kept their bytes.
        let holes = !matches!(mem::try_give_back(&tmp), Err(seen) if seen.starts_with("the hole"));
        // SAFETY: the view shows all eight pages read-write; window page 7 was mapped above.
        unsafe {
            if holes {
                assert_eq!(at(view, 2).cast::<u8>().read(), 0);
            }
            assert_eq!(at(view, 3).cast::<u8>().read(), 0x44);
            assert_eq!(at(window, 7).cast::<u8>().read(), 0x44);
            assert_eq!(at(view, 5).cast::<u8>().read(), 0x44);
            assert_eq!(at(view, 6).cast::<u8>().read(), 9);
        }
        // A page mapped while a hole is being made under it: the mapping call returns once the hole
        // is made, so that what the new owner writes is not lost to it.
        physical().pager.as_mut().expect("set above").giving = Some((2, 1));
        let hole = std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(60));
            let mut table = physical();
            table.pager.as_mut().expect("set above").giving = None;
            table.holes += 1;
            HOLE_DONE.notify_all();
        });
        let began = std::time::Instant::now();
        assert_eq!(XMemMapPhysicalPages(at(window, 2), 1, pages[2..].as_ptr()), at(window, 2));
        assert!(began.elapsed() >= std::time::Duration::from_millis(50), "{:?}", began.elapsed());
        hole.join().expect("the hole's thread");
        // One that meets no hole does not wait.
        let began = std::time::Instant::now();
        assert_eq!(XMemMapPhysicalPages(at(window, 3), 1, pages[4..].as_ptr()), at(window, 3));
        assert!(began.elapsed() < std::time::Duration::from_millis(50), "{:?}", began.elapsed());
        GIVE_BACK.store(GIVE_BACK_OFF, Ordering::Relaxed);
        physical().pager = None;
        assert_eq!(XMemMapPhysicalPages(window, 8, std::ptr::null()), window);
        assert_eq!(XMemMapPhysicalPages(view, 8, std::ptr::null()), view);
        assert_eq!(XMemFreePhysicalPages(pages.len(), pages.as_ptr()), 1);
    }

    #[test]
    fn freed_page_numbers_are_given_again_once_unmapped() {
        // A physical page table of its own: other tests allocate and free at the same time.
        let mut physical = Physical {
            next_page: 0x10_0000,
            ..Default::default()
        };
        let pool = |n| Arc::new(Pool::new(n * PAGE).expect("pool"));
        let a = physical.number(&pool(2), 2);
        assert_eq!(a, [0x10_0000, 0x10_0010]);
        physical.free_number(a[1]);
        physical.free_number(a[0]);
        let b = physical.number(&pool(3), 3);
        assert_eq!(b, [a[0], a[1], 0x10_0020], "freed numbers first, lowest first");

        let p = reserve(1) as usize;
        let slice = physical.pages[&b[0]].clone();
        assert!(map(&mut physical, p, PAGE, slice));
        physical.free_number(b[0]);
        assert!(!physical.pages.contains_key(&b[0]));
        assert_eq!(
            physical.number(&pool(1), 1),
            [0x10_0030],
            "a number still mapped is not given again"
        );
        unmap(&mut physical, p, PAGE);
        assert_eq!(physical.number(&pool(1), 1), [b[0]], "unmapped, it is");
    }

    #[test]
    fn page_numbers_past_25_bits_are_named() {
        assert_eq!(number_kept(0x10_0000), None);
        assert_eq!(number_kept((1 << 25) - FRAMES), None);
        assert_eq!(number_kept(1 << 25), Some(0));
        assert_eq!(number_kept((1 << 25) + 0x10_0000), Some(0x10_0000));
    }
}
