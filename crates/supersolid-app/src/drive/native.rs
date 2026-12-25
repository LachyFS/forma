//! The Mac's side of a driven window: real events for GPUI's own view, and a
//! window that behaves as if it were in front while it is never shown.
use super::command::{Button, Modifiers, key_code};
use anyhow::{Context as _, Result, bail, ensure};
use gpui::Window;
use objc2::{
    class, ffi, msg_send,
    rc::Retained,
    runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Imp, Sel},
    sel,
};
use objc2_foundation::{NSNotFound, NSPoint, NSRange, NSRect, NSSize, NSString};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    cell::Cell,
    collections::HashMap,
    ffi::{CStr, c_void},
    ptr::NonNull,
};

/// Quartz's own event, which AppKit wraps. Only these carry a mouse button,
/// a trackpad's phases and the characters of the person's keyboard layout.
#[repr(C)]
struct QuartzEvent([u8; 0]);

// SAFETY: This is how the Objective-C runtime spells `CGEventRef`.
unsafe impl objc2::RefEncode for QuartzEvent {
    const ENCODING_REF: objc2::Encoding =
        objc2::Encoding::Pointer(&objc2::Encoding::Struct("__CGEvent", &[]));
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventCreate(source: *const c_void) -> *mut QuartzEvent;
    fn CGEventCreateMouseEvent(
        source: *const c_void,
        kind: u32,
        location: NSPoint,
        button: u32,
    ) -> *mut QuartzEvent;
    fn CGEventCreateKeyboardEvent(source: *const c_void, code: u16, down: bool)
    -> *mut QuartzEvent;
    fn CGEventCreateScrollWheelEvent2(
        source: *const c_void,
        units: u32,
        count: u32,
        vertical: i32,
        horizontal: i32,
        third: i32,
    ) -> *mut QuartzEvent;
    fn CGEventSetType(event: *mut QuartzEvent, kind: u32);
    fn CGEventSetFlags(event: *mut QuartzEvent, flags: u64);
    fn CGEventSetLocation(event: *mut QuartzEvent, location: NSPoint);
    fn CGEventSetIntegerValueField(event: *mut QuartzEvent, field: u32, value: i64);
    fn CGEventSetDoubleValueField(event: *mut QuartzEvent, field: u32, value: f64);
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(object: *const c_void);
}

unsafe extern "C" {
    fn dlsym(handle: *mut c_void, name: *const std::ffi::c_char) -> *mut c_void;
}

const LEFT_DOWN: u32 = 1;
const LEFT_UP: u32 = 2;
const RIGHT_DOWN: u32 = 3;
const RIGHT_UP: u32 = 4;
const MOVED: u32 = 5;
const LEFT_DRAGGED: u32 = 6;
const RIGHT_DRAGGED: u32 = 7;
const FLAGS_CHANGED: u32 = 12;
const OTHER_DOWN: u32 = 25;
const OTHER_UP: u32 = 26;
const OTHER_DRAGGED: u32 = 27;
const GESTURE: u32 = 29;

/// As AppKit numbers it, for an event that has come back from GPUI.
const KEY_DOWN: usize = 10;

const FIELD_CLICKS: u32 = 1;
const FIELD_WINDOW: u32 = 51;
const FIELD_SCROLL_PHASE: u32 = 99;
const FIELD_GESTURE_KIND: u32 = 110;
const FIELD_MAGNIFICATION: u32 = 113;
const FIELD_GESTURE_PHASE: u32 = 132;
const GESTURE_MAGNIFY: i64 = 8;

const FLAG_SHIFT: u64 = 1 << 17;
const FLAG_CONTROL: u64 = 1 << 18;
const FLAG_ALT: u64 = 1 << 19;
const FLAG_COMMAND: u64 = 1 << 20;
const FLAG_NUMERIC_PAD: u64 = 1 << 21;
const FLAG_FUNCTION: u64 = 1 << 23;

