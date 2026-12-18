//! The on-screen controller: Apple's `GCVirtualController` (GameController, iOS 15 or later) in
//! the Xbox layout: the left stick, LB and LT on the left; the right stick and A/B/X/Y on the right.
//! Its buttons and sticks are held for as long as a finger is on them, which the title sees whenever
//! it reads the pad; the old key buttons only press for a moment.
//!
//! Connected, it is a `GCController` with an extended gamepad like a Bluetooth one, so `pad` reads
//! it with no change to the input path: `GCController.current` is the controller used last, so a
//! Bluetooth controller keeps working beside it. It connects when the title boots, and the 'Pad'
//! button shows or hides it (hidden, it is disconnected).
//!
//! GameController is loaded at run time (`pad`), and its element names are looked up the same way,
//! so the link needs nothing of it. Everything here runs on the main thread.

use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

use block2::RcBlock;
use objc2::msg_send;
use objc2::runtime::{AnyClass, AnyObject};
use objc2_foundation::NSString;

use crate::logln;

/// The `GCVirtualController`, made once (owned: alloc/init, never released) and kept for the life
/// of the process.
static CONTROLLER: AtomicPtr<AnyObject> = AtomicPtr::new(std::ptr::null_mut());
/// Shown (connected, or connecting) or hidden.
static SHOWN: AtomicBool = AtomicBool::new(false);
/// It could not be made on this system (said once in the log).
static MISSING: AtomicBool = AtomicBool::new(false);

/// The elements, by the names of GameController's `GCInput...` constants: only those Apple lists for
/// a virtual controller's configuration. An element it does not take (Menu did, in build 1653) raises
/// an Objective-C exception, which aborts the app when it reaches Rust. Apple's layout takes, per
/// side, one stick and at most four buttons (WWDC21 10081): with RB and RT too, the right side had six,
/// and on build 1711 the stick that could be found turned the camera. RB and RT are left out for now.
const ELEMENTS: [&std::ffi::CStr; 8] = [
    c"GCInputLeftThumbstick",
    c"GCInputRightThumbstick",
    c"GCInputButtonA",
    c"GCInputButtonB",
    c"GCInputButtonX",
    c"GCInputButtonY",
    c"GCInputLeftShoulder",
    c"GCInputLeftTrigger",
];

/// `Documents/vpad-pending`: made before the controller is made or connected and removed once that
/// returned. Found at the next boot, it means the controller took the app down: it is then not shown
/// at boot ('Pad' still tries), so that a fault in it cannot stop every boot.
fn pending_mark() -> std::path::PathBuf {
    crate::data::documents().join("vpad-pending")
}

unsafe extern "C" {
    static _dispatch_main_q: std::ffi::c_void;
    fn dispatch_async_f(
        queue: *const std::ffi::c_void,
        context: *mut std::ffi::c_void,
        work: extern "C" fn(*mut std::ffi::c_void),
    );
}

/// The boot stage started (any thread): shows the controller on the main thread.
pub fn show_at_boot() {
    // SAFETY: the main queue exists for the life of the process; the callback takes no context.
    unsafe { dispatch_async_f(&raw const _dispatch_main_q, std::ptr::null_mut(), show_on_main) };
}

extern "C" fn show_on_main(_: *mut std::ffi::c_void) {
    if pending_mark().exists() {
        logln!("pad: the on-screen controller took the app down when it was last shown; not shown at boot ('Pad' tries again)");
        return;
    }
    show();
}

/// The 'Pad' button (main thread): hides the controller if it is shown, else shows it.
pub fn toggle() {
    if SHOWN.load(Ordering::SeqCst) {
        hide();
    } else {
        show();
    }
}

/// Makes the controller once. Null, said once in the log, where it cannot be made.
fn controller() -> *mut AnyObject {
    let made = CONTROLLER.load(Ordering::Acquire);
    if !made.is_null() || MISSING.load(Ordering::Relaxed) {
        return made;
    }
    let missing = |why: &str| {
        MISSING.store(true, Ordering::Relaxed);
        logln!("pad: no on-screen controller: {why}; the keys and a Bluetooth controller still work");
        std::ptr::null_mut()
    };
    if crate::pad::controller_class().is_none() {
        return missing("GameController is not available");
    }
    let (Some(controller_class), Some(config_class)) = (
        AnyClass::get(c"GCVirtualController"),
        AnyClass::get(c"GCVirtualControllerConfiguration"),
    ) else {
        return missing("GCVirtualController is missing (it needs iOS 15 or later)");
    };
    // SAFETY: documented GameController and Foundation messages on the main thread. The element
    // names are GameController's exported `NSString *const` constants, read where dlsym finds them.
    unsafe {
        let names: *mut AnyObject = msg_send![objc2::class!(NSMutableArray), new];
        for symbol in ELEMENTS {
            let name = libc::dlsym(libc::RTLD_DEFAULT, symbol.as_ptr()).cast::<*mut AnyObject>();
            if name.is_null() || (*name).is_null() {
                logln!("pad: GameController lacks {}; left out", symbol.to_string_lossy());
                continue;
            }
            let _: () = msg_send![names, addObject: *name];
        }
        let elements: *mut AnyObject = msg_send![objc2::class!(NSSet), setWithArray: names];
        let config: *mut AnyObject = msg_send![config_class, new];
        let _: () = msg_send![config, setElements: elements];
        let made: *mut AnyObject = msg_send![controller_class, alloc];
        let made: *mut AnyObject = msg_send![made, initWithConfiguration: config];
        if made.is_null() {
            return missing("GCVirtualController refused its configuration");
        }
        CONTROLLER.store(made, Ordering::Release);
        made
    }
}

fn show() {
    if SHOWN.load(Ordering::SeqCst) {
        return;
    }
    let mark = pending_mark();
    let _ = std::fs::write(&mark, b"");
    let controller = controller();
    if controller.is_null() || SHOWN.swap(true, Ordering::SeqCst) {
        let _ = std::fs::remove_file(&mark);
        return;
    }
    // The reply comes once the controller is connected (or could not be).
    let reply = RcBlock::new(|error: *mut AnyObject| {
        if error.is_null() {
            logln!("pad: on-screen controller connected ('Pad' hides it)");
            return;
        }
        // SAFETY: an NSError, whose description is an NSString.
        let why: *mut NSString = unsafe { msg_send![error, localizedDescription] };
        let why = if why.is_null() {
            "no reason given".to_string()
        } else {
            // SAFETY: a live NSString.
            unsafe { (*why).to_string() }
        };
        SHOWN.store(false, Ordering::SeqCst);
        logln!("pad: the on-screen controller did not connect: {why}");
    });
    // SAFETY: a documented message on the main thread; the controller copies the block.
    unsafe {
        let _: () = msg_send![controller, connectWithReplyHandler: &*reply];
    }
    let _ = std::fs::remove_file(&mark);
}

fn hide() {
    let controller = CONTROLLER.load(Ordering::Acquire);
    if controller.is_null() || !SHOWN.swap(false, Ordering::SeqCst) {
        return;
    }
    // SAFETY: a documented message on the main thread.
    unsafe {
        let _: () = msg_send![controller, disconnect];
    }
    logln!("pad: on-screen controller hidden ('Pad' shows it)");
}
