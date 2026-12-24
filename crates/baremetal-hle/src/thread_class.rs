//! Which cores each thread asks for on the phone (`BAREMETAL_THREAD_CLASSES`, on on iOS): two
//! performance cores and four efficiency cores, and frames that wait on a few threads.
//!
//! * frame, user-interactive (kept on the performance cores): as before the title's main thread
//!   and the thread that presents (`TitleQos::Frame`) and our audio threads; now also the title's
//!   render thread (its entry title+0x23cefb0, which the title starts at BELOW_NORMAL), title
//!   threads it asks HIGHEST or TIME_CRITICAL for, and the GPU's submit and timer threads (raised
//!   from outside with an override: their code is the GPU crate's);
//! * work, user-initiated: title threads asked ABOVE_NORMAL for, the DirectStorage workers;
//! * bookkeeping, utility (the efficiency cores): title threads asked LOWEST or IDLE for, and our
//!   own watchers: the footprint line, the stall report and the load line, the memory watches.
//!
//! Everything else keeps what the system gives it. Title threads follow this only while
//! `BAREMETAL_TITLE_QOS` is unset: a value there governs them as before. Each title thread's class
//! is logged once with its function and priority, so a log has the title's thread table.
//!
//! With `path` among the switch's words ([`on_path`]) the title's threads are ranked by what the
//! frame waits for, not by the priority the title asks. A hot phone gives the app one performance
//! core and four efficiency cores, with some ten threads ready and waiting at any time. In the
//! recordings of 2026-12-22 (build 2141, the open world) the ranks above put the title's 13 job
//! workers and its audio mixer level with the submit thread, which was then ready without a core
//! for 8 to 10% of the time and had the performance core for a third of its work (the scheduler
//! swaps threads of one class between the two kinds of core as each uses up its time). The five
//! recording threads and the texture helpers, which the submit thread waits for, stood below all
//! of them. The same trip with every title thread at the default class (`BAREMETAL_TITLE_QOS=frame`)
//! left the submit thread waiting 0.7% and on the performance core for half to three quarters of its
//! work, at 3.3 frames a second against 1.9 (one run each), and the mixer had no dry spell (9 before).

use std::sync::{Condvar, LazyLock, Mutex, MutexGuard};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// The class a thread is put in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Class {
    Frame,
    Work,
    Bookkeeping,
    /// The next four only with `path` ([`on_path`]). What the submit thread or the frame waits for: right under
    /// the submit thread.
    Path,
    /// The title's audio mixer, in a class of its own: it has a deadline and takes 70 to 80% of a core.
    Audio,
    /// With the word `sound` ([`of_sound_decoder`]): our thread that decodes what the mixer mixes, right under it.
    SoundDecoder,
    /// The title's job workers.
    Jobs,
    /// The DirectStorage workers.
    Storage,
    /// The next two only with `load` too ([`load_of`]): a DirectStorage worker while reads wait, and the title's job
    /// workers, then a little under it.
    Loading,
    JobsUnderLoading,
    /// The title's streaming thread, with the word `streaming`: level with the job workers.
    Streaming,
}

impl Class {
    fn name(self) -> &'static str {
        match self {
            Class::Frame => "frame (user-interactive)",
            Class::Work => "work (user-initiated)",
            Class::Bookkeeping => "bookkeeping (utility)",
            Class::Path => "path (user-interactive, under the submit thread)",
            Class::Audio => "audio (user-initiated)",
            Class::SoundDecoder => "sound decoder (user-initiated, under the mixer)",
            Class::Jobs => "jobs (default)",
            Class::Storage => "storage (default, low)",
            Class::Loading => "loading (default)",
            Class::JobsUnderLoading => "jobs (default, under loading)",
            Class::Streaming => "streaming (as the jobs)",
        }
    }
}

/// `BAREMETAL_THREAD_CLASSES` read: unset is on on iOS only; `0` or `off` is off.
pub(crate) fn on_of(raw: Option<&str>, ios: bool) -> bool {
    match raw.map(str::trim) {
        None | Some("") => ios,
        Some(v) => v != "0" && !v.eq_ignore_ascii_case("off"),
    }
}

pub(crate) fn on() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| {
        on_of(
            baremetal_core::switches::THREAD_CLASSES.var().ok().as_deref(),
            cfg!(target_os = "ios"),
        )
    });
    *ON
}

/// Whether title threads follow the classes: on, and `BAREMETAL_TITLE_QOS` not set.
fn for_title() -> bool {
    on() && !baremetal_core::switches::TITLE_QOS.is_set()
}

/// The class of a title thread the title asked `priority` for (Windows' THREAD_PRIORITY_*).
pub(crate) fn of_priority(priority: i32) -> Option<Class> {
    match priority {
        2.. => Some(Class::Frame),
        1 => Some(Class::Work),
        ..=-2 => Some(Class::Bookkeeping),
        _ => None,
    }
}

