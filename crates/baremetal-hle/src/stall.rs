//! The stall report: where every thread is when the title stops getting anywhere.
//!
//! A title that stops without a fault leaves a log that goes quiet: nothing aborts, the process lives, the picture
//! does not come. [`start`] runs a thread that watches the progress count of `baremetal_core::progress` (a wait got
//! its object, a read or a DirectStorage request completed, a thread was made; the GPU side adds submissions and
//! presents). When it has not moved for `BAREMETAL_STALL_REPORT` seconds (10 on iOS, off elsewhere), the thread
//! writes one report, and another every 60 s for as long as the stall lasts:
//!
//! ```text
//! stall: no progress for 10 s; 61 threads, 31 noted waits (report 1)
//! stall: thread 'title-main' id 31022 waiting, cpu 0%: WaitForSingleObject(handle 0x1a4: auto-reset event, not set; INFINITE) for 9.8 s
//! stall:   host: system_kernel __psynch_cvwait+0x8 < system_pthread _pthread_cond_wait+0x4d0 < BareMetal +0x3f2a10 < ...
//! stall:   guest calls, innermost first: game_scarlett_master 2236e00 < 2236c90 < 2240da0
//! stall: thread 'title' id 31040 running, cpu 99%: not in a noted wait
//! stall:   guest calls, innermost first: game_scarlett_master 81b200 < 53ebfe0
//! stall: host thread 'shader-prewarm' id 31051 waiting, cpu 0%: system_kernel __psynch_cvwait+0x8 < ...
//! stall: [faults] thread 'dstorage-2' id 31060 (pc 0x1f0e1c2a0, sp 0x16f2a3b10): store of 32 bytes at 0x2a40011000: title memory of the stream pool #7 +0x3c011000 (64 KiB page 0x3c01); a buffer the GPU may hold lies over it
//! stall: [gpu] 3 pipelines queued for the compiler, oldest 212 s
//! stall: end of report 1: 38 threads with title code or in a noted wait
//! ```
//!
//! A thread is listed in full when its stack has lifted functions (see `guest_stack`) or it is in a wait a host
//! function noted (`progress::waiting`): its name and id, whether the kernel has it running or waiting, its recent
//! CPU share, the wait with what it waits on, the host frames above the title's code and the guest call stack. A
//! thread at 99% with no noted wait is the title spinning in its own code (polling a flag); the guest stack says
//! where. Other threads (the GPU's workers, the audio thread, the app's own) get one line each. Then every
//! subsystem that registered a reporter writes its lines, from a thread of their own and for at most 5 s: a
//! read of title memory the kernel holds must not end the report, nor the reports after it.
//!
//! Nothing is stopped to make the report: thread states and stacks are read while the threads run (through the
//! kernel, so a stack that changes under the reader gives a short or odd list, never a fault). The thread that
//! reports must not wait for a title thread, so everything it reads is read without taking a lock a title thread
//! could hold; what cannot be read that way shows as `?`.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use baremetal_core::progress::{self, Wait};

use crate::guest_stack::{self, MAX_FRAMES};

/// Seconds between reports of one stall after the first.
const REPEAT: u64 = 60;
/// Host frames named on a title thread's `host:` line and on a host thread's line.
const HOST_FRAMES: usize = 10;
const HOST_THREAD_FRAMES: usize = 5;
/// Host frames named on the line of a host thread whose place is the point ([`host_thread_frames`]): enough to
/// reach, below a kernel wait's IOGPU and Metal frames, the backend call and the host's own frames under the
/// title lock (the timer's refresh, pump and execute, or the submit thread's job), which say whether that
/// thread is the lock's holder.
const DEEP_HOST_THREAD_FRAMES: usize = 32;
/// How long a report waits for the reporters' lines (`progress::run_reporters`).
const REPORTERS_WAIT: Duration = Duration::from_secs(5);
/// Guest frames listed for a thread.
const GUEST_FRAMES: usize = 64;

const ARM_THREAD_STATE64: i32 = 6;
const ARM_THREAD_STATE64_COUNT: u32 = 68;
/// `thread_identifier_info`: the thread's id, its handle and its dispatch queue, 64 bits each.
const THREAD_IDENTIFIER_INFO: u32 = 4;
const THREAD_IDENTIFIER_INFO_COUNT: u32 = 6;
/// `thread_extended_info`: two 64-bit times, eight 32-bit words (the third is the run state, the first the CPU
/// share per mille), then the name in 64 bytes.
const THREAD_EXTENDED_INFO: u32 = 5;
const THREAD_EXTENDED_INFO_COUNT: u32 = 28;

unsafe extern "C" {
    static mach_task_self_: u32;
    fn task_threads(task: u32, list: *mut *mut u32, count: *mut u32) -> i32;
    fn thread_get_state(thread: u32, flavor: i32, state: *mut u64, count: *mut u32) -> i32;
    fn thread_info(thread: u32, flavor: u32, info: *mut i32, count: *mut u32) -> i32;
    fn pthread_from_mach_thread_np(thread: u32) -> usize;
    fn mach_port_deallocate(task: u32, name: u32) -> i32;
    fn vm_deallocate(task: u32, address: usize, size: usize) -> i32;
}

/// One thread of the process, as the kernel shows it at an instant.
struct Seen {
    /// Its `pthread_t` (what `progress::thread_key` gives on that thread), 0 for a thread that has none.
    key: usize,
    name: String,
    /// The id `GetCurrentThreadId` gives on that thread (critical sections and mutexes name their owner by it).
    id: u32,
    /// "running", "waiting", ...
    state: &'static str,
    /// Recent share of one core, in percent.
    cpu: u32,
    /// The scheduler's priority for it now (47 user-interactive, 37 user-initiated, 31 default,
    /// 20 utility, 4 background; lower within a class for a negative relative priority).
    priority: i32,
    /// Return addresses, innermost first.
    frames: Vec<u64>,
    /// Its registers, for a thread the kernel holds (`faults`).
    regs: Option<crate::fault_at::Regs>,
}

/// Every thread of the process but the calling one.
fn threads() -> Vec<Seen> {
    let (mut list, mut count) = (std::ptr::null_mut::<u32>(), 0u32);
    // SAFETY: the kernel allocates the list and tells its length.
    if unsafe { task_threads(mach_task_self_, &mut list, &mut count) } != 0 || list.is_null() {
        return Vec::new();
    }
    // SAFETY: `count` ports, as the kernel said.
    let ports = unsafe { std::slice::from_raw_parts(list, count as usize) }.to_vec();
    let me = progress::thread_key();
    let mut seen = Vec::with_capacity(ports.len());
    for &port in &ports {
        // SAFETY: each call fills a local of the size it is told, or fails; the port is ours to release.
        unsafe {
            // Only the pointer is taken, to match the thread with its wait note: a thread can end while this runs,
            // so nothing is read through it. Name, state and id come from the kernel, which holds the thread for as
            // long as we hold its port.
            let key = pthread_from_mach_thread_np(port);
            if key != me || key == 0 {
                let mut words = [0i32; THREAD_EXTENDED_INFO_COUNT as usize];
                let mut n = THREAD_EXTENDED_INFO_COUNT;
                // thread_extended_info: user and system time (4 words), cpu usage, policy, run state, flags,
                // sleep time, current priority, base priority, most priority, name.
                let (name, state, cpu, priority) =
                    if thread_info(port, THREAD_EXTENDED_INFO, words.as_mut_ptr(), &mut n) == 0 {
                        let name: Vec<u8> = words[12..]
                            .iter()
                            .flat_map(|w| w.to_ne_bytes())
                            .take_while(|&b| b != 0)
                            .collect();
                        (
                            String::from_utf8_lossy(&name).into_owned(),
                            run_state(words[6]),
                            (words[4].max(0) as u32).div_ceil(10),
                            words[9],
                        )
                    } else {
                        (String::new(), "?", 0, 0)
                    };
                let mut ident = [0u64; THREAD_IDENTIFIER_INFO_COUNT as usize / 2];
                let mut n = THREAD_IDENTIFIER_INFO_COUNT;
                let id = if thread_info(
                    port,
                    THREAD_IDENTIFIER_INFO,
                    ident.as_mut_ptr().cast(),
                    &mut n,
                ) == 0
                {
                    ident[0]
                } else {
                    0
                };
                let mut regs = [0u64; ARM_THREAD_STATE64_COUNT as usize / 2];
                let mut n = ARM_THREAD_STATE64_COUNT;
                let mut frames = Vec::new();
                let mut kept = None;
                if thread_get_state(port, ARM_THREAD_STATE64, regs.as_mut_ptr(), &mut n) == 0 {
                    // x0..x28, then fp, lr, sp, pc.
                    let (fp, lr, pc) = (regs[29], regs[30], regs[32]);
                    let mut out = [0u64; MAX_FRAMES];
                    let got = guest_stack::walk(&[pc, lr], fp, &mut out);
                    frames.extend_from_slice(&out[..got]);
                    kept = crate::fault_at::Regs::of_state(&regs);
                }
                seen.push(Seen {
                    key,
                    name,
                    id: id as u32,
                    state,
                    cpu,
                    priority,
                    frames,
                    regs: kept,
                });
            }
            mach_port_deallocate(mach_task_self_, port);
        }
    }
    // SAFETY: the list the kernel allocated for us, of `count` ports.
    unsafe {
        vm_deallocate(
            mach_task_self_,
            list as usize,
            count as usize * std::mem::size_of::<u32>(),
        )
    };
    seen
}

