//! Where the busiest title threads spend their time: a low-rate sampler inside the process
//! (`BAREMETAL_THREAD_LOAD=<seconds>,profile`, off by default).
//!
//! The frame has three critical paths: the title lock, the GPU, and the title's own busiest thread. That thread ran
//! at 76-94% of a core in boot 1797611519's world frames, and whether that is the title's real work or busy-waiting
//! decides whether shortening the lock buys frame rate (`frame-prep-redesign.md`).
//!
//! What it does:
//! - Every [`WINDOW`], it takes the [`THREADS`] busiest threads that run lifted code.
//! - At [`HZ`] it reads each one's registers through the kernel (`thread_get_state`, as the stall report does: no
//!   debugger, nothing attached), and the instructions around its PC.
//! - Each sample goes in a bucket by what the thread was doing ([`kind`]):
//!   - **title:** a lifted function, named `<image>!<rva>`;
//!   - **host:** our code or a system library, named by its symbol;
//!   - **spin:** a `yield`, `wfe` or `wfet` within four instructions of the PC (the lift of `pause` and
//!     `monitorx`/`mwaitx` loops), or a known wait loop of the title ([`SPIN_FUNCTIONS`]);
//!   - **kernel:** in a system call, named by the libsystem function.
//! - One line per thread and window says the shares and the top functions of each bucket. A sample of a thread the
//!   kernel had off the cores counts apart, as off a core.
//!
//! It runs on a thread of its own at the bookkeeping class, takes no lock of the title's or the GPU's (never the
//! title lock), and costs a few µs per sample: about 270 samples a second.

use std::collections::HashMap;
use std::fmt::Write as _;

/// How long one window lasts: one line per sampled thread at its end.
pub(crate) const WINDOW: std::time::Duration = std::time::Duration::from_secs(10);
/// Samples a second per thread.
pub(crate) const HZ: u64 = 67;
/// Threads sampled in a window: the busiest that run lifted code.
pub(crate) const THREADS: usize = 4;
/// Functions named per bucket on a line.
const TOP: usize = 5;

/// Lifted functions of the title that are wait loops (the render thread's wait on a GPU value; 2026-12-16 MetricKit
/// profile: `f_4fb0a90` → `f_4fb0ad0`, monitorx/mwaitx, Sleep(0), a deadline check, Sleep(1)).
const SPIN_FUNCTIONS: &[u64] = &[0x4fb_0a90, 0x4fb_0ad0];

/// What a sampled thread was doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Kind {
    Title,
    Host,
    Spin,
    Kernel,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Title => "title",
            Kind::Host => "host",
            Kind::Spin => "spin",
            Kind::Kernel => "kernel",
        }
    }
}

/// `yield`, `wfe`, `wfet` (any register).
fn waits(w: u32) -> bool {
    w == 0xD503_203F || w == 0xD503_205F || w & 0xFFFF_FFE0 == 0xD503_1000
}

/// What a thread at `pc` was doing. `around`: the instructions from `pc - 16` to `pc + 12`, word 4 at the PC (`None`
/// where they could not be read); `lifted`: the rva of the lifted function the PC is in, if it is in one.
pub(crate) fn kind(around: &[Option<u32>; 8], lifted: Option<u64>) -> Kind {
    // Past an `svc`: in a system call.
    if around[3].is_some_and(|w| w & 0xFFE0_001F == 0xD400_0001) {
        return Kind::Kernel;
    }
    if around.iter().flatten().any(|&w| waits(w)) || lifted.is_some_and(|f| SPIN_FUNCTIONS.contains(&f)) {
        return Kind::Spin;
    }
    if lifted.is_some() { Kind::Title } else { Kind::Host }
}

/// The samples of one thread in one window.
#[derive(Default, Debug)]
pub(crate) struct Tally {
    on_core: HashMap<(Kind, String), u32>,
    off_core: u32,
}

impl Tally {
    /// A sample of the thread on a core, doing `kind` in `label`.
    pub(crate) fn add(&mut self, kind: Kind, label: &str) {
        *self.on_core.entry((kind, label.to_owned())).or_default() += 1;
    }

    /// A sample that found the thread off the cores (waiting or preempted).
    pub(crate) fn off_core(&mut self) {
        self.off_core += 1;
    }