/// The title's thread trampoline (its `CreateThread` start: the thread's function is the first word
/// of its parameter) and the render thread's function, with their first bytes, in the known build.
const TRAMPOLINE: usize = 0x221_5EA0;
const TRAMPOLINE_BYTES: [u8; 10] = [0x56, 0x48, 0x83, 0xec, 0x20, 0x65, 0x48, 0x8b, 0x14, 0x25];
const RENDER: usize = 0x23C_EFB0;
const RENDER_BYTES: [u8; 12] = [0x56, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xce, 0x31, 0xc9, 0xff, 0x15];

/// The class of a title thread whose function is at image offset `function` (when known) and
/// that the title asked `priority` for.
pub(crate) fn of_title_thread(function: Option<usize>, priority: i32) -> Option<Class> {
    if function == Some(RENDER) {
        return Some(Class::Frame);
    }
    of_priority(priority)
}

/// More of the known build's thread functions, by the class `path` gives them: the five recording threads, the
/// streaming manager (it polls: it takes the time it is given), and the job system's thread, which is a job
/// worker at the title's priority 2, the audio mixer at 15 and a background worker at -2.
const RECORDER: usize = 0x43C_4140;
const STREAMING: usize = 0x259_2C40;
const JOBS: usize = 0x221_C1F0;

/// Whether `path` is among the words of `BAREMETAL_THREAD_CLASSES` (`raw`).
pub(crate) fn path_of(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| baremetal_core::switches::has_word(v, "path"))
}

/// [`path_of`] of the switch as the process starts.
fn path() -> bool {
    static PATH: LazyLock<bool> =
        LazyLock::new(|| path_of(baremetal_core::switches::THREAD_CLASSES.var().ok().as_deref()));
    *PATH
}

/// Whether `load` is among the words too: the threads that bring the world in run by need. The phone's second start
/// of 2026-12-23 took 130 s to empty its queue of reads: with `path` the workers stand under the title's job
/// workers, all behind one performance core.
pub(crate) fn load_of(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| path_of(raw) && baremetal_core::switches::has_word(v, "load"))
}

/// [`load_of`] of the switch as the process starts.
fn load() -> bool {
    static LOAD: LazyLock<bool> =
        LazyLock::new(|| load_of(baremetal_core::switches::THREAD_CLASSES.var().ok().as_deref()));
    *LOAD
}

/// Whether `streaming` is among the words with `path`: the title's thread that asks for the reads stands level with
/// its job workers, not under all. A word of its own: with the streaming budget full that thread never sleeps and
/// takes 45% of a core for nothing.
pub(crate) fn streaming_of(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| path_of(raw) && baremetal_core::switches::has_word(v, "streaming"))
}

/// [`streaming_of`] of the switch as the process starts.
fn streaming() -> bool {
    static STREAMS: LazyLock<bool> =
        LazyLock::new(|| streaming_of(baremetal_core::switches::THREAD_CLASSES.var().ok().as_deref()));
    *STREAMS
}

/// The class of the thread that decodes the title's sounds (`modules::apu`) by the switch's words (`raw`): with
/// `sound` right under the mixer, which plays silence where a packet comes too late; without it the thread is left
/// alone.
///
/// Under it, not level with it: the mixer has 50 ms before the device runs dry, a voice 240 ms. On a PC with four
/// cores, 13 busy threads and 120 sounds, both were whole while other threads took 1.7 of the cores, what they took
/// in a recording of the phone of 24 December 2026. At 2.2 (six runs of 8 s each) the device had nothing for 150 to
/// 380 ms with the two level, and for 30 to 170 ms, one run 1.9 s, with the decoder under; that costs the sounds some
/// 2% of theirs. Level with the job workers they lacked 46 to 72%.
///
/// That thread was level with the title's job workers. In eleven recordings of the phone's scheduler (23 and 24
/// December 2026) it worked for 0.5 to 7.5% of the time; in ten of them it stood ready without a core for 12 to
/// 47%, up to 152 ms on end. With all of the title's sounds mixed (24 December, build 2000, 819 s) it was in
/// packets for 80% of the time and more in 169 s: 351 us for each and 2,500 a second, against 63 us otherwise and
/// 7,400 a second when it had a core. The seconds beside those show what was asked for: at least 5,300 a second,
/// so on average more than half of a sound was missing.
pub(crate) fn of_sound_decoder(raw: Option<&str>) -> Option<Class> {
    raw.is_some_and(|v| baremetal_core::switches::has_word(v, "sound")).then_some(Class::SoundDecoder)
}

/// Decoding threads that asked for their class.
#[cfg(test)]
pub(crate) static SOUND_DECODERS: AtomicUsize = AtomicUsize::new(0);