/// Where a gesture is: its first event, one in between or its last.
#[derive(Clone, Copy)]
pub(super) enum Phase {
    Began = 1,
    Changed = 2,
    Ended = 4,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Mouse {
    Moved,
    Dragged,
    Down,
    Up,
}

thread_local! {
    static DRIVEN: Cell<*mut AnyObject> = const { Cell::new(std::ptr::null_mut()) };
    static CURSOR: Cell<*mut AnyObject> = const { Cell::new(std::ptr::null_mut()) };
    static PASTEBOARD: Cell<*mut AnyObject> = const { Cell::new(std::ptr::null_mut()) };
    static INPUT: Cell<*mut AnyObject> = const { Cell::new(std::ptr::null_mut()) };
}

extern "C-unwind" fn always(_: &AnyObject, _: Sel) -> Bool {
    Bool::YES
}

extern "C-unwind" fn driven_window(_: &AnyObject, _: Sel) -> *mut AnyObject {
    DRIVEN.get()
}

extern "C-unwind" fn no_panel(_: &AnyObject, _: Sel) -> *mut AnyObject {
    std::ptr::null_mut()
}

extern "C-unwind" fn own_pasteboard(_: &AnyObject, _: Sel) -> *mut AnyObject {
    if PASTEBOARD.get().is_null() {
        // SAFETY: The named pasteboard is retained for the rest of the process.
        unsafe {
            let made: *mut AnyObject = msg_send![class!(NSPasteboard), pasteboardWithUniqueName];
            let _: *mut AnyObject = msg_send![made, retain];
            PASTEBOARD.set(made);
        }
    }
    PASTEBOARD.get()
}

extern "C-unwind" fn keep_cursor(_: &AnyObject, _: Sel, _: NSRect, cursor: *mut AnyObject) {
    CURSOR.set(cursor);
}

extern "C-unwind" fn driven_input(_: &AnyObject, _: Sel) -> *mut AnyObject {
    INPUT.get()
}

/// What the Mac's text input makes of a key for a plain Latin keyboard: it
/// hands characters over as text and every other key as a command.
extern "C-unwind" fn take_key(input: &AnyObject, _: Sel, event: *mut AnyObject) -> Bool {
    // SAFETY: AppKit's text input gets events only, a key event has
    // characters, and the client is GPUI's view, which implements both
    // methods. It looks at the key itself and not at the command's name.
    unsafe {
        let kind: usize = msg_send![event, type];
        if kind != KEY_DOWN {
            return Bool::NO;
        }
        let view: *mut AnyObject = msg_send![input, client];
        let characters: *mut NSString = msg_send![event, characters];
        let text = characters
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default();
        if is_text(&text) {
            let selection = NSRange::new(NSNotFound as usize, 0);
            let _: () = msg_send![view, insertText: characters, replacementRange: selection];
        } else {
            let _: () = msg_send![view, doCommandBySelector: sel!(noop:)];
        }
    }
    Bool::YES
}

/// AppKit gives keys such as the arrows and F1 characters of its own, from
/// U+F700 on.
fn is_text(characters: &str) -> bool {
    !characters.is_empty()
        && characters
            .chars()
            .all(|c| !c.is_control() && !('\u{f700}'..='\u{f8ff}').contains(&c))
}

/// Puts `method` in place of what `class` answers to `selector`.
///
/// # Safety
/// `method` has to be a method with the C signature `types` describes.
unsafe fn answer(class: &AnyClass, selector: Sel, method: Imp, types: &CStr) {
    // SAFETY: The class is registered; the caller vouches for the signature.
    unsafe {
        ffi::class_replaceMethod(
            std::ptr::from_ref(class).cast_mut(),
            selector,
            method,
            types.as_ptr(),
        );
    }
}

/// Keeps a driven app away from the person at this Mac: it gets a clipboard
/// of its own, and the file panels it would open never appear.
pub(super) fn keep_to_ourselves() {
    type Getter = extern "C-unwind" fn(&AnyObject, Sel) -> *mut AnyObject;
    // SAFETY: All three are class methods without arguments that return an
    // object, and so are the methods that answer for them.
    unsafe {
        let method = |method: Getter| std::mem::transmute::<Getter, Imp>(method);
        answer(
            class!(NSPasteboard).metaclass(),
            sel!(generalPasteboard),
            method(own_pasteboard),
            c"@@:",
        );
        for (class, selector) in [
            (class!(NSOpenPanel), sel!(openPanel)),
            (class!(NSSavePanel), sel!(savePanel)),
        ] {
            answer(class.metaclass(), selector, method(no_panel), c"@@:");
        }
    }
}

/// macOS keeps a clipboard for others until its maker says it is done.
pub(super) fn let_go() {
    let pasteboard = PASTEBOARD.replace(std::ptr::null_mut());
    if !pasteboard.is_null() {
        // SAFETY: Made by `own_pasteboard`, which is asked for a new one if
        // the clipboard is used again.
        unsafe {
            let _: () = msg_send![pasteboard, releaseGlobally];
        }
    }
}

/// GPUI's window and view, which live as long as the app does.
pub(super) struct Native {
    window: Retained<AnyObject>,
    view: Retained<AnyObject>,
    keyboard: HashMap<char, (u16, bool)>,
}

impl Native {
    /// Takes hold of the window and makes GPUI treat it as the active one,
    /// which AppKit is never asked to do.
    pub(super) fn new(window: &Window) -> Result<Self> {
        let RawWindowHandle::AppKit(handle) = HasWindowHandle::window_handle(window)
            .ok()
            .context("the window has no handle")?
            .as_raw()
        else {
            bail!("the window is not a Mac window");
        };
        // SAFETY: GPUI lends its live view on AppKit's main thread, and both
        // objects are retained here.
        let (native, view) = unsafe {
            let view = handle.ns_view.as_ptr().cast::<AnyObject>();
            let native: *mut AnyObject = msg_send![view, window];
            (
                Retained::retain(native).context("the view has no window")?,
                Retained::retain(view).context("the window has no view")?,
            )
        };
        Ok(Self {
            window: native,
            view,
            keyboard: read_keyboard(),
        })
    }