    /// The window's line: `who`, the samples on a core and off, each kind's share of those on a core with its top
    /// functions.
    pub(crate) fn line(&self, who: &str) -> String {
        let on: u32 = self.on_core.values().sum();
        let mut line = format!("profile: {who}: {on} samples on a core, {} off", self.off_core);
        if on == 0 {
            return line;
        }
        let pct = |n: u32| 100.0 * f64::from(n) / f64::from(on);
        let mut kinds: Vec<(Kind, u32)> = [Kind::Title, Kind::Host, Kind::Spin, Kind::Kernel]
            .into_iter()
            .map(|k| (k, self.on_core.iter().filter(|((kk, _), _)| *kk == k).map(|(_, &n)| n).sum()))
            .filter(|&(_, n)| n > 0)
            .collect();
        kinds.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        for (k, n) in kinds {
            let mut top: Vec<(&str, u32)> =
                self.on_core.iter().filter(|((kk, _), _)| *kk == k).map(|((_, l), &c)| (l.as_str(), c)).collect();
            top.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
            let _ = write!(line, "; {} {:.0}% (", k.name(), pct(n));
            for (i, (label, c)) in top.iter().take(TOP).enumerate() {
                let _ = write!(line, "{}{label} {:.0}%", if i > 0 { ", " } else { "" }, pct(*c));
            }
            line.push(')');
        }
        line
    }
}

/// `BAREMETAL_THREAD_LOAD`: `<seconds>` between load lines (0 = off; unset: 30 on the phone, off elsewhere), and
/// `,profile` after it, or `profile` alone with the default, to sample the busiest title threads too.
pub(crate) fn load_setting(raw: Option<&str>, phone: bool) -> (Option<u64>, bool) {
    let raw = raw.map(str::trim).unwrap_or("");
    let (seconds, profile) = match raw.split_once(',') {
        Some((s, p)) => (s.trim(), p.trim().eq_ignore_ascii_case("profile")),
        None if raw.eq_ignore_ascii_case("profile") => ("", true),
        None => (raw, false),
    };
    let every = if seconds.is_empty() { phone.then_some(30) } else { seconds.parse::<u64>().ok().filter(|&s| s > 0) };
    (every, profile)
}

#[cfg(target_vendor = "apple")]
pub(crate) use sampler::start;

#[cfg(target_vendor = "apple")]
mod sampler {
    use super::{HZ, THREADS, Tally, WINDOW, kind};
    use crate::guest_stack;
    use std::collections::HashMap;

    const ARM_THREAD_STATE64: i32 = 6;
    const ARM_THREAD_STATE64_COUNT: u32 = 68;
    const THREAD_EXTENDED_INFO: u32 = 5;
    const THREAD_EXTENDED_INFO_COUNT: u32 = 28;
    /// Threads under this share of a core are not candidates.
    const LEAST_CPU_PER_MILLE: i32 = 50;

    unsafe extern "C" {
        static mach_task_self_: u32;
        fn task_threads(task: u32, list: *mut *mut u32, count: *mut u32) -> i32;
        fn thread_get_state(thread: u32, flavor: i32, state: *mut u64, count: *mut u32) -> i32;
        fn thread_info(thread: u32, flavor: u32, info: *mut i32, count: *mut u32) -> i32;
        fn mach_port_deallocate(task: u32, name: u32) -> i32;
        fn vm_deallocate(task: u32, address: usize, size: usize) -> i32;
        fn mach_thread_self() -> u32;
    }

    /// A thread's name, run state (1 running) and CPU share per mille, from the kernel.
    fn info(port: u32) -> Option<(String, i32, i32)> {
        let mut words = [0i32; THREAD_EXTENDED_INFO_COUNT as usize];
        let mut n = THREAD_EXTENDED_INFO_COUNT;
        // SAFETY: fills a local of the size it is told, or fails.
        if unsafe { thread_info(port, THREAD_EXTENDED_INFO, words.as_mut_ptr(), &mut n) } != 0 {
            return None;
        }
        let name: Vec<u8> = words[12..].iter().flat_map(|w| w.to_ne_bytes()).take_while(|&b| b != 0).collect();
        Some((String::from_utf8_lossy(&name).into_owned(), words[6], words[4]))
    }

