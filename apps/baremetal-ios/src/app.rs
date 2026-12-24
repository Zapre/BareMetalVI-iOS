//! UIKit shell: `main`, the app and scene delegates, a view backed by a `CAMetalLayer`, the
//! on-screen log and its Share button. The iOS counterpart of `apps/baremetal/src/window.rs`.
//!
//! The classes are registered with the Objective-C runtime at start (no compiled Objective-C);
//! `Info.plist` names `BMSceneDelegate` in its scene manifest.

use std::ffi::{c_char, c_int};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};

use block2::RcBlock;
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
static LAST_RUN_UNFINISHED: AtomicBool = AtomicBool::new(false);
static SERVER_FIELD: AtomicPtr<AnyObject> = AtomicPtr::new(std::ptr::null_mut());
/// The link answered at least once in this launch (the uploader then keeps sending).
static LINK_UP: AtomicBool = AtomicBool::new(false);
/// A title was started in this process (it can be started once).
static BOOTED: AtomicBool = AtomicBool::new(false);
/// `UIDevice.systemVersion`: part of the compile-once stage's key (another iOS cannot load its
/// archive files).
static OS_VERSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// The app's entry point (the static library is linked as the executable by tools/ios).
///
/// # Safety
/// Called once by dyld on the main thread with the process arguments.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn main(argc: c_int, argv: *mut *mut c_char) -> c_int {
    // Settings before anything else: the runtime reads its switches from the environment, and the
    // environment may only be changed while this is the only thread.
    let settings = crate::data::apply_environment();
    let mode = crate::data::mode();
    if crate::data::offline() {
        baremetal_hle::modules::gpk::use_local_overlays_only();
    }
    crate::crash::install();
    // Before the log is opened and the heartbeat starts: both would cover the previous run's traces.
    let previous = crate::lastrun::read_previous();
    crate::log::open();
    crate::lastrun::start_heartbeat();
    crate::memwarn::start();
    logln!(" ");
    logln!(
        "=== baremetal-ios {} ({}, lift {}) started, unix time {} ===",
        env!("CARGO_PKG_VERSION"),
        crate::data::build_id(),
        crate::data::lift_name(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    );
    for line in &settings {
        logln!("{line}");
    }
    match mode {
        crate::offline::Mode::Normal => {}
        crate::offline::Mode::Local if option_env!("BAREMETAL_IOS_LOCAL_ONLY") == Some("1") => {
            logln!("OFFLINE BUILD. PC connections disabled. Reads use local files only.");
        }
        crate::offline::Mode::Local => {
            logln!(
                "OFFLINE (Documents/offline). No PC sync, settings fetch, uploads, library requests or range fetches. Remove the marker and relaunch to reconnect."
            );
        }
        crate::offline::Mode::Unavailable(error) => {
            logln!(
                "OFFLINE. Cannot check Documents/offline ({error}). All PC transfers disabled for this launch."
            );
        }
    }
    let unfinished = crate::log::take_unfinished_stage();
    for line in previous.lines(unfinished.as_deref()) {
        logln!("{line}");
    }
    if crate::data::offline() && let Some((count, note)) = previous.offline_advisory() {
        crate::status::previous_missing_reads(count);
        logln!("{note}");
    }
    if unfinished.is_some() {
        LAST_RUN_UNFINISHED.store(true, Ordering::SeqCst);
    }
    crate::thermal::start();
    crate::room_watch::start();
    #[cfg(feature = "pgo-record")]
    crate::pgo::start();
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

/// The page's view, or null before there is one.
pub fn root_view() -> *mut AnyObject {
    let controller = ROOT_CONTROLLER.load(Ordering::Acquire);
    if controller.is_null() {
        return controller;
    }
    // SAFETY: a live UIViewController; its view is made.
    unsafe { msg_send![controller, view] }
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

        crate::pad::start(target);
        crate::status::start(target);
        crate::room_ask::start(target);
        let status = crate::status::make_label();
        let sync_button = button("Sync", target, sel!(sync:));
        let stages = stack(&[
            sync_button,
            button("Checks", target, sel!(runChecks:)),
            button("Boot", target, sel!(boot:)),
            button("Log", target, sel!(shareLog:)),
            button("Zip", target, sel!(shareZip:)),
            button("Clean", target, sel!(clean:)),
            // The compile-once stage: starts it, or stops a running one after its current
            // pipeline (its progress is kept).
            button("Compile", target, sel!(compile:)),
        ]);
        // The PC's address on the private network; Return saves it and syncs.
        let server: *mut AnyObject = msg_send![class!(UITextField), new];
        let _: () = msg_send![server, setTranslatesAutoresizingMaskIntoConstraints: Bool::NO];
        if crate::data::offline() {
            let _: () = msg_send![sync_button, setEnabled: Bool::NO];
            let _: () = msg_send![server, setEnabled: Bool::NO];
            let _: () = msg_send![server, setText: &*ns("Offline • Local files only")];
        } else {
            let _: () = msg_send![server, setText: &*ns(&crate::data::server_setting())];
            SERVER_FIELD.store(server, Ordering::Release);
        }
        let _: () = msg_send![server, setPlaceholder: &*ns("PC address (port-pc)")];
        let _: () = msg_send![server, setBorderStyle: 3isize];
        let _: () = msg_send![server, setAutocapitalizationType: 0isize];
        let _: () = msg_send![server, setAutocorrectionType: 1isize];
        let _: () = msg_send![server, setKeyboardType: 3isize];
        let _: () = msg_send![server, setReturnKeyType: 9isize];
        let small: *mut AnyObject = msg_send![class!(UIFont), systemFontOfSize: 13.0f64];
        let _: () = msg_send![server, setFont: small];
        // Event 1 << 19: editing ended by Return.
        let _: () = msg_send![server, addTarget: target, action: sel!(serverChanged:), forControlEvents: 1usize << 19];
        // Live keys for the title (the pad's A is Enter, B is Esc), each pressed for a moment, and
        // 'Pad', which shows or hides the on-screen controller (`vpad`) that can be held.
        let keys = stack(&[
            button("Up", target, sel!(keyPress:)),
            button("Down", target, sel!(keyPress:)),
            button("Left", target, sel!(keyPress:)),
            button("Right", target, sel!(keyPress:)),
            button("Enter", target, sel!(keyPress:)),
            button("Esc", target, sel!(keyPress:)),
            button("Pad", target, sel!(padToggle:)),
        ]);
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
        for v in [stages, server, metal, status, keys, text] {
            let _: () = msg_send![root, addSubview: v];
        }
        // From the top: the stage buttons, the PC's address, the picture (16:9), the memory line, the
        // keys, the log.
        for row in [stages, server, metal, status, keys, text] {
            pin(row, sel!(leadingAnchor), guide, sel!(leadingAnchor), 0.0);
            pin(row, sel!(trailingAnchor), guide, sel!(trailingAnchor), 0.0);
        }
        pin(stages, sel!(topAnchor), guide, sel!(topAnchor), 2.0);
        pin(server, sel!(topAnchor), stages, sel!(bottomAnchor), 2.0);
        pin(metal, sel!(topAnchor), server, sel!(bottomAnchor), 2.0);
        let height: *mut AnyObject = msg_send![metal, heightAnchor];
        let width: *mut AnyObject = msg_send![metal, widthAnchor];
        let ratio: *mut AnyObject =
            msg_send![height, constraintEqualToAnchor: width, multiplier: 0.5625f64];
        let _: () = msg_send![ratio, setActive: Bool::YES];
        pin(status, sel!(topAnchor), metal, sel!(bottomAnchor), 2.0);
        pin(keys, sel!(topAnchor), status, sel!(bottomAnchor), 2.0);
        pin(text, sel!(topAnchor), keys, sel!(bottomAnchor), 2.0);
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
            let version = (*version).to_string();
            logln!("iOS {version}");
            let _ = OS_VERSION.set(version);
        }
    }
    show_log(&crate::log::screen_text());
    start_uploader();
    if LAST_RUN_UNFINISHED.load(Ordering::SeqCst) {
        // What the last run left goes to the PC by itself; nothing else starts.
        if crate::data::offline() {
            logln!("Offline. Tap 'Checks' or 'Boot' to continue. Logs stay on the phone.");
        } else {
            logln!(
                "Tap 'Sync', 'Checks' or 'Boot' to go on. The last run's log goes to the PC by itself if the link is up; 'Zip' shares it by hand."
            );
        }
        // The storage report all the same: it starts nothing of the title's. As a stage of its
        // own (some seconds): a button tapped meanwhile says that a stage is running.
        if !STARTED.swap(true, Ordering::SeqCst) {
            let spawned = std::thread::Builder::new()
                .name("storage".into())
                .spawn(|| {
                    storage_report();
                    STARTED.store(false, Ordering::SeqCst);
                });
            if spawned.is_err() {
                STARTED.store(false, Ordering::SeqCst);
            }
        }
    } else {
        start_stage(Stage::Launch);
    }
}

