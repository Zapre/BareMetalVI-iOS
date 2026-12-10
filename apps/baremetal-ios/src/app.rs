//! UIKit shell: `main`, the app and scene delegates, a view backed by a `CAMetalLayer`, the
//! on-screen log and its Share button. The iOS counterpart of `apps/baremetal/src/window.rs`.
//!
//! The classes are registered with the Objective-C runtime at start (no compiled Objective-C);
//! `Info.plist` names `BMSceneDelegate` in its scene manifest.

use std::ffi::{c_char, c_int};
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::{class, msg_send, sel};
use objc2_foundation::{NSRange, NSRect, NSString};

use crate::logln;

unsafe extern "C" {
    fn UIApplicationMain(
        argc: c_int,
        argv: *mut *mut c_char,
        principal_class_name: *const NSString,
        delegate_class_name: *const NSString,
    ) -> c_int;
}

/// The objects the shell keeps for the life of the process (owned: created with alloc/init and
/// never released).
static WINDOW: AtomicPtr<AnyObject> = AtomicPtr::new(std::ptr::null_mut());
static TEXT_VIEW: AtomicPtr<AnyObject> = AtomicPtr::new(std::ptr::null_mut());
static ROOT_CONTROLLER: AtomicPtr<AnyObject> = AtomicPtr::new(std::ptr::null_mut());
static METAL_VIEW: AtomicPtr<AnyObject> = AtomicPtr::new(std::ptr::null_mut());
static STARTED: AtomicBool = AtomicBool::new(false);

/// The app's entry point (the static library is linked as the executable by tools/ios).
///
/// # Safety
/// Called once by dyld on the main thread with the process arguments.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn main(argc: c_int, argv: *mut *mut c_char) -> c_int {
    crate::log::open();
    logln!(" ");
    logln!(
        "=== baremetal-ios {} ({}) started, unix time {} ===",
        env!("CARGO_PKG_VERSION"),
        option_env!("BAREMETAL_IOS_BUILD").unwrap_or("dev"),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    );
    register_classes();
    autoreleasepool(|_| {
        let delegate = NSString::from_str("BMAppDelegate");
        // SAFETY: the arguments are the process's own; the delegate class was just registered.
        unsafe { UIApplicationMain(argc, argv, std::ptr::null(), &*delegate) }
    })
}

/// Sets the text view's text and scrolls to the end. Main thread only.
pub fn show_log(text: &str) {
    let view = TEXT_VIEW.load(Ordering::Acquire);
    if view.is_null() {
        return;
    }
    autoreleasepool(|_| {
        let string = NSString::from_str(text);
        let length = string.length();
        // SAFETY: a UITextView on the main thread.
        unsafe {
            let _: () = msg_send![view, setText: &*string];
            if length > 0 {
                let _: () = msg_send![view, scrollRangeToVisible: NSRange::new(length - 1, 1)];
            }
        }
    });
}

/// The layer the GPU host draws to (a `CAMetalLayer*`), once the window exists.
pub fn metal_layer() -> *mut AnyObject {
    let view = METAL_VIEW.load(Ordering::Acquire);
    if view.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: a UIView; `layer` is its CAMetalLayer (see `layer_class`).
    unsafe { msg_send![view, layer] }
}

fn ns(text: &str) -> Retained<NSString> {
    NSString::from_str(text)
}

/// `view.<anchor>` pinned to `other.<anchor>` plus `constant`.
unsafe fn pin(
    view: *mut AnyObject,
    anchor: Sel,
    other: *mut AnyObject,
    other_anchor: Sel,
    constant: f64,
) {
    // SAFETY: both objects have layout anchors of the same kind under these selectors.
    unsafe {
        let a: *mut AnyObject = objc2::runtime::MessageReceiver::send_message(view, anchor, ());
        let b: *mut AnyObject =
            objc2::runtime::MessageReceiver::send_message(other, other_anchor, ());
        let c: *mut AnyObject = msg_send![a, constraintEqualToAnchor: b, constant: constant];
        let _: () = msg_send![c, setActive: Bool::YES];
    }
}