/// For the thread that decodes the title's sounds, as it starts: puts it in its class ([`of_sound_decoder`]) and
/// gives the name of that.
pub(crate) fn sound_decoder() -> Option<&'static str> {
    #[cfg(test)]
    SOUND_DECODERS.fetch_add(1, Relaxed);
    if !on() {
        return None;
    }
    let class = of_sound_decoder(baremetal_core::switches::THREAD_CLASSES.var().ok().as_deref())?;
    apply(class);
    Some(class.name())
}

/// Reads that wait before a storage worker is raised: fewer are done before it matters.
const LOADING_FROM: usize = 8;
/// Workers raised at once: all six went over the job workers for as long as reads came in, some 170 s at a time.
const RAISED_MOST: usize = 2;
static RAISED: AtomicUsize = AtomicUsize::new(0);

/// Whether a storage worker is raised, `waiting` reads being behind the one it takes: from [`LOADING_FROM`] on until
/// none is left, so that it does not go up and down with every read.
fn raised_for(raised: bool, waiting: usize) -> bool {
    waiting >= if raised { 1 } else { LOADING_FROM }
}

/// The class of the calling storage worker, by need. At most [`RAISED_MOST`] of those that count on `all` are raised.
pub(crate) struct ByNeed {
    on: bool,
    raised: bool,
    all: &'static AtomicUsize,
}

impl Default for ByNeed {
    fn default() -> Self {
        Self { on: on() && load(), raised: false, all: &RAISED }
    }
}

impl ByNeed {
    /// Before a read, or a rest, with `waiting` reads behind it: the class to go to, if it is another. It makes no
    /// call to the system, so it may be asked under the scheduler's lock; [`apply`] is for after it.
    #[must_use]
    pub(crate) fn before(&mut self, waiting: usize) -> Option<Class> {
        if !self.on {
            return None;
        }
        match (self.raised, raised_for(self.raised, waiting)) {
            (false, true) => {
                self.raised = self.all.fetch_update(Relaxed, Relaxed, |n| (n < RAISED_MOST).then_some(n + 1)).is_ok();
                self.raised.then_some(Class::Loading)
            }
            (true, false) => {
                self.give_back();
                Some(Class::Storage)
            }
            _ => None,
        }
    }

    fn give_back(&mut self) {
        if std::mem::take(&mut self.raised) {
            self.all.fetch_sub(1, Relaxed);
        }
    }
}

impl Drop for ByNeed {
    fn drop(&mut self) {
        self.give_back();
    }
}

/// A storage worker without a read waits until there may be one (`work`), with `held` of the scheduler's `lock`. One that
/// is to change its class first does that instead, without the lock, and looks again: lowered with it, it could lose
/// its core while the title waits for the lock to submit.
pub(crate) fn rest<'a, T>(
    lock: &'a Mutex<T>, work: &Condvar, held: MutexGuard<'a, T>, change: Option<Class>, apply: impl FnOnce(Class),
) -> MutexGuard<'a, T> {
    let Some(class) = change else {
        return work.wait(held).unwrap_or_else(|e| e.into_inner());
    };
    drop(held);
    apply(class);
    lock.lock().unwrap_or_else(|e| e.into_inner())
}

/// [`on_path`], with `load` the job workers a little lower, and with `streaming` the streaming thread level with them.
pub(crate) fn on_path_with(function: Option<usize>, priority: i32, load: bool, streaming: bool) -> Option<Class> {
    match on_path(function, priority) {
        Some(Class::Jobs) if load => Some(Class::JobsUnderLoading),
        _ if streaming && function == Some(STREAMING) => Some(if load { Class::JobsUnderLoading } else { Class::Streaming }),
        class => class,
    }
}

/// With `path`: the class of a title thread by its role on the frame's critical path. The title's priority
/// decides only for the functions not known here, and then under the submit thread.
pub(crate) fn on_path(function: Option<usize>, priority: i32) -> Option<Class> {
    match (function, priority) {
        (Some(RECORDER | RENDER), _) => Some(Class::Path),
        (Some(STREAMING), _) => Some(Class::Bookkeeping),
        (Some(JOBS), 3..) => Some(Class::Audio),
        (Some(JOBS), 0..=2) => Some(Class::Jobs),
        _ => of_priority(priority).map(|c| if c == Class::Frame { Class::Path } else { c }),
    }
}

/// `io` among the words of `BAREMETAL_THREAD_CLASSES`: on, and the freeze test's I/O set: the bookkeeping class kept
/// off throttled disk I/O ([`qos_of`]), the process's disk I/O at the important tier ([`launch_io_policy`]), and pack
/// reads past the file cache (`modules::gpk`, `F_NOCACHE`).
///
/// The world-entry freezes (launches 1797640295, 1797645070) stood with title, DirectStorage and scanner
/// threads in uninterruptible page waits next to the GPU's submission. The utility class's disk I/O is
/// throttled whatever the thread's own I/O policy asks: the kernel applies the more throttled of the two (XNU's
/// `thread_policy.c`, `qos_iotier`: tier 1 at best for utility, 0 for the default class and above). So a
/// watcher or a LOWEST title thread that faults a pool page in, or reads a pack, waits behind every other
/// read. A thread at a higher class that needs the same busy page waits with it.
pub(crate) fn io_of(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| baremetal_core::switches::has_word(v, "io"))
}

