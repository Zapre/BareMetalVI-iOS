//! A trap on the title's GPU command pages (`BAREMETAL_TRAP_COMMAND_PAGES`): a page the title has given
//! back is read-only for the CPU until the title takes it again, so whatever stores into it meanwhile
//! faults at the store, and the fault names the instruction and the thread.
//!
//! Why. The watch of [`super::command_pages`] found the lists of given-back pages written over with what
//! looks like vertex data, long arrays that run from one page into the next. It sees the damage within
//! milliseconds but not the writer. The writer is either code on the CPU (the title's own, lifted, or the
//! host's) or a shader on the GPU. A store by the CPU goes through the page table and a read-only page
//! stops it; the GPU's does not. So with the trap on, either a line names the storing instruction, or the
//! list goes bad with no such line and the writer is on the GPU.
//!
//! How. The watch's thread makes a page read-only (`mprotect`) when it sees the page's state is a fence
//! value, and writable again when the state is no longer one. A signal handler in front of the lifted
//! runtime's takes the fault of a store into such a page: it makes the page writable, notes the store in
//! a ring of words (nothing else is safe in a handler) and returns, and the store runs again and goes
//! through. The watch's thread turns the notes into log lines. The title takes a page again whenever it
//! likes, before the watch sees it, and its first store into it is the page's end node, written while the
//! state is still the fence value but after the descriptor's owner is set ([`the_titles_take`]). Such a
//! fault, and one on a page whose state is "in use" by then, is the title's own and is only counted. A page that caught a store stays writable until its state changes, so
//! a long write costs one fault a page.
//!
//! What it does not see: a store by the kernel on the host's behalf (a `read` into the page fails instead
//! of faulting; the host's storage reads and `ReadFile` open the page first and are logged by
//! [`super::command_pages::host_write`]), and, unless asked for with the value 2, a store through the
//! pool's own mapping of the pages, which is how the GPU side reaches them.
//!
//! Cost: two `mprotect` calls each time a page is given back and taken again, and one fault for each page
//! the title takes before the watch has seen it. Off by default.

use super::command_pages::{DESCRIPTOR, FREE, IN_USE, OWNER, REFERENCES, STATE, USES};

/// What the switch asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    Off,
    /// The title's view of the pages.
    Title,
    /// And the pool's own mapping of them, which the GPU side's code on the CPU writes through.
    Both,
}

/// The switch's value: unset, empty, `0` or `off` is off; `1` traps the title's view; `2` the pool's own
/// mapping as well.
pub fn parse(raw: Option<&str>) -> Result<Asked, String> {
    match raw.map(str::trim) {
        None | Some("" | "0" | "off") => Ok(Asked::Off),
        Some("1" | "on") => Ok(Asked::Title),
        Some("2") => Ok(Asked::Both),
        Some(v) => Err(format!("BAREMETAL_TRAP_COMMAND_PAGES={v}: 1 (the title's view), 2 (and the pool's own mapping) or 0")),
    }
}

/// Whether a page in `state` is one nothing of the title's writes into until the state changes: given
/// back with a fence value still to be reached.
pub fn given_back(state: u64) -> bool {
    state != IN_USE && state != FREE
}

/// Whether a store into a page that is not yet "in use" is the title's own, at a take. When a thread takes
/// a page (title+0x5c280) it sets the descriptor's owner, then writes the page's end node, the last 24
/// bytes (title+0x4e9b480 and its twin +0x50b8970), and only then sets the state to "in use" (+0x4a5a,
/// +0x31c3a). Nothing else of the title's stores into a page in another state: blocks are handed out and
/// the other nodes pushed only while it is in use.
pub fn the_titles_take(owner: u64, into_page: u64, page: u64) -> bool {
    owner != 0 && into_page >= page.saturating_sub(24)
}

/// The most pages a pool can have for the trap to take it.
pub const MOST_PAGES: usize = 4096;

#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
pub use sys::{Trap, host_opens};

/// Without the signal and page calls there is no trap.
#[cfg(not(all(target_vendor = "apple", target_arch = "aarch64")))]
pub struct Trap;