    /// GPUI draws an inactive window at 30 frames a second and shows no
    /// focus in it. The person's own window stays the active one for the Mac.
    pub(super) fn act_as_key_window(&self) {
        DRIVEN.set(Retained::as_ptr(&self.window).cast_mut());
        // SAFETY: The signatures match the types. GPUI's window class and
        // application class are its own, so no other window is affected.
        unsafe {
            answer(
                self.window.class(),
                sel!(isKeyWindow),
                std::mem::transmute::<extern "C-unwind" fn(&AnyObject, Sel) -> Bool, Imp>(always),
                c"B@:",
            );
            answer(
                self.view.class(),
                sel!(addCursorRect:cursor:),
                std::mem::transmute::<
                    extern "C-unwind" fn(&AnyObject, Sel, NSRect, *mut AnyObject),
                    Imp,
                >(keep_cursor),
                c"v@:{CGRect={CGPoint=dd}{CGSize=dd}}@",
            );
            let app = application();
            for selector in [sel!(keyWindow), sel!(mainWindow)] {
                answer(
                    app.class(),
                    selector,
                    std::mem::transmute::<
                        extern "C-unwind" fn(&AnyObject, Sel) -> *mut AnyObject,
                        Imp,
                    >(driven_window),
                    c"@@:",
                );
            }
            self.take_input();
            let nobody: *mut AnyObject = std::ptr::null_mut();
            let _: () = msg_send![&*self.window, windowDidBecomeKey: nobody];
        }
    }

