//! Watches on title memory: every store into a watched range is logged with the code and thread that made
//! it (`BAREMETAL_WATCH_WRITES`), and chosen words are logged every few seconds (`BAREMETAL_WATCH_WORDS`).
//!
//! Why. Phone runs ended on title objects whose first word read 0x100000000: a job the job runner called
//! (0x70062eba80 in builds 202612120206 and 1022's first launch, the same address with the same registers)
//! and an object whose vtable was read through it (0x7004d97a40 in build 1022). The memory around both held
//! 32-byte records of another kind, written by the title's CPU code. The same build writes the same records
//! over the same addresses, so a watch armed from boot sees every owner the memory has before the end.
//!
//! Never over pool-backed memory. Committed `XMemVirtualAlloc` memory and mapped physical pages (the title's
//! heaps among them) are pool-backed, and the GPU backend wraps that memory in Metal buffers. A page made
//! read-only there loses the GPU's writes into the buffers that wrap it: in build 202612151500 the title's GPU
//! sync slots never advanced while the watch held two heap pages of the same 64 MiB read-only, and the run
//! froze at a cutscene; with the watch off they advanced. Such pages are refused, with one warning per range.
//! What stays watchable is title memory no pool backs: the image's own sections, stacks, host heap blocks.
//!
//! How. The host pages holding a range are made read-only once the title has committed them (read-write)
//! and no pool backs them. A store into them faults; the handler notes the address, the code (pc, lr and the frame
//! records of the thread's own stack) and the thread, makes the page writable and lets the store run again.
//! The watch's thread makes opened pages read-only again every `RESHUT`, logs the notes, and every `LOOK`
//! looks at the ranges' pages again: pages committed since are armed, pages the host mapped anew are made
//! read-only again, pages no longer committed or now pool-backed are let go. Per range the first `most` stores are logged, then
//! only stores by code not seen storing there before. Stores into the pages outside every range are counted.
//!
//! Limits. A store into a page in the `RESHUT` after another store into it is not seen (the page is open).
//! The kernel does not fault on its own writes into a read-only page: a file read into those pages fails
//! (EFAULT) while they are watched. Between the
//! look that finds a page read-write and making it read-only, the host may decommit it: it is then readable
//! until the next look. The handler goes in front of the others (the runtime's take every fault in lifted
//! code) when the first page is armed; if another handler comes in front later, every page is let go and
//! the watch ends. At most `MOST_RANGES` ranges and `MOST_PAGES` pages. Off by default.

use std::time::Duration;

/// Between two shuts of the opened pages and two drains of the notes.
pub const RESHUT: Duration = Duration::from_millis(1);
/// Between two looks at the ranges' pages, and the words' period.
pub const LOOK: Duration = Duration::from_millis(100);
pub const WORDS_EVERY: Duration = Duration::from_secs(5);
/// Ranges and words at most, a range's bytes at most, stores logged per range by default and at most.
pub const MOST_RANGES: usize = 8;
pub const MOST_LEN: u64 = 0x1_0000;
pub const MOST_DEFAULT: u32 = 64;
pub const MOST_STORES: u32 = 4096;
pub const MOST_WORDS: u32 = 16;
/// Lines of stores at most, for all ranges together.
pub const MOST_LINES: u32 = 2048;

/// A title address: as is, or an offset into the title's main image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    At(u64),
    Image(u64),
}

impl Place {
    /// `0x70062eba80` or `image+0x9a631e0` (hex, `0x` optional).
    pub fn parse(s: &str) -> Result<Place, String> {
        let s = s.trim();
        let hex = |v: &str| {
            let v = v.trim();
            u64::from_str_radix(v.strip_prefix("0x").unwrap_or(v), 16)
                .map_err(|_| format!("{s}: not a hex address"))
        };
        match s.strip_prefix("image+") {
            Some(off) => hex(off).map(Place::Image),
            None => hex(s).map(Place::At),
        }
    }

    /// The address, once the image's base is known (for an image offset).
    pub fn resolve(self, image: Option<u64>) -> Option<u64> {
        match self {
            Place::At(at) => Some(at),
            Place::Image(off) => image.map(|base| base + off),
        }
    }
}

impl std::fmt::Display for Place {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Place::At(at) => write!(f, "{at:#x}"),
            Place::Image(off) => write!(f, "image+{off:#x}"),
        }
    }
}

/// A range `BAREMETAL_WATCH_WRITES` asks for: `<place>:<len>[:<stores logged>]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Asked {
    pub at: Place,
    pub len: u64,
    pub most: u32,
}