    /// pc, lr and fp of a thread.
    fn registers(port: u32) -> Option<(u64, u64, u64)> {
        let mut regs = [0u64; ARM_THREAD_STATE64_COUNT as usize / 2];
        let mut n = ARM_THREAD_STATE64_COUNT;
        // SAFETY: fills a local of the size it is told, or fails.
        (unsafe { thread_get_state(port, ARM_THREAD_STATE64, regs.as_mut_ptr(), &mut n) } == 0)
            .then(|| (regs[32], regs[30], regs[29]))
    }

    /// The lifted function `addr` is in: its image and rva.
    fn lifted(addr: u64) -> Option<(String, u64)> {
        // SAFETY: see `guest_stack::named`.
        let (file, symbol) = unsafe { guest_stack::named(addr) }?;
        let rva = guest_stack::lifted_rva(symbol?.0)?;
        Some((String::from_utf8_lossy(guest_stack::image_of(file)).into_owned(), rva))
    }

    /// What a sample at `pc` is, and its label: cached per address for the window (dladdr is the costly part).
    fn named(pc: u64, cache: &mut HashMap<u64, (Option<u64>, String)>) -> (Option<u64>, String) {
        cache
            .entry(pc)
            .or_insert_with(|| match lifted(pc) {
                Some((image, rva)) => (Some(rva), format!("{image}!{rva:x}")),
                None => {
                    let mut text = String::new();
                    crate::stall::host_frame(&mut text, pc);
                    (None, text.chars().take(90).collect())
                }
            })
            .clone()
    }

    /// The instructions from `pc - 16` to `pc + 12`.
    fn around(pc: u64) -> [Option<u32>; 8] {
        let mut words = [0u64; 4];
        let mut out = [None; 8];
        if guest_stack::read_words(pc.wrapping_sub(16), &mut words) {
            for (i, w) in words.iter().enumerate() {
                (out[2 * i], out[2 * i + 1]) = (Some(*w as u32), Some((*w >> 32) as u32));
            }
        }
        out
    }

    /// The busiest threads that run lifted code now (their ports, names, ids), busiest first; the caller releases
    /// the ports.
    fn busiest() -> Vec<(u32, String)> {
        let (mut list, mut count) = (std::ptr::null_mut::<u32>(), 0u32);
        // SAFETY: the kernel allocates the list and tells its length.
        if unsafe { task_threads(mach_task_self_, &mut list, &mut count) } != 0 || list.is_null() {
            return Vec::new();
        }
        // SAFETY: `count` ports, as the kernel said.
        let ports = unsafe { std::slice::from_raw_parts(list, count as usize) }.to_vec();
        // SAFETY: the list the kernel allocated for us.
        unsafe { vm_deallocate(mach_task_self_, list as usize, count as usize * std::mem::size_of::<u32>()) };
        // SAFETY: our own thread's port, released at once.
        let me = unsafe { mach_thread_self() };
        unsafe { mach_port_deallocate(mach_task_self_, me) };
        let mut chosen: Vec<(i32, u32, String)> = Vec::new();
        for port in ports {
            let keep = port != me
                && info(port).filter(|&(_, _, cpu)| cpu >= LEAST_CPU_PER_MILLE).is_some_and(|(name, _, cpu)| {
                    // lifted code in its stack: a title thread (or a title call into ours)
                    let runs_title = registers(port).is_some_and(|(pc, lr, fp)| {
                        let mut frames = [0u64; guest_stack::MAX_FRAMES];
                        let n = guest_stack::walk(&[pc, lr], fp, &mut frames);
                        frames[..n].iter().any(|&a| lifted(a).is_some())
                    });
                    if runs_title {
                        chosen.push((cpu, port, name));
                    }
                    runs_title
                });
            if !keep {
                // SAFETY: a port task_threads gave us.
                unsafe { mach_port_deallocate(mach_task_self_, port) };
            }
        }
        chosen.sort_by(|a, b| b.0.cmp(&a.0));
        for (_, port, _) in chosen.iter().skip(THREADS) {
            // SAFETY: as above.
            unsafe { mach_port_deallocate(mach_task_self_, *port) };
        }
        chosen.into_iter().take(THREADS).map(|(_, port, name)| (port, name)).collect()
    }