    /// GPUI asks the Mac's text input about keys such as Escape and Delete.
    /// That one serves the application in front, takes them from any other
    /// and never gives them back, so ours answers instead.
    ///
    /// # Safety
    /// Only on the main thread, as for everything of AppKit's.
    unsafe fn take_input(&self) {
        let Some(mut class) =
            ClassBuilder::new(c"SupersolidDrivenInput", class!(NSTextInputContext))
        else {
            return;
        };
        // SAFETY: The signatures match the types, and the input stays alive
        // for the rest of the process.
        unsafe {
            class.add_method(
                sel!(handleEvent:),
                take_key as extern "C-unwind" fn(_, _, _) -> _,
            );
            let input: *mut AnyObject = msg_send![class.register(), alloc];
            let input: *mut AnyObject = msg_send![input, initWithClient: &*self.view];
            INPUT.set(input);
            answer(
                self.view.class(),
                sel!(inputContext),
                std::mem::transmute::<extern "C-unwind" fn(&AnyObject, Sel) -> *mut AnyObject, Imp>(
                    driven_input,
                ),
                c"@@:",
            );
        }
    }

    /// One refresh of the display: what the display link would have called.
    pub(super) fn refresh(&self) {
        objc2::rc::autoreleasepool(|_| {
            // SAFETY: The view implements this method for AppKit and ignores
            // the layer it is given.
            unsafe {
                let layer: *mut AnyObject = msg_send![&*self.view, layer];
                let _: () = msg_send![&*self.view, displayLayer: layer];
            }
        });
    }

    /// Width and height of the window's content in points.
    pub(super) fn size(&self) -> (f32, f32) {
        // SAFETY: The view is live.
        let bounds: NSRect = unsafe { msg_send![&*self.view, bounds] };
        (bounds.size.width as f32, bounds.size.height as f32)
    }

    pub(super) fn resize(&self, width: f32, height: f32) {
        let size = NSSize::new(f64::from(width), f64::from(height));
        // SAFETY: The window is live.
        unsafe {
            let _: () = msg_send![&*self.window, setContentSize: size];
        }
    }

    /// The window's point `at` as Quartz has it for an event without a
    /// window: such an event reports its place on the main screen, counted
    /// from the bottom, as its place in the window.
    fn on_screen(&self, at: (f32, f32)) -> NSPoint {
        // SAFETY: The first screen is the one the coordinates refer to, and a
        // missing one reads as a frame of zeros.
        let screen: NSRect = unsafe {
            let screens: *mut AnyObject = msg_send![class!(NSScreen), screens];
            let first: *mut AnyObject = msg_send![screens, firstObject];
            msg_send![first, frame]
        };
        NSPoint::new(
            f64::from(at.0),
            screen.size.height - f64::from(self.size().1 - at.1),
        )
    }

    fn send(&self, event: Quartz, method: impl FnOnce(&AnyObject, &AnyObject)) -> Result<()> {
        objc2::rc::autoreleasepool(|_| {
            let event = event.native()?;
            method(&self.view, &event);
            Ok(())
        })
    }