/// The system's QoS classes used here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Qos {
    Interactive,
    Initiated,
    Default,
    Utility,
}

/// The QoS class and relative priority a thread of `class` is given (`io`: [`io_of`]).
///
/// The system scales a relative priority (0 to -15) into the gap to the next class (XNU's `thread_policy.c`,
/// `thread_qos_scaled_relative_priority`): -1 changes nothing in the user-interactive class, and -15 in the
/// default class is base priority 21, not 16 as was assumed here (the recordings of 2026-12-22 show 21).
fn level(class: Class, io: bool) -> (Qos, i32) {
    match class {
        Class::Frame => (Qos::Interactive, 0),
        Class::Path => (Qos::Interactive, -2),
        Class::Work | Class::Audio => (Qos::Initiated, 0),
        // -1 and -2 change nothing there: one step of base priority under the mixer, over all that has the default.
        Class::SoundDecoder => (Qos::Initiated, -3),
        // Not in the mixer's class, which it has for itself: it has a deadline.
        Class::Jobs | Class::Streaming | Class::Loading => (Qos::Default, 0),
        // Under a raised worker and over one that is not.
        Class::JobsUnderLoading => (Qos::Default, -3),
        // Not utility: its disk I/O is throttled, and these threads read.
        Class::Storage => (Qos::Default, -5),
        // The default class's disk I/O is not throttled, and the workers of that class still go first.
        Class::Bookkeeping if io => (Qos::Default, -15),
        Class::Bookkeeping => (Qos::Utility, 0),
    }
}

/// [`level`] in the system's numbers.
#[cfg(target_vendor = "apple")]
fn qos_of(class: Class, io: bool) -> (u32, i32) {
    use baremetal_platform::thread as t;
    let (qos, relative) = level(class, io);
    let qos = match qos {
        Qos::Interactive => t::QOS_CLASS_USER_INTERACTIVE,
        Qos::Initiated => t::QOS_CLASS_USER_INITIATED,
        Qos::Default => t::QOS_CLASS_DEFAULT,
        Qos::Utility => t::QOS_CLASS_UTILITY,
    };
    (qos, relative)
}

/// [`io_of`] of the switch as the process starts.
fn io() -> bool {
    static IO: LazyLock<bool> = LazyLock::new(|| io_of(baremetal_core::switches::THREAD_CLASSES.var().ok().as_deref()));
    *IO
}

/// With `BAREMETAL_THREAD_CLASSES=io`: the process's disk I/O at the important tier, said once with what it was.
/// Call it when the title starts.
pub(crate) fn launch_io_policy() {
    #[cfg(target_vendor = "apple")]
    if on() && io() {
        unsafe extern "C" {
            fn setiopolicy_np(iotype: i32, scope: i32, policy: i32) -> i32;
            fn getiopolicy_np(iotype: i32, scope: i32) -> i32;
        }
        const IOPOL_TYPE_DISK: i32 = 0;
        const IOPOL_SCOPE_PROCESS: i32 = 0;
        const IOPOL_IMPORTANT: i32 = 1;
        // SAFETY: calls with constant arguments that change only this process's I/O policy.
        let (was, set, now) = unsafe {
            let was = getiopolicy_np(IOPOL_TYPE_DISK, IOPOL_SCOPE_PROCESS);
            let set = setiopolicy_np(IOPOL_TYPE_DISK, IOPOL_SCOPE_PROCESS, IOPOL_IMPORTANT);
            (was, set, getiopolicy_np(IOPOL_TYPE_DISK, IOPOL_SCOPE_PROCESS))
        };
        tracing::info!(
            was,
            set,
            now,
            "thread classes: io: the process's disk I/O is at the important tier (1), and bookkeeping threads (our watchers, the title's LOWEST and IDLE threads) run at the default class, relative priority -15, not utility, so their page-ins and reads are not throttled; pack reads bypass the file cache (BAREMETAL_THREAD_CLASSES=io)"
        );
    }
}

/// Puts the calling thread in `class`.
pub(crate) fn apply(class: Class) {
    #[cfg(target_vendor = "apple")]
    {
        let (qos, relative) = qos_of(class, io());
        let _ = baremetal_platform::thread::set_qos(qos, relative);
    }
    #[cfg(not(target_vendor = "apple"))]
    let _ = class;
}

