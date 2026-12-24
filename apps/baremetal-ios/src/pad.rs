//! A Bluetooth or wired game controller drives the title's pad, as in upstream's
//! `apps/baremetal/src/window.rs`: the controller used last that has an extended gamepad (Xbox,
//! DualShock 4, DualSense, MFi) is read 120 times a second on the main thread and handed to
//! `GameInput`. The on-screen keys and the scripted keys keep working beside it.
//!
//! GameController is loaded at run time, so that the app starts where the framework is missing
//! and the link needs no stub for it.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use baremetal_hle::modules::gameinput::{self, ControllerSnapshot};
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::{msg_send, sel};
use objc2_foundation::NSString;

use crate::logln;

/// The controller read last (its address, 0 for none), so that a change is logged once.
static ACTIVE: AtomicUsize = AtomicUsize::new(usize::MAX);
static STARTED: AtomicBool = AtomicBool::new(false);

pub(crate) fn controller_class() -> Option<&'static AnyClass> {
    static LOADED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    LOADED.get_or_init(|| {
        let path = c"/System/Library/Frameworks/GameController.framework/GameController";
        // SAFETY: loading a system framework by its fixed path.
        !unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL) }.is_null()
    });
    AnyClass::get(c"GCController")
}

/// The controller that drives the pad: `GCController.current` when it has an extended gamepad,
/// otherwise the first connected one that has. Null when none is connected.
unsafe fn active_controller(class: &AnyClass) -> *mut AnyObject {
    // SAFETY: documented GameController class methods and getters.
    unsafe {
        let current: *mut AnyObject = msg_send![class, current];
        if !current.is_null() {
            let gamepad: *mut AnyObject = msg_send![current, extendedGamepad];
            if !gamepad.is_null() {
                return current;
            }
        }
        let controllers: *mut AnyObject = msg_send![class, controllers];
        if controllers.is_null() {
            return std::ptr::null_mut();
        }
        let count: usize = msg_send![controllers, count];
        for i in 0..count {
            let controller: *mut AnyObject = msg_send![controllers, objectAtIndex: i];
            if controller.is_null() {
                continue;
            }
            let gamepad: *mut AnyObject = msg_send![controller, extendedGamepad];
            if !gamepad.is_null() {
                return controller;
            }
        }
        std::ptr::null_mut()
    }
}

/// Whether `gamepad` is a PlayStation profile, which adds a touchpad to the extended gamepad.
unsafe fn has_touchpad(gamepad: *mut AnyObject) -> bool {
    // SAFETY: `respondsToSelector:` is valid on every NSObject.
    let responds: Bool = unsafe { msg_send![gamepad, respondsToSelector: sel!(touchpadButton)] };
    responds.as_bool()
}

