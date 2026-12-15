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
//! stall: [gpu] 3 pipelines queued for the compiler, oldest 212 s
//! stall: end of report 1: 38 threads with title code or in a noted wait
//! ```
//!
//! A thread is listed in full when its stack has lifted functions (see `guest_stack`) or it is in a wait a host
//! function noted (`progress::waiting`): its name and id, whether the kernel has it running or waiting, its recent
//! CPU share, the wait with what it waits on, the host frames above the title's code and the guest call stack. A
//! thread at 99% with no noted wait is the title spinning in its own code (polling a flag); the guest stack says
//! where. Other threads (the GPU's workers, the audio thread, the app's own) get one line each. Then every
//! subsystem that registered a reporter writes its lines.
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
    /// Return addresses, innermost first.
    frames: Vec<u64>,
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
                let (name, state, cpu) =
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
                        )
                    } else {
                        (String::new(), "?", 0)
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
                if thread_get_state(port, ARM_THREAD_STATE64, regs.as_mut_ptr(), &mut n) == 0 {
                    // x0..x28, then fp, lr, sp, pc.
                    let (fp, lr, pc) = (regs[29], regs[30], regs[32]);
                    let mut out = [0u64; MAX_FRAMES];
                    let got = guest_stack::walk(&[pc, lr], fp, &mut out);
                    frames.extend_from_slice(&out[..got]);
                }
                seen.push(Seen {
                    key,
                    name,
                    id: id as u32,
                    state,
                    cpu,
                    frames,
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
            let mut text = String::from("stall:   host: ");
            for (i, &a) in above.iter().take(HOST_FRAMES).enumerate() {
                if i > 0 {
                    text.push_str(" < ");
                }
                host_frame(&mut text, a);
            }
            if above.len() > HOST_FRAMES {
                let _ = write!(text, " < ... {} more", above.len() - HOST_FRAMES);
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
        for (i, &a) in t.frames.iter().take(HOST_THREAD_FRAMES).enumerate() {
            if i > 0 {
                text.push_str(" < ");
            }
            host_frame(&mut text, a);
        }
        line(&text);
    }
    for (name, reporter) in progress::reporters() {
        reporter(&mut |l| line(&format!("stall: [{name}] {l}")));
    }
    line(&format!(
        "stall: end of report {number}: {with_title} threads with title code or in a noted wait"
    ));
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
/// build of the title, and off Apple hosts.
fn title_frame() -> Option<u64> {
    #[cfg(target_vendor = "apple")]
    {
        const FRAME_INDEX: usize = 0x6CE_E308;
        let image = crate::modules::stream_budget::image()??;
        // SAFETY: the known build's mapped image; the word lies in its data.
        Some(unsafe { ((image + FRAME_INDEX) as *const u64).read_volatile() })
    }
    #[cfg(not(target_vendor = "apple"))]
    None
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
    let streamed = crate::modules::stream_budget::figures().map_or_else(String::new, |([used, budget, _], starved)| {
        format!("; streamed memory {} of {} MiB, refusing {starved}", used >> 20, budget >> 20)
    });
    line(&format!(
        "the system whose work the main thread's phase end waits for (title+0x99aad40): object {object:#x}, methods {}, work still owed (count at +0x48, 0x80000000 = a waiter) {}, its event's handle {}, flags at +0x6f8 {}{streamed}",
        word(0),
        read(object + 0x48).map_or_else(|| "?".to_string(), |v| format!("{:#x}", v as u32)),
        word(0x50),
        read(object + 0x6f8).map_or_else(|| "?".to_string(), |v| format!("{:#x}", v & 0xff_ffff)),
    ));
    line(&job_groups(&read, image));
}

/// The groups of work whose end the title's frame waits for (its executable, version 1.0.2.1). The object at
/// image offset +0xab760a0 keeps them at its +0x468: +0x18 an array of 20-byte entries, one per group (+8 a
/// signed state, below 0 for a group not in use; +0x10 its slot, top bit set for none) and +0x28 the slots, 16
/// bytes each (the count of pieces still owed, with 0x80000000 added by a waiter; +8 the handle of the event the
/// waiter sleeps on). +0x5df600 is the wait: it adds 0x80000000 to the count and, if pieces were still owed,
/// sleeps on the event until whoever finishes the last piece sets it. The main thread waits for group 2 near its
/// frame's end (+0x8c4e60) and for group 0 at +0x5df580. A phone stood on a frame for minutes with the main thread
/// in the wait for group 2 while every job worker and DirectStorage were idle; the counts say how many pieces of
/// each group were still owed.
#[cfg(any(test, target_vendor = "apple"))]
fn job_groups(read: &dyn Fn(usize) -> Option<usize>, image: usize) -> String {
    const OWNER: usize = 0xAB7_60A0;
    const GROUPS_SHOWN: usize = 4;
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
        let raw = baremetal_core::switches::STALL_REPORT.var().ok();
        let Some(limit) = limit_of(raw.as_deref(), cfg!(target_os = "ios")) else {
            return;
        };
        let spawned = std::thread::Builder::new()
            .name("stall-report".into())
            .spawn(move || {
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
                    let frame = title_frame().filter(|&frame| frame != 0);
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
mod tests {
    use super::*;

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
    fn a_frame_count_that_stands_is_a_stall_of_its_own() {
        // Half a minute at the least, and three times the limit for no progress at all.
        assert_eq!((frame_limit(5), frame_limit(10), frame_limit(20)), (30, 30, 60));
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
        assert_eq!(w.look(21, 1, frame_limit(10)), Look::Over { quiet: 30, reports: 1 });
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
        // group 3 without a slot. The words past each field are noise the reader must drop.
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
             event 0xea0, 3: no slot (owed: pieces not finished yet, 0x80000000 = a waiter sleeps on the event)"
        );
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