#[cfg(not(all(target_vendor = "apple", target_arch = "aarch64")))]
impl Trap {
    pub fn start(_: Asked, _: u64, _: u64, _: u32, _: u32, _: Option<u64>) -> Option<Trap> {
        None
    }
    pub fn look(&mut self, _: &dyn Fn(u64) -> u64) {}
    pub fn end(&mut self) {}
}

#[cfg(not(all(target_vendor = "apple", target_arch = "aarch64")))]
pub fn host_opens(_: u64, _: u64) {}

#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
mod sys {
    use super::{Asked, DESCRIPTOR, FREE, IN_USE, MOST_PAGES, OWNER, REFERENCES, STATE, USES, given_back, the_titles_take};
    use std::ffi::c_void;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};

    // The pool as the handler needs it: the title's address of the pages (0 while there is no trap), the
    // descriptors, the count, a page's size, and how far the pool's own mapping is from the title's
    // addresses (0 when that mapping is not trapped).
    static BASE: AtomicU64 = AtomicU64::new(0);
    static DESCRIPTORS: AtomicU64 = AtomicU64::new(0);
    static COUNT: AtomicU64 = AtomicU64::new(0);
    static PAGE: AtomicU64 = AtomicU64::new(0);
    static SHIFT: AtomicU64 = AtomicU64::new(0);

    /// A page's protection as the trap left it.
    const OPEN: u8 = 0;
    const SHUT: u8 = 1;
    /// Opened for a write of the host's that the kernel does: left open until the page's state changes.
    const HOST: u8 = 2;
    static PAGES: [AtomicU8; MOST_PAGES] = [const { AtomicU8::new(OPEN) }; MOST_PAGES];

    /// The notes of caught stores: `HEAD` counts them, note `n` is in slot `n % SLOTS`, and its first word
    /// is `n + 1` once the rest is written.
    const SLOTS: u64 = 64;
    const FRAMES: usize = 10;
    const SEQ: usize = 0;
    const ADDR: usize = 1;
    const PC: usize = 2;
    const LR: usize = 3;
    const AT_STATE: usize = 4;
    const INDEX: usize = 5;
    /// Bit 0: through the pool's own mapping; the fault's syndrome in the high half.
    const HOW: usize = 6;
    const COUNTS: usize = 7;
    const INSTRUCTION: usize = 8;
    const NAME: usize = 9;
    const FRAME: usize = NAME + 4;
    const FIELDS: usize = FRAME + FRAMES;
    static HEAD: AtomicU64 = AtomicU64::new(0);
    static RING: [[AtomicU64; FIELDS]; SLOTS as usize] = [const { [const { AtomicU64::new(0) }; FIELDS] }; SLOTS as usize];

    /// Faults on a page the title had taken again before the watch saw it, and faults in the pages that
    /// found the page already open (two threads stored at once).
    static LAG: AtomicU64 = AtomicU64::new(0);
    static STRAY: AtomicU64 = AtomicU64::new(0);
    static LAST_STRAY: AtomicU64 = AtomicU64::new(0);
    static STRAY_RUN: AtomicU32 = AtomicU32::new(0);

    const SIGNALS: [libc::c_int; 2] = [libc::SIGBUS, libc::SIGSEGV];
    /// What handled each of [`SIGNALS`] before the trap: every fault that is not the trap's goes there.
    static BEFORE: [OnceLock<libc::sigaction>; 2] = [const { OnceLock::new() }; 2];

    /// Makes page `index` writable again, in the mappings the trap shuts.
    ///
    /// # Safety
    /// The statics describe mapped pages (they do from `Trap::start` on).
    unsafe fn open(base: u64, page: u64, shift: u64, index: u64) {
        let at = base + index * page;
        // SAFETY: the caller's promise; the call changes only the protection.
        unsafe {
            libc::mprotect(at as *mut c_void, page as usize, libc::PROT_READ | libc::PROT_WRITE);
            if shift != 0 {
                libc::mprotect(at.wrapping_add(shift) as *mut c_void, page as usize, libc::PROT_READ | libc::PROT_WRITE);
            }
        }
    }

    /// Makes page `index` read-only.
    ///
    /// # Safety
    /// As [`open`].
    unsafe fn shut(base: u64, page: u64, shift: u64, index: u64) -> bool {
        let at = base + index * page;
        // SAFETY: as `open`.
        unsafe {
            let mut ok = libc::mprotect(at as *mut c_void, page as usize, libc::PROT_READ) == 0;
            if shift != 0 {
                ok &= libc::mprotect(at.wrapping_add(shift) as *mut c_void, page as usize, libc::PROT_READ) == 0;
            }
            ok
        }
    }

    /// The handler's whole work for a fault at `addr`: `true` if the fault was a store into a trapped
    /// page and the store can run again. Only atomics, reads of mapped memory and `mprotect`.
    ///
    /// # Safety
    /// On the faulting thread, in the signal handler, with the handler's context.
    unsafe fn ours(addr: u64, context: *mut c_void) -> bool {
        let base = BASE.load(Ordering::Acquire);
        if base == 0 {
            return false;
        }
        let (count, page, shift) = (COUNT.load(Ordering::Relaxed), PAGE.load(Ordering::Relaxed), SHIFT.load(Ordering::Relaxed));
        let all = count * page;
        let (at, by_pool) = if addr.wrapping_sub(base) < all {
            (addr, false)
        } else if shift != 0 && addr.wrapping_sub(base.wrapping_add(shift)) < all {
            (addr.wrapping_sub(shift), true)
        } else {
            return false;
        };
        let index = (at - base) / page;
        let was = PAGES[index as usize].swap(OPEN, Ordering::AcqRel);
        // SAFETY: the statics are set, so the pages are mapped.
        unsafe { open(base, page, shift, index) };
        if was != SHUT {
            if was == HOST {
                PAGES[index as usize].store(HOST, Ordering::Release);
            }
            // Another thread's fault opened the page at this instant, and the store goes through now. A
            // fault that keeps coming at one address is not the trap's: the handler before takes it.
            STRAY.fetch_add(1, Ordering::Relaxed);
            let run = if LAST_STRAY.swap(addr, Ordering::Relaxed) == addr {
                STRAY_RUN.fetch_add(1, Ordering::Relaxed) + 1
            } else {
                STRAY_RUN.store(0, Ordering::Relaxed);
                0
            };
            return run < 64;
        }
        let descriptor = DESCRIPTORS.load(Ordering::Relaxed) + index * DESCRIPTOR;
        // SAFETY: the descriptors were readable when the trap started, and the title never frees them; the
        // context is the handler's.
        unsafe {
            let state = ((descriptor + STATE) as *const u64).read_unaligned();
            let owner = ((descriptor + OWNER) as *const u64).read_unaligned();
            if state == IN_USE || the_titles_take(owner, (at - base) % page, page) {
                // The title is taking the page again, or took it before the watch saw it: its own first
                // store (the end node, written before the state says "in use").
                LAG.fetch_add(1, Ordering::Relaxed);
                return true;
            }
            let n = HEAD.fetch_add(1, Ordering::Relaxed);
            let slot = &RING[(n % SLOTS) as usize];
            slot[SEQ].store(0, Ordering::Release);
            let machine = (*(context as *const libc::ucontext_t)).uc_mcontext;
            let (pc, lr, mut fp, sp) = ((*machine).__ss.__pc, (*machine).__ss.__lr, (*machine).__ss.__fp, (*machine).__ss.__sp);
            slot[ADDR].store(addr, Ordering::Relaxed);
            slot[PC].store(pc, Ordering::Relaxed);
            slot[LR].store(lr, Ordering::Relaxed);
            slot[AT_STATE].store(state, Ordering::Relaxed);
            slot[INDEX].store(index, Ordering::Relaxed);
            slot[HOW].store(u64::from(by_pool) | u64::from((*machine).__es.__esr) << 32, Ordering::Relaxed);
            let references = ((descriptor + REFERENCES) as *const u32).read_unaligned();
            let uses = ((descriptor + USES) as *const u32).read_unaligned();
            slot[COUNTS].store(u64::from(references) | u64::from(uses) << 32, Ordering::Relaxed);
            let instruction = if pc != 0 && pc.is_multiple_of(4) { (pc as *const u32).read() } else { 0 };
            slot[INSTRUCTION].store(u64::from(instruction), Ordering::Relaxed);
            let me = libc::pthread_self();
            let mut name = [0u8; 32];
            libc::pthread_getname_np(me, name.as_mut_ptr().cast(), name.len());
            for (k, word) in name.as_chunks::<8>().0.iter().enumerate() {
                slot[NAME + k].store(u64::from_le_bytes(*word), Ordering::Relaxed);
            }
            // The calls the store came from, by the frame records on the thread's own stack: nothing is
            // read outside it.
            let top = libc::pthread_get_stackaddr_np(me) as u64;
            let low = top.saturating_sub(libc::pthread_get_stacksize_np(me) as u64);
            let mut k = 0;
            if sp >= low && sp < top {
                while k < FRAMES && fp >= sp && fp.is_multiple_of(8) && fp + 16 <= top {
                    let (next, ret) = ((fp as *const u64).read(), ((fp + 8) as *const u64).read());
                    slot[FRAME + k].store(ret, Ordering::Relaxed);
                    k += 1;
                    if next <= fp {
                        break;
                    }
                    fp = next;
                }
            }
            for rest in k..FRAMES {
                slot[FRAME + rest].store(0, Ordering::Relaxed);
            }
            slot[SEQ].store(n + 1, Ordering::Release);
        }
        true
    }

    unsafe extern "C" fn on_fault(signal: libc::c_int, info: *mut libc::siginfo_t, context: *mut c_void) {
        // SAFETY: the kernel's arguments to a handler set with SA_SIGINFO; `errno` is the thread's.
        unsafe {
            let errno = *libc::__error();
            let mine = ours((*info).si_addr as u64, context);
            *libc::__error() = errno;
            if mine {
                return;
            }
            let before = SIGNALS.iter().position(|&s| s == signal).and_then(|i| BEFORE[i].get());
            match before {
                Some(old) if old.sa_sigaction != libc::SIG_DFL && old.sa_sigaction != libc::SIG_IGN => {
                    if old.sa_flags & libc::SA_SIGINFO != 0 {
                        let handler: unsafe extern "C" fn(libc::c_int, *mut libc::siginfo_t, *mut c_void) =
                            std::mem::transmute(old.sa_sigaction);
                        handler(signal, info, context);
                    } else {
                        let handler: unsafe extern "C" fn(libc::c_int) = std::mem::transmute(old.sa_sigaction);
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

    /// Puts the trap's handler in front of the handlers of bus and segmentation faults.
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

    /// Whether the trap's handler is still the one the kernel calls.
    fn installed() -> bool {
        SIGNALS.iter().all(|&signal| {
            // SAFETY: reads the current action.
            unsafe {
                let mut now: libc::sigaction = std::mem::zeroed();
                libc::sigaction(signal, std::ptr::null(), &mut now) == 0 && now.sa_sigaction == on_fault as *const () as usize
            }
        })
    }

    /// Sets the pool the handler knows, the address last (it is what the handler asks first).
    fn set(base: u64, descriptors: u64, count: u64, page: u64, shift: u64) {
        BASE.store(0, Ordering::Release);
        DESCRIPTORS.store(descriptors, Ordering::Relaxed);
        COUNT.store(count, Ordering::Relaxed);
        PAGE.store(page, Ordering::Relaxed);
        SHIFT.store(shift, Ordering::Relaxed);
        BASE.store(base, Ordering::Release);
    }

    /// Runs the trap once on a page of its own, with a descriptor of its own: a store into the shut page
    /// must go through and leave a note, and a store into a page "in use" must go through and leave none.
    fn try_it() -> Result<(), String> {
        // SAFETY: a fresh mapping of one host page, written only here; the descriptor is a local the
        // handler reads while the statics name it, and they are cleared before it goes.
        unsafe {
            let size = libc::sysconf(libc::_SC_PAGESIZE) as usize;
            let at = libc::mmap(std::ptr::null_mut(), size, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANON, -1, 0);
            if at == libc::MAP_FAILED {
                return Err("no page to try it on".into());
            }
            let mut descriptor = [0u64; DESCRIPTOR as usize / 8];
            let state = descriptor.as_mut_ptr().byte_add(STATE as usize);
            let owner = descriptor.as_mut_ptr().byte_add(OWNER as usize);
            let mut result = Ok(());
            // A store into a given-back page, the title's first store after a take the watch has not seen,
            // and its end node at a take (the owner set, the last 24 bytes).
            for (given, owned, into, value) in
                [(0x1234u64, 0u64, 8, 0x5a5a_0001u64), (IN_USE, 1, 8, 0x5a5a_0002), (0x1234, 1, size - 24, 0x5a5a_0003), (0x1234, 1, 16, 0x5a5a_0004)]
            {
                state.write_volatile(given);
                owner.write_volatile(owned);
                set(at as u64, descriptor.as_ptr() as u64, 1, size as u64, 0);
                let (notes, lag) = (HEAD.load(Ordering::Relaxed), LAG.load(Ordering::Relaxed));
                PAGES[0].store(SHUT, Ordering::Release);
                if !shut(at as u64, size as u64, 0, 0) {
                    result = Err("the page could not be made read-only".into());
                    break;
                }
                let word = at.byte_add(into).cast::<u64>();
                word.write_volatile(value);
                let (noted, lagged) = (HEAD.load(Ordering::Relaxed) - notes, LAG.load(Ordering::Relaxed) - lag);
                let want = if given == IN_USE || the_titles_take(owned, into as u64, size as u64) { (0, 1) } else { (1, 0) };
                if word.read_volatile() != value || (noted, lagged) != want {
                    result = Err(format!(
                        "a store {into:#x} into its page in state {given:#x} with owner {owned} left {noted} notes and {lagged} counts of the title's own, not {want:?}"
                    ));
                    break;
                }
            }
            BASE.store(0, Ordering::Release);
            PAGES[0].store(OPEN, Ordering::Release);
            libc::munmap(at, size);
            result
        }
    }

    /// The trap, held by the watch's thread.
    pub struct Trap {
        base: u64,
        descriptors: u64,
        count: u64,
        page: u64,
        shift: u64,
        /// The state each page had when a store into it was caught or the host opened it: it is not shut
        /// again while its state is that.
        spared: Vec<Option<u64>>,
        /// The notes read so far, and the lines said.
        tail: u64,
        first: u64,
        said: u64,
        shuts: u64,
        looks: u64,
        over: bool,
    }

    impl Trap {
        /// Starts the trap over the pool at `base` (the title's address) if `asked` wants one. `shift` is
        /// how far the pool's own mapping of the pages is from the title's addresses, if it is one run.
        pub fn start(asked: Asked, base: u64, descriptors: u64, count: u32, page: u32, shift: Option<u64>) -> Option<Trap> {
            if asked == Asked::Off {
                return None;
            }
            // SAFETY: asks the page size.
            let host = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64;
            let (count, page) = (u64::from(count), u64::from(page));
            if host == 0 || !base.is_multiple_of(host) || !page.is_multiple_of(host) || count as usize > MOST_PAGES {
                tracing::warn!(
                    "command pages: trap: the pool ({count} pages of {page:#x} bytes at {base:#x}) does not fit the host's pages of {host:#x} bytes; no trap"
                );
                return None;
            }
            if !install() {
                tracing::warn!("command pages: trap: the fault handler could not be set; no trap");
                return None;
            }
            tracing::info!(
                "command pages: trap: trying it on a page of its own; if this is the log's last line, a store into a read-only page did not reach the trap's handler"
            );
            if let Err(why) = try_it() {
                tracing::error!("command pages: trap: {why}; no trap");
                return None;
            }
            let shift = match (asked, shift) {
                (Asked::Both, Some(shift)) if shift.is_multiple_of(host) => shift,
                (Asked::Both, _) => {
                    tracing::warn!("command pages: trap: the pool's own mapping of the pages is not known; only the title's view is trapped");
                    0
                }
                _ => 0,
            };
            set(base, descriptors, count, page, shift);
            tracing::info!(
                "command pages: trap: on (BAREMETAL_TRAP_COMMAND_PAGES): it works on a page of its own; a page given back is read-only in the title's view{} until the title takes it again, and a store into it meanwhile is logged with its instruction",
                if shift != 0 { " and in the pool's own mapping" } else { "" }
            );
            Some(Trap {
                base,
                descriptors,
                count,
                page,
                shift,
                spared: vec![None; count as usize],
                // The notes of the trial are not the title's.
                tail: HEAD.load(Ordering::Relaxed),
                first: HEAD.load(Ordering::Relaxed),
                said: 0,
                shuts: 0,
                looks: 0,
                over: false,
            })
        }

        /// One look: the caught stores since the last are logged, then every page is shut or opened by its
        /// state. `read` gives the eight bytes at a title address.
        pub fn look(&mut self, read: &dyn Fn(u64) -> u64) {
            if self.over {
                return;
            }
            self.looks += 1;
            self.said_notes(read);
            if !installed() {
                tracing::error!(
                    "command pages: trap: its fault handler was replaced (the title's crash path does that); every page is writable again and the trap ends"
                );
                return self.end();
            }
            let mut now_shut = 0;
            for index in 0..self.count {
                let state = read(self.descriptors + index * DESCRIPTOR + STATE);
                let flag = &PAGES[index as usize];
                let spared = &mut self.spared[index as usize];
                if flag.compare_exchange(HOST, OPEN, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
                    *spared = Some(state);
                }
                if spared.is_some_and(|s| s != state) {
                    *spared = None;
                }
                if given_back(state) {
                    if spared.is_none() && flag.load(Ordering::Acquire) == OPEN {
                        flag.store(SHUT, Ordering::Release);
                        // SAFETY: the pool's pages, mapped (the watch checks before each look).
                        if unsafe { shut(self.base, self.page, self.shift, index) } {
                            self.shuts += 1;
                            // The host opened it for a write of the kernel's between the two steps.
                            if flag.load(Ordering::Acquire) == HOST {
                                // SAFETY: as above.
                                unsafe { open(self.base, self.page, self.shift, index) };
                            }
                        } else {
                            flag.store(OPEN, Ordering::Release);
                            // SAFETY: as above.
                            unsafe { open(self.base, self.page, self.shift, index) };
                        }
                    }
                } else if flag.swap(OPEN, Ordering::AcqRel) == SHUT {
                    // SAFETY: as above.
                    unsafe { open(self.base, self.page, self.shift, index) };
                }
                now_shut += u64::from(flag.load(Ordering::Relaxed) == SHUT);
            }
            if self.looks.is_power_of_two() || self.looks.is_multiple_of(4096) {
                tracing::info!(
                    "command pages: trap: {now_shut} of {} pages read-only now, {} made read-only so far, {} stores caught, {} stores of the title's own at a take (its end node, or its first store after), {} faults on a page already open (look {})",
                    self.count,
                    self.shuts,
                    self.tail - self.first,
                    LAG.load(Ordering::Relaxed),
                    STRAY.load(Ordering::Relaxed),
                    self.looks,
                );
            }
        }

        fn said_notes(&mut self, read: &dyn Fn(u64) -> u64) {
            loop {
                let head = HEAD.load(Ordering::Acquire);
                if self.tail >= head {
                    return;
                }
                if head - self.tail > SLOTS {
                    tracing::warn!("command pages: trap: {} caught stores were not kept (more than {SLOTS} between two looks)", head - self.tail - SLOTS);
                    self.tail = head - SLOTS;
                }
                let slot = &RING[(self.tail % SLOTS) as usize];
                if slot[SEQ].load(Ordering::Acquire) != self.tail + 1 {
                    // Being written; the next look has it.
                    return;
                }
                let words: [u64; FIELDS] = std::array::from_fn(|k| slot[k].load(Ordering::Relaxed));
                if slot[SEQ].load(Ordering::Acquire) != self.tail + 1 {
                    return;
                }
                self.tail += 1;
                let index = words[INDEX];
                if index < self.count {
                    // Not shut again until the page's state is another.
                    self.spared[index as usize] = Some(read(self.descriptors + index * DESCRIPTOR + STATE));
                }
                self.said += 1;
                if self.said > 200 && !self.said.is_power_of_two() {
                    continue;
                }
                let by_pool = words[HOW] & 1 != 0;
                let at = if by_pool { words[ADDR].wrapping_sub(self.shift) } else { words[ADDR] };
                let name: Vec<u8> = words[NAME..NAME + 4].iter().flat_map(|w| w.to_le_bytes()).take_while(|&b| b != 0).collect();
                let mut calls = String::new();
                for (k, &frame) in words[FRAME..].iter().take_while(|&&f| f != 0).enumerate() {
                    if k > 0 {
                        calls.push_str(" < ");
                    }
                    crate::stall::host_frame(&mut calls, frame);
                }
                let (mut pc, mut lr) = (String::new(), String::new());
                crate::stall::host_frame(&mut pc, words[PC]);
                crate::stall::host_frame(&mut lr, words[LR]);
                tracing::error!(
                    "command pages: trap: thread {:?} stored at {:#x} ({:#x} into page {index}{}) while the page was {} (state {:#x}, {} references, taken {} times; state now {:#x}); the storing instruction is at {:#x} = {pc} (its word {:#010x}, fault syndrome {:#x}), link register {lr}, called from {calls}; the eight bytes there now {:#x}; the page stays writable until its state changes (store {} caught)",
                    String::from_utf8_lossy(&name),
                    words[ADDR],
                    at.wrapping_sub(self.base) % self.page,
                    if by_pool { ", through the pool's own mapping" } else { "" },
                    if words[AT_STATE] == FREE { "free" } else { "given back and waiting for a fence" },
                    words[AT_STATE],
                    words[COUNTS] as u32,
                    words[COUNTS] >> 32,
                    if index < self.count { read(self.descriptors + index * DESCRIPTOR + STATE) } else { 0 },
                    words[PC],
                    words[INSTRUCTION],
                    words[HOW] >> 32,
                    if at.wrapping_sub(self.base) < self.count * self.page { read(at & !7) } else { 0 },
                    self.said,
                );
            }
        }

        /// Ends the trap: every page is writable again and the handler takes no more faults.
        pub fn end(&mut self) {
            if self.over {
                return;
            }
            self.over = true;
            BASE.store(0, Ordering::Release);
            for index in 0..self.count {
                PAGES[index as usize].store(OPEN, Ordering::Release);
                // SAFETY: the pool's pages; a page that is gone gives an error that is not looked at.
                unsafe { open(self.base, self.page, self.shift, index) };
            }
        }
    }

    /// The host is about to have the kernel write `[at, at + len)` (a title address) for it: a read-only
    /// page would fail the call instead of faulting, so the pages are opened, and stay open until their
    /// state changes.
    pub fn host_opens(at: u64, len: u64) {
        let base = BASE.load(Ordering::Acquire);
        if base == 0 || len == 0 {
            return;
        }
        let (count, page, shift) = (COUNT.load(Ordering::Relaxed), PAGE.load(Ordering::Relaxed), SHIFT.load(Ordering::Relaxed));
        if at >= base + count * page || at + len <= base {
            return;
        }
        let (first, last) = (at.saturating_sub(base) / page, ((at + len - 1 - base) / page).min(count - 1));
        for index in first..=last {
            if PAGES[index as usize].swap(HOST, Ordering::AcqRel) == SHUT {
                // SAFETY: the statics are set, so the pages are mapped.
                unsafe { open(base, page, shift, index) };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch() {
        assert_eq!(parse(None), Ok(Asked::Off));
        assert_eq!(parse(Some(" 0 ")), Ok(Asked::Off));
        assert_eq!(parse(Some("1")), Ok(Asked::Title));
        assert_eq!(parse(Some("2")), Ok(Asked::Both));
        assert!(parse(Some("3")).is_err());
    }

    #[test]
    fn the_end_node_of_a_take_is_the_titles_own() {
        assert!(the_titles_take(0x7000, 0x1ffe8, 0x20000));
        assert!(the_titles_take(0x7000, 0x1fff8, 0x20000));
        // No owner: nobody is taking the page. Elsewhere in the page: not the end node.
        assert!(!the_titles_take(0, 0x1ffe8, 0x20000));
        assert!(!the_titles_take(0x7000, 0x1ffe0, 0x20000));
        assert!(!the_titles_take(0x7000, 0x1f7e8, 0x20000));
    }

    #[test]
    fn only_a_page_waiting_for_a_fence_is_shut() {
        assert!(given_back(0x1883));
        assert!(!given_back(IN_USE));
        assert!(!given_back(FREE));
    }
}
