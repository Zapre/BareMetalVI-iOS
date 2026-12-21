//! Two lines on screen. The first has the memory figures, so that they can be read without the log:
//! the app's footprint, what is left before iOS's limit for the app, the phone's wired memory
//! (all processes: what cannot be paged out or compressed, the figure the story load runs into),
//! the count of memory warnings and, once there are any, the count of reads the packs lacked that
//! were fetched from the PC. The second names the lift in this build and says how the link to the
//! PC is: `PC ok`, or in red what is wrong (not reached, slow, no link at all), then what it
//! supplied. While reads of the title wait for the PC (its link failed; the reader asks again until
//! they arrive, `gpk::waiting_line`), the second line begins with that, in red: the picture stands
//! or stutters for the link and nothing else, and goes on when the PC answers. Once the host has stopped the GPU, a line above the two says so, in red: the picture
//! stands from then on and the run is over (`baremetal_metal::revoked::stopped_line`). Updated once
//! a second on the main thread; the same timer draws the log at its low rate while a title has the
//! screen.

use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, Ordering};

use objc2::rc::autoreleasepool;
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::{msg_send, sel};
use objc2_foundation::NSString;

static LABEL: AtomicPtr<AnyObject> = AtomicPtr::new(std::ptr::null_mut());
static STARTED: AtomicBool = AtomicBool::new(false);
static WARNINGS: AtomicU32 = AtomicU32::new(0);
static PREVIOUS_MISSING: AtomicU64 = AtomicU64::new(0);

/// Keep last launch's evidence visible while the log scrolls during startup.
pub(crate) fn previous_missing_reads(count: u64) {
    PREVIOUS_MISSING.store(count, Ordering::Relaxed);
}

unsafe extern "C" {
    fn host_page_size(host: libc::mach_port_t, bytes: *mut libc::vm_size_t) -> libc::kern_return_t;
}

/// The phone's wired memory in MB (every process and the kernel).
pub fn wired_mb() -> Option<u64> {
    // SAFETY: plain Mach host queries with out-parameters of the documented sizes.
    unsafe {
        #[allow(deprecated)]
        let host = libc::mach_host_self();
        let mut page: libc::vm_size_t = 0;
        if host_page_size(host, &mut page) != libc::KERN_SUCCESS || page == 0 {
            return None;
        }
        let mut info = std::mem::MaybeUninit::<libc::vm_statistics64>::zeroed();
        let mut count = libc::HOST_VM_INFO64_COUNT;
        let result = libc::host_statistics64(
            host,
            libc::HOST_VM_INFO64,
            info.as_mut_ptr().cast(),
            &mut count,
        );
        if result != libc::KERN_SUCCESS || count < libc::HOST_VM_INFO64_COUNT {
            return None;
        }
        Some((u64::from(info.assume_init().wire_count) * page as u64) >> 20)
    }
}

/// iOS sent a memory warning (for the count on the line).
pub fn note_memory_warning() {
    WARNINGS.fetch_add(1, Ordering::Relaxed);
}

/// The line of a GPU the host has stopped, for the screen: `None` while it runs.
fn gpu_stopped() -> Option<String> {
    baremetal_metal::revoked::stopped_line()
}

/// `waiting for the PC: N reads, M s` while reads of the title wait for the PC (the reader asks
/// again for a fetch the link failed until it arrives); `None` while none does.
fn reads_waiting() -> Option<String> {
    baremetal_hle::modules::gpk::waiting_line()
}

/// The line as text.
pub fn text() -> String {
    let footprint = baremetal_platform::mem::footprint() as u64 >> 20;
    let left = baremetal_platform::mem::available().map_or(0, |b| b as u64 >> 20);
    let wired = wired_mb().map_or("?".to_owned(), |mb| mb.to_string());
    let warnings = WARNINGS.load(Ordering::Relaxed);
    // The second line: the lift in this build, then the link to the PC. What is wrong with it
    // comes first (a long line loses its end); then what the PC supplied: reads the packs lacked
    // (and those it could not give) and shader libraries the cache lacked.
    let fps = crate::lastrun::fps();
    let rate = fps.map_or(String::new(), |fps| format!("{fps:.1} fps   "));
    let link = match crate::miss::trouble() {
        _ if crate::data::offline() => {
            let refused = baremetal_hle::modules::gpk::miss_use().refused;
            let previous = PREVIOUS_MISSING.load(Ordering::Relaxed);
            if previous != 0 && (fps.is_some() || refused != 0) {
                PREVIOUS_MISSING.store(0, Ordering::Relaxed);
            }
            if refused != 0 {
                format!("   Offline   {refused} missing reads")
            } else if previous != 0 && fps.is_none() {
                let noun = if previous == 1 { "read" } else { "reads" };
                format!("   Offline   Last run had ≥{previous} missing {noun}")
            } else {
                "   Offline".to_owned()
            }
        }
        Some(trouble) => format!("   {trouble}"),
        None if crate::miss::registered() => "   PC ok".to_owned(),
        None => String::new(),
    };
    let misses = match crate::miss::counts() {
        (0, _, 0) => String::new(),
        (fetched, _, 0) => format!("   misses fetched {fetched}"),
        (fetched, _, failed) => format!("   misses fetched {fetched}, NOT {failed}"),
    };
    let shaders = match crate::miss::libraries() {
        0 => String::new(),
        n => format!("   shaders fetched {n}"),
    };
    // The shader stage before the title, while it runs, leads the second line.
    let stage =
        baremetal_gpu::native::boot_warm::progress().map_or(String::new(), |p| format!("{p}   "));
    // A stopped GPU first: nothing else on the lines matters to the run after it.
    let stopped = gpu_stopped().map_or(String::new(), |line| format!("{line}\n"));
    // Reads of the title that wait for the PC lead the second line: the end of a long line is
    // the part that is lost.
    let waiting = reads_waiting().map_or(String::new(), |line| format!("{line}   "));
    format!(
        "{stopped}{rate}app {footprint} MB   left {left} MB   phone wired {wired} MB   warnings {warnings}\n{waiting}{stage}lift {}{link}{misses}{shaders}",
        crate::data::lift_name()
    )
}

