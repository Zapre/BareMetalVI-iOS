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

use std::sync::LazyLock;

/// The class a thread is put in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Class {
    Frame,
    Work,
    Bookkeeping,
}

impl Class {
    fn name(self) -> &'static str {
        match self {
            Class::Frame => "frame (user-interactive)",
            Class::Work => "work (user-initiated)",
            Class::Bookkeeping => "bookkeeping (utility)",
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

/// `BAREMETAL_THREAD_CLASSES=io`: on, and the freeze test's I/O set: the bookkeeping class kept off throttled disk
/// I/O ([`qos_of`]), the process's disk I/O at the important tier ([`launch_io_policy`]), and pack reads past the
/// file cache (`modules::gpk`, `F_NOCACHE`).
///
/// The world-entry freezes (launches 1797640295, 1797645070) stood with title, DirectStorage and scanner
/// threads in uninterruptible page waits next to the GPU's submission. The utility class's disk I/O is
/// throttled whatever the thread's own I/O policy asks: the kernel applies the more throttled of the two (XNU's
/// `thread_policy.c`, `qos_iotier`: tier 1 at best for utility, 0 for the default class and above). So a
/// watcher or a LOWEST title thread that faults a pool page in, or reads a pack, waits behind every other
/// read. A thread at a higher class that needs the same busy page waits with it.
pub(crate) fn io_of(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| v.trim().eq_ignore_ascii_case("io"))
}

/// The QoS class and relative priority a thread of `class` is given (`io`: [`io_of`]).
#[cfg(target_vendor = "apple")]
fn qos_of(class: Class, io: bool) -> (u32, i32) {
    use baremetal_platform::thread as t;
    match class {
        Class::Frame => (t::QOS_CLASS_USER_INTERACTIVE, 0),
        Class::Work => (t::QOS_CLASS_USER_INITIATED, 0),
        // The default class's disk I/O is not throttled; at −15 its CPU priority (16) stays under utility's (20).
        Class::Bookkeeping if io => (t::QOS_CLASS_DEFAULT, -15),
        Class::Bookkeeping => (t::QOS_CLASS_UTILITY, 0),
    }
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

/// For a worker of ours that frames wait for (DirectStorage): user-initiated while the classes are on.
pub(crate) fn work() {
    if on() {
        apply(Class::Work);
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

/// A title thread starts its own code (on that thread, after any suspension): its class from its
/// function and the priority the title asked for, logged once.
pub(crate) fn title_thread_started(start: usize, param: usize, priority: i32) {
    if !for_title() {
        return;
    }
    let function = title_function(start, param);
    let class = of_title_thread(function, priority);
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
    if let Some(class) = of_priority(priority).filter(|_| for_title()) {
        apply(class);
    }
}

/// Host threads of other crates raised to the frame class by name, from outside: the GPU's submit
/// thread, and its timer thread (`glue::start_timer`), which runs the held GPU work whose fences
/// come in under the title lock. At its default priority (31) the timer held that lock about half
/// of a world frame on build 1752 while the title's job workers ran at 47, and every thread that
/// needs the lock waited for the slowest one on two performance cores.
pub(crate) const RAISED_BY_NAME: &[&str] = &["baremetal submit", "baremetal native host"];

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