/// Reads a `GCExtendedGamepad` into a snapshot in the Xbox layout. On a PlayStation pad
/// Cross/Circle/Square/Triangle are A/B/X/Y, Options is Menu, Share and the touchpad click are View.
unsafe fn snapshot_of(gamepad: *mut AnyObject) -> ControllerSnapshot {
    // SAFETY: documented GameController getters on a live extended gamepad; every element is
    // checked for null before use.
    unsafe {
        let pressed = |button: *mut AnyObject| -> bool {
            !button.is_null() && {
                let b: Bool = msg_send![button, isPressed];
                b.as_bool()
            }
        };
        let trigger = |button: *mut AnyObject| -> f32 {
            if button.is_null() {
                0.0
            } else {
                msg_send![button, value]
            }
        };
        let axis = |stick: *mut AnyObject| -> (f32, f32) {
            if stick.is_null() {
                return (0.0, 0.0);
            }
            let x_axis: *mut AnyObject = msg_send![stick, xAxis];
            let y_axis: *mut AnyObject = msg_send![stick, yAxis];
            let x: f32 = if x_axis.is_null() {
                0.0
            } else {
                msg_send![x_axis, value]
            };
            let y: f32 = if y_axis.is_null() {
                0.0
            } else {
                msg_send![y_axis, value]
            };
            (x, y)
        };
        let dpad: *mut AnyObject = msg_send![gamepad, dpad];
        let (up, down, left, right) = if dpad.is_null() {
            (false, false, false, false)
        } else {
            (
                pressed(msg_send![dpad, up]),
                pressed(msg_send![dpad, down]),
                pressed(msg_send![dpad, left]),
                pressed(msg_send![dpad, right]),
            )
        };
        let (left_x, left_y) = axis(msg_send![gamepad, leftThumbstick]);
        let (right_x, right_y) = axis(msg_send![gamepad, rightThumbstick]);
        let touchpad = has_touchpad(gamepad) && pressed(msg_send![gamepad, touchpadButton]);
        ControllerSnapshot {
            a: pressed(msg_send![gamepad, buttonA]),
            b: pressed(msg_send![gamepad, buttonB]),
            x: pressed(msg_send![gamepad, buttonX]),
            y: pressed(msg_send![gamepad, buttonY]),
            up,
            down,
            left,
            right,
            left_shoulder: pressed(msg_send![gamepad, leftShoulder]),
            right_shoulder: pressed(msg_send![gamepad, rightShoulder]),
            left_stick: pressed(msg_send![gamepad, leftThumbstickButton]),
            right_stick: pressed(msg_send![gamepad, rightThumbstickButton]),
            menu: pressed(msg_send![gamepad, buttonMenu]),
            view: pressed(msg_send![gamepad, buttonOptions]),
            touchpad,
            left_trigger: trigger(msg_send![gamepad, leftTrigger]),
            right_trigger: trigger(msg_send![gamepad, rightTrigger]),
            left_x,
            left_y,
            right_x,
            right_y,
        }
    }
}

unsafe fn text(s: *mut AnyObject) -> String {
    if s.is_null() {
        return "unknown".into();
    }
    // SAFETY: the caller passes an NSString.
    unsafe { (*s.cast::<NSString>()).to_string() }
}

/// Says in the log, once per change, which controller drives the pad.
unsafe fn note_controller(controller: *mut AnyObject) {
    let id = controller as usize;
    if ACTIVE.swap(id, Ordering::Relaxed) == id {
        return;
    }
    if controller.is_null() {
        logln!("controller: none connected; the on-screen keys drive the pad");
        return;
    }
    // SAFETY: documented GCController getters on a live controller.
    unsafe {
        let gamepad: *mut AnyObject = msg_send![controller, extendedGamepad];
        let vendor = text(msg_send![controller, vendorName]);
        let category = text(msg_send![controller, productCategory]);
        let touchpad = !gamepad.is_null() && has_touchpad(gamepad);
        logln!("controller: {vendor} ({category}, touchpad {touchpad}) drives the pad");
    }
}

/// The timer's method: reads the active controller and hands its state to `GameInput`.
extern "C-unwind" fn pad_tick(_this: &AnyObject, _cmd: Sel, _timer: *mut AnyObject) {
    let Some(class) = controller_class() else {
        return;
    };
    // SAFETY: GameController queries on the main thread (the timer runs on its run loop).
    unsafe {
        let controller = active_controller(class);
        note_controller(controller);
        if controller.is_null() {
            gameinput::release_live_pad();
            return;
        }
        let gamepad: *mut AnyObject = msg_send![controller, extendedGamepad];
        let snapshot = snapshot_of(gamepad);
        note_input(&snapshot);
        note_mark(&snapshot);
        gameinput::set_live_pad(snapshot);
    }
}

