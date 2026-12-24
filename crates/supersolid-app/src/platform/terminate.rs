//! Quits that macOS starts: the Dock's Quit, logging out, shutting down.
//!
//! They send `terminate:` to the application. AppKit then asks its delegate
//! `applicationShouldTerminate:`, and GPUI's delegate does not answer, which
//! means yes: the process ends at once, unsaved work and all. This adds the
//! answer to GPUI's delegate class.
use objc2::ffi::class_addMethod;
use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use objc2::sel;
use std::cell::RefCell;

/// `NSApplicationTerminateReply`.
const CANCEL: usize = 0;
const NOW: usize = 1;

type Ask = Box<dyn FnMut() -> bool>;

thread_local! {
    static ASK: RefCell<Option<Ask>> = const { RefCell::new(None) };
}

extern "C-unwind" fn should_terminate(_: &AnyObject, _: Sel, _: *mut AnyObject) -> usize {
    let may_quit = ASK.with(|ask| {
        // While a question is being put, it stands: do not ask twice.
        let mut ask = ask.try_borrow_mut().ok()?;
        Some(ask.as_mut().is_none_or(|ask| ask()))
    });
    if may_quit == Some(true) { NOW } else { CANCEL }
}

/// Answer for GPUI's application delegate. Runs before the application, so
/// the method is there when AppKit first looks at the delegate.
pub(crate) fn install() {
    let Some(class) = AnyClass::get(c"GPUIApplicationDelegate") else {
        return;
    };
    let method: extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject) -> usize = should_terminate;
    // SAFETY: the class is registered and stays so, and the method has the
    // signature its type encoding gives: an NSUInteger from self, the
    // selector and one object.
    unsafe {
        class_addMethod(
            std::ptr::from_ref(class).cast_mut(),
            sel!(applicationShouldTerminate:),
            std::mem::transmute::<
                extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject) -> usize,
                Imp,
            >(method),
            c"Q@:@".as_ptr(),
        );
    }
}

/// Call `ask` before macOS ends the app. It returns whether that may happen
/// now. When not, it has asked the user, and the app quits by itself later.
pub(crate) fn before_quit(ask: impl FnMut() -> bool + 'static) {
    ASK.with(|slot| *slot.borrow_mut() = Some(Box::new(ask)));
}

#[cfg(test)]
mod tests {
    use super::{before_quit, install};
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2::{msg_send, sel};
    use std::cell::Cell;
    use std::rc::Rc;

    #[test]
    fn quitting_from_the_dock_asks_first() {
        // Links GPUI's platform, which registers the class at load.
        std::hint::black_box(gpui_platform::application as fn() -> gpui::Application);
        let class = AnyClass::get(c"GPUIApplicationDelegate").expect("GPUI renamed its delegate");
        assert!(
            !class.responds_to(sel!(applicationShouldTerminate:)),
            "GPUI answers now: use its hook instead"
        );
        install();
        // SAFETY: an NSResponder subclass, created and released here.
        let delegate: Retained<AnyObject> = unsafe { msg_send![class, new] };
        let nobody: *mut AnyObject = std::ptr::null_mut();
        // SAFETY: the method was just added with this signature.
        let reply =
            || -> usize { unsafe { msg_send![&*delegate, applicationShouldTerminate: nobody] } };
        assert_eq!(reply(), 1, "an app without a window may quit");
        let clean = Rc::new(Cell::new(false));
        let asked = clean.clone();
        before_quit(move || asked.get());
        assert_eq!(reply(), 0, "quit over unsaved work");
        clean.set(true);
        assert_eq!(reply(), 1);
    }
}