    pub(super) fn mouse(
        &self,
        what: Mouse,
        at: (f32, f32),
        button: Button,
        modifiers: Modifiers,
        clicks: u8,
    ) -> Result<()> {
        let kind = match (what, button) {
            (Mouse::Moved, _) => MOVED,
            (Mouse::Down, Button::Left) => LEFT_DOWN,
            (Mouse::Down, Button::Right) => RIGHT_DOWN,
            (Mouse::Down, Button::Middle) => OTHER_DOWN,
            (Mouse::Up, Button::Left) => LEFT_UP,
            (Mouse::Up, Button::Right) => RIGHT_UP,
            (Mouse::Up, Button::Middle) => OTHER_UP,
            (Mouse::Dragged, Button::Left) => LEFT_DRAGGED,
            (Mouse::Dragged, Button::Right) => RIGHT_DRAGGED,
            (Mouse::Dragged, Button::Middle) => OTHER_DRAGGED,
        };
        let number = match button {
            Button::Left => 0,
            Button::Right => 1,
            Button::Middle => 2,
        };
        // SAFETY: Creates an event nobody else knows of; nothing is posted.
        let event = Quartz::new(unsafe {
            CGEventCreateMouseEvent(std::ptr::null(), kind, self.on_screen(at), number)
        })?;
        event.whole(FIELD_CLICKS, i64::from(clicks));
        event.flags(flags(modifiers));
        self.send(event, |view, event| {
            // SAFETY: The view implements these methods for AppKit.
            unsafe {
                match (what, button) {
                    (Mouse::Moved, _) => msg_send![view, mouseMoved: event],
                    (Mouse::Down, Button::Left) => msg_send![view, mouseDown: event],
                    (Mouse::Down, Button::Right) => msg_send![view, rightMouseDown: event],
                    (Mouse::Down, Button::Middle) => msg_send![view, otherMouseDown: event],
                    (Mouse::Up, Button::Left) => msg_send![view, mouseUp: event],
                    (Mouse::Up, Button::Right) => msg_send![view, rightMouseUp: event],
                    (Mouse::Up, Button::Middle) => msg_send![view, otherMouseUp: event],
                    (Mouse::Dragged, Button::Left) => msg_send![view, mouseDragged: event],
                    (Mouse::Dragged, Button::Right) => msg_send![view, rightMouseDragged: event],
                    (Mouse::Dragged, Button::Middle) => msg_send![view, otherMouseDragged: event],
                }
            }
        })
    }

    /// Two fingers on a trackpad: `by` in points, with a phase.
    pub(super) fn scroll(
        &self,
        at: (f32, f32),
        by: (i32, i32),
        phase: Phase,
        modifiers: Modifiers,
    ) -> Result<()> {
        // SAFETY: As for the mouse. The first unit is the pixel.
        let event = Quartz::new(unsafe {
            CGEventCreateScrollWheelEvent2(std::ptr::null(), 0, 2, by.1, by.0, 0)
        })?;
        event.whole(FIELD_SCROLL_PHASE, phase as i64);
        self.wheel_event(event, at, modifiers)
    }

    /// One notch of a mouse wheel or more, away from the person if positive.
    pub(super) fn wheel(&self, at: (f32, f32), notches: i32, modifiers: Modifiers) -> Result<()> {
        // SAFETY: As for the mouse. The second unit is the line.
        let event = Quartz::new(unsafe {
            CGEventCreateScrollWheelEvent2(std::ptr::null(), 1, 2, notches, 0, 0)
        })?;
        self.wheel_event(event, at, modifiers)
    }

    fn wheel_event(&self, event: Quartz, at: (f32, f32), modifiers: Modifiers) -> Result<()> {
        // SAFETY: The event is ours.
        unsafe { CGEventSetLocation(event.0.as_ptr(), self.on_screen(at)) };
        event.flags(flags(modifiers));
        self.send(event, |view, event| {
            // SAFETY: The view implements this method for AppKit.
            unsafe { msg_send![view, scrollWheel: event] }
        })
    }