/// For a watcher of ours: utility while the classes are on, else the lowest of the default class.
pub(crate) fn bookkeeping() {
    if on() {
        apply(Class::Bookkeeping);
    } else {
        #[cfg(target_vendor = "apple")]
        baremetal_platform::thread::lower_priority();
    }
}

/// For a DirectStorage worker, whose reads frames wait for in the end: user-initiated while the classes are on,
/// and with `path` under the threads the frame waits for now.
pub(crate) fn storage() {
    if on() {
        apply(if path() { Class::Storage } else { Class::Work });
    }
}

/// The image offset of the function a title thread runs, if it was started through the known
/// build's trampoline: the first word of its parameter.
fn title_function(start: usize, param: usize) -> Option<usize> {
    let base = crate::modules::stream_budget::image()??;
    if start != base + TRAMPOLINE || param == 0 {
        return None;
    }
    // SAFETY: the known build's mapped image holds the trampoline and the render thread's entry.
    let same = |at: usize, bytes: &[u8]| unsafe {
        std::slice::from_raw_parts((base + at) as *const u8, bytes.len()) == bytes
    };
    if !same(TRAMPOLINE, &TRAMPOLINE_BYTES) || !same(RENDER, &RENDER_BYTES) {
        return None;
    }
    // The parameter is the title's (made by the trampoline's caller): read without trusting it.
    #[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
    {
        let mut word = [0u64; 1];
        if !crate::guest_stack::read_words(param as u64, &mut word) {
            return None;
        }
        word[0].checked_sub(base as u64).map(|o| o as usize)
    }
    #[cfg(not(all(target_vendor = "apple", target_arch = "aarch64")))]
    None
}