/// Says in the log which sticks and buttons the controller reports, when that changes: at most once
/// a second and 300 times a launch. It shows which stick a touch on the on-screen controller moves.
fn note_input(s: &ControllerSnapshot) {
    static LAST: std::sync::Mutex<(String, Option<std::time::Instant>, u32)> =
        std::sync::Mutex::new((String::new(), None, 0));
    let stick = |name: &str, x: f32, y: f32| {
        if x.hypot(y) > 0.3 {
            format!("{name} stick ({x:+.1},{y:+.1})")
        } else {
            String::new()
        }
    };
    let mut parts = vec![stick("left", s.left_x, s.left_y), stick("right", s.right_x, s.right_y)];
    for (on, name) in [
        (s.a, "A"),
        (s.b, "B"),
        (s.x, "X"),
        (s.y, "Y"),
        (s.left_shoulder, "LB"),
        (s.right_shoulder, "RB"),
        (s.left_trigger > 0.3, "LT"),
        (s.right_trigger > 0.3, "RT"),
        (s.up || s.down || s.left || s.right, "d-pad"),
        (s.menu, "Menu"),
    ] {
        if on {
            parts.push(name.to_string());
        }
    }
    parts.retain(|p| !p.is_empty());
    // Which sticks and buttons, without the stick values: a held stick logs once, not every tick.
    let shape: String = parts.iter().map(|p| p.split(" (").next().unwrap_or(p)).collect::<Vec<_>>().join(",");
    let Ok(mut last) = LAST.lock() else {
        return;
    };
    let now = std::time::Instant::now();
    if shape == last.0 || last.2 >= 300 || last.1.is_some_and(|t| now.duration_since(t).as_secs() < 1) {
        return;
    }
    *last = (shape, Some(now), last.2 + 1);
    drop(last);
    if parts.is_empty() {
        logln!("pad input: nothing held");
    } else {
        logln!("pad input: {}", parts.join(", "));
    }
}

/// With `BAREMETAL_TRACE_PLACE`, `BAREMETAL_TRACE_BLACK` or `BAREMETAL_TRACE_GROUND`: both sticks pressed in for a second write the owner's mark into the log
/// (`crate::mark`), one line for each such hold, free of the limits of [`note_input`]. The title sees the
/// sticks as always.
fn note_mark(s: &ControllerSnapshot) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    static MARK: std::sync::Mutex<(crate::mark::Mark, Option<std::time::Instant>)> =
        std::sync::Mutex::new((crate::mark::Mark::new(), None));
    if !*ON.get_or_init(|| baremetal_core::switches::TRACE_PLACE.on() || baremetal_core::switches::TRACE_GROUND.on() || baremetal_core::switches::TRACE_BLACK.var().is_ok_and(|v| v != "0")) {
        return;
    }
    let Ok(mut mark) = MARK.lock() else {
        return;
    };
    let now = std::time::Instant::now();
    let began = *mark.1.get_or_insert(now);
    if mark.0.read(s.left_stick && s.right_stick, now.duration_since(began).as_millis() as u64) {
        drop(mark);
        let unix_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
        logln!("{}", crate::mark::line(unix_ms, baremetal_gpu::frame::current()));
        baremetal_core::owner_mark::set();
    }
}

/// Adds the timer's method to `class` (the object `start` is given must be of it).
///
/// # Safety
/// `pad_tick` has the signature a timer's selector is called with.
pub unsafe fn add_method(class: &mut ClassBuilder) {
    // SAFETY: forwarded from the caller.
    unsafe {
        class.add_method(sel!(padTick:), pad_tick as extern "C-unwind" fn(_, _, _));
    }
}

/// Starts reading controllers, with `target` (an object whose class got `add_method`) as the
/// timer's target. Main thread; the second call does nothing.
pub fn start(target: *mut AnyObject) {
    if target.is_null() || STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    if controller_class().is_none() {
        logln!("controller: GameController is not available on this system; on-screen keys only");
        return;
    }
    let Some(timer) = AnyClass::get(c"NSTimer") else {
        return;
    };
    // SAFETY: a repeating timer on the main run loop; the target lives as long as the process.
    unsafe {
        let _: *mut AnyObject = msg_send![
            timer,
            scheduledTimerWithTimeInterval: 1.0f64 / 120.0,
            target: target,
            selector: sel!(padTick:),
            userInfo: std::ptr::null_mut::<AnyObject>(),
            repeats: Bool::YES
        ];
    }
    logln!("controller: watching for a game controller (pair it in Settings > Bluetooth)");
}
