//! The question the start page asks instead of a start when too little room is really empty (`room::Short`): a square
//! panel over the page, on which nothing else can be pressed until it is answered.

use std::ffi::c_void;
use std::sync::atomic::{AtomicPtr, Ordering};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, ClassBuilder, Sel};
use objc2::{class, msg_send, sel};
use objc2_foundation::NSString;

use crate::room::Short;

/// The object whose class got [`add_methods`].
static TARGET: AtomicPtr<AnyObject> = AtomicPtr::new(std::ptr::null_mut());
/// The panel's view while it is asked, held by its superview. Main thread only.
static SHOWN: AtomicPtr<AnyObject> = AtomicPtr::new(std::ptr::null_mut());

/// The page's colours, as red, green, blue and what it covers.
const SHADE: [f64; 4] = [0.0, 0.0, 0.0, 0.8];
const PLUM: [f64; 4] = [0.078, 0.063, 0.086, 1.0];
const RAISED: [f64; 4] = [0.18, 0.15, 0.19, 1.0];
const BONE: [f64; 4] = [0.93, 0.91, 0.87, 1.0];

unsafe extern "C" {
    static _dispatch_main_q: c_void;
    fn dispatch_async_f(
        queue: *const c_void,
        context: *mut c_void,
        work: extern "C" fn(*mut c_void),
    );
}

/// # Safety
/// The class is under construction and has neither selector yet.
pub unsafe fn add_methods(class: &mut ClassBuilder) {
    // SAFETY: forwarded from the caller; both have an action's signature.
    unsafe {
        class.add_method(sel!(roomBack:), back as extern "C-unwind" fn(_, _, _));
        class.add_method(sel!(roomAnyway:), anyway as extern "C-unwind" fn(_, _, _));
    }
}

/// The buttons send their messages to `target`. Main thread, before the first question.
pub fn start(target: *mut AnyObject) {
    TARGET.store(target, Ordering::Release);
}

/// Asks. From any thread; returns at once.
pub fn show(short: Short) {
    let context = Box::into_raw(Box::new(short)).cast();
    // SAFETY: the main queue exists for the life of the process; the callback takes the box back.
    unsafe { dispatch_async_f(&raw const _dispatch_main_q, context, show_on_main) };
}

extern "C" fn show_on_main(context: *mut c_void) {
    // SAFETY: `show` made it, for this one call.
    let short = unsafe { Box::from_raw(context.cast::<Short>()) };
    let root = crate::app::root_view();
    if root.is_null() {
        return;
    }
    close();
    // SAFETY: UIKit on the main thread, with objects of the right classes.
    objc2::rc::autoreleasepool(|_| unsafe { build(&short, root) });
}

extern "C-unwind" fn back(_this: &AnyObject, _cmd: Sel, _sender: *mut AnyObject) {
    close();
}

extern "C-unwind" fn anyway(_this: &AnyObject, _cmd: Sel, _sender: *mut AnyObject) {
    close();
    crate::app::start_anyway();
}

/// Takes the panel away. Main thread.
fn close() {
    let shown = SHOWN.swap(std::ptr::null_mut(), Ordering::AcqRel);
    if !shown.is_null() {
        // SAFETY: its superview holds it until this message.
        let _: () = unsafe { msg_send![shown, removeFromSuperview] };
    }
}

unsafe fn color([r, g, b, a]: [f64; 4]) -> *mut AnyObject {
    // SAFETY: four CGFloats, as the method takes them.
    unsafe { msg_send![class!(UIColor), colorWithRed: r, green: g, blue: b, alpha: a] }
}

/// A view of `class` in `colour` that takes its place by constraints.
unsafe fn view(class: &objc2::runtime::AnyClass, colour: [f64; 4]) -> Retained<AnyObject> {
    // SAFETY: `class` is UIView or one of its subclasses.
    unsafe {
        let v: Retained<AnyObject> = msg_send![class, new];
        let _: () = msg_send![&v, setTranslatesAutoresizingMaskIntoConstraints: Bool::NO];
        let _: () = msg_send![&v, setBackgroundColor: color(colour)];
        v
    }
}

/// `inner` in `outer`, `inset` points from each of its edges.
unsafe fn fill(inner: &AnyObject, outer: &AnyObject, inset: f64) {
    // SAFETY: two views, `inner` below `outer`.
    unsafe {
        for (edge, by) in [
            (sel!(topAnchor), inset),
            (sel!(leadingAnchor), inset),
            (sel!(bottomAnchor), -inset),
            (sel!(trailingAnchor), -inset),
        ] {
            let ours: *mut AnyObject =
                objc2::runtime::MessageReceiver::send_message(inner, edge, ());
            let theirs: *mut AnyObject =
                objc2::runtime::MessageReceiver::send_message(outer, edge, ());
            let equal: *mut AnyObject =
                msg_send![ours, constraintEqualToAnchor: theirs, constant: by];
            let _: () = msg_send![equal, setActive: Bool::YES];
        }
    }
}

/// `size` points of `name`, or of the system's bold where the phone has no such font.
unsafe fn font(name: &str, size: f64) -> *mut AnyObject {
    // SAFETY: UIFont's constructors.
    unsafe {
        let font: *mut AnyObject =
            msg_send![class!(UIFont), fontWithName: &*NSString::from_str(name), size: size];
        if font.is_null() {
            msg_send![class!(UIFont), boldSystemFontOfSize: size]
        } else {
            font
        }
    }
}