/// `BAREMETAL_WATCH_WRITES`: ranges separated by commas; unset, empty, `0` or `off` is none.
pub fn parse_writes(raw: Option<&str>) -> Result<Vec<Asked>, String> {
    let raw = match raw.map(str::trim) {
        None | Some("" | "0" | "off") => return Ok(Vec::new()),
        Some(raw) => raw,
    };
    let ranges = raw
        .split(',')
        .map(|item| {
            let mut parts = item.split(':');
            let at = Place::parse(parts.next().unwrap_or(""))?;
            let len = parts
                .next()
                .ok_or_else(|| format!("{item}: <address>:<len>[:<stores>]"))?
                .trim();
            let len = match len.strip_prefix("0x") {
                Some(h) => u64::from_str_radix(h, 16),
                None => len.parse(),
            }
            .ok()
            .filter(|l| (1..=MOST_LEN).contains(l))
            .ok_or_else(|| format!("{item}: a length from 1 to {MOST_LEN:#x}"))?;
            let most = match parts.next() {
                None => MOST_DEFAULT,
                Some(n) => n
                    .trim()
                    .parse()
                    .ok()
                    .filter(|n| (1..=MOST_STORES).contains(n))
                    .ok_or_else(|| format!("{item}: stores to log from 1 to {MOST_STORES}"))?,
            };
            if parts.next().is_some() {
                return Err(format!("{item}: <address>:<len>[:<stores>]"));
            }
            Ok(Asked { at, len, most })
        })
        .collect::<Result<Vec<_>, String>>()
        .map_err(|e| format!("BAREMETAL_WATCH_WRITES: {e}"))?;
    if ranges.len() > MOST_RANGES {
        return Err(format!(
            "BAREMETAL_WATCH_WRITES: {MOST_RANGES} ranges at most"
        ));
    }
    Ok(ranges)
}

/// Words `BAREMETAL_WATCH_WORDS` asks for: `<place>[*][:<qwords>]`; `*` reads the pointer at the place and
/// logs the words it points to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Words {
    pub at: Place,
    pub through: bool,
    pub n: u32,
}

/// `BAREMETAL_WATCH_WORDS`: entries separated by commas; unset, empty, `0` or `off` is none.
pub fn parse_words(raw: Option<&str>) -> Result<Vec<Words>, String> {
    let raw = match raw.map(str::trim) {
        None | Some("" | "0" | "off") => return Ok(Vec::new()),
        Some(raw) => raw,
    };
    let words = raw
        .split(',')
        .map(|item| {
            let (place, n) = item.split_once(':').unwrap_or((item, "4"));
            let (place, through) = match place.trim().strip_suffix('*') {
                Some(p) => (p, true),
                None => (place, false),
            };
            let n = n
                .trim()
                .parse()
                .ok()
                .filter(|n| (1..=MOST_WORDS).contains(n))
                .ok_or_else(|| format!("{item}: words from 1 to {MOST_WORDS}"))?;
            Ok(Words {
                at: Place::parse(place)?,
                through,
                n,
            })
        })
        .collect::<Result<Vec<_>, String>>()
        .map_err(|e| format!("BAREMETAL_WATCH_WORDS: {e}"))?;
    if words.len() > MOST_RANGES {
        return Err(format!(
            "BAREMETAL_WATCH_WORDS: {MOST_RANGES} entries at most"
        ));
    }
    Ok(words)
}

/// The host pages that hold `[at, at + len)`: the first page's address and how many.
pub fn pages_of(at: u64, len: u64, page: u64) -> (u64, u64) {
    let first = at & !(page - 1);
    let end = at.saturating_add(len).next_multiple_of(page);
    (first, (end - first) / page)
}

/// `+0x10` or `-0x10`.
pub fn signed(offset: i64) -> String {
    if offset < 0 {
        format!("-{:#x}", -offset)
    } else {
        format!("+{offset:#x}")
    }
}

/// The host pages of `[at, at + len)` that may be made read-only, and those that may not: the pages
/// `pool_backed` says pool-backed memory holds, which Metal buffers wrap (module docs).
pub fn armable(
    at: u64,
    len: u64,
    page: u64,
    pool_backed: &dyn Fn(u64) -> bool,
) -> (Vec<u64>, Vec<u64>) {
    let (first, n) = pages_of(at, len, page);
    (0..n)
        .map(|i| first + i * page)
        .partition(|&p| !pool_backed(p))
}

