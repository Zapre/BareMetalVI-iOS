//! The phone's thermal state and Low Power Mode in the log, to tell throttling from a regression:
//! a line at start and each minute, and one when iOS posts that the thermal state changed. Reads
//! only `NSProcessInfo` and the GPU's lock-free present count (never the title lock).

use std::sync::atomic::{AtomicIsize, Ordering};

use block2::RcBlock;
use objc2::msg_send;
use objc2::runtime::AnyObject;

use crate::logln;

/// `NSProcessInfoThermalState` by value.
const NAMES: [&str; 4] = ["nominal", "fair", "serious", "critical"];
/// The last thermal state logged, -1 before the first.
static LAST: AtomicIsize = AtomicIsize::new(-1);

/// Logs the thermal state, Low Power Mode and the frames presented so far (`frame_stats` is
/// lock-free; it also resets the worst-gap figure that only the macOS window title reads).
fn report(change: bool) {
    // SAFETY: NSProcessInfo's shared object and two of its properties, readable from any thread.
    let (state, low): (isize, bool) = unsafe {
        let info: *mut AnyObject = msg_send![objc2::class!(NSProcessInfo), processInfo];
        let state: isize = msg_send![info, thermalState];
        (state, msg_send![info, isLowPowerModeEnabled])
    };
    let name = |s: isize| NAMES.get(s as usize).copied().unwrap_or("unknown");
    let (was, state) = (name(LAST.swap(state, Ordering::Relaxed)), name(state));
    let (frame, low) = (
        baremetal_gpu::native::frame_stats().0,
        if low { "on" } else { "off" },
    );
    let now = format!("{state} at frame {frame}, low power mode {low}");
    if change {
        logln!("thermal: {was} -> {now}");
    } else {
        logln!("thermal: {now}");
    }
}

fn minutes() {
    loop {
        std::thread::sleep(std::time::Duration::from_secs(60));
        objc2::rc::autoreleasepool(|_| report(false));
    }
}

pub fn start() {
    report(false);
    // SAFETY: the name is Foundation's exported `NSString *const`, read where dlsym finds it; the
    // center copies the block and keeps the observer for the life of the app.
    unsafe {
        let symbol = c"NSProcessInfoThermalStateDidChangeNotification";
        let note = libc::dlsym(libc::RTLD_DEFAULT, symbol.as_ptr()).cast::<*mut AnyObject>();
        if !note.is_null() {
            let changed = RcBlock::new(|_: *mut AnyObject| report(true));
            let class = objc2::class!(NSNotificationCenter);
            let center: *mut AnyObject = msg_send![class, defaultCenter];
            let none = std::ptr::null_mut::<AnyObject>();
            let _: *mut AnyObject = msg_send![center, addObserverForName: *note, object: none, queue: none, usingBlock: &*changed];
        }
    }
    if std::thread::Builder::new()
        .name("thermal".into())
        .spawn(minutes)
        .is_err()
    {
        logln!("thermal: the minute thread could not be started");
    }
}