/// A horizontal row of equally wide views.
unsafe fn stack(views: &[*mut AnyObject]) -> *mut AnyObject {
    // SAFETY: UIKit on the main thread; axis 0 is horizontal, distribution 1 fills equally.
    unsafe {
        let array: *mut AnyObject = msg_send![class!(NSMutableArray), new];
        for &v in views {
            let _: () = msg_send![array, addObject: v];
        }
        let row: *mut AnyObject = msg_send![class!(UIStackView), alloc];
        let row: *mut AnyObject = msg_send![row, initWithArrangedSubviews: array];
        let _: () = msg_send![row, setAxis: 0isize];
        let _: () = msg_send![row, setDistribution: 1isize];
        let _: () = msg_send![row, setTranslatesAutoresizingMaskIntoConstraints: Bool::NO];
        row
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Stage {
    /// What a launch does by itself: sync, then (on a build's first launch only) the quick checks,
    /// then boot if `Documents/autoboot` is there. The full checks run only when 'Checks' is tapped.
    Launch,
    Sync,
    Checks,
    Boot,
    /// 'Start anyway': a boot whatever room there is.
    BootAnyway,
    /// The compile-once stage (`baremetal_gpu::native::compile_once`): the title's pipelines made
    /// ahead into archive files, never while a title runs. Also after a sync, while the synced
    /// list is not gone through.
    Compile,
}

/// Runs a stage on a thread of its own; one at a time.
fn start_stage(stage: Stage) {
    if STARTED.swap(true, Ordering::SeqCst) {
        logln!("(a stage is already running)");
        return;
    }
    let layer = metal_layer() as usize;
    let spawned = std::thread::Builder::new()
        .name("stage".into())
        .spawn(move || {
            let layer = layer as *mut AnyObject;
            let boot_next = match stage {
                Stage::Launch => {
                    sync();
                    compile_once_if_pending();
                    storage_report();
                    launch_checks(layer)
                }
                Stage::Sync => {
                    sync();
                    compile_once_if_pending();
                    false
                }
                Stage::Checks => checks(layer, true),
                Stage::Boot | Stage::BootAnyway => true,
                Stage::Compile => {
                    compile_once_stage();
                    false
                }
            };
            if boot_next {
                boot(layer, stage == Stage::BootAnyway);
            }
            STARTED.store(false, Ordering::SeqCst);
        });
    if let Err(e) = spawned {
        logln!("cannot start the stage thread: {e}");
        STARTED.store(false, Ordering::SeqCst);
    }
}

/// The sync stage: fetch from the PC what Documents lacks (packs, shader libraries, settings).
fn sync() {
    let Some(mut link) = crate::data::link() else {
        if crate::data::offline() {
            logln!("sync: skipped for this offline launch");
        } else {
            logln!(
                "sync: this build has no link key (built without one): data must be in the bundle"
            );
        }
        return;
    };
    crate::log::stage_begin("sync");
    let outcome = match link.hello() {
        Err(e) => {
            logln!("sync: {e}");
            logln!(
                "sync: is Tailscale switched ON on this phone? Switch it on, then tap 'Sync'. Address used: {}",
                crate::data::server_setting()
            );
            "the PC was not reached".to_owned()
        }
        Ok(_) => {
            LINK_UP.store(true, Ordering::SeqCst);
            logln!("sync: connected to {}", link.reached().unwrap_or("the PC"));
            // A phone's link drops now and then: go on from where it stopped, and give up only
            // after a long run of attempts that brought nothing.
            let started = std::time::Instant::now();
            let mut pulled = crate::sync::Pulled::default();
            // How many connections fetch at once: the path to the PC is long and loses a packet now
            // and then, which holds one connection to a trickle; the total grows with their number.
            let connections = std::env::var("BAREMETAL_SYNC_CONNECTIONS")
                .ok()
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(16);
            let pull = |link: &mut crate::sync::Link, pulled: &mut crate::sync::Pulled| {
                let mut barren = 0;
                loop {
                    let before = pulled.fetched_bytes;
                    match link.pull(
                        &crate::data::documents(),
                        connections,
                        pulled,
                        &mut |line| logln!("{line}"),
                    ) {
                        Ok(()) => break true,
                        Err(e) => {
                            logln!("sync: {e}");
                            barren = if pulled.fetched_bytes > before {
                                0
                            } else {
                                barren + 1
                            };
                            if barren >= 12 {
                                break false;
                            }
                            logln!(
                                "sync: trying again in 5 s (keep the app open; Tailscale must stay on)"
                            );
                            std::thread::sleep(std::time::Duration::from_secs(5));
                        }
                    }
                }
            };
            // Everything but the translation map first (the link names no build of it yet).
            let mut finished = pull(&mut link, &mut pulled);
            // What arrived may be settings, or folders the settings depend on (a pack folder turns
            // the pack switches on): read them again unless a title is already running.
            if pulled.fetched > 0 && !BOOTED.load(Ordering::SeqCst) {
                for line in crate::data::reapply_environment() {
                    logln!("{line}");
                }
            }
            // Then this build's folder of the PC's translations (`translations/<build>`). Its name
            // comes from the translator and the translation switches, and is fixed for the process
            // the first time it is asked for: so only now, with the settings that arrived applied.
            if finished {
                let build = baremetal_gpu::shader_cache::build_folder();
                logln!(
                    "sync: the PC's translations for this build, if it has them: translations/{build}"
                );
                link.set_translations(Some(&build));
                // The first pass checked everything else: this one checks only the translations.
                link.set_translations_only(true);
                let (fetched, files) = (pulled.fetched, pulled.files);
                finished = pull(&mut link, &mut pulled);
                pulled.files += files;
                if pulled.fetched > fetched {
                    logln!("sync: {} translations fetched", pulled.fetched - fetched);
                }
            }
            let seconds = started.elapsed().as_secs_f64();
            let mb = pulled.fetched_bytes as f64 / 1048576.0;
            let per: Vec<String> = pulled
                .per_connection
                .iter()
                .map(|&b| format!("{:.2}", b as f64 / 1048576.0 / seconds.max(0.001)))
                .collect();
            logln!(
                "RESULT sync: {} of {} files fetched, {mb:.0} MB in {seconds:.0} s ({:.2} MB/s over {} connections){}",
                pulled.fetched,
                pulled.files,
                mb / seconds.max(0.001),
                per.len(),
                if finished { "" } else { "; NOT finished" }
            );
            if mb >= 1.0 {
                logln!("RESULT sync per connection, MB/s: {}", per.join(" "));
            }
            if finished {
                "everything on the PC's list is on the phone".to_owned()
            } else {
                "stopped early; 'Sync' continues where it stopped".to_owned()
            }
        }
    };
    crate::log::stage_end("sync", &outcome);
}

/// The settings files from the PC (`baremetal.env`, `phone-defaults.txt`), alone, in a request or
/// two, before a Boot: a change to them needs no Sync (close the app, open it, Boot). A PC that does
/// not answer in a few seconds, or a server without `/v1/named`, leaves the settings here as they are.
fn fetch_settings() {
    let Some(mut link) = crate::data::link() else {
        return;
    };
    link.set_io_timeout(std::time::Duration::from_secs(5));
    let docs = crate::data::documents();
    let started = std::time::Instant::now();
    let mut changed = Vec::new();
    for name in [baremetal_core::sandbox::ENV_FILE, "phone-defaults.txt"] {
        match link.named(name) {
            Ok(Some(bytes)) => {
                let path = docs.join(name);
                if std::fs::read(&path).ok().as_deref() != Some(&bytes[..]) {
                    let tmp = docs.join(format!("{name}.{}.tmp", std::process::id()));
                    if std::fs::write(&tmp, &bytes)
                        .and_then(|()| std::fs::rename(&tmp, &path))
                        .is_ok()
                    {
                        changed.push(format!("{name} ({} bytes)", bytes.len()));
                    }
                }
            }
            Ok(None) => {}
            Err(e) => {
                logln!("settings: not fetched from the PC ({e}); the ones here stay");
                return;
            }
        }
    }
    if changed.is_empty() {
        logln!(
            "settings: the same as the PC's ({:.1} s)",
            started.elapsed().as_secs_f64()
        );
    } else {
        logln!(
            "settings: new from the PC: {} ({:.1} s)",
            changed.join(", "),
            started.elapsed().as_secs_f64()
        );
        for line in crate::data::reapply_environment() {
            logln!("{line}");
        }
    }
}

/// Sends the log, the seeds file and new shader misses to the PC every few seconds while the link
/// is up, so that a run's results arrive without anyone tapping anything, and a run that ends by
/// being killed has already sent all but its last seconds.
fn start_uploader() {
    if crate::data::link_key().is_none() {
        return;
    }
    let run = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
        .to_string();
    start_big_uploader(run.clone());
    let spawned = std::thread::Builder::new().name("uploader".into()).spawn(move || {
        // The large files (pool traces) are the lane's: this thread keeps to the logs.
        let mut sent = crate::sync::Pushed::default().with_lane();
        let mut announced = false;
        loop {
            // A fresh link each round: the address may have been edited.
            if let Some(mut link) = crate::data::link() {
                // Small requests on a connection of their own: one that stalls is given up
                // quickly, so the log on the PC is never far behind while a sync is fetching.
                link.set_io_timeout(std::time::Duration::from_secs(15));
                match link.push_reports(&crate::data::documents(), crate::data::build_id(), &run, &mut sent) {
                    Ok((files, _)) => {
                        LINK_UP.store(true, Ordering::SeqCst);
                        if !announced && files > 0 {
                            announced = true;
                            logln!("upload: this run's log and misses go to the PC as they are written (run {run})");
                        }
                    }
                    Err(_) => LINK_UP.store(false, Ordering::SeqCst),
                }
            }
            let pause = if LINK_UP.load(Ordering::SeqCst) { 3 } else { 15 };
            std::thread::sleep(std::time::Duration::from_secs(pause));
        }
    });
    if let Err(e) = spawned {
        logln!("cannot start the uploader thread: {e}");
    }
}

/// Sends the large files of `logs/` (pool traces, up to 512 MiB) on a thread of its own, below the
/// log uploader, in pieces sized to the link and several at once (`sync::Lane`), so that a trace
/// does not trickle at one small piece a round and the live log still goes first. A trace a killed
/// run left goes on at the next launch, into the folder where it began.
fn start_big_uploader(run: String) {
    let spawned = std::thread::Builder::new().name("uploader-big".into()).spawn(move || {
        baremetal_platform::thread::lower_priority();
        // A trace or dump the PC has whole and has checked by its hash is removed here, if no run
        // of this launch can still be writing it: `logs/` no longer only grows.
        let mut lane = crate::sync::Lane::default().remove_verified(std::time::SystemTime::now());
        let mut announced = false;
        loop {
            let mut pause = 15;
            if let Some(mut link) = crate::data::link() {
                // Pieces of up to a megabyte on a slow path: more patience than the log's.
                link.set_io_timeout(std::time::Duration::from_secs(30));
                let pushed = link.push_big(&crate::data::documents(), crate::data::build_id(), &run, &mut lane);
                for line in lane.notes() {
                    logln!("{line}");
                }
                match pushed {
                    Ok((_, 0)) => pause = 5,
                    Ok((files, bytes)) => {
                        pause = 1;
                        if !announced {
                            announced = true;
                            logln!("upload: large files (pool traces) go to the PC on several connections: {files} under way, {} KB so far", bytes >> 10);
                        }
                    }
                    Err(_) => {}
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(pause));
        }
    });
    if let Err(e) = spawned {
        logln!("cannot start the large-file uploader thread: {e}");
    }
}

/// The checks stage. Returns whether to go on to boot (everything passed and `Documents/autoboot`
/// exists).
fn checks(layer: *mut AnyObject, by_hand: bool) -> bool {
    crate::log::stage_begin("checks");
    crate::data::install_bundle_data();
    crate::data::inventory();
    let booted = BOOTED.load(Ordering::SeqCst);
    let mut failed = 0u32;
    if booted {
        logln!("(a title runs in this process: only the checks that do not disturb it)");
    } else {
        crate::metal::run_checks(layer);
        // The GPU host's own tests, over the libraries converted for them on the PC.
        let cache = crate::data::library_cache();
        logln!("--- GPU tests (baremetal_metal::selftest) ---");
        let (passed, tests_failed) =
            baremetal_metal::selftest::run(&cache, &mut |line| logln!("{line}"));
        logln!("RESULT GPU tests: {passed} passed, {tests_failed} failed");
        failed += tests_failed;
        failed += crate::memcheck::run();
        // Whether Metal works in file-backed memory without copying, and what that costs.
        logln!("--- GPU buffers over a file (baremetal_metal::device_report::file_backed) ---");
        for line in
            baremetal_metal::device_report::file_backed(&crate::data::documents(), 64).lines()
        {
            logln!("{line}");
        }
    }
    let (_, lift_failed) = crate::lift::run();
    failed += lift_failed;
    let missing = crate::boot::missing_pieces();
    if missing.is_empty() {
        logln!(
            "lift: the call into lifted code is left to the boot (it can be made once per process)"
        );
    } else if !booted
        && crate::data::frameworks().join("librt.dylib").is_file()
        && !crate::lift::call_lifted_function()
    {
        failed += 1;
    }
    // Last, and only when Checks was tapped: the bench catches a fault in a lifted variant itself,
    // but that path has not run on a phone yet, and in the checks a launch runs by itself a fault
    // that got through would end the app at every start. Never on the way to a boot.
    if by_hand && !booted {
        failed += crate::lift::bench();
    } else if !booted && crate::lift::bench_present() {
        logln!("lift bench: in the bundle; it runs when 'Checks' is tapped, not at launch");
    }
    let autoboot = crate::data::documents().join("autoboot").exists();
    let outcome = if failed == 0 {
        "all passed".to_owned()
    } else {
        format!("{failed} FAILED")
    };
    crate::log::stage_end("checks", &outcome);
    if missing.is_empty() {
        logln!(
            "boot: basic prerequisites present. This does not verify all data or shaders. Tap 'Boot'{}.",
            if autoboot {
                " (or wait: Documents/autoboot exists)"
            } else {
                ""
            }
        );
    } else {
        logln!("boot: not possible with what is on the phone:");
        for line in &missing {
            logln!("  - {line}");
        }
    }
    if !crate::data::offline() {
        logln!(
            "Results go to the PC by themselves while the link is up; 'Zip' shares logs and shader misses by hand."
        );
    }
    failed == 0 && missing.is_empty() && autoboot && !booted
}

/// What a launch checks, after its sync. The full checks took some three minutes at every launch
/// (the GPU tests alone two), so they run only when 'Checks' is tapped. On the first launch of a
/// build (`Documents/.checked-build` names another) a quick subset runs instead: the Metal device
/// and a few seconds of presenting to the layer, `Metal::new`, and loading the lifted code. Returns
/// whether to boot now (`Documents/autoboot`).
fn launch_checks(layer: *mut AnyObject) -> bool {
    // Not a check: the bundle's data files the title reads from Documents (copied once).
    crate::data::install_bundle_data();
    let build = crate::data::build_id();
    let marker = crate::data::documents().join(".checked-build");
    let checked = std::fs::read_to_string(&marker).ok();
    let mut failed = 0u32;
    if checked.as_deref().map(str::trim) == Some(build) {
        logln!(
            "checks: not at launch (build {build} had its quick checks at its first launch); tap 'Checks' for the full checks"
        );
    } else {
        crate::log::stage_begin("quick checks");
        let started = std::time::Instant::now();
        logln!(
            "quick checks: the first launch of build {build}: the Metal device, the layer, Metal::new, the lifted code (the full checks: tap 'Checks')"
        );
        crate::metal::run_checks(layer);
        let (_, lift_failed) = crate::lift::run();
        failed += lift_failed;
        let seconds = started.elapsed().as_secs_f64();
        if failed == 0 {
            let _ = std::fs::write(&marker, format!("{build}\n"));
            crate::log::stage_end("quick checks", &format!("all passed in {seconds:.1} s"));
        } else {
            // Not marked: the next launch runs them again.
            crate::log::stage_end(
                "quick checks",
                &format!("{failed} FAILED in {seconds:.1} s"),
            );
        }
    }
    let missing = crate::boot::missing_pieces();
    let autoboot = crate::data::documents().join("autoboot").exists();
    if missing.is_empty() {
        logln!(
            "boot: basic prerequisites present. This does not verify all data or shaders. Tap 'Boot'{}.",
            if autoboot {
                " (or wait: Documents/autoboot exists)"
            } else {
                ""
            }
        );
    } else {
        logln!("boot: not possible with what is on the phone:");
        for line in &missing {
            logln!("  - {line}");
        }
    }
    failed == 0 && missing.is_empty() && autoboot && !BOOTED.load(Ordering::SeqCst)
}

/// Whether the title may start with the room that is really empty; if not, the page asks. `anyway`: it has been asked.
fn enough_room(anyway: bool) -> bool {
    let raw = baremetal_core::switches::START_ROOM_MB.var().ok();
    let (limit, note) = crate::room::start_limit(raw.as_deref());
    if let Some(note) = note {
        logln!("{note}");
    }
    match crate::room::may_start(crate::data::really_empty(), limit, anyway) {
        Ok(()) => true,
        Err(short) => {
            logln!("{}", short.line());
            crate::room_ask::show(short);
            false
        }
    }
}

/// 'Start anyway' on the page's question.
pub fn start_anyway() {
    logln!("boot: started anyway, by hand");
    start_stage(Stage::BootAnyway);
}

/// The boot stage: starts the title and waits for it. `anyway`: with however little room.
fn boot(layer: *mut AnyObject, anyway: bool) {
    let missing = crate::boot::missing_pieces();
    if !missing.is_empty() {
        logln!("boot: not possible with what is on the phone:");
        for line in &missing {
            logln!("  - {line}");
        }
        return;
    }
    // Only the one stage at a time comes here, so nothing sets it between this look and the store below.
    if BOOTED.load(Ordering::SeqCst) {
        logln!(
            "boot: a title was already started in this process; close the app and open it again to boot again"
        );
        return;
    }
    fetch_settings();
    // After the settings: the limit is one of them.
    if !enough_room(anyway) {
        return;
    }
    BOOTED.store(true, Ordering::SeqCst);
    crate::log::stage_begin("boot");
    crate::vpad::show_at_boot();
    audio_session();
    crate::metal::prepare_layer_for_title(layer);
    // Before the title reads anything: what the packs lack comes from the PC, if it is there.
    crate::miss::register();
    crate::log::set_quiet(true);
    let outcome = crate::boot::run(layer.cast());
    crate::log::set_quiet(false);
    match outcome {
        Ok(code) => crate::log::stage_end("boot", &format!("the title exited with code {code}")),
        Err(e) => crate::log::stage_end("boot", &format!("stopped: {e}")),
    }
}

/// Sound that plays with the ring switch off and is not mixed away: the playback category.
fn audio_session() {
    // SAFETY: AVFAudio's session object, used as documented; the framework is loaded by path.
    unsafe {
        libc::dlopen(
            c"/System/Library/Frameworks/AVFAudio.framework/AVFAudio".as_ptr(),
            libc::RTLD_NOW,
        );
        let Some(cls) = AnyClass::get(c"AVAudioSession") else {
            logln!("audio: AVAudioSession is not available");
            return;
        };
        let session: *mut AnyObject = msg_send![cls, sharedInstance];
        let category = ns("AVAudioSessionCategoryPlayback");
        let none = std::ptr::null_mut::<*mut AnyObject>();
        let set: bool = msg_send![session, setCategory: &*category, error: none];
        let active: bool = msg_send![session, setActive: true, error: none];
        logln!(
            "audio: playback category {}, session {}",
            if set { "set" } else { "REFUSED" },
            if active { "active" } else { "NOT active" }
        );
    }
}

// ---- Objective-C entry points ----

extern "C-unwind" fn did_finish_launching(
    _this: &AnyObject,
    _cmd: Sel,
    _app: *mut AnyObject,
    _options: *mut AnyObject,
) -> Bool {
    crate::lastrun::start_metrics();
    Bool::YES
}

/// iOS says the app is being closed (swiped away, or ended by the system while in front).
extern "C-unwind" fn will_terminate(_this: &AnyObject, _cmd: Sel, _app: *mut AnyObject) {
    crate::log_line("CLOSED: iOS told the app it is being closed (applicationWillTerminate)");
}

extern "C-unwind" fn memory_warning(_this: &AnyObject, _cmd: Sel, _app: *mut AnyObject) {
    crate::lastrun::note_memory_warning();
    crate::status::note_memory_warning();
    logln!("MEMORY WARNING from iOS");
    crate::memwarn::warn();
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
    crate::lastrun::set_foreground(true);
    if BOOTED.load(Ordering::SeqCst) {
        baremetal_hle::launch::set_foreground(true);
    }
}

extern "C-unwind" fn scene_will_resign_active(
    _this: &AnyObject,
    _cmd: Sel,
    _scene: *mut AnyObject,
) {
    logln!("scene inactive");
    crate::lastrun::set_foreground(false);
    if BOOTED.load(Ordering::SeqCst) {
        baremetal_hle::launch::set_foreground(false);
    }
}

extern "C-unwind" fn scene_did_enter_background(_this: &AnyObject, _cmd: Sel, _scene: *mut AnyObject) {
    logln!("scene background");
    if BOOTED.load(Ordering::SeqCst) {
        baremetal_hle::launch::set_background(true);
        save_archives_in_background();
    }
}

/// The background task covering a pipeline-archive save (0 is `UIBackgroundTaskInvalid`).
/// Whoever swaps it to 0 ends it: the save thread when done, or iOS's expiration handler first.
static ARCHIVE_TASK: AtomicUsize = AtomicUsize::new(0);
/// A save is running: going to the background again meanwhile starts no second one.
static ARCHIVE_SAVING: AtomicBool = AtomicBool::new(false);

fn end_archive_task() {
    let task = ARCHIVE_TASK.swap(0, Ordering::SeqCst);
    if task != 0 {
        // SAFETY: `endBackgroundTask:` may be called from any thread, with an identifier that
        // `beginBackgroundTaskWithName:expirationHandler:` returned and that is ended once.
        unsafe {
            let app: *mut AnyObject = msg_send![class!(UIApplication), sharedApplication];
            let _: () = msg_send![app, endBackgroundTask: task];
        }
    }
}

/// Swiping the app away in the app switcher kills it while it is suspended, with no exit path, so
/// the pipelines learned since the last archive write would be lost: this writes them as the app
/// goes to the background, on a thread of its own (the main thread is not held), under a
/// background task so that iOS lets it finish before suspending the app. On the main thread.
fn save_archives_in_background() {
    if ARCHIVE_SAVING.swap(true, Ordering::SeqCst) {
        logln!("pipeline archives: a save is still running, none started");
        return;
    }
    let expired = RcBlock::new(|| {
        logln!("pipeline archives: iOS ended the background time before the save was done");
        end_archive_task();
    });
    // SAFETY: on the main thread (a scene delegate callback); UIKit copies the block. The
    // expiration handler runs on the main thread too, so not before the store below.
    let task: usize = unsafe {
        let app: *mut AnyObject = msg_send![class!(UIApplication), sharedApplication];
        msg_send![app, beginBackgroundTaskWithName: &*ns("pipeline archives"), expirationHandler: &*expired]
    };
    if task == 0 {
        logln!("pipeline archives: iOS gave no background time; saving anyway");
    }
    ARCHIVE_TASK.store(task, Ordering::SeqCst);
    let spawned = std::thread::Builder::new().name("archive save".into()).spawn(|| {
        let started = std::time::Instant::now();
        let left = baremetal_gpu::save_pipeline_archives(std::time::Duration::from_secs(4));
        logln!(
            "pipeline archives: saved on going to the background in {} ms, {left} still queued",
            started.elapsed().as_millis()
        );
        end_archive_task();
        ARCHIVE_SAVING.store(false, Ordering::SeqCst);
    });
    if let Err(e) = spawned {
        logln!("pipeline archives: no thread for the save: {e}");
        end_archive_task();
        ARCHIVE_SAVING.store(false, Ordering::SeqCst);
    }
}

extern "C-unwind" fn scene_will_enter_foreground(_this: &AnyObject, _cmd: Sel, _scene: *mut AnyObject) {
    logln!("scene foreground");
    if BOOTED.load(Ordering::SeqCst) {
        baremetal_hle::launch::set_background(false);
    }
}

/// The compile-once stage, on the stage thread. It reads the translator's build folder, fixed at
/// its first use: it runs after the settings are applied (at start, and again by a sync that
/// brought new ones). Never once a title has booted (one title a process, and the stage must not
/// run beside it).
fn compile_once_stage() {
    if BOOTED.load(Ordering::SeqCst) {
        logln!("compile once: not while a title runs (it runs before 'Boot')");
        return;
    }
    crate::log::stage_begin("compile once");
    let os = OS_VERSION.get().map_or("", String::as_str);
    let line = baremetal_gpu::native::compile_once::run(
        &crate::data::library_cache(),
        os,
        &crate::data::free_both,
    );
    logln!("{line}");
}

/// After a sync: the stage, when the synced list is not gone through yet (cheap, reads no setting).
fn compile_once_if_pending() {
    if !BOOTED.load(Ordering::SeqCst)
        && baremetal_gpu::native::compile_once::pending(&crate::data::library_cache())
    {
        compile_once_stage();
    }
}

/// 'Compile': starts the stage, or asks a running one to stop after its current pipeline.
extern "C-unwind" fn compile_action(_this: &AnyObject, _cmd: Sel, _sender: *mut AnyObject) {
    if STARTED.load(Ordering::SeqCst) {
        baremetal_gpu::native::compile_once::stop();
        logln!("compile once: asked to stop after the pipeline it is making ('Compile' goes on)");
        return;
    }
    start_stage(Stage::Compile);
}

extern "C-unwind" fn run_checks_action(_this: &AnyObject, _cmd: Sel, _sender: *mut AnyObject) {
    start_stage(Stage::Checks);
}

extern "C-unwind" fn sync_action(_this: &AnyObject, _cmd: Sel, _sender: *mut AnyObject) {
    save_server_field();
    start_stage(Stage::Sync);
}

/// Return in the address field: keep the address, put the keyboard away, sync.
extern "C-unwind" fn server_changed_action(_this: &AnyObject, _cmd: Sel, sender: *mut AnyObject) {
    // SAFETY: the sender is the UITextField.
    let _: bool = unsafe { msg_send![sender, resignFirstResponder] };
    save_server_field();
    start_stage(Stage::Sync);
}

fn save_server_field() {
    let field = SERVER_FIELD.load(Ordering::Acquire);
    if field.is_null() {
        return;
    }
    // SAFETY: a UITextField on the main thread.
    let text: *mut NSString = unsafe { msg_send![field, text] };
    if !text.is_null() {
        // SAFETY: a live NSString.
        let text = unsafe { (*text).to_string() };
        if text.trim() != crate::data::server_setting() {
            crate::data::set_server_setting(&text);
            logln!("PC address set to {}", text.trim());
        }
    }
}

extern "C-unwind" fn boot_action(_this: &AnyObject, _cmd: Sel, _sender: *mut AnyObject) {
    start_stage(Stage::Boot);
}

/// A key button: its title is the key's name.
extern "C-unwind" fn key_press_action(_this: &AnyObject, _cmd: Sel, sender: *mut AnyObject) {
    // SAFETY: the sender is the UIButton that was tapped.
    let title: *mut NSString = unsafe { msg_send![sender, currentTitle] };
    if !title.is_null() {
        // SAFETY: a live NSString.
        crate::data::press_key(&unsafe { (*title).to_string() });
    }
}

/// 'Pad': shows or hides the on-screen controller.
extern "C-unwind" fn pad_toggle_action(_this: &AnyObject, _cmd: Sel, _sender: *mut AnyObject) {
    crate::vpad::toggle();
}

/// When 'Clean' last listed what it would remove (unix time): a second tap within
/// [`CLEAN_CONFIRM_S`] removes it.
static CLEAN_LISTED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
const CLEAN_CONFIRM_S: u64 = 120;
/// MetricKit reports kept on the phone whatever went to the PC: the newest this many.
pub(crate) const KEEP_REPORTS: usize = 6;

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// What the app keeps on the phone, by kind, and the free space: a few lines in the log at every
/// launch (`storage::report`).
fn storage_report() {
    // The connected report walks all files and prunes previously uploaded crash data.
    // Neither the long walk nor automatic removal belongs on the offline launch path.
    if crate::data::offline() {
        // Record both estimates in the same launch. Reclaimable space
        // can make the important-use estimate much higher than statfs.
        let free = crate::data::free_both();
        let gb = |v: Option<u64>| v.map_or_else(|| "unknown".to_owned(), |b| format!("{:.2} GB", b as f64 / 1e9));
        logln!(
            "storage: immediately free {}, available for important use {}. Offline launch skips automatic cleanup.",
            gb(free.file_system), gb(free.important)
        );
        return;
    }
    let started = std::time::Instant::now();
    let mut entries = crate::data::storage_entries();
    // The title's temp drive is kept to its newest crash log (no title runs now: this is called at
    // launch and after 'Clean'): its crash reporter adds a log, and in some builds a dump of tens
    // of megabytes, at every crash. The logs go to the PC with the run's log, and an older one is
    // removed only once the uploader has sent it (`.sync-pushed`); the dump is never sent and goes
    // at once.
    let pushed = crate::sync::pushed_once(&crate::data::documents());
    let over: std::collections::HashSet<String> =
        crate::storage::title_temp_over_cap(&entries, &pushed)
            .into_iter()
            .collect();
    let (mut gone, mut bytes) = (0usize, 0u64);
    entries.retain(|e| {
        let removed = over.contains(&e.path)
            && !crate::storage::never(&e.path)
            && crate::data::storage_path(&e.path).is_some_and(|p| std::fs::remove_file(p).is_ok());
        if removed {
            gone += 1;
            bytes += e.bytes;
        }
        !removed
    });
    if gone > 0 {
        logln!(
            "storage: the title's temp drive: {gone} old crash logs and dumps removed ({:.1} MB); its newest crash log stays",
            bytes as f64 / 1048576.0
        );
    }
    for line in crate::storage::report(&entries, crate::data::free_bytes()) {
        logln!("{line}");
    }
    logln!(
        "storage: {} files looked at in {:.1} s; 'Clean' lists what of this is stale",
        entries.len(),
        started.elapsed().as_secs_f64()
    );
}

/// 'Clean': the first tap lists what would be removed, with sizes; a second tap within two minutes
/// removes it. Only stale data of ours (`storage::plan` says which, and what it never touches).
/// Not while a title runs or a stage is under way: both write the folders this looks at.
extern "C-unwind" fn clean_action(_this: &AnyObject, _cmd: Sel, _sender: *mut AnyObject) {
    if BOOTED.load(Ordering::SeqCst) {
        logln!(
            "clean: a title was started in this process; close the app, open it again and tap 'Clean' before 'Boot'"
        );
        return;
    }
    if STARTED.swap(true, Ordering::SeqCst) {
        logln!("(a stage is already running)");
        return;
    }
    let spawned = std::thread::Builder::new().name("clean".into()).spawn(|| {
        clean();
        STARTED.store(false, Ordering::SeqCst);
    });
    if spawned.is_err() {
        STARTED.store(false, Ordering::SeqCst);
        logln!("clean: the thread could not be started");
    }
}

fn clean() {
    let docs = crate::data::documents();
    let entries = crate::data::storage_entries();
    // An older PC manifest may omit data installed locally for offline use.
    let listed = if crate::data::offline() {
        None
    } else {
        crate::sync::kept_paths(&docs)
    };
    let (verified, pushed) = (
        crate::sync::verified_uploads(&docs),
        crate::sync::pushed_once(&docs),
    );
    let build = baremetal_gpu::shader_cache::build_folder();
    let now = unix_now();
    let (removals, notes) = crate::storage::plan(
        &entries,
        &crate::storage::Context {
            build: &build,
            listed: listed.as_ref(),
            verified: &verified,
            pushed: &pushed,
            now,
            keep_reports: KEEP_REPORTS,
            pid: std::process::id(),
        },
    );
    let confirmed = now.saturating_sub(CLEAN_LISTED.load(Ordering::SeqCst)) <= CLEAN_CONFIRM_S;
    if removals.is_empty() {
        CLEAN_LISTED.store(0, Ordering::SeqCst);
        logln!("clean: nothing stale to remove");
        for note in &notes {
            logln!("{note}");
        }
        return;
    }
    if !confirmed {
        CLEAN_LISTED.store(now, Ordering::SeqCst);
        logln!("clean: this would be removed (nothing is removed yet):");
        for line in crate::storage::plan_lines(&removals) {
            logln!("{line}");
        }
        for note in &notes {
            logln!("{note}");
        }
        logln!(
            "clean: never the packs and their overlays, the saves, the pipeline archive, the logs or the settings. Tap 'Clean' again within two minutes to remove what is listed."
        );
        return;
    }
    CLEAN_LISTED.store(0, Ordering::SeqCst);
    crate::log::stage_begin("clean");
    let (mut files, mut bytes, mut failed) = (0usize, 0u64, 0usize);
    let mut by: std::collections::BTreeMap<&str, (usize, u64)> = std::collections::BTreeMap::new();
    let mut folders = std::collections::BTreeSet::new();
    for removal in &removals {
        // Checked again here, at the last step before a file goes.
        let Some(path) = crate::data::storage_path(&removal.path)
            .filter(|_| crate::storage::allowed_in_clean(&removal.path, &build))
        else {
            failed += 1;
            continue;
        };
        if std::fs::remove_file(&path).is_ok() {
            files += 1;
            bytes += removal.bytes;
            let slot = by.entry(removal.why).or_default();
            slot.0 += 1;
            slot.1 += removal.bytes;
            if removal.path.starts_with("Documents/translations/") {
                folders.extend(
                    path.ancestors()
                        .skip(1)
                        .take(2)
                        .map(std::path::Path::to_path_buf),
                );
            }
        } else {
            failed += 1;
        }
    }
    // The folders the translations left empty, deepest first (a folder with a file in it stays).
    for folder in folders.iter().rev() {
        let _ = std::fs::remove_dir(folder);
    }
    for (why, (n, b)) in &by {
        logln!("clean: removed {why}: {n} files, {} MB", b >> 20);
    }
    crate::log::stage_end(
        "clean",
        &format!(
            "{files} files removed, {} MB freed{}",
            bytes >> 20,
            if failed > 0 {
                format!("; {failed} could not be removed")
            } else {
                String::new()
            }
        ),
    );
    storage_report();
}

extern "C-unwind" fn share_zip_action(_this: &AnyObject, _cmd: Sel, sender: *mut AnyObject) {
    match crate::data::report_zip() {
        Ok((path, files, bytes)) => {
            logln!(
                "report zip: {files} files, {} KB (logs, shader misses, settings)",
                bytes >> 10
            );
            share_file(&path.to_string_lossy(), sender);
        }
        Err(e) => logln!("report zip: could not be written: {e}"),
    }
}

extern "C-unwind" fn share_log_action(_this: &AnyObject, _cmd: Sel, sender: *mut AnyObject) {
    share_file(&crate::log::path().to_string_lossy(), sender);
}

/// The share sheet for one file.
fn share_file(file: &str, sender: *mut AnyObject) {
    let controller = ROOT_CONTROLLER.load(Ordering::Acquire);
    if controller.is_null() {
        return;
    }
    autoreleasepool(|_| {
        let path = ns(file);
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

/// The buttons' actions, on whichever delegate is their target.
///
/// # Safety
/// Each function has the signature its selector's callers use.
unsafe fn add_actions(class: &mut ClassBuilder) {
    // SAFETY: forwarded from the caller.
    unsafe {
        class.add_method(
            sel!(runChecks:),
            run_checks_action as extern "C-unwind" fn(_, _, _),
        );
        class.add_method(sel!(boot:), boot_action as extern "C-unwind" fn(_, _, _));
        class.add_method(sel!(sync:), sync_action as extern "C-unwind" fn(_, _, _));
        class.add_method(
            sel!(serverChanged:),
            server_changed_action as extern "C-unwind" fn(_, _, _),
        );
        class.add_method(
            sel!(shareLog:),
            share_log_action as extern "C-unwind" fn(_, _, _),
        );
        class.add_method(
            sel!(shareZip:),
            share_zip_action as extern "C-unwind" fn(_, _, _),
        );
        class.add_method(sel!(clean:), clean_action as extern "C-unwind" fn(_, _, _));
        class.add_method(
            sel!(compile:),
            compile_action as extern "C-unwind" fn(_, _, _),
        );
        class.add_method(
            sel!(keyPress:),
            key_press_action as extern "C-unwind" fn(_, _, _),
        );
        class.add_method(
            sel!(padToggle:),
            pad_toggle_action as extern "C-unwind" fn(_, _, _),
        );
        crate::pad::add_method(class);
        crate::status::add_method(class);
        crate::room_ask::add_methods(class);
    }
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
            sel!(applicationWillTerminate:),
            will_terminate as extern "C-unwind" fn(_, _, _),
        );
        app.add_method(
            sel!(applicationDidReceiveMemoryWarning:),
            memory_warning as extern "C-unwind" fn(_, _, _),
        );
        add_actions(&mut app);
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
            sel!(sceneDidEnterBackground:),
            scene_did_enter_background as extern "C-unwind" fn(_, _, _),
        );
        scene.add_method(
            sel!(sceneWillEnterForeground:),
            scene_will_enter_foreground as extern "C-unwind" fn(_, _, _),
        );
        add_actions(&mut scene);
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