/// What the drain does with a store into a range: log it as one of the first, log it as by new code, or
/// only count it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    First,
    NewCode,
    Counted,
}

/// A range's log so far: stores seen and the code seen storing.
#[derive(Default, Debug)]
pub struct Tally {
    pub seen: u64,
    pub code: std::collections::HashSet<u64>,
}

impl Tally {
    /// What to do with a store by `pc` into a range that logs its first `most` stores.
    pub fn store(&mut self, pc: u64, most: u32) -> Verdict {
        self.seen += 1;
        let new = self.code.insert(pc);
        if self.seen <= u64::from(most) {
            Verdict::First
        } else if new {
            Verdict::NewCode
        } else {
            Verdict::Counted
        }
    }
}

#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
mod sys {
    use super::*;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
    use std::sync::{Mutex, OnceLock};
    use std::time::Instant;

    /// Watched pages at most.
    pub const MOST_PAGES: usize = 64;
    /// A watched page's address (0: none).
    static PAGES: [AtomicU64; MOST_PAGES] = [const { AtomicU64::new(0) }; MOST_PAGES];
    /// 1 while a fault has made the page writable and the watch's thread has not made it read-only again.
    static OPENED: [AtomicU8; MOST_PAGES] = [const { AtomicU8::new(0) }; MOST_PAGES];
    static PAGE: AtomicU64 = AtomicU64::new(0);

    /// The notes: a ring of slots the handler fills and the watch's thread reads.
    const SLOTS: u64 = 256;
    const FRAMES: usize = 8;
    const SEQ: usize = 0;
    const ADDR: usize = 1;
    const PC: usize = 2;
    const LR: usize = 3;
    const NAME: usize = 4;
    const FRAME: usize = NAME + 4;
    const FIELDS: usize = FRAME + FRAMES;
    static HEAD: AtomicU64 = AtomicU64::new(0);
    static RING: [[AtomicU64; FIELDS]; SLOTS as usize] =
        [const { [const { AtomicU64::new(0) }; FIELDS] }; SLOTS as usize];

    const SIGNALS: [libc::c_int; 2] = [libc::SIGBUS, libc::SIGSEGV];
    static BEFORE: [OnceLock<libc::sigaction>; 2] = [const { OnceLock::new() }; 2];

    /// The handler's whole work for a fault at `addr`: `true` if it was a store into a watched page, which
    /// can run again now. Only atomics, reads of the thread's own stack and `mprotect`.
    ///
    /// # Safety
    /// On the faulting thread, in the signal handler, with the handler's context.
    unsafe fn ours(addr: u64, context: *mut c_void) -> bool {
        let page = PAGE.load(Ordering::Acquire);
        if page == 0 {
            return false;
        }
        let Some(k) = (0..MOST_PAGES).find(|&k| {
            let at = PAGES[k].load(Ordering::Acquire);
            at != 0 && addr.wrapping_sub(at) < page
        }) else {
            return false;
        };
        let at = PAGES[k].load(Ordering::Acquire);
        // SAFETY: a page this watch made read-only; the call changes only its protection.
        if unsafe {
            libc::mprotect(
                at as *mut c_void,
                page as usize,
                libc::PROT_READ | libc::PROT_WRITE,
            )
        } != 0
        {
            // It cannot be opened: give it up, so the fault goes to the handler before.
            PAGES[k].store(0, Ordering::Release);
            return false;
        }
        OPENED[k].store(1, Ordering::Release);
        let n = HEAD.fetch_add(1, Ordering::Relaxed);
        let slot = &RING[(n % SLOTS) as usize];
        slot[SEQ].store(0, Ordering::Release);
        // SAFETY: the context is the handler's; only the thread's own stack is read.
        unsafe {
            let machine = (*(context as *const libc::ucontext_t)).uc_mcontext;
            let (pc, lr, mut fp, sp) = (
                (*machine).__ss.__pc,
                (*machine).__ss.__lr,
                (*machine).__ss.__fp,
                (*machine).__ss.__sp,
            );
            slot[ADDR].store(addr, Ordering::Relaxed);
            slot[PC].store(pc, Ordering::Relaxed);
            slot[LR].store(lr, Ordering::Relaxed);
            let me = libc::pthread_self();
            let mut name = [0u8; 32];
            libc::pthread_getname_np(me, name.as_mut_ptr().cast(), name.len());
            for (j, word) in name.as_chunks::<8>().0.iter().enumerate() {
                slot[NAME + j].store(u64::from_le_bytes(*word), Ordering::Relaxed);
            }
            let top = libc::pthread_get_stackaddr_np(me) as u64;
            let low = top.saturating_sub(libc::pthread_get_stacksize_np(me) as u64);
            let mut j = 0;
            if sp >= low && sp < top {
                while j < FRAMES && fp >= sp && fp.is_multiple_of(8) && fp + 16 <= top {
                    let (next, ret) = ((fp as *const u64).read(), ((fp + 8) as *const u64).read());
                    slot[FRAME + j].store(ret, Ordering::Relaxed);
                    j += 1;
                    if next <= fp {
                        break;
                    }
                    fp = next;
                }
            }
            for rest in j..FRAMES {
                slot[FRAME + rest].store(0, Ordering::Relaxed);
            }
        }
        slot[SEQ].store(n + 1, Ordering::Release);
        true
    }