    /// A pinch on a trackpad. It goes through the application, where the app
    /// listens for it.
    pub(super) fn magnify(&self, at: (f32, f32), by: f64, phase: Phase) -> Result<()> {
        type SetPlace = unsafe extern "C" fn(*mut QuartzEvent, NSPoint);
        // SAFETY: As for the mouse.
        let event = Quartz::new(unsafe { CGEventCreate(std::ptr::null()) })?;
        // SAFETY: The symbol is looked up in what is loaded already.
        let place = unsafe { dlsym(DEFAULT, c"CGEventSetWindowLocation".as_ptr()) };
        ensure!(
            !place.is_null(),
            "this version of macOS does not let a script pinch; use wheel or scroll with cmd"
        );
        // SAFETY: The window is live, the function has had this signature in
        // every version of macOS that has it, and the event is ours.
        unsafe {
            let number: isize = msg_send![&*self.window, windowNumber];
            CGEventSetType(event.0.as_ptr(), GESTURE);
            event.whole(FIELD_WINDOW, number as i64);
            std::mem::transmute::<*mut c_void, SetPlace>(place)(
                event.0.as_ptr(),
                NSPoint::new(f64::from(at.0), f64::from(self.size().1 - at.1)),
            );
        }
        event.whole(FIELD_GESTURE_KIND, GESTURE_MAGNIFY);
        event.whole(FIELD_GESTURE_PHASE, phase as i64);
        // SAFETY: The event is ours.
        unsafe { CGEventSetDoubleValueField(event.0.as_ptr(), FIELD_MAGNIFICATION, by) };
        objc2::rc::autoreleasepool(|_| {
            let event = event.native()?;
            // SAFETY: The application takes any event.
            unsafe {
                let _: () = msg_send![application(), sendEvent: &*event];
            }
            Ok(())
        })
    }

    /// The modifier keys went down or up.
    pub(super) fn modifiers(&self, modifiers: Modifiers) -> Result<()> {
        // SAFETY: As for the mouse. 56 is the left shift key.
        let event = Quartz::new(unsafe { CGEventCreateKeyboardEvent(std::ptr::null(), 56, true) })?;
        // SAFETY: The event is ours.
        unsafe { CGEventSetType(event.0.as_ptr(), FLAGS_CHANGED) };
        event.flags(flags(modifiers));
        self.send(event, |view, event| {
            // SAFETY: The view implements this method for AppKit.
            unsafe { msg_send![view, flagsChanged: event] }
        })
    }

    /// The key that types `character` here, and whether it needs shift.
    pub(super) fn key_for(&self, character: char) -> Option<(u16, bool)> {
        self.keyboard.get(&character).copied()
    }

    /// The key and modifiers of a chord.
    pub(super) fn chord(&self, key: &str, modifiers: Modifiers) -> Result<(u16, Modifiers)> {
        if let Some(code) = key_code(key) {
            return Ok((code, modifiers));
        }
        let character = key.chars().next().context("the key is missing")?;
        let (code, shift) = self
            .key_for(character)
            .with_context(|| format!("no key of this Mac's keyboard types {character:?}"))?;
        Ok((
            code,
            Modifiers {
                shift: modifiers.shift || shift,
                ..modifiers
            },
        ))
    }

    /// Presses or releases a key as the application would hand it on: a chord
    /// with cmd or ctrl goes to the view as a shortcut, then to the menu bar,
    /// and then to the view as a key.
    pub(super) fn key(&self, code: u16, modifiers: Modifiers, down: bool) -> Result<()> {
        // SAFETY: As for the mouse.
        let event =
            Quartz::new(unsafe { CGEventCreateKeyboardEvent(std::ptr::null(), code, down) })?;
        let extra = match code {
            123..=126 => FLAG_FUNCTION | FLAG_NUMERIC_PAD,
            96..=122 => FLAG_FUNCTION,
            _ => 0,
        };
        event.flags(flags(modifiers) | extra);
        self.send(event, |view, event| {
            // SAFETY: The view and the menu implement these for AppKit.
            unsafe {
                if !down {
                    // AppKit keeps the release of a cmd chord to itself.
                    if !modifiers.command {
                        let _: () = msg_send![view, keyUp: event];
                    }
                    return;
                }
                if modifiers.command || modifiers.control || extra != 0 {
                    let handled: Bool = msg_send![view, performKeyEquivalent: event];
                    if handled.as_bool() {
                        return;
                    }
                    let menu: *mut AnyObject = msg_send![application(), mainMenu];
                    let handled: Bool = msg_send![menu, performKeyEquivalent: event];
                    if handled.as_bool() {
                        return;
                    }
                }
                let _: () = msg_send![view, keyDown: event];
            }
        })
    }

