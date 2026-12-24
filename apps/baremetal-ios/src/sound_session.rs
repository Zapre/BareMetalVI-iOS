//! The app's audio session: sound that plays with the ring switch off, and what iOS says about it afterwards.
//!
//! Interruptions, changed outputs and media services that start again go to `baremetal_hle`'s `sound_calls`, which
//! opens the device again and calls [`activate`] before it does.

use crate::logln;
use baremetal_hle::modules::sound_calls::{self, Told};
use block2::RcBlock;
use objc2::msg_send;
use objc2::runtime::{AnyClass, AnyObject};
use objc2_foundation::NSString;
use std::ffi::CStr;

/// Loads AVFAudio, makes the session active and listens to what iOS says about it from here on.
pub fn start() {
    // SAFETY: the framework is loaded by path.
    unsafe {
        libc::dlopen(
            c"/System/Library/Frameworks/AVFAudio.framework/AVFAudio".as_ptr(),
            libc::RTLD_NOW,
        );
    }
    activate(true);
    sound_calls::set_session(activate);
    listen(c"AVAudioSessionInterruptionNotification", interruption);
    listen(c"AVAudioSessionRouteChangeNotification", route);
    listen(c"AVAudioSessionMediaServicesWereLostNotification", |_| {
        logln!("audio: iOS's media services ended");
        sound_calls::told(Told::Lost);
    });
    listen(c"AVAudioSessionMediaServicesWereResetNotification", |_| {
        logln!("audio: iOS's media services started again");
        sound_calls::told(Told::Reset);
    });
}

fn session() -> Option<*mut AnyObject> {
    let class = AnyClass::get(c"AVAudioSession")?;
    // SAFETY: the shared session, used as documented.
    Some(unsafe { msg_send![class, sharedInstance] })
}

/// The playback category, set if it is not (the media services forget it), and the session active. `asked`: iOS or
/// the player gave the reason; without one another app's sound is left alone. On any thread; it may take a while.
fn activate(asked: bool) -> bool {
    objc2::rc::autoreleasepool(|_| {
        let Some(session) = session() else {
            logln!("audio: AVAudioSession is not available");
            // The device is still to be tried.
            return true;
        };
        // SAFETY: AVFAudio's session object, used as documented; the error pointer may be null.
        unsafe {
            if !asked {
                let other: bool = msg_send![session, isOtherAudioPlaying];
                if other {
                    return false;
                }
            }
            let playback = NSString::from_str("AVAudioSessionCategoryPlayback");
            let none = std::ptr::null_mut::<*mut AnyObject>();
            let now: *mut AnyObject = msg_send![session, category];
            let is: bool = !now.is_null() && msg_send![now, isEqualToString: &*playback];
            let set: bool = is || msg_send![session, setCategory: &*playback, error: none];
            let active: bool = msg_send![session, setActive: true, error: none];
            logln!(
                "audio: playback category {}, session {}",
                if set { "set" } else { "REFUSED" },
                if active { "active" } else { "NOT active" }
            );
            active
        }
    })
}

/// The `NSString` a framework exports under `symbol`, or null.
fn exported(symbol: &CStr) -> *mut AnyObject {
    // SAFETY: an exported `NSString *const`, read where dlsym finds it.
    unsafe {
        let at = libc::dlsym(libc::RTLD_DEFAULT, symbol.as_ptr()).cast::<*mut AnyObject>();
        if at.is_null() {
            std::ptr::null_mut()
        } else {
            *at
        }
    }
}

fn listen(name: &CStr, heard: fn(*mut AnyObject)) {
    let note = exported(name);
    if note.is_null() {
        logln!("audio: {} is not known here", name.to_string_lossy());
        return;
    }
    // The block runs on whatever thread iOS tells it on; `told` takes any.
    let block = RcBlock::new(move |note: *mut AnyObject| heard(note));
    // SAFETY: the center copies the block and keeps the observer for the life of the app.
    unsafe {
        let center: *mut AnyObject = msg_send![objc2::class!(NSNotificationCenter), defaultCenter];
        let none = std::ptr::null_mut::<AnyObject>();
        let _: *mut AnyObject = msg_send![center, addObserverForName: note, object: none, queue: none, usingBlock: &*block];
    }
}

/// A number out of a notification.
fn number(note: *mut AnyObject, key: &CStr) -> Option<usize> {
    let key = exported(key);
    if note.is_null() || key.is_null() {
        return None;
    }
    // SAFETY: an NSNotification, whose dictionary has an NSNumber under each of AVFAudio's keys used here.
    unsafe {
        let info: *mut AnyObject = msg_send![note, userInfo];
        if info.is_null() {
            return None;
        }
        let value: *mut AnyObject = msg_send![info, objectForKey: key];
        (!value.is_null()).then(|| msg_send![value, unsignedIntegerValue])
    }
}

fn interruption(note: *mut AnyObject) {
    /// `AVAudioSessionInterruptionTypeBegan`; 0 is its end.
    const BEGAN: usize = 1;
    /// `AVAudioSessionInterruptionReasonAppWasSuspended`: told when the app is back, of what is over.
    const SUSPENDED: usize = 1;
    let kind = number(note, c"AVAudioSessionInterruptionTypeKey");
    let reason = number(note, c"AVAudioSessionInterruptionReasonKey");
    logln!("audio: interruption type={kind:?} reason={reason:?}");
    // A game has nothing to press to go on, so it goes on whether or not iOS adds that it should.
    sound_calls::told(if kind == Some(BEGAN) && reason != Some(SUSPENDED) {
        Told::Interrupted
    } else {
        Told::Ended
    });
}

fn route(note: *mut AnyObject) {
    /// `AVAudioSessionRouteChangeReasonCategoryChange`: our own doing.
    const CATEGORY: usize = 3;
    let reason = number(note, c"AVAudioSessionRouteChangeReasonKey");
    logln!("audio: the output changed, reason={reason:?}");
    if reason != Some(CATEGORY) {
        sound_calls::told(Told::Route);
    }
}