    unsafe extern "C" fn on_fault(
        signal: libc::c_int,
        info: *mut libc::siginfo_t,
        context: *mut c_void,
    ) {
        // SAFETY: the kernel's arguments to a handler set with SA_SIGINFO; `errno` is the thread's.
        unsafe {
            let errno = *libc::__error();
            let mine = ours((*info).si_addr as u64, context);
            *libc::__error() = errno;
            if mine {
                return;
            }
            let before = SIGNALS
                .iter()
                .position(|&s| s == signal)
                .and_then(|i| BEFORE[i].get());
            match before {
                Some(old)
                    if old.sa_sigaction != libc::SIG_DFL && old.sa_sigaction != libc::SIG_IGN =>
                {
                    if old.sa_flags & libc::SA_SIGINFO != 0 {
                        let handler: unsafe extern "C" fn(
                            libc::c_int,
                            *mut libc::siginfo_t,
                            *mut c_void,
                        ) = std::mem::transmute(old.sa_sigaction);
                        handler(signal, info, context);
                    } else {
                        let handler: unsafe extern "C" fn(libc::c_int) =
                            std::mem::transmute(old.sa_sigaction);
                        handler(signal);
                    }
                }
                // No handler before: the fault comes again once this returns and ends the process as it would have.
                Some(old) => {
                    libc::sigaction(signal, old, std::ptr::null_mut());
                }
                None => {
                    libc::signal(signal, libc::SIG_DFL);
                }
            }
        }
    }

    /// Puts the watch's handler in front of the handlers of bus and segmentation faults.
    fn install() -> bool {
        for (i, &signal) in SIGNALS.iter().enumerate() {
            // SAFETY: plain calls with structures of the right size; the old action is kept before the new
            // one can run.
            unsafe {
                let mut old: libc::sigaction = std::mem::zeroed();
                if libc::sigaction(signal, std::ptr::null(), &mut old) != 0 {
                    return false;
                }
                if old.sa_sigaction == on_fault as *const () as usize {
                    continue;
                }
                let _ = BEFORE[i].set(old);
                let mut new: libc::sigaction = std::mem::zeroed();
                new.sa_sigaction = on_fault as *const () as usize;
                new.sa_flags = libc::SA_SIGINFO;
                libc::sigemptyset(&mut new.sa_mask);
                if libc::sigaction(signal, &new, std::ptr::null_mut()) != 0 {
                    return false;
                }
            }
        }
        true
    }

    /// A range being watched.
    struct Range {
        /// What the log calls it, and the address offsets are told from.
        name: String,
        origin: u64,
        at: Place,
        len: u64,
        most: u32,
        tally: Tally,
        /// `at` resolved, once the image's base is known.
        start: Option<u64>,
        /// Pool-backed memory holds some of it, and the warning was given.
        refused: bool,
    }

    struct State {
        ranges: Vec<Range>,
        words: Vec<Words>,
        lines: u32,
        elsewhere: u64,
        rearmed: u64,
        /// The handler was put in place; another came in front of it since.
        installed: bool,
        displaced: bool,
    }

    static STATE: Mutex<State> = Mutex::new(State {
        ranges: Vec::new(),
        words: Vec::new(),
        lines: MOST_LINES,
        elsewhere: 0,
        rearmed: 0,
        installed: false,
        displaced: false,
    });
    static THREAD: std::sync::Once = std::sync::Once::new();

    fn state() -> std::sync::MutexGuard<'static, State> {
        STATE.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn page() -> u64 {
        // SAFETY: plain query.
        unsafe { libc::sysconf(libc::_SC_PAGESIZE) as u64 }
    }