fn run_state(state: i32) -> &'static str {
    match state {
        1 => "running",
        2 => "stopped",
        3 => "waiting",
        4 => "waiting (uninterruptible)",
        5 => "halted",
        _ => "?",
    }
}

/// A frame by name: `image symbol+0xoff`, or `image +0xoff` when the image has no symbol near it (a stripped
/// application: the offset is into the file, for a symbol table kept on the build machine).
pub(crate) fn host_frame(out: &mut String, addr: u64) {
    // SAFETY: see `guest_stack::named`.
    match unsafe { guest_stack::named(addr) } {
        Some((file, Some((symbol, offset)))) => {
            let symbol = String::from_utf8_lossy(&symbol[..symbol.len().min(96)]);
            let _ = write!(
                out,
                "{} {symbol}+{offset:#x}",
                String::from_utf8_lossy(guest_stack::image_of(file))
            );
        }
        Some((file, None)) => {
            let _ = write!(
                out,
                "{} {addr:#x}",
                String::from_utf8_lossy(guest_stack::image_of(file))
            );
        }
        None => {
            let _ = write!(out, "{addr:#x}");
        }
    }
}

/// The lifted function `addr` is in: its image and guest address.
fn guest_frame(addr: u64) -> Option<(&'static [u8], u64)> {
    // SAFETY: see `guest_stack::named`.
    let (file, symbol) = unsafe { guest_stack::named(addr) }?;
    Some((
        guest_stack::image_of(file),
        guest_stack::lifted_rva(symbol?.0)?,
    ))
}

/// The guest frames of a stack, innermost first, as one line's text (the image is named when it changes); `None`
/// when there are none.
fn guest_calls(frames: &[u64]) -> Option<String> {
    let guest: Vec<_> = frames.iter().filter_map(|&a| guest_frame(a)).collect();
    if guest.is_empty() {
        return None;
    }
    let mut line = String::new();
    let mut image: &[u8] = b"";
    for (i, (this, rva)) in guest.iter().take(GUEST_FRAMES).enumerate() {
        if i > 0 {
            line.push_str(" < ");
        }
        if *this != image {
            let _ = write!(line, "{} ", String::from_utf8_lossy(this));
            image = this;
        }
        let _ = write!(line, "{rva:x}");
    }
    if guest.len() > GUEST_FRAMES {
        let _ = write!(line, " < ... {} more", guest.len() - GUEST_FRAMES);
    }
    Some(line)
}

fn timeout(ms: u64) -> String {
    if ms as u32 == u32::MAX {
        "INFINITE".to_owned()
    } else {
        format!("{ms} ms")
    }
}

/// A noted wait in words: the function, what it waits on, for how long.
fn wait_text(wait: &Wait) -> String {
    let Wait { what, a, b, ms, .. } = *wait;
    let handle = |h: u64| {
        format!(
            "handle {h:#x}: {}",
            crate::host_posix::describe_handle(h as usize)
        )
    };
    let call = match what {
        "WaitForSingleObject" => format!("WaitForSingleObject({}; {})", handle(a), timeout(b)),
        "WaitForMultipleObjects(any)" | "WaitForMultipleObjects(all)" => {
            let count = ((b >> 32) as usize).min(64);
            let mut handles = vec![0u64; count];
            let listed = if guest_stack::read_words(a, &mut handles) {
                handles
                    .iter()
                    .take(8)
                    .map(|&h| handle(h))
                    .collect::<Vec<_>>()
                    .join("; ")
            } else {
                "handles not readable any more".to_owned()
            };
            format!("{what} of {count} ({listed}; {})", timeout(b & 0xffff_ffff))
        }
        "Sleep" => format!("Sleep({a} ms)"),
        "EnterCriticalSection" => {
            format!("EnterCriticalSection({a:#x}), held by thread id {b} when the wait began")
        }
        "AcquireSRWLockShared" | "AcquireSRWLockExclusive" => {
            format!("{what}({a:#x}), lock word {b:#x} when the wait began")
        }
        "SleepConditionVariable" => format!("SleepConditionVariable({a:#x}; {})", timeout(b)),
        "WaitOnAddress" => format!("WaitOnAddress({a:#x}; {})", timeout(b)),
        other => format!("{other}({a:#x}, {b:#x})"),
    };
    format!("{call} for {}.{} s", ms / 1000, ms % 1000 / 100)
}

/// Writes one report through `line`.
fn report(what: &str, number: u32, line: &mut dyn FnMut(&str)) {
    let seen = threads();
    let waits = progress::waits();
    // Out before anything is named: naming asks the dynamic loader, which a stuck thread could hold. A report
    // that stops after this line says so.
    line(&format!(
        "stall: {what}; {} threads, {} noted waits (report {number})",
        seen.len(),
        waits.len()
    ));
    let mut with_title = 0;
    let mut host_only = Vec::new();
    for t in &seen {
        let wait = waits.iter().find(|w| t.key != 0 && w.thread == t.key);
        let guest = guest_calls(&t.frames);
        if wait.is_none() && guest.is_none() {
            host_only.push(t);
            continue;
        }
        with_title += 1;
        let wait = wait.map_or_else(|| "not in a noted wait".to_owned(), wait_text);
        line(&format!(
            "stall: thread '{}' id {} {}, cpu {}%: {wait}",
            t.name, t.id, t.state, t.cpu
        ));
        // The host frames above the first lifted function: what the title's call ended up in.
        let above: Vec<u64> = t
            .frames
            .iter()
            .copied()
            .take_while(|&a| guest_frame(a).is_none())
            .collect();
        if !above.is_empty() {
            // A title call the kernel holds (a D3D call stuck in Metal under the title lock): all the way down.
            let named = host_thread_frames(&t.name, t.state).max(HOST_FRAMES);
            let mut text = String::from("stall:   host: ");
            for (i, &a) in above.iter().take(named).enumerate() {
                if i > 0 {
                    text.push_str(" < ");
                }
                host_frame(&mut text, a);
            }
            if above.len() > named {
                let _ = write!(text, " < ... {} more", above.len() - named);
            }
            line(&text);
        }
        if let Some(guest) = guest {
            line(&format!("stall:   guest calls, innermost first: {guest}"));
        }
    }
    for t in host_only {
        let mut text = format!(
            "stall: host thread '{}' id {} {}, cpu {}%: ",
            t.name, t.id, t.state, t.cpu
        );
        for (i, &a) in t.frames.iter().take(host_thread_frames(&t.name, t.state)).enumerate() {
            if i > 0 {
                text.push_str(" < ");
            }
            host_frame(&mut text, a);
        }
        line(&text);
    }
    // The threads the kernel holds, for the `faults` reporter: their instructions are read off this thread.
    *HELD.lock().unwrap_or_else(|e| e.into_inner()) = seen
        .iter()
        .filter(|t| t.state == "waiting (uninterruptible)")
        .filter_map(|t| Some((t.name.clone(), t.id, t.regs?)))
        .collect();
    match progress::run_reporters(REPORTERS_WAIT, &mut |name, l| line(&format!("stall: [{name}] {l}"))) {
        progress::Reported::Done => {}
        progress::Reported::Late => line(&format!(
            "stall: a reporter did not finish in {} s and is left running (a read of title memory the kernel holds?); \
             its thread 'stall-reporters' is listed in the next report",
            REPORTERS_WAIT.as_secs()
        )),
        progress::Reported::EarlierStillRunning => {
            line("stall: no reporter ran: one of an earlier report's has still not finished (see 'stall-reporters')")
        }
    }
    line(&format!(
        "stall: end of report {number}: {with_title} threads with title code or in a noted wait"
    ));
}

/// The threads of the latest report the kernel holds in an uninterruptible wait: name, id, registers.
static HELD: std::sync::Mutex<Vec<(String, u32, crate::fault_at::Regs)>> = std::sync::Mutex::new(Vec::new());

/// Within this many bytes of a thread's stack pointer, an address is taken for its stack.
#[cfg(target_vendor = "apple")]
const STACK_NEAR: u64 = 1 << 20;