/// The label for the line. Main thread; the caller puts it in the layout.
///
/// # Safety
/// UIKit on the main thread.
pub unsafe fn make_label() -> *mut AnyObject {
    // SAFETY: a UILabel set up with documented selectors.
    unsafe {
        let Some(class) = AnyClass::get(c"UILabel") else {
            return std::ptr::null_mut();
        };
        let label: *mut AnyObject = msg_send![class, new];
        let _: () = msg_send![label, setTranslatesAutoresizingMaskIntoConstraints: Bool::NO];
        let font: *mut AnyObject = msg_send![objc2::class!(UIFont), monospacedDigitSystemFontOfSize: 12.0f64, weight: 0.0f64];
        if !font.is_null() {
            let _: () = msg_send![label, setFont: font];
        }
        let white: *mut AnyObject = msg_send![objc2::class!(UIColor), whiteColor];
        let _: () = msg_send![label, setTextColor: white];
        let _: () = msg_send![label, setTextAlignment: 1isize];
        let _: () = msg_send![label, setAdjustsFontSizeToFitWidth: Bool::YES];
        let _: () = msg_send![label, setMinimumScaleFactor: 0.6f64];
        // Two lines, and a third above them once the GPU is stopped.
        let _: () = msg_send![label, setNumberOfLines: 3isize];
        let _: () = msg_send![label, setText: &*NSString::from_str(&text())];
        LABEL.store(label, Ordering::Release);
        label
    }
}

extern "C-unwind" fn status_tick(_this: &AnyObject, _cmd: Sel, _timer: *mut AnyObject) {
    let label = LABEL.load(Ordering::Acquire);
    if !label.is_null() {
        autoreleasepool(|_| {
            // SAFETY: a UILabel on the main thread. Red while the link to the PC is in trouble
            // or reads wait for it, and once the GPU is stopped.
            unsafe {
                let _: () = msg_send![label, setText: &*NSString::from_str(&text())];
                let color: *mut AnyObject = if crate::miss::trouble().is_some()
                    || (crate::data::offline() && baremetal_hle::modules::gpk::miss_use().refused > 0)
                    || gpu_stopped().is_some()
                    || reads_waiting().is_some()
                {
                    msg_send![objc2::class!(UIColor), systemRedColor]
                } else {
                    msg_send![objc2::class!(UIColor), whiteColor]
                };
                let _: () = msg_send![label, setTextColor: color];
            }
        });
    }
    crate::log::tick();
    crate::memwarn::watch();
}

/// Adds the timer's method to `class` (the object `start` is given must be of it).
///
/// # Safety
/// `status_tick` has the signature a timer's selector is called with.
pub unsafe fn add_method(class: &mut ClassBuilder) {
    // SAFETY: forwarded from the caller.
    unsafe {
        class.add_method(
            sel!(statusTick:),
            status_tick as extern "C-unwind" fn(_, _, _),
        );
    }
}

/// Starts the once-a-second timer with `target` as its target. Main thread; once.
pub fn start(target: *mut AnyObject) {
    if target.is_null() || STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let Some(timer) = AnyClass::get(c"NSTimer") else {
        return;
    };
    // SAFETY: a repeating timer on the main run loop; the target lives as long as the process.
    unsafe {
        let _: *mut AnyObject = msg_send![
            timer,
            scheduledTimerWithTimeInterval: 1.0f64,
            target: target,
            selector: sel!(statusTick:),
            userInfo: std::ptr::null_mut::<AnyObject>(),
            repeats: Bool::YES
        ];
    }
}