    /// Watches the stores into `[at, at + len)` (a title address), logging the first `most` and then those
    /// by new code, with offsets from `at`. The pages are armed once committed, if no pool backs them.
    fn watch(name: String, at: Place, len: u64, most: u32) -> Result<(), String> {
        {
            let mut state = state();
            if state.ranges.len() >= MOST_RANGES {
                return Err(format!("{} ranges are watched already", state.ranges.len()));
            }
            state.ranges.push(Range {
                name,
                origin: 0,
                at,
                len,
                most,
                tally: Tally::default(),
                start: None,
                refused: false,
            });
        }
        start_thread()
    }

    fn start_thread() -> Result<(), String> {
        let mut result = Ok(());
        THREAD.call_once(|| {
            PAGE.store(page(), Ordering::Release);
            if let Err(e) = std::thread::Builder::new()
                .name("write watch".into())
                .spawn(|| {
                    crate::thread_class::bookkeeping();
                    run()
                })
            {
                result = Err(format!("no thread for the watch: {e}"));
            }
        });
        result
    }

    /// Whether the watch's handler is the one the kernel calls first.
    fn in_front() -> bool {
        SIGNALS.iter().all(|&signal| {
            // SAFETY: reads the current action.
            unsafe {
                let mut now: libc::sigaction = std::mem::zeroed();
                libc::sigaction(signal, std::ptr::null(), &mut now) == 0
                    && now.sa_sigaction == on_fault as *const () as usize
            }
        })
    }

    /// Whether pages may be armed: the handler is put in front at the first page (after the runtime's own
    /// handlers, which take every fault in lifted code), and must still be in front. If another handler came
    /// in front since, every page is let go for good: a store into one would reach that handler first.
    fn may_arm(state: &mut State, page: u64) -> bool {
        if state.displaced {
            return false;
        }
        if !state.installed {
            state.installed = install();
            if !state.installed {
                state.displaced = true;
                tracing::warn!(
                    "write watch: the fault handler could not be put in place; nothing watched"
                );
                return false;
            }
        }
        if in_front() {
            return true;
        }
        state.displaced = true;
        for k in 0..MOST_PAGES {
            let at = PAGES[k].load(Ordering::Acquire);
            if at != 0 && committed(at, true) {
                // SAFETY: a page this watch made read-only; back to read-write.
                unsafe {
                    libc::mprotect(
                        at as *mut c_void,
                        page as usize,
                        libc::PROT_READ | libc::PROT_WRITE,
                    )
                };
            }
            PAGES[k].store(0, Ordering::Release);
            OPENED[k].store(0, Ordering::Release);
        }
        tracing::warn!(
            "write watch: another fault handler came in front of the watch's; nothing watched from now on"
        );
        false
    }

    /// Makes every watched page read-only again that a fault opened.
    fn reshut(page: u64) {
        for k in 0..MOST_PAGES {
            let at = PAGES[k].load(Ordering::Acquire);
            if at != 0 && OPENED[k].swap(0, Ordering::AcqRel) == 1 {
                // SAFETY: a page this watch watches; the call changes only its protection.
                unsafe { libc::mprotect(at as *mut c_void, page as usize, libc::PROT_READ) };
            }
        }
    }

    /// Whether host page `at` is committed title memory: mapped, readable, and read-write unless this watch
    /// made it read-only.
    fn committed(at: u64, ours: bool) -> bool {
        use baremetal_platform::mem::{Protect, query};
        query(at as usize).is_some_and(|r| {
            r.protect == Protect::READ_WRITE || (ours && r.protect == Protect::READ)
        })
    }