/// The `faults` reporter: for each thread the kernel holds (the world-entry freezes: Metal's submission thread, and
/// title and DirectStorage threads beside it), what it is doing at its PC.
/// - At a load or store (a page fault the kernel holds it on): the address, and where that is: a title pool page
///   (the stream pool's or another's), whether a buffer the GPU may hold lies over it, the pool's own mapping,
///   the thread's stack, an image, or none of these.
/// - Past an `svc`: the call (x16) and x0 to x2, with where a read's or write's buffer is.
///
/// It reads the instruction words through the kernel, and a code page the kernel is still bringing in can hold that
/// read: so it runs among the reporters, on their thread, with their time limit. Nothing here waits for a lock.
#[cfg(target_vendor = "apple")]
fn faults(line: &mut dyn FnMut(&str)) {
    use crate::fault_at::{At, at, call_name};
    let held = std::mem::take(&mut *HELD.lock().unwrap_or_else(|e| e.into_inner()));
    for (name, id, r) in held {
        let who = format!("thread '{name}' id {id} (pc {:#x}, sp {:#x})", r.pc, r.sp);
        let (mut before, mut word) = (None, None);
        let mut pair = [0u64; 1];
        if guest_stack::read_words(r.pc.wrapping_sub(4), &mut pair) {
            (before, word) = (Some(pair[0] as u32), Some((pair[0] >> 32) as u32));
        } else if guest_stack::read_words(r.pc, &mut pair) {
            word = Some(pair[0] as u32);
        }
        match at(before, word, &r) {
            At::Access(a) => line(&format!(
                "{who}: {} of {} bytes at {:#x}: {}",
                if a.store { "store" } else { "load" },
                a.bytes,
                a.address,
                place(a.address, r.sp)
            )),
            At::Call { number, args: [x0, x1, x2] } => {
                let call = call_name(number).map_or_else(|| format!("call {}", number as i64), str::to_owned);
                // read, write, pread, pwrite: x1 is the buffer.
                let buffer = matches!(number, 3 | 4 | 153 | 154)
                    .then(|| format!("; its buffer is {}", place(x1, r.sp)))
                    .unwrap_or_default();
                line(&format!("{who}: in {call} (x16 {}), x0 {x0:#x}, x1 {x1:#x}, x2 {x2:#x}{buffer}", number as i64))
            }
            At::Other(Some(w)) => line(&format!("{who}: the instruction there ({w:#010x}) is not a load, store or call")),
            At::Other(None) => line(&format!(
                "{who}: its instruction cannot be read (a code page the kernel is bringing in?); the pc is {}",
                place(r.pc, r.sp)
            )),
        }
    }
}

/// Where `address` is, for [`faults`].
#[cfg(target_vendor = "apple")]
fn place(address: u64, sp: u64) -> String {
    use crate::modules::xmem_physical::{Place, try_place};
    let held = |own: usize| match baremetal_gpu::native::give_back::try_in_use_by_gpu(own, 1) {
        Some(true) => "a buffer the GPU may hold lies over it",
        Some(false) => "no GPU buffer lies over it",
        None => "GPU buffers: ? (their list is busy)",
    };
    let pool = |stream: bool| if stream { "the stream pool" } else { "pool" };
    match try_place(address as usize) {
        None => "? (the page table is busy)".to_owned(),
        Some(Place::View { pool: id, offset, own, stream }) => format!(
            "title memory of {} #{id} +{offset:#x} (64 KiB page {:#x}); {}",
            pool(stream),
            offset >> 16,
            own.map_or("the pool has no own mapping", held)
        ),
        Some(Place::Own { pool: id, offset, stream }) => format!(
            "the own mapping of {} #{id} +{offset:#x} (64 KiB page {:#x}); {}",
            pool(stream),
            offset >> 16,
            held(address as usize)
        ),
        Some(Place::Neither) if address.abs_diff(sp) < STACK_NEAR => "the thread's stack".to_owned(),
        Some(Place::Neither) => {
            let mut text = String::from("no pool's: ");
            host_frame(&mut text, address);
            text
        }
    }
}

/// The host frames named on a host thread's line: more for the GPU's threads that run title work under the
/// title lock (`thread_class::RAISED_BY_NAME`), for the reporters' own thread, and for any thread the kernel
/// holds in an uninterruptible wait. A phone (launch 1797605634) stood with Metal's submission thread in such a
/// wait and the title lock held for good, and five frames showed neither where nor why.
fn host_thread_frames(name: &str, state: &str) -> usize {
    if state == "waiting (uninterruptible)"
        || name == "stall-reporters"
        || crate::thread_class::RAISED_BY_NAME.contains(&name)
    {
        DEEP_HOST_THREAD_FRAMES
    } else {
        HOST_THREAD_FRAMES
    }
}

/// The multi-object wake line, beside the load line: over `every` seconds, how many waiters each signal woke while
/// threads waited on several objects, and how many of those wakes found nothing to take.
fn multi_wakes_line([signals, with_waiters, woken, took_nothing]: [u64; 4], every: u64) -> String {
    let per = |n: u64, d: u64| if d == 0 { 0.0 } else { n as f64 / d as f64 };
    format!(
        "multi-waits in {every} s: {signals} signals, {with_waiters} while threads waited on several objects, waking {woken} ({:.1} a signal); {took_nothing} wakes found nothing to take ({:.0}%)",
        per(woken, with_waiters),
        100.0 * per(took_nothing, woken),
    )
}

/// Most threads the load line names.
const LOAD_THREADS: usize = 10;
/// Threads below this share of a core are left out of the load line.
const LOAD_LEAST_CPU: u32 = 3;

/// One thread of the load line: name, id, CPU share, priority, state, and where it is (the
/// innermost lifted function, else the innermost host frame).
struct Load<'a> {
    name: &'a str,
    id: u32,
    cpu: u32,
    priority: i32,
    state: &'static str,
    at: String,
}

/// The load line: the busiest threads first, those under [`LOAD_LEAST_CPU`] left out.
fn load_line(mut threads: Vec<Load<'_>>, total: usize) -> String {
    threads.retain(|t| t.cpu >= LOAD_LEAST_CPU);
    threads.sort_by(|a, b| b.cpu.cmp(&a.cpu).then(a.id.cmp(&b.id)));
    let busy: u32 = threads.iter().map(|t| t.cpu).sum();
    let mut line = format!(
        "threads: {busy}% of a core in {} of {total} threads at {LOAD_LEAST_CPU}% or more (name id cpu priority state: where)",
        threads.len()
    );
    for t in threads.iter().take(LOAD_THREADS) {
        let _ = write!(
            line,
            "; '{}' {} {}% p{} {}: {}",
            t.name,
            t.id,
            t.cpu,
            t.priority,
            t.state,
            t.at
        );
    }
    line
}

/// Logs the busiest threads every `BAREMETAL_THREAD_LOAD` seconds (30 on iOS, off elsewhere), from
/// a thread of its own: which threads take the cores in a normal run, at what priority (are the
/// frame's threads on the fast cores?), and in which function.
fn start_load_line() {
    let raw = baremetal_core::switches::THREAD_LOAD.var().ok();
    let (every, profile) = crate::title_profile::load_setting(raw.as_deref(), cfg!(target_os = "ios"));
    // `,profile`: the busiest title threads are sampled too (`title_profile`), with or without the load line.
    #[cfg(target_vendor = "apple")]
    if profile {
        crate::title_profile::start();
    }
    #[cfg(not(target_vendor = "apple"))]
    let _ = profile;
    let Some(every) = every else {
        return;
    };
    crate::host_posix::count_multi_wakes();
    let spawned = std::thread::Builder::new().name("thread-load".into()).spawn(move || {
        crate::thread_class::bookkeeping();
        loop {
            std::thread::sleep(Duration::from_secs(every));
            let seen = threads();
            let loads = seen
                .iter()
                .filter(|t| t.cpu >= LOAD_LEAST_CPU)
                .map(|t| {
                    let at = match t.frames.iter().find_map(|&a| guest_frame(a)) {
                        Some((image, rva)) => format!("{} {rva:x}", String::from_utf8_lossy(image)),
                        None => {
                            let mut text = String::new();
                            if let Some(&a) = t.frames.first() {
                                host_frame(&mut text, a);
                            }
                            text.chars().take(90).collect()
                        }
                    };
                    Load { name: &t.name, id: t.id, cpu: t.cpu, priority: t.priority, state: t.state, at }
                })
                .collect();
            tracing::info!("{}", load_line(loads, seen.len()));
            tracing::info!("{}", multi_wakes_line(crate::host_posix::take_multi_wakes(), every));
        }
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "no thread for the thread load line");
    }
}

/// Raises the host threads of other crates that the classes put in the frame class by name
/// (`thread_class::RAISED_BY_NAME`: the GPU's submit thread, which title threads wait for when
/// its queue is full, and its timer thread, which runs held GPU work under the title lock) with an
/// override, once each: 5, 15 and 30 s after the title starts, then
/// every minute, as such threads are made when the title first needs them.
fn start_raising() {
    if !crate::thread_class::on() {
        return;
    }
    let spawned = std::thread::Builder::new().name("thread-classes".into()).spawn(|| {
        crate::thread_class::bookkeeping();
        let mut raised: Vec<u32> = Vec::new();
        for wait in [5u64, 10, 15].into_iter().chain(std::iter::repeat(60)) {
            std::thread::sleep(Duration::from_secs(wait));
            for t in threads() {
                if t.key == 0
                    || raised.contains(&t.id)
                    || !crate::thread_class::RAISED_BY_NAME.contains(&t.name.as_str())
                {
                    continue;
                }
                raised.push(t.id);
                // SAFETY: the thread was alive a moment ago, and these threads live as long as the
                // process (the submit and timer threads end only with it).
                let ok = unsafe {
                    baremetal_platform::thread::raise_other(
                        t.key,
                        baremetal_platform::thread::QOS_CLASS_USER_INTERACTIVE,
                    )
                };
                tracing::info!(
                    name = %t.name,
                    id = t.id,
                    priority_before = t.priority,
                    raised = ok,
                    "thread class: a host thread of the frame is raised to user-interactive"
                );
            }
        }
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "no thread to raise the frame's host threads");
    }
}

