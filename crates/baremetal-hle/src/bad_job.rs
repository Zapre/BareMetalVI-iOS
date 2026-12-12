//! `BAREMETAL_WATCH_BAD_JOB`: when the title's job runner (image +0x63cd0) calls a job whose function reads
//! 0x100000000, the run goes on without that job, and for the seconds the switch gives every store into the
//! job's memory is logged with the code that made it.
//!
//! Why. Phone runs ended in the job runner calling 0x100000000. The job (0x70062eba80 in build 202612120206)
//! lay in the title's first committed `XMemVirtualAlloc` block (1162 MiB, one pool), inside the title's own
//! heap: no host allocator hands out blocks there, and the host released or decommitted none of that block in
//! the whole run. The memory around the job held 32-byte records of another kind, with pointers into the same
//! block and into the image: the title's CPU code had written it, so the job's memory has another owner. Who
//! that owner is says which title allocator handed the job's block out again. The memory there is still
//! written after the failure (the new owner keeps using it), so the stores that follow name the owner.
//!
//! How. The job is skipped as an import that returns 0 would be: `rax` 0 and the return address popped. The
//! host pages holding `[job - LEAD, job + SPAN)` are made read-only, in the title's view and in the pool's
//! own mapping (the host's own writes go through that one). A store into them faults; the handler notes the
//! address, the code (pc, lr and the frame records of the thread's own stack) and the thread, makes the page
//! writable and lets the store run again. A thread of the watch makes the pages read-only again every
//! `RESHUT` and logs the notes. Stores elsewhere in the pages are counted, not logged.
//!
//! Limits. The kernel does not fault on its own writes into a read-only page: a file read into those pages
//! fails (EFAULT) while the watch runs. The GPU writes through its own mappings and is not seen. At most
//! `MOST_JOBS` jobs are watched and `MOST_SKIPS` skipped; the next bad dispatch ends the run as before.
//! Off by default.

use std::time::Duration;

/// The value a pointer into the image reads with its low half zeroed: the function the runner was given.
pub const ZEROED: u64 = 0x1_0000_0000;
/// Watched bytes before the job and from the job on.
pub const LEAD: u64 = 0x40;
pub const SPAN: u64 = 0x140;
/// Jobs watched at most, and jobs skipped at most.
pub const MOST_JOBS: usize = 4;
pub const MOST_SKIPS: u32 = 16;
/// Between two looks of the watch's thread (the pages are made read-only again then).
pub const RESHUT: Duration = Duration::from_millis(2);
/// Lines of stores at most.
pub const MOST_LINES: u32 = 256;

/// The switch's value: seconds to watch, 1 to 600; unset, empty, `0` or `off` is off (the run ends at the
/// bad dispatch).
pub fn parse(raw: Option<&str>) -> Result<Option<Duration>, String> {
    match raw.map(str::trim) {
        None | Some("" | "0" | "off") => Ok(None),
        Some(v) => match v.parse::<u64>() {
            Ok(s) if (1..=600).contains(&s) => Ok(Some(Duration::from_secs(s))),
            _ => Err(format!("BAREMETAL_WATCH_BAD_JOB={v}: seconds from 1 to 600, or 0")),
        },
    }
}

/// Whether a dispatch to `target` from the lifted function `from` is the job runner calling a job whose
/// function reads [`ZEROED`]: the one bad dispatch the watch skips.
pub fn the_bad_job(target: u64, from: &str) -> bool {
    target == ZEROED && from.ends_with("+0x63cd0")
}

/// The host pages that hold `[job - LEAD, job + SPAN)`: the first page's address and how many.
pub fn pages_of(job: u64, page: u64) -> (u64, u64) {
    let first = job.saturating_sub(LEAD) & !(page - 1);
    let end = job.saturating_add(SPAN).next_multiple_of(page);
    (first, (end - first) / page)
}

/// Where `at` lies in the watched memory of `job`: its offset from the job, if it is in `[job - LEAD,
/// job + SPAN)`.
pub fn in_job(at: u64, job: u64) -> Option<i64> {
    (at.wrapping_sub(job.wrapping_sub(LEAD)) < LEAD + SPAN).then(|| at.wrapping_sub(job) as i64)
}