    /// Starts the sampler's thread (`BAREMETAL_THREAD_LOAD=…,profile`).
    pub(crate) fn start() {
        let spawned = std::thread::Builder::new().name("title-profile".into()).spawn(|| {
            crate::thread_class::bookkeeping();
            tracing::info!(
                hz = HZ,
                threads = THREADS,
                window_s = WINDOW.as_secs(),
                "profile: sampling the busiest title threads (BAREMETAL_THREAD_LOAD=…,profile)"
            );
            let step = std::time::Duration::from_nanos(1_000_000_000 / HZ);
            loop {
                let threads = busiest();
                if threads.is_empty() {
                    std::thread::sleep(WINDOW);
                    continue;
                }
                let mut tallies: Vec<Tally> = threads.iter().map(|_| Tally::default()).collect();
                let mut cache = HashMap::new();
                let end = std::time::Instant::now() + WINDOW;
                while std::time::Instant::now() < end {
                    for ((port, _), tally) in threads.iter().zip(tallies.iter_mut()) {
                        match (info(*port), registers(*port)) {
                            (Some((_, 1, _)), Some((pc, _, _))) => {
                                let (rva, label) = named(pc, &mut cache);
                                tally.add(kind(&around(pc), rva), &label);
                            }
                            (Some(_), _) => tally.off_core(),
                            (None, _) => {}
                        }
                    }
                    std::thread::sleep(step);
                }
                for ((port, name), tally) in threads.iter().zip(&tallies) {
                    tracing::info!("{}", tally.line(&format!("thread '{name}' port {port}")));
                    // SAFETY: a port task_threads gave us.
                    unsafe { mach_port_deallocate(mach_task_self_, *port) };
                }
            }
        });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "profile: the sampler's thread did not start");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOP: Option<u32> = Some(0xD503_201F);

    #[test]
    fn a_sample_is_kernel_past_an_svc_spin_near_a_yield_title_in_lifted_code_else_host() {
        let plain = [NOP; 8];
        assert_eq!(kind(&plain, Some(0x4e5_f640)), Kind::Title);
        assert_eq!(kind(&plain, None), Kind::Host);
        let mut svc = plain;
        svc[3] = Some(0xD400_1001);
        assert_eq!(kind(&svc, Some(0x4e5_f640)), Kind::Kernel);
        for w in [0xD503_203F, 0xD503_205F, 0xD503_1003] {
            let mut near = plain;
            near[6] = Some(w);
            assert_eq!(kind(&near, Some(0x123)), Kind::Spin, "{w:#x}");
            assert_eq!(kind(&near, None), Kind::Spin, "{w:#x}");
        }
        assert_eq!(kind(&plain, Some(0x4fb_0ad0)), Kind::Spin, "a known wait loop");
        assert_eq!(kind(&[None; 8], None), Kind::Host, "unreadable");
    }

    #[test]
    fn the_line_gives_shares_of_the_samples_on_a_core_and_the_top_functions() {
        let mut t = Tally::default();
        for _ in 0..6 {
            t.add(Kind::Title, "game!4e5f640");
        }
        for _ in 0..2 {
            t.add(Kind::Title, "game!55d59d0");
        }
        t.add(Kind::Host, "opus_pure::celt");
        t.add(Kind::Spin, "game!4fb0ad0");
        t.off_core();
        let line = t.line("thread 'title-thread' port 7");
        assert_eq!(
            line,
            "profile: thread 'title-thread' port 7: 10 samples on a core, 1 off; title 80% (game!4e5f640 60%, game!55d59d0 20%); host 10% (opus_pure::celt 10%); spin 10% (game!4fb0ad0 10%)"
        );
        assert_eq!(Tally::default().line("x"), "profile: x: 0 samples on a core, 0 off");
    }

    #[test]
    fn the_load_switch_takes_seconds_and_profile() {
        assert_eq!(load_setting(None, true), (Some(30), false));
        assert_eq!(load_setting(None, false), (None, false));
        assert_eq!(load_setting(Some("15"), false), (Some(15), false));
        assert_eq!(load_setting(Some("0"), true), (None, false));
        assert_eq!(load_setting(Some("15,profile"), false), (Some(15), true));
        assert_eq!(load_setting(Some(" 30 , PROFILE "), false), (Some(30), true));
        assert_eq!(load_setting(Some("profile"), true), (Some(30), true));
        assert_eq!(load_setting(Some("profile"), false), (None, true));
        assert_eq!(load_setting(Some("0,profile"), true), (None, true));
        assert_eq!(load_setting(Some("x"), true), (None, false));
    }
}