unsafe fn button(title: &str, target: *mut AnyObject, action: Sel) -> *mut AnyObject {
    // SAFETY: UIKit on the main thread; type 1 is the system button style, state 0 normal,
    // event 1 << 6 touch-up-inside.
    unsafe {
        let b: *mut AnyObject = msg_send![class!(UIButton), buttonWithType: 1isize];
        let _: () = msg_send![b, setTitle: &*ns(title), forState: 0usize];
        let _: () = msg_send![b, addTarget: target, action: action, forControlEvents: 1usize << 6];
        let _: () = msg_send![b, setTranslatesAutoresizingMaskIntoConstraints: Bool::NO];
        b
    }
}

/// Builds the window: buttons, the Metal view, the log. `scene` may be null (legacy lifecycle).
unsafe fn make_ui(scene: *mut AnyObject, target: *mut AnyObject) {
    if !WINDOW.load(Ordering::Acquire).is_null() {
        return;
    }
    // SAFETY: UIKit calls on the main thread with objects of the right classes.
    unsafe {
        let window: *mut AnyObject = if scene.is_null() {
            let screen: *mut AnyObject = msg_send![class!(UIScreen), mainScreen];
            let bounds: NSRect = msg_send![screen, bounds];
            let w: *mut AnyObject = msg_send![class!(UIWindow), alloc];
            msg_send![w, initWithFrame: bounds]
        } else {
            let w: *mut AnyObject = msg_send![class!(UIWindow), alloc];
            msg_send![w, initWithWindowScene: scene]
        };
        let controller: *mut AnyObject = msg_send![class!(UIViewController), new];
        let root: *mut AnyObject = msg_send![controller, view];
        let background: *mut AnyObject = msg_send![class!(UIColor), blackColor];
        let _: () = msg_send![root, setBackgroundColor: background];
        let guide: *mut AnyObject = msg_send![root, safeAreaLayoutGuide];

        let share = button("Share log", target, sel!(shareLog:));
        let rerun = button("Run checks", target, sel!(runChecks:));
        let metal: *mut AnyObject = msg_send![metal_view_class(), new];
        let _: () = msg_send![metal, setTranslatesAutoresizingMaskIntoConstraints: Bool::NO];
        let text: *mut AnyObject = msg_send![class!(UITextView), new];
        let _: () = msg_send![text, setTranslatesAutoresizingMaskIntoConstraints: Bool::NO];
        let _: () = msg_send![text, setEditable: Bool::NO];
        let _: () = msg_send![text, setAlwaysBounceVertical: Bool::YES];
        let font: *mut AnyObject =
            msg_send![class!(UIFont), monospacedSystemFontOfSize: 10.5f64, weight: 0.0f64];
        if !font.is_null() {
            let _: () = msg_send![text, setFont: font];
        }
        for v in [rerun, share, metal, text] {
            let _: () = msg_send![root, addSubview: v];
        }
        // Buttons on one row at the top, the Metal view under them (a strip), the log below.
        pin(rerun, sel!(topAnchor), guide, sel!(topAnchor), 4.0);
        pin(rerun, sel!(leadingAnchor), guide, sel!(leadingAnchor), 12.0);
        pin(share, sel!(topAnchor), guide, sel!(topAnchor), 4.0);
        pin(
            share,
            sel!(trailingAnchor),
            guide,
            sel!(trailingAnchor),
            -12.0,
        );
        pin(metal, sel!(topAnchor), rerun, sel!(bottomAnchor), 4.0);
        pin(metal, sel!(leadingAnchor), guide, sel!(leadingAnchor), 0.0);
        pin(
            metal,
            sel!(trailingAnchor),
            guide,
            sel!(trailingAnchor),
            0.0,
        );
        let height: *mut AnyObject = msg_send![metal, heightAnchor];
        let fixed: *mut AnyObject = msg_send![height, constraintEqualToConstant: 120.0f64];
        let _: () = msg_send![fixed, setActive: Bool::YES];
        pin(text, sel!(topAnchor), metal, sel!(bottomAnchor), 4.0);
        pin(text, sel!(leadingAnchor), guide, sel!(leadingAnchor), 0.0);
        pin(text, sel!(trailingAnchor), guide, sel!(trailingAnchor), 0.0);
        pin(text, sel!(bottomAnchor), guide, sel!(bottomAnchor), 0.0);

        let _: () = msg_send![window, setRootViewController: controller];
        let _: () = msg_send![window, makeKeyAndVisible];
        WINDOW.store(window, Ordering::Release);
        ROOT_CONTROLLER.store(controller, Ordering::Release);
        METAL_VIEW.store(metal, Ordering::Release);
        TEXT_VIEW.store(text, Ordering::Release);

        let app: *mut AnyObject = msg_send![class!(UIApplication), sharedApplication];
        let _: () = msg_send![app, setIdleTimerDisabled: Bool::YES];
        let device: *mut AnyObject = msg_send![class!(UIDevice), currentDevice];
        let version: *mut NSString = msg_send![device, systemVersion];
        if !version.is_null() {
            logln!("iOS {}", (*version).to_string());
        }
    }
    show_log(&crate::log::screen_text());
    start_checks();
}