    /// The shape the pointer has now, in plain words.
    pub(super) fn cursor(&self) -> &'static str {
        // SAFETY: The view answers with its cursor through `keep_cursor`, and
        // the cursors compared are AppKit's shared ones.
        unsafe {
            let _: () = msg_send![&*self.view, resetCursorRects];
            let current = CURSOR.get();
            let shapes = [
                (sel!(arrowCursor), "arrow"),
                (sel!(pointingHandCursor), "hand"),
                (sel!(IBeamCursor), "text"),
                (sel!(crosshairCursor), "cross"),
                (sel!(openHandCursor), "open hand"),
                (sel!(closedHandCursor), "closed hand"),
                (sel!(resizeLeftRightCursor), "resize sideways"),
                (sel!(resizeUpDownCursor), "resize up and down"),
                (sel!(operationNotAllowedCursor), "not allowed"),
            ];
            for (selector, name) in shapes {
                let cursor: *mut AnyObject = msg_send![class!(NSCursor), performSelector: selector];
                if cursor == current {
                    return name;
                }
            }
        }
        "other"
    }

    /// The menu bar as lines such as `File > Save as…  (cmd-shift-s)`.
    pub(super) fn menus(&self) -> Vec<MenuEntry> {
        let mut entries = Vec::new();
        // SAFETY: Only reads the application's own menus.
        unsafe {
            let bar: *mut AnyObject = msg_send![application(), mainMenu];
            each_item(bar, |_, _, top| {
                let menu: *mut AnyObject = msg_send![top, submenu];
                let title = text_of(msg_send![menu, title]);
                let _: () = if menu.is_null() {
                } else {
                    msg_send![menu, update]
                };
                each_item(menu, |menu, index, item| {
                    let separator: Bool = msg_send![item, isSeparatorItem];
                    let hidden: Bool = msg_send![item, isHidden];
                    if separator.as_bool() || hidden.as_bool() {
                        return;
                    }
                    let enabled: Bool = msg_send![item, isEnabled];
                    entries.push(MenuEntry {
                        menu: title.clone(),
                        name: text_of(msg_send![item, title]),
                        enabled: enabled.as_bool(),
                        shortcut: shortcut(
                            &text_of(msg_send![item, keyEquivalent]),
                            msg_send![item, keyEquivalentModifierMask],
                        ),
                        place: (menu, index),
                    });
                });
            });
        }
        entries
    }

    /// Chooses an item of the menu bar.
    pub(super) fn choose(&self, entry: &MenuEntry) {
        // SAFETY: The menu lives as long as the menu bar, which GPUI sets once.
        unsafe {
            let _: () = msg_send![entry.place.0, performActionForItemAtIndex: entry.place.1];
        }
    }
}

/// An item of the menu bar.
pub(super) struct MenuEntry {
    pub menu: String,
    pub name: String,
    pub enabled: bool,
    pub shortcut: Option<String>,
    place: (*mut AnyObject, isize),
}

/// # Safety
/// `menu` is an `NSMenu` or null, on the main thread.
unsafe fn each_item(
    menu: *mut AnyObject,
    mut item: impl FnMut(*mut AnyObject, isize, *mut AnyObject),
) {
    if menu.is_null() {
        return;
    }
    // SAFETY: The caller vouches for the menu.
    unsafe {
        let count: isize = msg_send![menu, numberOfItems];
        for index in 0..count {
            let entry: *mut AnyObject = msg_send![menu, itemAtIndex: index];
            item(menu, index, entry);
        }
    }
}