/// `+0x10` or `-0x10`.
pub fn signed(offset: i64) -> String {
    if offset < 0 { format!("-{:#x}", -offset) } else { format!("+{offset:#x}") }
}

mod sys {
    use super::*;
    use std::ffi::c_void;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};

    /// Watched pages at most: each job's pages in the title's view and in the pool's own mapping.
    const MOST_PAGES: usize = MOST_JOBS * 2 * 2;
    /// The jobs watched (0: none).
    static JOBS: [AtomicU64; MOST_JOBS] = [const { AtomicU64::new(0) }; MOST_JOBS];
    /// A watched page's address (0: none), and what to add to an address in it for the title's address.
    static PAGES: [AtomicU64; MOST_PAGES] = [const { AtomicU64::new(0) }; MOST_PAGES];
    static SHIFT: [AtomicU64; MOST_PAGES] = [const { AtomicU64::new(0) }; MOST_PAGES];
    /// 1 while a fault has made the page writable and the watch's thread has not made it read-only again.
    static OPENED: [AtomicU8; MOST_PAGES] = [const { AtomicU8::new(0) }; MOST_PAGES];
    static PAGE: AtomicU64 = AtomicU64::new(0);
    static SKIPS: AtomicU32 = AtomicU32::new(0);
    /// Stores into the pages outside the jobs' memory, and notes the ring had no room for.
    static ELSEWHERE: AtomicU64 = AtomicU64::new(0);

    /// The notes: a ring of slots the handler fills and the watch's thread reads.
    const SLOTS: u64 = 64;
    const FRAMES: usize = 8;
    const SEQ: usize = 0;
    const ADDR: usize = 1;
    const PC: usize = 2;
    const LR: usize = 3;
    const VIA: usize = 4;
    const NAME: usize = 5;
    const FRAME: usize = NAME + 4;
    const FIELDS: usize = FRAME + FRAMES;
    static HEAD: AtomicU64 = AtomicU64::new(0);
    static RING: [[AtomicU64; FIELDS]; SLOTS as usize] = [const { [const { AtomicU64::new(0) }; FIELDS] }; SLOTS as usize];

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
        if unsafe { libc::mprotect(at as *mut c_void, page as usize, libc::PROT_READ | libc::PROT_WRITE) } != 0 {
            // It cannot be opened: give it up, so the fault goes to the handler before.
            PAGES[k].store(0, Ordering::Release);
            return false;
        }
        OPENED[k].store(1, Ordering::Release);
        let title = addr.wrapping_add(SHIFT[k].load(Ordering::Relaxed));
        let mine = JOBS.iter().any(|job| {
            let job = job.load(Ordering::Relaxed);
            job != 0 && in_job(title, job).is_some()
        });
        if !mine {
            ELSEWHERE.fetch_add(1, Ordering::Relaxed);
            return true;
        }
        let n = HEAD.fetch_add(1, Ordering::Relaxed);
        let slot = &RING[(n % SLOTS) as usize];
        slot[SEQ].store(0, Ordering::Release);
        // SAFETY: the context is the handler's; only the thread's own stack is read.
        unsafe {
            let machine = (*(context as *const libc::ucontext_t)).uc_mcontext;
            let (pc, lr, mut fp, sp) = ((*machine).__ss.__pc, (*machine).__ss.__lr, (*machine).__ss.__fp, (*machine).__ss.__sp);
            slot[ADDR].store(title, Ordering::Relaxed);
            slot[PC].store(pc, Ordering::Relaxed);
            slot[LR].store(lr, Ordering::Relaxed);
            slot[VIA].store(u64::from(SHIFT[k].load(Ordering::Relaxed) != 0), Ordering::Relaxed);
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

    /// Makes every watched page writable and forgets it.
    fn open_all(page: u64) {
        for (k, at) in PAGES.iter().enumerate() {
            let at = at.swap(0, Ordering::AcqRel);
            if at != 0 {
                // SAFETY: as `reshut`.
                unsafe { libc::mprotect(at as *mut c_void, page as usize, libc::PROT_READ | libc::PROT_WRITE) };
            }
            OPENED[k].store(0, Ordering::Release);
        }
        for job in &JOBS {
            job.store(0, Ordering::Release);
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

    /// Logs the notes from `*next` on. Returns the lines left.
    fn drain(next: &mut u64, mut lines: u32) -> u32 {
        let head = HEAD.load(Ordering::Acquire);
        if head.saturating_sub(*next) > SLOTS {
            ELSEWHERE.fetch_add(head - *next - SLOTS, Ordering::Relaxed);
            *next = head - SLOTS;
        }
        while *next < head && lines > 0 {
            let slot = &RING[(*next % SLOTS) as usize];
            if slot[SEQ].load(Ordering::Acquire) != *next + 1 {
                // Still being written: the next look takes it.
                break;
            }
            let field = |i: usize| slot[i].load(Ordering::Relaxed);
            let at = field(ADDR);
            let job = JOBS.iter().map(|j| j.load(Ordering::Relaxed)).find(|&j| j != 0 && in_job(at, j).is_some());
            let name: Vec<u8> = (0..4).flat_map(|j| field(NAME + j).to_le_bytes()).take_while(|&b| b != 0).collect();
            let frames: Vec<u64> = (0..FRAMES).map(|j| field(FRAME + j)).collect();
            let now = baremetal_loader::native::read_word((at & !7) as usize).map_or("-".to_string(), |v| format!("{v:#x}"));
            let (mut pc, mut lr) = (String::new(), String::new());
            crate::stall::host_frame(&mut pc, field(PC));
            crate::stall::host_frame(&mut lr, field(LR));
            tracing::warn!(
                "bad job: a store at {at:#x} ({}) {}by {pc} (lr {lr}), calls {}; thread {:?}; the word there now {now}",
                job.map_or_else(|| "?".to_string(), |j| format!("job {j:#x}{}", signed(at.wrapping_sub(j) as i64))),
                if field(VIA) == 1 { "through the pool's own mapping " } else { "" },
                named(&frames),
                String::from_utf8_lossy(&name),
            );
            *next += 1;
            lines -= 1;
        }
        lines
    }

    /// The watch's thread: pages read-only again every `RESHUT`, notes logged, until `until`.
    fn watch(until: std::time::Instant, page: u64) {
        let mut next = HEAD.load(Ordering::Acquire);
        let mut lines = MOST_LINES;
        while std::time::Instant::now() < until {
            std::thread::sleep(RESHUT);
            lines = drain(&mut next, lines);
            reshut(page);
        }
        open_all(page);
        drain(&mut next, lines);
        tracing::warn!(
            noted = HEAD.load(Ordering::Relaxed),
            elsewhere = ELSEWHERE.load(Ordering::Relaxed),
            "bad job: the watch on the skipped jobs' memory ended (BAREMETAL_WATCH_BAD_JOB)"
        );
    }

    fn asked() -> Option<Duration> {
        static ASKED: OnceLock<Option<Duration>> = OnceLock::new();
        *ASKED.get_or_init(|| match parse(baremetal_core::switches::WATCH_BAD_JOB.var().ok().as_deref()) {
            Ok(asked) => asked,
            Err(e) => {
                tracing::warn!("{e}");
                None
            }
        })
    }

    /// Watches the memory of `job`: its pages in the title's view and in the pool's own mapping. Returns
    /// the watched range, or why it is not watched.
    fn arm(job: u64, asked: Duration) -> Result<(u64, u64), String> {
        // SAFETY: plain query.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64;
        let slot = JOBS
            .iter()
            .position(|j| j.load(Ordering::Relaxed) == 0)
            .ok_or_else(|| format!("{MOST_JOBS} jobs are watched already"))?;
        let (first, n) = pages_of(job, page);
        let mut places: Vec<(u64, u64)> = (0..n).map(|i| (first + i * page, 0)).collect();
        for i in 0..n {
            let title = first + i * page;
            if let Some(own) = crate::modules::xmem_physical::in_pool(title as usize, page as usize) {
                places.push((own as u64, title.wrapping_sub(own as u64)));
            }
        }
        let free: Vec<usize> = (0..MOST_PAGES).filter(|&k| PAGES[k].load(Ordering::Relaxed) == 0).collect();
        if free.len() < places.len() {
            return Err("no room for its pages".into());
        }
        if !install() {
            return Err("the fault handler could not be put in place".into());
        }
        let fresh = PAGE.swap(page, Ordering::AcqRel) == 0;
        JOBS[slot].store(job, Ordering::Release);
        for (&k, &(at, shift)) in free.iter().zip(&places) {
            SHIFT[k].store(shift, Ordering::Relaxed);
            PAGES[k].store(at, Ordering::Release);
            // SAFETY: a page of title memory the dispatch just read; the call changes only its protection.
            unsafe { libc::mprotect(at as *mut c_void, page as usize, libc::PROT_READ) };
        }
        if fresh {
            let until = std::time::Instant::now() + asked;
            let spawned = std::thread::Builder::new().name("bad-job watch".into()).spawn(move || watch(until, page));
            if let Err(e) = spawned {
                open_all(page);
                return Err(format!("no thread for the watch: {e}"));
            }
        }
        Ok((job.saturating_sub(LEAD), job.saturating_add(SPAN)))
    }

    /// At an unresolved dispatch: if the switch is on and this is the job runner calling a job whose function
    /// reads 0x100000000, skips the job as a call that returns 0, watches the job's memory, and returns
    /// `true`; the run goes on. `false` otherwise: the run ends at the dispatch as before.
    pub fn skip(cpu: &mut baremetal_rt::Cpu, target: u64, from: &str) -> bool {
        let Some(asked) = asked() else {
            return false;
        };
        if !the_bad_job(target, from) || SKIPS.fetch_add(1, Ordering::Relaxed) >= MOST_SKIPS {
            return false;
        }
        let job = cpu.r[3];
        let watched = if JOBS.iter().any(|j| j.load(Ordering::Relaxed) == job) {
            Err("it is watched already".to_string())
        } else {
            arm(job, asked)
        };
        match watched {
            Ok((from_at, to)) => tracing::error!(
                "bad job: the job at {job:#x} is skipped and the run goes on (BAREMETAL_WATCH_BAD_JOB); stores into [{from_at:#x}, {to:#x}) are logged for {} s",
                asked.as_secs()
            ),
            Err(why) => tracing::error!("bad job: the job at {job:#x} is skipped and the run goes on; its memory is not watched: {why}"),
        }
        // The callee's `ret`: rax 0, the return address the call pushed popped.
        cpu.r[0] = 0;
        cpu.r[4] = cpu.r[4].wrapping_add(8);
        true
    }
}

pub use sys::skip;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch() {
        assert_eq!(parse(None), Ok(None));
        assert_eq!(parse(Some(" off ")), Ok(None));
        assert_eq!(parse(Some("0")), Ok(None));
        assert_eq!(parse(Some("30")), Ok(Some(Duration::from_secs(30))));
        assert!(parse(Some("601")).is_err());
        assert!(parse(Some("on")).is_err());
    }

    #[test]
    fn only_the_runner_calling_a_zeroed_pointer_is_skipped() {
        assert!(the_bad_job(0x1_0000_0000, "game_scarlett_master+0x63cd0"));
        assert!(!the_bad_job(0x1_0000_0008, "game_scarlett_master+0x63cd0"));
        assert!(!the_bad_job(0x1_0000_0000, "game_scarlett_master+0x25e5000"));
        assert!(!the_bad_job(0x00ff_ff01_1d57_a040, "game_scarlett_master+0x221c1f0"));
    }

    #[test]
    fn the_pages_cover_the_job_and_what_lies_before_it() {
        let page = 0x4000;
        // The job of build 202612120206: one page.
        assert_eq!(pages_of(0x70_062e_ba80, page), (0x70_062e_8000, 1));
        // Near the start of a page: the page before too.
        assert_eq!(pages_of(0x70_062e_c010, page), (0x70_062e_8000, 2));
        // Near the end: the page after too.
        assert_eq!(pages_of(0x70_062e_bf00, page), (0x70_062e_8000, 2));
    }

    #[test]
    fn a_store_is_placed_in_the_job() {
        let job = 0x70_062e_ba80;
        assert_eq!(in_job(job + 0x50, job), Some(0x50));
        assert_eq!(in_job(job - 0x30, job), Some(-0x30));
        assert_eq!(in_job(job - LEAD, job), Some(-(LEAD as i64)));
        assert_eq!(in_job(job - LEAD - 1, job), None);
        assert_eq!(in_job(job + SPAN, job), None);
        assert_eq!(signed(-0x30), "-0x30");
        assert_eq!(signed(0x50), "+0x50");
    }
}