/// The seconds without progress after which a stall is reported: `raw` is the switch's value, `phone` whether this
/// is the host where it is on by default. `None` is off.
fn limit_of(raw: Option<&str>, phone: bool) -> Option<u64> {
    match raw.map(str::trim) {
        None | Some("") => phone.then_some(10),
        Some(v) => match v.parse::<u64>() {
            Ok(0) => None,
            Ok(n) => Some(n),
            Err(_) => Some(10),
        },
    }
}

/// The title's own count of frames (its executable, version 1.0.2.1: the eight bytes at image offset
/// +0x6cee308, which +0x24844d0 reads at each frame's end); `None` before the image is mapped, for another
/// build of the title, off Apple hosts, and until the title has counted a frame ([`counted`]).
pub(crate) fn title_frame() -> Option<u64> {
    #[cfg(target_vendor = "apple")]
    {
        const FRAME_INDEX: usize = 0x6CE_E308;
        let image = crate::modules::stream_budget::image()??;
        // SAFETY: the known build's mapped image; the word lies in its data.
        counted(unsafe { ((image + FRAME_INDEX) as *const u64).read_volatile() })
    }
    #[cfg(not(target_vendor = "apple"))]
    None
}

/// The frame count's word as a count: `None` while the title has counted none. It holds all ones before
/// its first frame (the host's own work before the title starts, a stage of shader builds of two minutes,
/// was reported as a frame count standing at 18446744073709551615) and 0 before the image's data is set.
fn counted(word: u64) -> Option<u64> {
    (word != 0 && word != u64::MAX).then_some(word)
}

/// What the title's main thread waits for at the end of an update phase, for the report (its executable,
/// version 1.0.2.1). One of its systems, the object at image offset +0x99aad40, starts work on other threads
/// during the frame; the phase's end (+0x67b730) waits until the count of that work at the object's +0x48
/// is 0 (+0x5098940: the waiter adds 0x80000000 to it and sleeps on the event at +0x50; whoever finishes the
/// last piece sets the event). A phone stood on a frame with the main thread in that wait and every worker
/// idle; the count says how many pieces were still owed.
#[cfg(target_vendor = "apple")]
fn title_wait(line: &mut dyn FnMut(&str)) {
    const SYSTEM: usize = 0x99A_AD40;
    let Some(Some(image)) = crate::modules::stream_budget::image() else {
        return;
    };
    let read = |at: usize| baremetal_loader::native::read_word(at);
    let Some(object) = read(image + SYSTEM).filter(|&o| o != 0) else {
        return line("the system the main thread's phase end waits for is not made yet");
    };
    let word = |at: usize| read(object + at).map_or_else(|| "?".to_string(), |v| format!("{v:#x}"));
    let streamed = crate::modules::stream_budget::figures().map_or_else(
        String::new,
        |([used, budget, _], starved)| {
            format!(
                "; streamed memory {} of {} MiB, refusing {starved}",
                used >> 20,
                budget >> 20
            )
        },
    );
    line(&format!(
        "the system whose work the main thread's phase end waits for (title+0x99aad40): object {object:#x}, methods {}, work still owed (count at +0x48, 0x80000000 = a waiter) {}, its event's handle {}, flags at +0x6f8 {}{streamed}",
        word(0),
        read(object + 0x48).map_or_else(|| "?".to_string(), |v| format!("{:#x}", v as u32)),
        word(0x50),
        read(object + 0x6f8).map_or_else(|| "?".to_string(), |v| format!("{:#x}", v & 0xff_ffff)),
    ));
    line(&job_groups(&read, image));
    line(&frame_batch(&read, image));
    line(&job_queues(&read, image));
    let read_seq = |at: usize| {
        let mut bytes = [0u8; RING_SLOTS * 4];
        baremetal_loader::native::read_into(at, &mut bytes)
            .then(|| bytes.as_chunks::<4>().0.iter().map(|w| u32::from_le_bytes(*w)).collect())
    };
    for ring in job_rings(&read, &read_seq, image) {
        line(&ring);
    }
}

/// Slots in a sub-queue of the title's job queues ([`job_queues`]).
#[cfg(any(test, target_vendor = "apple"))]
pub(crate) const RING_SLOTS: usize = 0x800;

/// What the sequence words of one sub-queue say against the pattern ([`expected_sequence`]).
#[cfg(any(test, target_vendor = "apple"))]
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct SequenceCheck {
    /// Words that are not what the pattern wants.
    pub(crate) off: usize,
    /// Of those, words a push or a take in progress leaves for a moment (one behind what it wants).
    pub(crate) in_flight: usize,
    /// Of those, words that are 0 or 1.
    pub(crate) zero_or_one: usize,
    /// The first word off: its slot, its value, what it wants.
    pub(crate) first: Option<(usize, u32, u32)>,
}

/// The sequence word slot `slot` of a sub-queue holds when the next job goes at position `put` and the next
/// is taken at `taken` (the title's ring is Vyukov's bounded queue: +0x4da41c0 puts the job at `put` once the
/// word is `put` and then makes it `put + 1`; +0x4d9da60 takes the one at `taken` once the word is `taken + 1`
/// and then makes it `taken + 2048`). Of the positions the slot stands for, the one in
/// `[taken, taken + 2048)`: queued (below `put`), its word is the position + 1; free, the position.
/// Also whether the slot holds a queued job.
#[cfg(any(test, target_vendor = "apple"))]
fn expected_sequence(slot: usize, put: u32, taken: u32) -> (u32, bool) {
    let position = taken.wrapping_add((slot as u32).wrapping_sub(taken) % RING_SLOTS as u32);
    let queued = position.wrapping_sub(taken) < put.wrapping_sub(taken);
    (if queued { position.wrapping_add(1) } else { position }, queued)
}

#[cfg(any(test, target_vendor = "apple"))]
pub(crate) fn check_sequence(words: &[u32], put: u32, taken: u32) -> SequenceCheck {
    let mut check = SequenceCheck::default();
    for (slot, &word) in words.iter().enumerate() {
        let (wants, queued) = expected_sequence(slot, put, taken);
        if word == wants {
            continue;
        }
        check.off += 1;
        // A push that has moved `put` and not yet published its job leaves the position; a take that has
        // moved `taken` and not yet freed the slot leaves the old position + 1, a lap behind.
        if (queued && word == wants.wrapping_sub(1)) || (!queued && word == wants.wrapping_sub(RING_SLOTS as u32 - 1)) {
            check.in_flight += 1;
        }
        if word <= 1 {
            check.zero_or_one += 1;
        }
        check.first.get_or_insert((slot, word, wants));
    }
    check
}

/// A sub-queue of the title's job queues as read now: its queue, its number, where it is, where the next job is
/// put and taken, and whether it is above the queue's highest.
#[cfg(any(test, target_vendor = "apple"))]
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SubQueue {
    pub(crate) queue: usize,
    pub(crate) sub: usize,
    pub(crate) base: usize,
    pub(crate) put: u32,
    pub(crate) taken: u32,
    pub(crate) above: bool,
}

/// The sub-queues 0 to 15 of every job queue that is made whose put and taken can be read ([`job_rings`]).
#[cfg(any(test, target_vendor = "apple"))]
pub(crate) fn sub_queues(read: &dyn Fn(usize) -> Option<usize>, image: usize) -> Vec<SubQueue> {
    let word = |at: usize| read(at).map(|v| v as u32);
    let mut all = Vec::new();
    for queue in 0..4 {
        let at = image + 0x71B_FD00 + queue * 0x40;
        let (Some(subs), Some(top)) = (read(at + 8), word(at + 0x18)) else {
            continue;
        };
        if subs == 0 {
            continue;
        }
        for sub in 0..16 {
            let base = subs + sub * 0x6008;
            if let (Some(put), Some(taken)) = (word(base), word(base + 4)) {
                all.push(SubQueue { queue, sub, base, put, taken, above: sub as i64 > i64::from(top as i32) });
            }
        }
    }
    all
}