thread_local! {
    /// The function the calling title thread was started with: with `path` it keeps its role when the title
    /// changes its priority.
    static FUNCTION: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// Whether a title thread that starts with `function` is the one whose processor time the place trace says
/// (`traced`: `BAREMETAL_TRACE_PLACE` is on): the streaming thread, by its function in the known build.
fn kept_for_the_trace(function: Option<usize>, traced: bool) -> bool {
    traced && function == Some(STREAMING)
}

/// The title's streaming thread for the place trace (`crate::place`): its Mach port, kept from its start on and
/// never given back (0: none started through the known build's trampoline since the switch was on).
#[cfg(target_vendor = "apple")]
static STREAMING_PORT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The calling thread is the title's streaming thread: its port is kept for [`streaming_cpu_ns`].
fn keep_streaming_thread() {
    #[cfg(target_vendor = "apple")]
    {
        unsafe extern "C" {
            fn mach_thread_self() -> u32;
        }
        // SAFETY: the calling thread's own port; the right it adds is kept for the life of the process.
        STREAMING_PORT.store(unsafe { mach_thread_self() }, Relaxed);
    }
}

/// The processor time the title's streaming thread has used so far, in nanoseconds; `None` while none is known,
/// and once it has ended.
#[cfg_attr(not(all(target_vendor = "apple", target_arch = "aarch64")), allow(dead_code))]
pub(crate) fn streaming_cpu_ns() -> Option<u64> {
    #[cfg(target_vendor = "apple")]
    {
        const THREAD_EXTENDED_INFO: u32 = 5;
        const THREAD_EXTENDED_INFO_COUNT: u32 = 28;
        unsafe extern "C" {
            fn thread_info(thread: u32, flavor: u32, info: *mut i32, count: *mut u32) -> i32;
        }
        let port = STREAMING_PORT.load(Relaxed);
        if port == 0 {
            return None;
        }
        let mut words = [0i32; THREAD_EXTENDED_INFO_COUNT as usize];
        let mut n = THREAD_EXTENDED_INFO_COUNT;
        // SAFETY: fills a local of the size it is told, or fails (a thread that has ended).
        if unsafe { thread_info(port, THREAD_EXTENDED_INFO, words.as_mut_ptr(), &mut n) } != 0 {
            return None;
        }
        // Its first two fields: user and system time, eight bytes of nanoseconds each.
        let time = |i: usize| (words[i] as u32 as u64) | ((words[i + 1] as u32 as u64) << 32);
        Some(time(0) + time(2))
    }
    #[cfg(not(target_vendor = "apple"))]
    None
}

/// A title thread starts its own code (on that thread, after any suspension): its class from its
/// function and the priority the title asked for, logged once.
pub(crate) fn title_thread_started(start: usize, param: usize, priority: i32) {
    let (classed, traced) = (for_title(), baremetal_core::switches::TRACE_PLACE.on());
    if !classed && !traced {
        return;
    }
    let function = title_function(start, param);
    if kept_for_the_trace(function, traced) {
        keep_streaming_thread();
    }
    if !classed {
        return;
    }
    FUNCTION.set(function);
    let class = if path() { on_path_with(function, priority, load(), streaming()) } else { of_title_thread(function, priority) };
    if let Some(class) = class {
        apply(class);
    }
    #[cfg(target_vendor = "apple")]
    let thread = baremetal_platform::thread::current_id();
    #[cfg(not(target_vendor = "apple"))]
    let thread = 0u32;
    tracing::info!(
        thread,
        function = %function.map_or_else(|| format!("{start:#x}"), |f| format!("title+{f:#x}")),
        priority,
        class = class.map_or("unchanged (default)", Class::name),
        "thread class: a title thread starts"
    );
}

/// The title set the calling thread's priority while it runs.
pub(crate) fn title_priority_set(priority: i32) {
    if !for_title() {
        return;
    }
    let class = if path() { on_path_with(FUNCTION.get(), priority, load(), streaming()) } else { of_priority(priority) };
    if let Some(class) = class {
        apply(class);
    }
}

/// Host threads of other crates raised to the frame class by name, from outside: the GPU's submit
/// thread, and its timer thread (`glue::start_timer`), which runs the held GPU work whose fences
/// come in under the title lock. At its default priority (31) the timer held that lock about half
/// of a world frame on build 1752 while the title's job workers ran at 47, and every thread that
/// needs the lock waited for the slowest one on two performance cores.
pub(crate) const RAISED_BY_NAME: &[&str] = &["baremetal submit", "baremetal native host"];

/// With `path`, raised too, by how their names begin: the threads that read textures for the submit thread, which
/// waits until they are done (3 to 7% of a frame of the recordings of 2026-12-22 went to them waiting for a core),
/// the one that sweeps the descriptor views under the lock the recording and submit threads take, and the one that
/// looks through queued submissions for the submit thread (`BAREMETAL_SUBMIT_AHEAD`).
const RAISED_ON_PATH: &[&str] = &["baremetal texture helper", "baremetal views reclaim", "baremetal submit ahead"];

/// Whether the host thread called `name` is raised to the frame class from outside.
pub(crate) fn raised(name: &str) -> bool {
    raised_with(name, path())
}

fn raised_with(name: &str, path: bool) -> bool {
    RAISED_BY_NAME.contains(&name) || path && RAISED_ON_PATH.iter().any(|p| name.starts_with(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_parses() {
        assert!(on_of(None, true));
        assert!(!on_of(None, false));
        assert!(!on_of(Some("0"), true));
        assert!(!on_of(Some("off"), true));
        assert!(on_of(Some("1"), false));
    }

    /// The GPU crate's threads that title threads wait on are raised by their names (the
    /// timer's is `baremetal_gpu::native::glue::start_timer`'s; the submit thread's its `Fifo`'s).
    #[test]
    fn io_is_its_own_value_of_the_switch() {
        assert!(io_of(Some("io")) && io_of(Some(" IO ")));
        for other in [None, Some(""), Some("1"), Some("on"), Some("0"), Some("off"), Some("io2")] {
            assert!(!io_of(other), "{other:?}");
        }
        // And it turns the classes on.
        assert!(on_of(Some("io"), false));
    }

    /// With io, bookkeeping leaves utility (throttled disk I/O) for the default class at -15; the others stay.
    #[cfg(target_vendor = "apple")]
    #[test]
    fn io_moves_only_bookkeeping_off_the_throttled_class() {
        use baremetal_platform::thread as t;
        assert_eq!(qos_of(Class::Bookkeeping, false), (t::QOS_CLASS_UTILITY, 0));
        assert_eq!(qos_of(Class::Bookkeeping, true), (t::QOS_CLASS_DEFAULT, -15));
        for io in [false, true] {
            assert_eq!(qos_of(Class::Frame, io), (t::QOS_CLASS_USER_INTERACTIVE, 0));
            assert_eq!(qos_of(Class::Work, io), (t::QOS_CLASS_USER_INITIATED, 0));
        }
    }

    #[test]
    fn the_gpu_threads_the_frame_waits_on_are_raised() {
        assert!(RAISED_BY_NAME.contains(&"baremetal submit"));
        assert!(RAISED_BY_NAME.contains(&"baremetal native host"));
        for path in [false, true] {
            assert!(raised_with("baremetal submit", path) && !raised_with("dstorage 1", path));
            assert_eq!(raised_with("baremetal texture helper 3", path), path);
            assert_eq!(raised_with("baremetal views reclaim", path), path);
            assert_eq!(raised_with("baremetal submit ahead", path), path);
        }
    }

    #[test]
    fn io_and_path_combine() {
        for (raw, io, path) in [
            ("io", true, false),
            ("path", false, true),
            ("io,path", true, true),
            (" PATH , io ", true, true),
            ("paths", false, false),
            ("1", false, false),
        ] {
            assert_eq!((io_of(Some(raw)), path_of(Some(raw))), (io, path), "{raw:?}");
            assert!(on_of(Some(raw), false), "{raw:?}");
        }
        assert!(!path_of(None));
    }

    /// The base priority the system gives a class at a relative priority: the classes' own (46 and one more for
    /// the app in front, 37, 31, 20) less the relative one scaled into the gap to the next class.
    fn base(class: Class, io: bool) -> i32 {
        let (qos, relative) = level(class, io);
        let (top, next) = match qos {
            Qos::Interactive => (46, 37),
            Qos::Initiated => (37, 31),
            Qos::Default => (31, 20),
            Qos::Utility => (20, 4),
        };
        top - (((top - next) * -relative) >> 4) + i32::from(qos == Qos::Interactive)
    }

    /// `path`: the submit thread (raised to the frame class) first, then what it waits for, the mixer, the job
    /// workers, storage and the threads nothing waits for, each strictly under the one before.
    #[test]
    fn path_ranks_threads_by_what_the_frame_waits_for() {
        for io in [false, true] {
            let ranks = [Class::Frame, Class::Path, Class::Audio, Class::Jobs, Class::Storage, Class::Bookkeeping];
            let bases = ranks.map(|c| base(c, io));
            assert!(bases.windows(2).all(|w| w[0] > w[1]), "{bases:?}");
        }
        assert_eq!(base(Class::Bookkeeping, true), 21, "as the recordings show the default class at -15");
        assert_eq!(base(Class::Frame, true), 47, "and the submit thread");
        // The mixer is alone in its class but for the title's few ABOVE_NORMAL threads.
        assert_ne!(level(Class::Audio, true).0, level(Class::Jobs, true).0);
        assert_ne!(level(Class::Audio, true).0, level(Class::Path, true).0);
    }

    /// The title's threads as a phone's log names them (function, priority), with their class before and with `path`.
    #[test]
    fn path_gives_the_titles_threads_their_roles() {
        use Class::*;
        for (function, priority, before, with_path) in [
            (RECORDER, 0, None, Some(Path)),
            (RENDER, 1, Some(Frame), Some(Path)),
            (JOBS, 2, Some(Frame), Some(Jobs)),
            (JOBS, 15, Some(Frame), Some(Audio)),
            (JOBS, -2, Some(Bookkeeping), Some(Bookkeeping)),
            (STREAMING, -1, None, Some(Bookkeeping)),
            // It wakes the submit thread; its role is not known by function.
            (0x248_1E90, 15, Some(Frame), Some(Path)),
            (0x25A_56F0, 1, Some(Work), Some(Work)),
            (0x257_85C0, -15, Some(Bookkeeping), Some(Bookkeeping)),
            (0x221_8C60, 0, None, None),
            (0x221_7090, -1, None, None),
        ] {
            assert_eq!(of_title_thread(Some(function), priority), before, "{function:#x} {priority}");
            assert_eq!(on_path(Some(function), priority), with_path, "{function:#x} {priority} with path");
        }
        // A thread of another build has no known function: its priority decides, under the submit thread.
        assert_eq!(on_path(None, 15), Some(Path));
        assert_eq!(on_path(None, 0), None);
    }

    /// For the place trace only the title's streaming thread is kept, and only with the switch on; with the
    /// switch off no thread is known.
    #[test]
    fn only_the_streaming_thread_is_kept_for_the_place_trace() {
        assert!(kept_for_the_trace(Some(STREAMING), true));
        assert!(!kept_for_the_trace(Some(STREAMING), false), "the switch is off");
        for other in [Some(RENDER), Some(RECORDER), Some(JOBS), None] {
            assert!(!kept_for_the_trace(other, true), "{other:?}");
        }
        #[cfg(not(target_vendor = "apple"))]
        assert_eq!(streaming_cpu_ns(), None);
    }

    /// `load` asks for both words, and raises the workers over the title's jobs only while reads wait.
    #[test]
    fn storage_goes_up_while_reads_wait_and_down_when_none_does() {
        assert!(load_of(Some("io,path,load")) && !load_of(Some("io,load")) && !load_of(Some("io,path")) && !load_of(None));
        let mut raised = false;
        let steps = [0, 7, 8, 40, 3, 1, 0, 1, 7].map(|waiting| {
            raised = raised_for(raised, waiting);
            raised
        });
        assert_eq!(steps, [false, false, true, true, true, true, false, false, false]);
        for io in [false, true] {
            let ranks = [Class::Audio, Class::Loading, Class::JobsUnderLoading, Class::Storage, Class::Bookkeeping].map(|c| base(c, io));
            assert!(ranks.windows(2).all(|w| w[0] > w[1]), "{ranks:?}");
        }
        assert_eq!(on_path_with(Some(JOBS), 2, true, false), Some(Class::JobsUnderLoading));
        assert_eq!(on_path_with(Some(JOBS), 2, false, false), Some(Class::Jobs), "off: as before");
        assert_eq!(on_path_with(Some(JOBS), 15, true, true), Some(Class::Audio));
    }

    /// With `sound` the thread that decodes the title's sounds goes over the job workers, whatever the other words
    /// are, and stays under the mixer, which must not wait for it; without it nothing changes.
    #[test]
    fn the_sound_decoder_stands_between_the_mixer_and_the_job_workers() {
        for (raw, raised) in [
            (Some("io,path,sound"), true),
            (Some("sound"), true),
            (Some("io, path , load, streaming, Sound"), true),
            (Some("io,path"), false),
            (Some("sounds"), false),
            (Some("0"), false),
            (None, false),
        ] {
            assert_eq!(of_sound_decoder(raw).is_some(), raised, "{raw:?}");
        }
        let decoder = of_sound_decoder(Some("io,path,sound")).unwrap();
        let jobs = [on_path_with(Some(JOBS), 2, false, false), on_path_with(Some(JOBS), 2, true, false)];
        for io in [false, true] {
            assert!(jobs.iter().all(|j| base(decoder, io) > base(j.unwrap(), io)));
            assert!(base(decoder, io) < base(on_path(Some(JOBS), 15).unwrap(), io), "under the mixer");
        }
    }

    /// The mixer keeps its class for itself, whatever the words.
    #[test]
    fn nothing_that_loads_shares_the_mixers_class() {
        for class in [Class::Loading, Class::JobsUnderLoading, Class::Streaming, Class::Storage, Class::Jobs, Class::Bookkeeping] {
            for io in [false, true] {
                assert_ne!(level(class, io).0, level(Class::Audio, io).0, "{class:?}");
            }
        }
    }

    /// `load` leaves the streaming thread where it was; its own word puts it level with the job workers.
    #[test]
    fn the_streaming_thread_has_its_own_word() {
        assert!(streaming_of(Some("io,path,streaming")) && !streaming_of(Some("io,path,load")) && !streaming_of(Some("io,streaming")));
        for load in [false, true] {
            assert_eq!(on_path_with(Some(STREAMING), -1, load, false), Some(Class::Bookkeeping));
            let level_with = |c: Option<Class>| base(c.unwrap(), true);
            assert_eq!(level_with(on_path_with(Some(STREAMING), -1, load, true)), level_with(on_path_with(Some(JOBS), 2, load, true)));
        }
    }

    /// Two of six workers go up, however many reads wait, and one that is done makes room for another.
    #[test]
    fn at_most_two_workers_are_raised_at_once() {
        static ALL: AtomicUsize = AtomicUsize::new(0);
        let mut workers: Vec<ByNeed> = (0..6).map(|_| ByNeed { on: true, raised: false, all: &ALL }).collect();
        for _ in 0..100 {
            workers.iter_mut().for_each(|w| assert_ne!(w.before(1000), Some(Class::Storage)));
            assert_eq!(workers.iter().filter(|w| w.raised).count(), 2);
        }
        assert_eq!(workers[0].before(0), Some(Class::Storage));
        assert_eq!((workers[5].before(20), workers[4].before(20)), (Some(Class::Loading), None));
        // A worker that ends gives its place back.
        workers.truncate(1);
        assert_eq!((ALL.load(Relaxed), workers[0].before(20)), (0, Some(Class::Loading)));
        // Off, it says nothing.
        assert_eq!(ByNeed { on: false, raised: false, all: &ALL }.before(1000), None);
    }

    /// A worker changes its class without the scheduler's lock, which the title takes to submit, and does not wait then.
    #[test]
    fn a_worker_changes_its_class_without_the_lock() {
        let (lock, work, mut changed) = (Mutex::new(5), Condvar::new(), None);
        let held = rest(&lock, &work, lock.lock().unwrap(), Some(Class::Storage), |class| {
            assert!(lock.try_lock().is_ok(), "the title can submit meanwhile");
            changed = Some(class);
        });
        assert_eq!((*held, lock.try_lock().is_err()), (5, true));
        drop(held);
        assert_eq!(changed, Some(Class::Storage));
    }

    #[test]
    fn title_threads_are_classed_by_function_then_priority() {
        assert_eq!(of_title_thread(Some(RENDER), -1), Some(Class::Frame));
        assert_eq!(of_title_thread(Some(0x221_5A60), 15), Some(Class::Frame));
        assert_eq!(of_title_thread(None, 2), Some(Class::Frame));
        assert_eq!(of_title_thread(None, 1), Some(Class::Work));
        assert_eq!(of_title_thread(None, 0), None);
        assert_eq!(of_title_thread(None, -1), None);
        assert_eq!(of_title_thread(None, -2), Some(Class::Bookkeeping));
        assert_eq!(of_title_thread(None, -15), Some(Class::Bookkeeping));
    }
}