/// The start-up checks, once per tap, off the main thread.
fn start_checks() {
    if STARTED.swap(true, Ordering::SeqCst) {
        logln!("(checks are already running)");
        return;
    }
    let layer = metal_layer() as usize;
    let spawned = std::thread::Builder::new()
        .name("checks".into())
        .spawn(move || {
            crate::metal::run_checks(layer as *mut AnyObject);
            STARTED.store(false, Ordering::SeqCst);
        });
    if let Err(e) = spawned {
        logln!("cannot start the checks thread: {e}");
        STARTED.store(false, Ordering::SeqCst);
    }
}

// ---- Objective-C entry points ----

extern "C-unwind" fn did_finish_launching(
    _this: &AnyObject,
    _cmd: Sel,
    _app: *mut AnyObject,
    _options: *mut AnyObject,
) -> Bool {
    Bool::YES
}

extern "C-unwind" fn memory_warning(_this: &AnyObject, _cmd: Sel, _app: *mut AnyObject) {
    logln!("MEMORY WARNING from iOS");
}

extern "C-unwind" fn scene_will_connect(
    this: &AnyObject,
    _cmd: Sel,
    scene: *mut AnyObject,
    _session: *mut AnyObject,
    _options: *mut AnyObject,
) {
    // SAFETY: UIKit calls this on the main thread with a UIWindowScene.
    unsafe { make_ui(scene, std::ptr::from_ref(this).cast_mut()) };
}

extern "C-unwind" fn scene_window(_this: &AnyObject, _cmd: Sel) -> *mut AnyObject {
    WINDOW.load(Ordering::Acquire)
}

extern "C-unwind" fn scene_set_window(_this: &AnyObject, _cmd: Sel, _window: *mut AnyObject) {}

extern "C-unwind" fn scene_did_become_active(_this: &AnyObject, _cmd: Sel, _scene: *mut AnyObject) {
    logln!("scene active");
}

extern "C-unwind" fn scene_will_resign_active(
    _this: &AnyObject,
    _cmd: Sel,
    _scene: *mut AnyObject,
) {
    logln!("scene inactive");
}

extern "C-unwind" fn run_checks_action(_this: &AnyObject, _cmd: Sel, _sender: *mut AnyObject) {
    start_checks();
}

extern "C-unwind" fn share_log_action(_this: &AnyObject, _cmd: Sel, sender: *mut AnyObject) {
    let controller = ROOT_CONTROLLER.load(Ordering::Acquire);
    if controller.is_null() {
        return;
    }
    autoreleasepool(|_| {
        let path = ns(&crate::log::path().to_string_lossy());
        // SAFETY: Foundation and UIKit on the main thread.
        unsafe {
            let url: *mut AnyObject = msg_send![class!(NSURL), fileURLWithPath: &*path];
            let items: *mut AnyObject = msg_send![class!(NSArray), arrayWithObject: url];
            let sheet: *mut AnyObject = msg_send![class!(UIActivityViewController), alloc];
            let sheet: *mut AnyObject = msg_send![sheet, initWithActivityItems: items, applicationActivities: std::ptr::null_mut::<AnyObject>()];
            let popover: *mut AnyObject = msg_send![sheet, popoverPresentationController];
            if !popover.is_null() {
                let _: () = msg_send![popover, setSourceView: sender];
            }
            let _: () = msg_send![controller, presentViewController: sheet, animated: Bool::YES, completion: std::ptr::null_mut::<AnyObject>()];
        }
    });
}