/// Every sub-queue of the title's job queues for the report, 0 to 15 whatever the queue's highest is (a job
/// may name one above it): where it is, where the next job is put and taken, the sequence word a push at
/// `put` spins on (+0x4da41c0 waits for it to be `put`, a pure compare-and-swap loop), the eight words around
/// it, and how many of the 2048 words break the pattern ([`expected_sequence`]). Workers spinning in the
/// push while the queue says nothing is queued (phone, launch 1797401838, frame 1841) is a sequence array
/// that is wrong or a sub-queue the queue line does not show. One line per queue that is made.
#[cfg(any(test, target_vendor = "apple"))]
fn job_rings(
    read: &dyn Fn(usize) -> Option<usize>,
    read_seq: &dyn Fn(usize) -> Option<Vec<u32>>,
    image: usize,
) -> Vec<String> {
    const QUEUES: usize = 0x71B_FD00;
    const SUB_QUEUE: usize = 0x6008;
    const SUB_QUEUES: usize = 16;
    let word = |at: usize| read(at).map(|v| v as u32);
    let mut lines = Vec::new();
    for queue in 0..4 {
        let at = image + QUEUES + queue * 0x40;
        let (Some(subs), Some(top)) = (read(at + 8), word(at + 0x18)) else {
            lines.push(format!("the title's job ring {queue}: ?"));
            continue;
        };
        if subs == 0 {
            continue;
        }
        let top = top as i32;
        let mut text = format!(
            "the title's job ring {queue} (sub-queues of {SUB_QUEUE:#x} bytes from {subs:#x}, the queue's highest {top}):"
        );
        for sub in 0..SUB_QUEUES {
            let base = subs + sub * SUB_QUEUE;
            let above = if sub as i64 > i64::from(top) { " (above the highest)" } else { "" };
            let (Some(put), Some(taken)) = (word(base), word(base + 4)) else {
                let _ = write!(text, " {sub}{above} at {base:#x}: ?;");
                continue;
            };
            let _ = write!(text, " {sub}{above} at {base:#x}: put {put:#x}, taken {taken:#x}");
            if put.wrapping_sub(taken) > RING_SLOTS as u32 {
                text.push_str(" (more apart than the ring holds)");
            }
            let Some(words) = read_seq(base + 8).filter(|w| w.len() == RING_SLOTS) else {
                text.push_str(", sequence words ?;");
                continue;
            };
            let slot = put as usize % RING_SLOTS;
            let at_put = words[slot];
            let verdict = if at_put == put {
                "a push goes".to_string()
            } else {
                format!("a push there spins, it wants {put:#x}")
            };
            let first = slot.wrapping_sub(4) % RING_SLOTS;
            let around: Vec<String> = (0..8).map(|k| format!("{:#x}", words[(first + k) % RING_SLOTS])).collect();
            let check = check_sequence(&words, put, taken);
            let _ = write!(
                text,
                ", seq[{slot:#x}] {at_put:#x} ({verdict}), seq[{first:#x}..] [{}], {} of {RING_SLOTS} words off the pattern ({} a push or take under way, {} are 0 or 1)",
                around.join(" "),
                check.off,
                check.in_flight,
                check.zero_or_one,
            );
            if let Some((slot, value, wants)) = check.first {
                let _ = write!(text, ", the first seq[{slot:#x}] {value:#x} wants {wants:#x}");
            }
            text.push(';');
        }
        text.pop();
        lines.push(text);
    }
    lines
}

/// The object whose work the main thread waits for at its frame's end (its executable, version 1.0.2.1): +0x6c5350
/// waits (+0x5098940, as for the phase end) on the object at image offset +0x93f35d8, whose count of work still
/// owed is at +0x48 and whose event's handle is at +0x50. The work is one job queued by the previous wait
/// (+0x5098a70); that job (its call at job +0xb0 is +0x258d740, then +0x500a0f0) loops over the object's items,
/// takes one from the count and sets the event when a waiter sleeps: it never blocks. A phone stood on a frame for
/// minutes with the main thread in this wait and every job worker asleep.
#[cfg(any(test, target_vendor = "apple"))]
fn frame_batch(read: &dyn Fn(usize) -> Option<usize>, image: usize) -> String {
    const BATCH: usize = 0x93F_35D8;
    let head = "the batch the main thread's frame end waits for (title+0x93f35d8)";
    let Some(object) = read(image + BATCH).filter(|&o| o != 0) else {
        return format!("{head}: not made yet");
    };
    let owed = read(object + 0x48).map_or_else(|| "?".to_string(), |v| format!("{:#x}", v as u32));
    let event = read(object + 0x50).map_or_else(|| "?".to_string(), |v| format!("{v:#x}"));
    format!(
        "{head}: object {object:#x}, work still owed (count at +0x48, 0x80000000 = a waiter) {owed}, its event's \
         handle {event} (the job that owes it calls title+0x258d740 and never blocks)"
    )
}

/// The title's job queues (its executable, version 1.0.2.1), for the report. Four queues of 0x40 bytes lie at
/// image offset +0x71bfd00; a job goes to the one its byte +0xb names (+0x50f6bb0) and to the sub-queue its byte
/// +0xc names (+0x4da41a0). A queue: +0 its workers, 0x40 bytes each (+0x10 1 while marked awake, +0x18 the handle
/// of the event it sleeps on); +8 its sub-queues, 0x6008 bytes each (+0 where the next job is put, +4 where the
/// next is taken, +8 2048 sequence words, +0x2008 2048 job slots; +0x4d9da60 takes the job at +4 only once its
/// sequence word is that position + 1); +0x14 the count of workers; +0x18 the highest sub-queue; +0x1c the work
/// queued and running. A worker (+0x221c1f0) marks itself asleep, looks once more and sleeps on its event; whoever
/// queues work (+0x4da4240) marks sleeping workers awake and sets their events. A job: +8 the count of jobs it
/// still waits for, +0xb0 its call. A queued job with its queue's workers asleep is a wake that never came; a head
/// that is not ready holds its whole sub-queue; nothing queued while work is owed means the job was taken.
#[cfg(any(test, target_vendor = "apple"))]
fn job_queues(read: &dyn Fn(usize) -> Option<usize>, image: usize) -> String {
    const QUEUES: usize = 0x71B_FD00;
    const QUEUE_COUNT: usize = 4;
    const SUB_QUEUE: usize = 0x6008;
    const RING: u32 = 0x800;
    const JOBS_SHOWN: u32 = 4;
    let word = |at: usize| read(at).map(|v| v as u32);
    let mut text = String::from("the title's job queues (title+0x71bfd00):");
    for queue in 0..QUEUE_COUNT {
        let at = image + QUEUES + queue * 0x40;
        let _ = write!(text, " {queue}:");
        let (Some(workers), Some(subs), Some(count), Some(top), Some(work)) = (
            read(at),
            read(at + 8),
            word(at + 0x14),
            word(at + 0x18),
            word(at + 0x1c),
        ) else {
            text.push_str(" ?;");
            continue;
        };
        if workers == 0 || subs == 0 {
            text.push_str(" not made;");
            continue;
        }
        let mut asleep = 0;
        let mut awake = Vec::new();
        for worker in 0..(count as usize).min(64) {
            let worker = workers + worker * 0x40;
            match (word(worker + 0x10), read(worker + 0x18)) {
                (Some(0), _) => asleep += 1,
                (Some(_), Some(event)) => awake.push(format!("{event:#x}")),
                _ => awake.push("?".to_string()),
            }
        }
        let _ = write!(
            text,
            " work {}, {count} workers, {asleep} marked asleep, marked awake (by event) [{}],",
            work as i32,
            awake.join(" ")
        );
        let mut queued = false;
        for sub in 0..=(top as i32).clamp(-1, 15) {
            let sub_queue = subs + sub as usize * SUB_QUEUE;
            let (Some(put), Some(taken)) = (word(sub_queue), word(sub_queue + 4)) else {
                queued = true;
                let _ = write!(text, " sub-queue {sub} ?,");
                continue;
            };
            let waiting = put.wrapping_sub(taken);
            if waiting == 0 {
                continue;
            }
            queued = true;
            if waiting > RING {
                let _ = write!(
                    text,
                    " sub-queue {sub}: positions {put:#x} and {taken:#x} (not a count),"
                );
                continue;
            }
            let slot = |position: u32| (position % RING) as usize;
            let head = match word(sub_queue + 8 + slot(taken) * 4) {
                Some(sequence) if sequence == taken.wrapping_add(1) => "ready".to_string(),
                Some(sequence) => format!(
                    "not ready (sequence {sequence:#x}, wants {:#x})",
                    taken.wrapping_add(1)
                ),
                None => "?".to_string(),
            };
            let _ = write!(
                text,
                " sub-queue {sub}: {waiting} waiting from {taken:#x}, head {head}, jobs"
            );
            for position in (0..waiting.min(JOBS_SHOWN)).map(|n| taken.wrapping_add(n)) {
                let Some(job) = read(sub_queue + 0x2008 + slot(position) * 8).filter(|&j| j != 0)
                else {
                    text.push_str(" ?");
                    continue;
                };
                let call = read(job + 0xb0).map_or_else(
                    || "?".to_string(),
                    |c| match c.checked_sub(image) {
                        Some(offset) if offset < 0x1000_0000 => format!("title+{offset:#x}"),
                        _ => format!("{c:#x}"),
                    },
                );
                let waits =
                    read(job + 8).map_or_else(|| "?".to_string(), |v| (v & 0xffff).to_string());
                let _ = write!(text, " {job:#x} (calls {call}, waits for {waits})");
            }
            text.push(',');
        }
        if !queued {
            text.push_str(" nothing queued,");
        }
        text.pop();
        text.push(';');
    }
    text.pop();
    text
}