    /// Looks at the ranges' pages: arms those committed since that no pool backs, makes those the host mapped
    /// anew read-only again, lets go those no longer committed or now pool-backed.
    fn look(state: &mut State, page: u64, image: Option<u64>) {
        // The pages wanted: each range's pages that no pool backs (module docs).
        let pool_backed =
            |p: u64| crate::modules::xmem_physical::pool_backed(p as usize, page as usize);
        let mut wanted: Vec<u64> = Vec::new();
        for r in &mut state.ranges {
            if r.start.is_none() {
                r.start = r.at.resolve(image);
                if r.origin == 0 {
                    r.origin = r.start.unwrap_or(0);
                }
            }
            let Some(start) = r.start else { continue };
            let (pages, refused) = armable(start, r.len, page, &pool_backed);
            if let Some(&first) = refused.first()
                && !r.refused
            {
                r.refused = true;
                tracing::warn!(
                    "write watch: {} [{start:#x}, {:#x}) is not watched where pool-backed memory holds it (from page {first:#x}, {} of {} pages): Metal buffers wrap that memory and a read-only page there loses the GPU's writes",
                    r.name,
                    start + r.len,
                    refused.len(),
                    refused.len() + pages.len(),
                );
            }
            for p in pages {
                if !wanted.contains(&p) {
                    wanted.push(p);
                }
            }
        }
        let places: Vec<u64> = wanted
            .into_iter()
            .filter(|&p| committed(p, PAGES.iter().any(|w| w.load(Ordering::Relaxed) == p)))
            .collect();
        // Let go: pages no longer wanted, committed, or free of pools.
        for k in 0..MOST_PAGES {
            let at = PAGES[k].load(Ordering::Acquire);
            if at == 0 || places.contains(&at) {
                continue;
            }
            // Writable first, forgotten then: a store in between must not reach the handlers after this one.
            if OPENED[k].load(Ordering::Acquire) == 0 && committed(at, true) {
                // SAFETY: a page this watch made read-only; back to read-write.
                unsafe {
                    libc::mprotect(
                        at as *mut c_void,
                        page as usize,
                        libc::PROT_READ | libc::PROT_WRITE,
                    )
                };
            }
            PAGES[k].store(0, Ordering::Release);
            OPENED[k].store(0, Ordering::Release);
        }
        // Arm: new pages, and watched pages the host made read-write without a fault.
        if places.is_empty() || !may_arm(state, page) {
            return;
        }
        for &at in &places {
            let k = match (0..MOST_PAGES).find(|&k| PAGES[k].load(Ordering::Relaxed) == at) {
                Some(k) => {
                    if OPENED[k].load(Ordering::Acquire) == 1 || !committed(at, false) {
                        continue;
                    }
                    state.rearmed += 1;
                    k
                }
                None => {
                    let Some(k) = (0..MOST_PAGES).find(|&k| PAGES[k].load(Ordering::Relaxed) == 0)
                    else {
                        continue;
                    };
                    PAGES[k].store(at, Ordering::Release);
                    k
                }
            };
            OPENED[k].store(0, Ordering::Release);
            // SAFETY: committed title memory no pool backs; only its protection changes.
            unsafe { libc::mprotect(at as *mut c_void, page as usize, libc::PROT_READ) };
        }
    }

    /// The calls a note's frames name, innermost first.
    fn named(frames: &[u64]) -> String {
        let mut text = String::new();
        for (i, &frame) in frames.iter().filter(|&&f| f != 0).enumerate() {
            if i > 0 {
                text.push_str(" < ");
            }
            crate::stall::host_frame(&mut text, frame);
        }
        text
    }

    /// Logs the notes from `*next` on.
    fn drain(state: &mut State, next: &mut u64) {
        let head = HEAD.load(Ordering::Acquire);
        if head.saturating_sub(*next) > SLOTS {
            state.elsewhere += head - *next - SLOTS;
            *next = head - SLOTS;
        }
        while *next < head {
            let slot = &RING[(*next % SLOTS) as usize];
            if slot[SEQ].load(Ordering::Acquire) != *next + 1 {
                // Still being written: the next drain takes it.
                break;
            }
            *next += 1;
            let field = |i: usize| slot[i].load(Ordering::Relaxed);
            let at = field(ADDR);
            let Some(r) = state
                .ranges
                .iter_mut()
                .find(|r| r.start.is_some_and(|s| at.wrapping_sub(s) < r.len))
            else {
                state.elsewhere += 1;
                continue;
            };
            let verdict = r.tally.store(field(PC), r.most);
            if verdict == Verdict::Counted || state.lines == 0 {
                continue;
            }
            state.lines -= 1;
            let name: Vec<u8> = (0..4)
                .flat_map(|j| field(NAME + j).to_le_bytes())
                .take_while(|&b| b != 0)
                .collect();
            let frames: Vec<u64> = (0..FRAMES).map(|j| field(FRAME + j)).collect();
            let now = baremetal_loader::native::read_word((at & !7) as usize)
                .map_or("-".to_string(), |v| format!("{v:#x}"));
            let (mut pc, mut lr) = (String::new(), String::new());
            crate::stall::host_frame(&mut pc, field(PC));
            crate::stall::host_frame(&mut lr, field(LR));
            tracing::warn!(
                "write watch: store {} at {at:#x} ({}{}) by {pc} (lr {lr}), calls {}; thread {:?}; the word there now {now}{}",
                r.tally.seen,
                r.name,
                signed(at.wrapping_sub(r.origin) as i64),
                named(&frames),
                String::from_utf8_lossy(&name),
                if verdict == Verdict::NewCode {
                    " (code new to this range)"
                } else {
                    ""
                },
            );
        }
    }

