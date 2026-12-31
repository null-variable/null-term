//! Has macOS ask the app before it quits from the Dock or for a logout, which GPUI does not.

use gpui::App;
use objc2::{
    class, ffi, msg_send,
    rc::Retained,
    runtime::{AnyClass, AnyObject, Imp, Sel},
    sel,
};
use std::cell::RefCell;

/// `NSTerminateCancel` and `NSTerminateNow`.
const CANCEL: usize = 0;
const NOW: usize = 1;
const QUIT_EVENT: u32 = u32::from_be_bytes(*b"quit");
/// Only there if the whole session ends, as for a logout or restart.
const QUIT_REASON: u32 = u32::from_be_bytes(*b"why?");

type Handler = Box<dyn Fn(bool) -> bool>;

thread_local! {
    static HANDLER: RefCell<Option<Handler>> = const { RefCell::new(None) };
}

/// Call before the app runs, as macOS looks only once for what the delegate can do.
pub fn listen() {
    let Some(delegate) = AnyClass::get(c"GPUIApplicationDelegate") else {
        eprintln!("quitting from the Dock does not ask: GPUI has another delegate");
        return;
    };
    let answer: extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject) -> usize = should_terminate;
    // SAFETY: the types are those of `applicationShouldTerminate:`, which returns an `NSUInteger`.
    // The class lives as long as the program.
    let is_added = unsafe {
        let answer = std::mem::transmute::<
            extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject) -> usize,
            Imp,
        >(answer);
        let class = std::ptr::from_ref(delegate).cast_mut();
        let name = sel!(applicationShouldTerminate:);
        ffi::class_addMethod(class, name, answer, c"Q@:@".as_ptr())
    };
    if !is_added.as_bool() {
        eprintln!("quitting from the Dock does not ask: GPUI answers by itself");
    }
}

/// `quits` gets whether the whole session ends. If it returns false, the app goes on.
pub fn handle(cx: &App, quits: impl Fn(bool, &mut App) -> bool + 'static) {
    let cx = cx.to_async();
    let handler = move |ends_session| cx.update(|cx| quits(ends_session, cx));
    HANDLER.set(Some(Box::new(handler)));
}

extern "C-unwind" fn should_terminate(_: &AnyObject, _: Sel, _: *mut AnyObject) -> usize {
    // The app has asked already when it quits by itself.
    let Some(ends_session) = asked_by_system() else {
        return NOW;
    };
    let quits = HANDLER.with_borrow(|handler| {
        let handler = handler.as_ref();
        handler.is_none_or(|handler| handler(ends_session))
    });
    if quits { NOW } else { CANCEL }
}

/// Whether the whole session ends, or `None` if macOS did not ask.
fn asked_by_system() -> Option<bool> {
    // SAFETY: the types are those of `NSAppleEventManager` and `NSAppleEventDescriptor`.
    unsafe {
        let manager: Retained<AnyObject> =
            msg_send![class!(NSAppleEventManager), sharedAppleEventManager];
        let event: Option<Retained<AnyObject>> = msg_send![&manager, currentAppleEvent];
        let event = event?;
        let id: u32 = msg_send![&event, eventID];
        if id != QUIT_EVENT {
            return None;
        }
        let reason: Option<Retained<AnyObject>> =
            msg_send![&event, attributeDescriptorForKeyword: QUIT_REASON];
        Some(reason.is_some())
    }
}