/// The groups of work whose end the title's frame waits for (its executable, version 1.0.2.1). The object at
/// image offset +0xab760a0 keeps them at its +0x468: +0x18 an array of 20-byte entries, one per group (+8 a
/// signed state, below 0 for a group not in use; +0x10 its slot, top bit set for none) and +0x28 the slots, 16
/// bytes each (the count of pieces still owed, with 0x80000000 added by a waiter; +8 the handle of the event the
/// waiter sleeps on). +0x5df600 is the wait: it adds 0x80000000 to the count and, if pieces were still owed,
/// sleeps on the event until whoever finishes the last piece sets it. The main thread waits for group 2 near its
/// frame's end (+0x8c4e60) and for group 0 at +0x5df580. A phone stood on a frame for minutes with the main thread
/// in the wait for group 2 while every job worker and DirectStorage were idle; the counts say how many pieces of
/// each group were still owed. Only groups 0 to 2 are shown: nothing calls the wait for a later group, and the
/// fourth entry read as float data, not as a count and a handle.
#[cfg(any(test, target_vendor = "apple"))]
fn job_groups(read: &dyn Fn(usize) -> Option<usize>, image: usize) -> String {
    const OWNER: usize = 0xAB7_60A0;
    const GROUPS_SHOWN: usize = 3;
    let head = "the groups of work the main thread's frame waits for (title+0xab760a0, +0x468)";
    let Some(owner) = read(image + OWNER).filter(|&o| o != 0) else {
        return format!("{head}: not made yet");
    };
    let groups = read(owner + 0x468).filter(|&g| g != 0);
    let arrays = groups.and_then(|g| Some((read(g + 0x18)?, read(g + 0x28)?)));
    let Some((entries, slots)) = arrays.filter(|&(e, s)| e != 0 && s != 0) else {
        return format!("{head}: object {owner:#x}, its groups not readable or not made");
    };
    let mut text = format!(
        "{head}: object {owner:#x}, groups {:#x};",
        groups.unwrap_or(0)
    );
    for group in 0..GROUPS_SHOWN {
        let entry = entries + group * 20;
        let state = read(entry + 8).map(|v| v as u32 as i32);
        let slot = read(entry + 0x10).map(|v| v & 0xff);
        let _ = match (state, slot) {
            (Some(state), _) if state < 0 => write!(text, " {group}: not in use"),
            (Some(_), Some(slot)) if slot & 0x80 != 0 => write!(text, " {group}: no slot"),
            (Some(_), Some(slot)) => {
                let at = slots + slot * 16;
                let owed = read(at).map_or_else(|| "?".to_string(), |v| format!("{:#x}", v as u32));
                let event = read(at + 8).map_or_else(|| "?".to_string(), |v| format!("{v:#x}"));
                write!(text, " {group}: slot {slot}, owed {owed}, event {event}")
            }
            _ => write!(text, " {group}: ?"),
        };
        if group + 1 < GROUPS_SHOWN {
            text.push(',');
        }
    }
    text.push_str(" (owed: pieces not finished yet, 0x80000000 = a waiter sleeps on the event)");
    text
}

/// The seconds the title's frame count may stand before that is reported by itself, given the limit for no
/// progress at all: three times as long and half a minute at the least. A title that stands on one frame
/// often still has waits that complete (its audio thread's, a thread that polls with an event): the
/// progress count then never stands, and two phone runs stood for minutes with no report.
fn frame_limit(limit: u64) -> u64 {
    (3 * limit).max(30)
}

/// What the watching thread does at one look: `Some(n)` to write report `n` now.
#[derive(Default)]
struct Watch {
    ticks: u64,
    /// Seconds since progress was last seen, and since the last report of this stall.
    quiet: u64,
    since_report: u64,
    reports: u32,
}

impl Watch {
    /// One look, `step` seconds after the last, with the progress count now at `ticks`.
    fn look(&mut self, ticks: u64, step: u64, limit: u64) -> Look {
        if ticks != self.ticks {
            let over = (self.reports > 0).then_some((self.quiet, self.reports));
            *self = Watch {
                ticks,
                ..Watch::default()
            };
            return over.map_or(Look::Nothing, |(quiet, reports)| Look::Over {
                quiet,
                reports,
            });
        }
        self.quiet += step;
        self.since_report += step;
        if self.quiet < limit || (self.reports > 0 && self.since_report < REPEAT) {
            return Look::Nothing;
        }
        self.reports += 1;
        self.since_report = 0;
        Look::Report(self.reports)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Look {
    Nothing,
    Report(u32),
    /// Progress again, after a stall that was reported.
    Over {
        quiet: u64,
        reports: u32,
    },
}

/// Starts the watching thread, once (later calls do nothing); nothing when the switch is off. Call it when the
/// title starts: before that nothing ticks, and a slow start would be reported as a stall.
pub fn start() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        start_load_line();
        start_raising();
        crate::thread_class::launch_io_policy();
        let raw = baremetal_core::switches::STALL_REPORT.var().ok();
        let Some(limit) = limit_of(raw.as_deref(), cfg!(target_os = "ios")) else {
            return;
        };
        let spawned = std::thread::Builder::new()
            .name("stall-report".into())
            .spawn(move || {
                crate::thread_class::bookkeeping();
                // First: the threads the kernel holds, before anything else reads title memory.
                #[cfg(target_vendor = "apple")]
                progress::add_reporter("faults", faults);
                #[cfg(target_vendor = "apple")]
                progress::add_reporter("title", title_wait);
                let mut watch = Watch {
                    ticks: progress::ticks(),
                    ..Watch::default()
                };
                // The same watch over the title's frame count, from its first frame on.
                let mut frames = Watch::default();
                let mut last = Instant::now();
                loop {
                    std::thread::sleep(Duration::from_secs(1));
                    // The time that really passed: a process the system held back for a while (in the background)
                    // has not stalled for the whole of it, but it has not made progress either.
                    let step = last.elapsed().as_secs().max(1);
                    last = Instant::now();
                    let frame = title_frame();
                    let standing = frame.map_or(Look::Nothing, |frame| frames.look(frame, step, frame_limit(limit)));
                    match watch.look(progress::ticks(), step, limit) {
                        Look::Report(n) => {
                            report(&format!("no progress for {} s", watch.quiet), n, &mut |l| tracing::warn!("{l}"));
                            continue;
                        }
                        Look::Over { quiet, reports } => {
                            tracing::warn!(
                                "stall: over: progress again after {quiet} s ({reports} reports)"
                            );
                        }
                        Look::Nothing => {}
                    }
                    match standing {
                        Look::Nothing => {}
                        Look::Report(n) => report(
                            &format!(
                                "the title's frame count stands at {} for {} s while waits still complete",
                                frame.unwrap_or(0),
                                frames.quiet
                            ),
                            n,
                            &mut |l| tracing::warn!("{l}"),
                        ),
                        Look::Over { quiet, reports } => {
                            tracing::warn!("stall: over: a new frame after {quiet} s ({reports} reports)");
                        }
                    }
                }
            });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "stall: no thread for the stall report");
        }
    });
}

#[cfg(test)]
mod load_tests {
    use super::*;