unsafe fn label(text: &str, font: *mut AnyObject) -> Retained<AnyObject> {
    // SAFETY: a UILabel on the main thread.
    unsafe {
        let l = view(class!(UILabel), PLUM);
        let _: () = msg_send![&l, setNumberOfLines: 0isize];
        let _: () = msg_send![&l, setFont: font];
        let _: () = msg_send![&l, setTextColor: color(BONE)];
        let _: () = msg_send![&l, setText: &*NSString::from_str(text)];
        l
    }
}

/// A square button. `main`: the one the page advises.
unsafe fn button(title: &str, main: bool, action: Sel) -> Retained<AnyObject> {
    let (words, ground) = if main { (PLUM, BONE) } else { (BONE, RAISED) };
    // SAFETY: a UIButton of the custom kind (`new` makes one); state 0 is normal, event 1 << 6 a touch let go inside.
    unsafe {
        let b = view(class!(UIButton), ground);
        let _: () = msg_send![&b, setTitle: &*NSString::from_str(title), forState: 0usize];
        let _: () = msg_send![&b, setTitleColor: color(words), forState: 0usize];
        let l: *mut AnyObject = msg_send![&b, titleLabel];
        let _: () = msg_send![l, setFont: font("HelveticaNeue-CondensedBold", 19.0)];
        let target = TARGET.load(Ordering::Acquire);
        let _: () = msg_send![&b, addTarget: target, action: action, forControlEvents: 1usize << 6];
        let height: *mut AnyObject = msg_send![&b, heightAnchor];
        let tall: *mut AnyObject = msg_send![height, constraintEqualToConstant: 48.0f64];
        let _: () = msg_send![tall, setActive: Bool::YES];
        b
    }
}

/// `views` in a row or a column (`axis` 0 or 1) with `gap` points between them.
unsafe fn stack(views: &[Retained<AnyObject>], axis: isize, gap: f64) -> Retained<AnyObject> {
    // SAFETY: a UIStackView on the main thread; distribution 0 keeps the views' own sizes, 1 makes them equal.
    unsafe {
        let s = view(class!(UIStackView), PLUM);
        let _: () = msg_send![&s, setAxis: axis];
        let _: () = msg_send![&s, setDistribution: 1 - axis];
        let _: () = msg_send![&s, setSpacing: gap];
        for v in views {
            let _: () = msg_send![&s, addArrangedSubview: &**v];
        }
        s
    }
}

/// The page dimmed, on it a line's breadth of light round a dark panel: the title, what is the matter, two buttons.
unsafe fn build(short: &Short, root: *mut AnyObject) {
    // SAFETY: UIKit on the main thread; `root` is the page's view.
    unsafe {
        let small: *mut AnyObject = msg_send![class!(UIFont), systemFontOfSize: 15.0f64];
        let title = label(
            &Short::TITLE.to_uppercase(),
            font("HelveticaNeue-CondensedBold", 26.0),
        );
        let mut rows = vec![title];
        rows.extend(short.text().iter().map(|t| label(t, small)));
        let buttons = [
            button(Short::BACK, true, sel!(roomBack:)),
            button(Short::ANYWAY, false, sel!(roomAnyway:)),
        ];
        rows.push(stack(&buttons, 0, 12.0));
        let words = stack(&rows, 1, 12.0);

        let panel = view(class!(UIView), PLUM);
        let _: () = msg_send![&panel, addSubview: &*words];
        fill(&words, &panel, 20.0);
        let line = view(class!(UIView), BONE);
        let _: () = msg_send![&line, addSubview: &*panel];
        fill(&panel, &line, 1.0);
        let shade = view(class!(UIView), SHADE);
        let _: () = msg_send![&shade, addSubview: &*line];
        let _: () = msg_send![&shade, setAccessibilityViewIsModal: Bool::YES];
        let _: () = msg_send![root, addSubview: &*shade];
        fill(&shade, &*root, 0.0);

        // In the middle, 540 points wide or as wide as the phone is with a margin.
        let guide: *mut AnyObject = msg_send![&shade, safeAreaLayoutGuide];
        for (ours, theirs) in [
            (sel!(centerXAnchor), sel!(centerXAnchor)),
            (sel!(centerYAnchor), sel!(centerYAnchor)),
        ] {
            let a: *mut AnyObject = objc2::runtime::MessageReceiver::send_message(&*line, ours, ());
            let b: *mut AnyObject =
                objc2::runtime::MessageReceiver::send_message(guide, theirs, ());
            let equal: *mut AnyObject = msg_send![a, constraintEqualToAnchor: b];
            let _: () = msg_send![equal, setActive: Bool::YES];
        }
        let width: *mut AnyObject = msg_send![&line, widthAnchor];
        let room: *mut AnyObject = msg_send![guide, widthAnchor];
        let most: *mut AnyObject =
            msg_send![width, constraintLessThanOrEqualToAnchor: room, constant: -32.0f64];
        let _: () = msg_send![most, setActive: Bool::YES];
        let wide: *mut AnyObject = msg_send![width, constraintEqualToConstant: 540.0f64];
        // Below what is required (1000): it gives way where the phone is narrower.
        let _: () = msg_send![wide, setPriority: 750.0f32];
        let _: () = msg_send![wide, setActive: Bool::YES];
        SHOWN.store(Retained::as_ptr(&shade).cast_mut(), Ordering::Release);
    }
}