    /// The words `BAREMETAL_WATCH_WORDS` asks for, one line each.
    fn log_words(words: &[Words], image: Option<u64>) {
        let read = |at: u64| baremetal_loader::native::read_word(at as usize).map(|v| v as u64);
        for w in words {
            let Some(mut at) = w.at.resolve(image) else {
                continue;
            };
            let mut how = format!("{}", w.at);
            if w.through {
                match read(at) {
                    Some(p) => {
                        how = format!("*{} = {p:#x}", w.at);
                        at = p;
                    }
                    None => {
                        tracing::info!("write watch: words at {how}: the pointer cannot be read");
                        continue;
                    }
                }
            }
            let values: Vec<String> = (0..u64::from(w.n))
                .map(|i| read(at + i * 8).map_or("-".to_string(), |v| format!("{v:#x}")))
                .collect();
            tracing::info!("write watch: words at {how}: [{}]", values.join(", "));
        }
    }

    /// The watch's thread: opened pages read-only again every `RESHUT`, notes logged, pages looked at every
    /// `LOOK`, words logged every `WORDS_EVERY`.
    fn run() {
        let page = PAGE.load(Ordering::Acquire);
        let mut next = HEAD.load(Ordering::Acquire);
        let (mut looked, mut worded) = (Instant::now() - LOOK, Instant::now());
        let mut said = (0u64, 0u64, 0u64);
        loop {
            std::thread::sleep(RESHUT);
            let mut state = state();
            drain(&mut state, &mut next);
            reshut(page);
            if looked.elapsed() >= LOOK {
                looked = Instant::now();
                let image = crate::runtime::main_image().map(|b| b as u64);
                look(&mut state, page, image);
                if worded.elapsed() >= WORDS_EVERY {
                    worded = Instant::now();
                    log_words(&state.words, image);
                    let seen: u64 = state.ranges.iter().map(|r| r.tally.seen).sum();
                    let now = (seen, state.elsewhere, state.rearmed);
                    if now != said && !state.ranges.is_empty() {
                        said = now;
                        let armed = PAGES
                            .iter()
                            .filter(|p| p.load(Ordering::Relaxed) != 0)
                            .count();
                        tracing::info!(
                            stores = seen,
                            elsewhere = state.elsewhere,
                            rearmed = state.rearmed,
                            armed,
                            lines_left = state.lines,
                            "write watch: so far"
                        );
                    }
                }
            }
        }
    }

    /// At boot: the ranges of `BAREMETAL_WATCH_WRITES` and the words of `BAREMETAL_WATCH_WORDS`.
    pub fn start() {
        static STARTED: std::sync::Once = std::sync::Once::new();
        STARTED.call_once(|| {
            let writes = parse_writes(baremetal_core::switches::WATCH_WRITES.var().ok().as_deref());
            let words = parse_words(baremetal_core::switches::WATCH_WORDS.var().ok().as_deref());
            let (writes, words) = match (writes, words) {
                (Ok(a), Ok(b)) => (a, b),
                (Err(e), _) | (_, Err(e)) => return tracing::warn!("write watch: {e}; nothing watched"),
            };
            if writes.is_empty() && words.is_empty() {
                return;
            }
            state().words = words.clone();
            for asked in &writes {
                let name = format!("{}:{:#x}", asked.at, asked.len);
                if let Err(why) = watch(name, asked.at, asked.len, asked.most) {
                    return tracing::warn!("write watch: {why}; nothing watched");
                }
            }
            if let Err(why) = start_thread() {
                return tracing::warn!("write watch: {why}; nothing watched");
            }
            tracing::info!(
                ranges = writes.len(),
                words = words.len(),
                "write watch: stores into the ranges are logged once their pages are committed (BAREMETAL_WATCH_WRITES, BAREMETAL_WATCH_WORDS)"
            );
        });
    }
}