/// `+[BMMetalView layerClass]`: the view's backing layer is a `CAMetalLayer`.
extern "C-unwind" fn layer_class(_cls: &AnyClass, _cmd: Sel) -> *const AnyClass {
    class!(CAMetalLayer)
}

/// `-[BMMetalView layoutSubviews]`: keep the drawable at the view's size in pixels.
extern "C-unwind" fn metal_layout(this: &AnyObject, _cmd: Sel) {
    // SAFETY: a UIView on the main thread; its layer is a CAMetalLayer.
    unsafe {
        let bounds: NSRect = msg_send![this, bounds];
        let scale: f64 = msg_send![this, contentScaleFactor];
        let layer: *mut AnyObject = msg_send![this, layer];
        let size =
            objc2_foundation::NSSize::new(bounds.size.width * scale, bounds.size.height * scale);
        if size.width >= 1.0 && size.height >= 1.0 {
            let _: () = msg_send![layer, setDrawableSize: size];
        }
    }
}

fn metal_view_class() -> &'static AnyClass {
    AnyClass::get(c"BMMetalView").expect("registered at start")
}

fn register_classes() {
    let responder = class!(UIResponder);
    // SAFETY (all `add_method` calls): each function has the signature its selector's callers use.
    unsafe {
        let mut app = ClassBuilder::new(c"BMAppDelegate", responder).expect("class name is free");
        app.add_method(
            sel!(application:didFinishLaunchingWithOptions:),
            did_finish_launching as extern "C-unwind" fn(_, _, _, _) -> _,
        );
        app.add_method(
            sel!(applicationDidReceiveMemoryWarning:),
            memory_warning as extern "C-unwind" fn(_, _, _),
        );
        app.add_method(
            sel!(runChecks:),
            run_checks_action as extern "C-unwind" fn(_, _, _),
        );
        app.add_method(
            sel!(shareLog:),
            share_log_action as extern "C-unwind" fn(_, _, _),
        );
        app.register();

        let mut scene =
            ClassBuilder::new(c"BMSceneDelegate", responder).expect("class name is free");
        scene.add_method(
            sel!(scene:willConnectToSession:options:),
            scene_will_connect as extern "C-unwind" fn(_, _, _, _, _),
        );
        scene.add_method(
            sel!(window),
            scene_window as extern "C-unwind" fn(_, _) -> _,
        );
        scene.add_method(
            sel!(setWindow:),
            scene_set_window as extern "C-unwind" fn(_, _, _),
        );
        scene.add_method(
            sel!(sceneDidBecomeActive:),
            scene_did_become_active as extern "C-unwind" fn(_, _, _),
        );
        scene.add_method(
            sel!(sceneWillResignActive:),
            scene_will_resign_active as extern "C-unwind" fn(_, _, _),
        );
        scene.add_method(
            sel!(runChecks:),
            run_checks_action as extern "C-unwind" fn(_, _, _),
        );
        scene.add_method(
            sel!(shareLog:),
            share_log_action as extern "C-unwind" fn(_, _, _),
        );
        if let Some(protocol) = objc2::runtime::AnyProtocol::get(c"UIWindowSceneDelegate") {
            scene.add_protocol(protocol);
        }
        scene.register();

        let mut view =
            ClassBuilder::new(c"BMMetalView", class!(UIView)).expect("class name is free");
        view.add_class_method(
            sel!(layerClass),
            layer_class as extern "C-unwind" fn(_, _) -> _,
        );
        view.add_method(
            sel!(layoutSubviews),
            metal_layout as extern "C-unwind" fn(_, _),
        );
        view.register();
    }
}