    #[test]
    fn the_load_line_names_the_busiest_threads_first_and_leaves_out_idle_ones() {
        let t = |name: &'static str, id, cpu, priority, at: &str| Load {
            name,
            id,
            cpu,
            priority,
            state: "running",
            at: at.to_owned(),
        };
        let line = load_line(
            vec![
                t("title-thread", 2, 54, 31, "game 40ec0"),
                t("title-main", 1, 100, 47, "game 507b460"),
                t("idle", 3, 1, 31, "x"),
                t("baremetal submit", 4, 30, 31, "BareMetal safe_read+0x11c"),
            ],
            105,
        );
        assert_eq!(
            line,
            "threads: 184% of a core in 3 of 105 threads at 3% or more (name id cpu priority state: where); \
             'title-main' 1 100% p47 running: game 507b460; 'title-thread' 2 54% p31 running: game 40ec0; \
             'baremetal submit' 4 30% p31 running: BareMetal safe_read+0x11c"
        );
        let many: Vec<_> = (0..20).map(|i| t("w", i, 50, 31, "a")).collect();
        assert_eq!(load_line(many, 20).matches(" 'w' ").count(), LOAD_THREADS);
    }

    #[test]
    fn the_load_line_is_every_30_s_on_a_phone_and_off_elsewhere_unless_set() {
        let load_every = |raw, phone| crate::title_profile::load_setting(raw, phone).0;
        assert_eq!(load_every(None, true), Some(30));
        assert_eq!(load_every(None, false), None);
        assert_eq!(load_every(Some("0"), true), None);
        assert_eq!(load_every(Some(" 10 "), false), Some(10));
        assert_eq!(load_every(Some("x"), true), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_multi_wait_line_says_wakes_per_signal_and_the_share_that_took_nothing() {
        let line = multi_wakes_line([10, 4, 12, 6], 30);
        assert!(line.contains("in 30 s: 10 signals, 4 while"), "{line}");
        assert!(line.contains("waking 12 (3.0 a signal); 6 wakes found nothing to take (50%)"), "{line}");
        assert!(multi_wakes_line([3, 0, 0, 0], 30).contains("waking 0 (0.0 a signal); 0 wakes found nothing to take (0%)"));
    }

    #[test]
    fn the_gpu_threads_and_threads_the_kernel_holds_get_the_deep_stack() {
        assert_eq!(host_thread_frames("baremetal native host", "waiting"), DEEP_HOST_THREAD_FRAMES);
        assert_eq!(host_thread_frames("baremetal submit", "running"), DEEP_HOST_THREAD_FRAMES);
        assert_eq!(host_thread_frames("stall-reporters", "waiting"), DEEP_HOST_THREAD_FRAMES);
        assert_eq!(host_thread_frames("", "waiting (uninterruptible)"), DEEP_HOST_THREAD_FRAMES);
        assert_eq!(host_thread_frames("dstorage 0", "waiting"), HOST_THREAD_FRAMES);
        const { assert!(DEEP_HOST_THREAD_FRAMES > HOST_THREAD_FRAMES) };
        // Below a kernel trap, some 4 IOGPU and Metal frames, the backend's and the host's down to the timer's
        // refresh or the submit thread's job: 16 stopped short of them.
        const { assert!(DEEP_HOST_THREAD_FRAMES >= 24) };
    }

    #[test]
    fn the_switch_gives_the_limit() {
        assert_eq!(limit_of(None, true), Some(10));
        assert_eq!(limit_of(None, false), None);
        assert_eq!(limit_of(Some("0"), true), None);
        assert_eq!(limit_of(Some("30"), false), Some(30));
        assert_eq!(limit_of(Some(" 5 "), true), Some(5));
        assert_eq!(limit_of(Some("yes"), false), Some(10));
        assert_eq!(limit_of(Some(""), true), Some(10));
    }

    #[test]
    fn a_stall_is_reported_once_then_every_minute_and_its_end_is_said() {
        let mut w = Watch {
            ticks: 7,
            ..Watch::default()
        };
        // Nine quiet seconds are not a stall; the tenth is.
        for _ in 0..9 {
            assert_eq!(w.look(7, 1, 10), Look::Nothing);
        }
        assert_eq!(w.look(7, 1, 10), Look::Report(1));
        // Then nothing for a minute, and the second report.
        for _ in 0..59 {
            assert_eq!(w.look(7, 1, 10), Look::Nothing);
        }
        assert_eq!(w.look(7, 1, 10), Look::Report(2));
        // Progress ends it, with how long it lasted; the next stall starts from nothing.
        assert_eq!(
            w.look(8, 1, 10),
            Look::Over {
                quiet: 70,
                reports: 2
            }
        );
        for _ in 0..9 {
            assert_eq!(w.look(8, 1, 10), Look::Nothing);
        }
        assert_eq!(w.look(8, 1, 10), Look::Report(1));
    }

    #[test]
    fn a_frame_count_is_none_until_the_title_has_counted_a_frame() {
        assert_eq!(counted(u64::MAX), None);
        assert_eq!(counted(0), None);
        assert_eq!(counted(1), Some(1));
        assert_eq!(counted(1874), Some(1874));
        assert_eq!(counted(u64::MAX - 1), Some(u64::MAX - 1));
    }

    #[test]
    fn a_frame_count_that_stands_is_a_stall_of_its_own() {
        // Half a minute at the least, and three times the limit for no progress at all.
        assert_eq!(
            (frame_limit(5), frame_limit(10), frame_limit(20)),
            (30, 30, 60)
        );
        // The same watch, fed the title's frame count: frames a few seconds apart are none.
        let mut w = Watch::default();
        for frame in 1..20 {
            for _ in 0..9 {
                assert_eq!(w.look(frame, 1, frame_limit(10)), Look::Nothing);
            }
        }
        // The look that sees frame 20 come, then 29 s of it standing.
        for _ in 0..30 {
            assert_eq!(w.look(20, 1, frame_limit(10)), Look::Nothing);
        }
        assert_eq!(w.look(20, 1, frame_limit(10)), Look::Report(1));
        assert_eq!(
            w.look(21, 1, frame_limit(10)),
            Look::Over {
                quiet: 30,
                reports: 1
            }
        );
    }

    #[test]
    fn progress_before_the_limit_is_not_a_stall() {
        let mut w = Watch::default();
        for tick in 1..100 {
            for _ in 0..8 {
                assert_eq!(w.look(tick, 1, 10), Look::Nothing);
            }
        }
    }

    #[test]
    fn a_long_step_counts_whole() {
        let mut w = Watch::default();
        assert_eq!(w.look(0, 45, 10), Look::Report(1));
        assert_eq!(w.look(0, 45, 10), Look::Nothing);
        assert_eq!(w.look(0, 45, 10), Look::Report(2));
    }

    #[test]
    fn the_groups_a_frame_waits_for_say_what_is_still_owed() {
        use std::collections::HashMap;
        let image = 0x1_4000_0000;
        let mut words: HashMap<usize, usize> = HashMap::new();
        let read = |words: &HashMap<usize, usize>| {
            let words = words.clone();
            move |at: usize| words.get(&at).copied()
        };
        assert_eq!(
            job_groups(&read(&words), image),
            "the groups of work the main thread's frame waits for (title+0xab760a0, +0x468): not made yet"
        );
        let (owner, groups, entries, slots) = (
            0x70_0000_0000,
            0x70_0001_0000,
            0x70_0002_0000,
            0x70_0003_0000,
        );
        words.insert(image + 0xAB7_60A0, owner);
        assert!(job_groups(&read(&words), image).ends_with("its groups not readable or not made"));
        words.insert(owner + 0x468, groups);
        words.insert(groups + 0x18, entries);
        words.insert(groups + 0x28, slots);
        // Group 0 in slot 1, nothing owed; group 1 not in use; group 2 in slot 3, two pieces owed and a waiter;
        // group 3, not shown, without a slot. The words past each field are noise the reader must drop.
        words.insert(entries + 8, 0xdead_0000_0000_0001);
        words.insert(entries + 0x10, 0xff00 | 1);
        words.insert(entries + 20 + 8, 0xffff_ffff);
        words.insert(entries + 40 + 8, 0);
        words.insert(entries + 40 + 0x10, 3);
        words.insert(entries + 60 + 8, 5);
        words.insert(entries + 60 + 0x10, 0x80);
        words.insert(slots + 16, 0x1234_0000_0000);
        words.insert(slots + 16 + 8, 0xd58);
        words.insert(slots + 48, 0x8000_0002);
        words.insert(slots + 48 + 8, 0xea0);
        assert_eq!(
            job_groups(&read(&words), image),
            "the groups of work the main thread's frame waits for (title+0xab760a0, +0x468): object 0x7000000000, \
             groups 0x7000010000; 0: slot 1, owed 0x0, event 0xd58, 1: not in use, 2: slot 3, owed 0x80000002, \
             event 0xea0 (owed: pieces not finished yet, 0x80000000 = a waiter sleeps on the event)"
        );
    }

    #[test]
    fn the_batch_a_frame_end_waits_for_says_what_it_owes() {
        use std::collections::HashMap;
        let image = 0x1_4000_0000;
        let object = 0x70_1414_0000;
        let mut words: HashMap<usize, usize> = HashMap::new();
        let read = |words: &HashMap<usize, usize>| {
            let words = words.clone();
            move |at: usize| words.get(&at).copied()
        };
        assert_eq!(
            frame_batch(&read(&words), image),
            "the batch the main thread's frame end waits for (title+0x93f35d8): not made yet"
        );
        words.insert(image + 0x93F_35D8, object);
        words.insert(object + 0x48, 0x5555_0000_8000_0001);
        words.insert(object + 0x50, 0xee0);
        assert_eq!(
            frame_batch(&read(&words), image),
            "the batch the main thread's frame end waits for (title+0x93f35d8): object 0x7014140000, work still owed \
             (count at +0x48, 0x80000000 = a waiter) 0x80000001, its event's handle 0xee0 (the job that owes it \
             calls title+0x258d740 and never blocks)"
        );
    }

    /// The sequence words of a sound ring with five jobs queued from 0x900.
    fn ring(put: u32, taken: u32) -> Vec<u32> {
        (0..RING_SLOTS).map(|slot| expected_sequence(slot, put, taken).0).collect()
    }

    #[test]
    fn a_rings_sequence_words_follow_its_put_and_taken() {
        // A ring never used: each word its slot.
        let fresh: Vec<u32> = (0..RING_SLOTS as u32).collect();
        assert_eq!(check_sequence(&fresh, 0, 0), SequenceCheck::default());
        // Five queued from 0x900 (slot 0x100): those words the position + 1, the rest the next position put there.
        let words = ring(0x905, 0x900);
        assert_eq!(words[0x100], 0x901);
        assert_eq!(words[0x104], 0x905);
        assert_eq!(words[0x105], 0x905, "free, and the next push goes there");
        assert_eq!(words[0xff], 0x10ff, "taken a lap ago: the position a lap on");
        assert_eq!(check_sequence(&words, 0x905, 0x900), SequenceCheck::default());
        // A push that moved put and has not published, and a take that moved taken and has not freed.
        let check = check_sequence(&words, 0x906, 0x901);
        assert_eq!((check.off, check.in_flight, check.zero_or_one), (2, 2, 0));
        assert_eq!(check.first, Some((0x100, 0x901, 0x1100)));
        // Positions that wrap the 32 bits.
        let wrapped = ring(3, u32::MAX - 1);
        assert_eq!(check_sequence(&wrapped, 3, u32::MAX - 1), SequenceCheck::default());
        assert_eq!(wrapped[0x7fe], u32::MAX);
        // A stripe: three of every eight words 0 or 1.
        let mut striped = ring(0x905, 0x900);
        for (slot, w) in striped.iter_mut().enumerate() {
            if slot % 8 < 3 {
                *w = (slot % 2) as u32;
            }
        }
        let check = check_sequence(&striped, 0x905, 0x900);
        assert_eq!((check.off, check.in_flight, check.zero_or_one), (768, 0, 768));
        assert_eq!(check.first, Some((0, 0, 0x1000)));
    }

    #[test]
    fn the_job_rings_show_every_sub_queue_and_the_word_a_push_spins_on() {
        use std::collections::HashMap;
        let image = 0x1_4000_0000;
        let queue = |n: usize| image + 0x71B_FD00 + n * 0x40;
        let subs = 0x70_1000_0000;
        let mut words: HashMap<usize, usize> = HashMap::new();
        // Queue 0 with its highest sub-queue 1; queue 1 not made; queues 2 and 3 not readable.
        words.insert(queue(0) + 8, subs);
        words.insert(queue(0) + 0x18, 0x9_0000_0001);
        words.insert(queue(1) + 8, 0);
        words.insert(queue(1) + 0x18, 0);
        // Sub-queue 0 sound with five queued; sub-queue 1 empty with the word at put wrong; sub-queue 2,
        // above the highest, readable but its words not.
        let sub = |n: usize| subs + n * 0x6008;
        words.insert(sub(0), 0x905);
        words.insert(sub(0) + 4, 0x900);
        words.insert(sub(1), 0x40);
        words.insert(sub(1) + 4, 0x40);
        words.insert(sub(2), 7);
        words.insert(sub(2) + 4, 7);
        let mut seqs: HashMap<usize, Vec<u32>> = HashMap::new();
        seqs.insert(sub(0) + 8, ring(0x905, 0x900));
        let mut stuck = ring(0x40, 0x40);
        stuck[0x40] = 1;
        seqs.insert(sub(1) + 8, stuck);
        let read = move |at: usize| words.get(&at).copied();
        let read_seq = move |at: usize| seqs.get(&at).cloned();
        let lines = job_rings(&read, &read_seq, image);
        assert_eq!(lines.len(), 3, "{lines:?}");
        let ring0 = &lines[0];
        assert!(ring0.starts_with(
            "the title's job ring 0 (sub-queues of 0x6008 bytes from 0x7010000000, the queue's highest 1): 0 at \
             0x7010000000: put 0x905, taken 0x900, seq[0x105] 0x905 (a push goes), seq[0x101..] [0x902 0x903 0x904 \
             0x905 0x905 0x906 0x907 0x908], 0 of 2048 words off the pattern (0 a push or take under way, 0 are 0 or \
             1); 1 at 0x7010006008: put 0x40, taken 0x40, seq[0x40] 0x1 (a push there spins, it wants 0x40)"
        ), "{ring0}");
        assert!(ring0.contains("1 of 2048 words off the pattern (0 a push or take under way, 1 are 0 or 1), the first seq[0x40] 0x1 wants 0x40;"), "{ring0}");
        assert!(ring0.contains(" 2 (above the highest) at 0x701000c010: put 0x7, taken 0x7, sequence words ?;"), "{ring0}");
        assert!(ring0.ends_with(" 15 (above the highest) at 0x701005a078: ?"), "{ring0}");
        assert_eq!(lines[1], "the title's job ring 2: ?");
        assert_eq!(lines[2], "the title's job ring 3: ?");
    }

    #[test]
    fn the_job_queues_say_what_waits_and_who_sleeps() {
        use std::collections::HashMap;
        let image = 0x1_4000_0000;
        let queue = |n: usize| image + 0x71B_FD00 + n * 0x40;
        let (workers, subs, job, other) = (
            0x70_0000_0000,
            0x70_1000_0000,
            0x70_2000_0000,
            0x70_2000_1000,
        );
        let mut words: HashMap<usize, usize> = HashMap::new();
        // Queue 0: two workers, one marked asleep and one marked awake (its event 0x4e8); sub-queue 0 empty,
        // sub-queue 1 holding two jobs from position 0x900 (slot 0x100), the head ready. Queue 1 not made; queues 2
        // and 3 not readable. The words past each field are noise the reader must drop.
        words.insert(queue(0), workers);
        words.insert(queue(0) + 8, subs);
        words.insert(queue(0) + 0x14, 0x1_0000_0002);
        words.insert(queue(0) + 0x18, 0x2_0000_0001);
        words.insert(queue(0) + 0x1c, 0x3_0000_0002);
        words.insert(workers + 0x10, 0x9_0000_0000);
        words.insert(workers + 0x18, 0x47c);
        words.insert(workers + 0x40 + 0x10, 1);
        words.insert(workers + 0x40 + 0x18, 0x4e8);
        words.insert(subs, 0x7_0000_0005);
        words.insert(subs + 4, 5);
        let sub = subs + 0x6008;
        words.insert(sub, 0x902);
        words.insert(sub + 4, 0x900);
        words.insert(sub + 8 + 0x100 * 4, 0x901);
        words.insert(sub + 0x2008 + 0x100 * 8, job);
        words.insert(sub + 0x2008 + 0x101 * 8, other);
        words.insert(job + 8, 0xabcd_0000);
        words.insert(job + 0xb0, image + 0x258_D740);
        words.insert(other + 8, 2);
        words.insert(other + 0xb0, 0x5_0000);
        words.insert(queue(1), 0);
        words.insert(queue(1) + 8, 0);
        words.insert(queue(1) + 0x14, 0);
        words.insert(queue(1) + 0x18, 0);
        words.insert(queue(1) + 0x1c, 0);
        let read = |words: &HashMap<usize, usize>| {
            let words = words.clone();
            move |at: usize| words.get(&at).copied()
        };
        assert_eq!(
            job_queues(&read(&words), image),
            "the title's job queues (title+0x71bfd00): 0: work 2, 2 workers, 1 marked asleep, marked awake (by \
             event) [0x4e8], sub-queue 1: 2 waiting from 0x900, head ready, jobs 0x7020000000 (calls \
             title+0x258d740, waits for 0) 0x7020001000 (calls 0x50000, waits for 2); 1: not made; 2: ?; 3: ?"
        );
        // The head's sequence word not yet its position + 1: the job is not ready and holds the sub-queue.
        words.insert(sub + 8 + 0x100 * 4, 0x100);
        assert!(job_queues(&read(&words), image).contains(
            "sub-queue 1: 2 waiting from 0x900, head not ready (sequence 0x100, wants 0x901), jobs"
        ));
        // Nothing queued: the job was taken.
        words.insert(sub, 0x900);
        assert!(job_queues(&read(&words), image)
            .starts_with("the title's job queues (title+0x71bfd00): 0: work 2, 2 workers, 1 marked asleep, marked \
                          awake (by event) [0x4e8], nothing queued; 1: not made"));
    }

    #[test]
    fn waits_read_as_the_call_that_made_them() {
        let wait = |what, a, b, ms| Wait {
            thread: 1,
            what,
            a,
            b,
            ms,
        };
        assert_eq!(
            wait_text(&wait("Sleep", 1, 0, 12_340)),
            "Sleep(1 ms) for 12.3 s"
        );
        assert_eq!(
            wait_text(&wait("WaitOnAddress", 0x1000, 0xffff_ffff, 900)),
            "WaitOnAddress(0x1000; INFINITE) for 0.9 s"
        );
        assert_eq!(
            wait_text(&wait("present: next drawable", 2, 3, 61_000)),
            "present: next drawable(0x2, 0x3) for 61.0 s"
        );
        assert_eq!(
            wait_text(&wait("WaitForSingleObject", 0x7fff_fff0, 250, 100)),
            "WaitForSingleObject(handle 0x7ffffff0: not an open handle; 250 ms) for 0.1 s"
        );
    }
}