#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
pub use sys::start;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places() {
        assert_eq!(Place::parse("0x70062eba80"), Ok(Place::At(0x70_062e_ba80)));
        assert_eq!(Place::parse(" 7004d97a40 "), Ok(Place::At(0x70_04d9_7a40)));
        assert_eq!(
            Place::parse("image+0x9a631e0"),
            Ok(Place::Image(0x9a6_31e0))
        );
        assert!(Place::parse("image+zz").is_err());
        assert_eq!(
            Place::Image(0x10).resolve(Some(0x1_4000_0000)),
            Some(0x1_4000_0010)
        );
        assert_eq!(Place::Image(0x10).resolve(None), None);
        assert_eq!(Place::At(5).resolve(None), Some(5));
        assert_eq!(Place::Image(0x9a6_31e0).to_string(), "image+0x9a631e0");
    }

    #[test]
    fn the_writes_switch() {
        assert_eq!(parse_writes(None), Ok(vec![]));
        assert_eq!(parse_writes(Some(" off ")), Ok(vec![]));
        assert_eq!(
            parse_writes(Some("0x70062eba80:0x200,0x7004d97a40:256:100")),
            Ok(vec![
                Asked {
                    at: Place::At(0x70_062e_ba80),
                    len: 0x200,
                    most: MOST_DEFAULT
                },
                Asked {
                    at: Place::At(0x70_04d9_7a40),
                    len: 256,
                    most: 100
                },
            ])
        );
        assert_eq!(
            parse_writes(Some("image+0x100:8")),
            Ok(vec![Asked {
                at: Place::Image(0x100),
                len: 8,
                most: MOST_DEFAULT
            }])
        );
        assert!(parse_writes(Some("0x70062eba80")).is_err());
        assert!(parse_writes(Some("0x70062eba80:0")).is_err());
        assert!(parse_writes(Some("0x70062eba80:0x10001")).is_err());
        assert!(parse_writes(Some("0x70062eba80:8:0")).is_err());
        assert!(parse_writes(Some("0x70062eba80:8:1:2")).is_err());
        assert!(parse_writes(Some(&["1:1"; MOST_RANGES + 1].join(","))).is_err());
    }

    #[test]
    fn the_words_switch() {
        assert_eq!(parse_words(Some("")), Ok(vec![]));
        assert_eq!(
            parse_words(Some("image+0x9a631e0*:7,0x70062eba80")),
            Ok(vec![
                Words {
                    at: Place::Image(0x9a6_31e0),
                    through: true,
                    n: 7
                },
                Words {
                    at: Place::At(0x70_062e_ba80),
                    through: false,
                    n: 4
                },
            ])
        );
        assert!(parse_words(Some("image+0x9a631e0*:17")).is_err());
        assert!(parse_words(Some("image+0x9a631e0*:0")).is_err());
    }

    #[test]
    fn the_pages_of_a_range() {
        let page = 0x4000;
        assert_eq!(pages_of(0x70_062e_ba80, 0x200, page), (0x70_062e_8000, 1));
        assert_eq!(pages_of(0x70_062e_bf00, 0x200, page), (0x70_062e_8000, 2));
        assert_eq!(pages_of(0x70_062e_8000, 0x4000, page), (0x70_062e_8000, 1));
        assert_eq!(pages_of(0x70_062e_8000, 0x4001, page), (0x70_062e_8000, 2));
    }

    #[test]
    fn pool_backed_pages_are_never_armed() {
        let page = 0x4000;
        // Two pages, the second pool-backed (Metal wraps it): only the first may be made read-only.
        let pool = |p: u64| p >= 0x70_062e_c000;
        assert_eq!(
            armable(0x70_062e_bf00, 0x200, page, &pool),
            (vec![0x70_062e_8000], vec![0x70_062e_c000])
        );
        // All of it pool-backed, as the title's heap is: nothing armed.
        assert_eq!(
            armable(0x70_062e_ba40, 0x180, page, &|_| true),
            (vec![], vec![0x70_062e_8000])
        );
        // No pool: every page.
        assert_eq!(
            armable(0x1_4000_1000, 0x4001, page, &|_| false),
            (vec![0x1_4000_0000, 0x1_4000_4000], vec![])
        );
    }

    #[test]
    fn the_first_stores_then_new_code_only() {
        let mut tally = Tally::default();
        assert_eq!(tally.store(0xa, 2), Verdict::First);
        assert_eq!(tally.store(0xa, 2), Verdict::First);
        assert_eq!(tally.store(0xa, 2), Verdict::Counted);
        assert_eq!(tally.store(0xb, 2), Verdict::NewCode);
        assert_eq!(tally.store(0xb, 2), Verdict::Counted);
        assert_eq!(tally.seen, 5);
        assert_eq!(signed(-0x30), "-0x30");
        assert_eq!(signed(0x50), "+0x50");
    }
}