fn shortcut(key: &str, mask: usize) -> Option<String> {
    let key = match key.chars().next()? {
        '\u{8}' => "backspace".into(),
        '\u{7f}' => "delete".into(),
        '\r' => "enter".into(),
        '\u{1b}' => "escape".into(),
        ' ' => "space".into(),
        other => other.to_lowercase().to_string(),
    };
    let mask = mask as u64;
    let names = [
        (FLAG_CONTROL, "ctrl-"),
        (FLAG_ALT, "alt-"),
        (FLAG_SHIFT, "shift-"),
        (FLAG_COMMAND, "cmd-"),
    ];
    Some(
        names
            .iter()
            .filter(|(flag, _)| mask & flag != 0)
            .map(|(_, name)| *name)
            .chain([key.as_str()])
            .collect(),
    )
}

/// # Safety
/// `text` is an `NSString` or null.
unsafe fn text_of(text: *mut AnyObject) -> String {
    // SAFETY: The caller vouches for the type.
    unsafe { text.cast::<NSString>().as_ref() }
        .map(ToString::to_string)
        .unwrap_or_default()
}

/// `RTLD_DEFAULT` on macOS.
const DEFAULT: *mut c_void = -2_isize as *mut c_void;

fn application() -> &'static AnyObject {
    // SAFETY: The shared application lives as long as the process.
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        &*app
    }
}

fn flags(modifiers: Modifiers) -> u64 {
    [
        (modifiers.shift, FLAG_SHIFT),
        (modifiers.control, FLAG_CONTROL),
        (modifiers.alt, FLAG_ALT),
        (modifiers.command, FLAG_COMMAND),
    ]
    .iter()
    .filter(|(held, _)| *held)
    .fold(0, |all, (_, flag)| all | flag)
}

/// Which key types which character here, alone or with shift.
fn read_keyboard() -> HashMap<char, (u16, bool)> {
    let mut keyboard = HashMap::new();
    for shift in [false, true] {
        for code in 0..50 {
            objc2::rc::autoreleasepool(|_| {
                // SAFETY: As for the mouse.
                let event = Quartz::new(unsafe {
                    CGEventCreateKeyboardEvent(std::ptr::null(), code, true)
                });
                let Ok(event) = event else { return };
                event.flags(if shift { FLAG_SHIFT } else { 0 });
                let Ok(native) = event.native() else { return };
                // SAFETY: A key event has characters.
                let typed = unsafe { text_of(msg_send![&*native, characters]) };
                let mut characters = typed.chars();
                if let (Some(character), None) = (characters.next(), characters.next())
                    && !character.is_control()
                {
                    keyboard.entry(character).or_insert((code, shift));
                }
            });
        }
    }
    keyboard
}

/// An event of our own, released when dropped.
struct Quartz(NonNull<QuartzEvent>);

impl Quartz {
    fn new(event: *mut QuartzEvent) -> Result<Self> {
        NonNull::new(event).map(Self).context("macOS made no event")
    }

    fn whole(&self, field: u32, value: i64) {
        // SAFETY: The event is ours.
        unsafe { CGEventSetIntegerValueField(self.0.as_ptr(), field, value) };
    }

    fn flags(&self, flags: u64) {
        // SAFETY: The event is ours.
        unsafe { CGEventSetFlags(self.0.as_ptr(), flags) };
    }

    fn native(&self) -> Result<Retained<AnyObject>> {
        // SAFETY: AppKit keeps what it needs of the event.
        unsafe {
            let event: *mut AnyObject =
                msg_send![class!(NSEvent), eventWithCGEvent: self.0.as_ptr()];
            Retained::retain(event).context("macOS did not take the event")
        }
    }
}

impl Drop for Quartz {
    fn drop(&mut self) {
        // SAFETY: Created with one reference, given back here.
        unsafe { CFRelease(self.0.as_ptr().cast()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Escape and Delete never arrived while they were taken for text.
    #[test]
    fn keys_without_a_character_are_commands() {
        assert!(is_text("a") && is_text("é") && is_text(" "));
        for key in ["", "\u{1b}", "\u{7f}", "\r", "\t", "\u{f700}", "\u{f728}"] {
            assert!(!is_text(key), "{key:?}");
        }
    }
}
