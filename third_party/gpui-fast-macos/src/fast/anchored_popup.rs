// Modified by Longbridge for gpui-fast.
//! `WindowKind::AnchoredPopup` on AppKit.
//!
//! A popup is a borderless, non-activating, transparent `NSPanel` made a child
//! window of its parent, so AppKit moves it with the parent and keeps it
//! ordered above it. Its frame comes from the anchor rectangle, anchor,
//! gravity and offset, flipped, slid or shrunk to stay inside the visible
//! part of the screen the parent is shown on ([`placement`]). It is placed
//! again whenever the parent is resized, moved or changes screen, and when the
//! popup itself is resized.
//!
//! The panel is one of two subclasses of `GPUIPanel`:
//!
//! - a passive popup (`grab: false`: tooltips, a combobox's list) never
//!   becomes key or main, so its parent keeps the keyboard and stays active;
//! - a grabbing popup (`grab: true`: menus) becomes key when shown, so keys
//!   reach it, and gives the keyboard back to a grabbing parent popup when it
//!   closes, so nested menus unwind in order.
//!
//! As `PopupOptions::grab` documents, a grabbing popup is dismissed only by
//! input its application cannot see: a mouse press in another application,
//! the application losing focus, or a press on a part of one of its windows
//! that GPUI does not draw, such as a native title bar. A press on GPUI
//! content reaches the application as usual, which decides whether to close.
//!
//! A popup closes with its parent, so the popups nested in it close too.
//!
//! The window server draws the popup's shadow from the alpha of its content,
//! so the content needs no transparent margin, which would take clicks meant
//! for whatever is below it. The shadow is recomputed after a frame of a new
//! size is drawn.

#[path = "anchored_popup_placement.rs"]
pub(crate) mod placement;

use std::{cell::RefCell, ptr, sync::OnceLock};

use anyhow::{Result, anyhow};
use block2::RcBlock;
use gpui::{
    AnyWindowHandle, Bounds, ForegroundExecutor, Pixels, Size, WindowKind, popup::PopupOptions,
    size,
};
use gpui_util::collections::FxHashMap;
use objc2::{
    class, msg_send,
    rc::Retained,
    runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel},
    sel,
};
use objc2_app_kit::{NSWindowOrderingMode, NSWindowStyleMask};
use objc2_foundation::{NSInteger, NSPoint, NSRect, NSSize, NSString, NSUInteger};

use crate::window::{MacWindow, MacWindowState, PANEL_CLASS, get_window_state, is_gpui_window};
use placement::{ScreenArea, place, popup_area};

/// What [`prepare`] hands to [`attach`] while `MacWindow::open` runs.
pub(crate) struct PopupRequest {
    options: PopupOptions,
    show: bool,
}

/// Takes the popup options out of a window request, and keeps
/// `MacWindow::open` from showing or focusing the panel before it has been
/// placed. Returns the `focus` and `show` to open the window with.
pub(crate) fn prepare(
    kind: &WindowKind,
    focus: bool,
    show: bool,
) -> (bool, bool, Option<PopupRequest>) {
    let WindowKind::AnchoredPopup(options) = kind else {
        return (focus, show, None);
    };
    let request = PopupRequest {
        options: options.clone(),
        show,
    };
    (false, false, Some(request))
}

/// Allocates the panel `MacWindow::open` initializes for a popup: of the
/// passive or grabbing popup class, and borderless.
///
/// # Safety
///
/// Must be called on the main thread; the result must be initialized.
pub(crate) unsafe fn alloc_panel(
    options: &PopupOptions,
    style_mask: &mut NSWindowStyleMask,
) -> *mut AnyObject {
    *style_mask = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
    unsafe { msg_send![popup_class(options.grab), alloc] }
}

/// Turns the panel `MacWindow::open` created into a popup of its parent:
/// places it, makes it a child window of the parent and shows it.
pub(crate) fn attach(window: MacWindow, request: Option<PopupRequest>) -> Result<MacWindow> {
    let Some(request) = request else {
        return Ok(window);
    };
    let options = request.options;
    let (panel, executor) = {
        let state = window.0.lock();
        (state.native_window, state.foreground_executor.clone())
    };
    unsafe {
        let parent = find_native_window(options.parent)
            .ok_or_else(|| anyhow!("popup parent window not found"))?;

        let _: () = msg_send![panel, setHasShadow: Bool::YES];
        let _: () = msg_send![panel, setOpaque: Bool::NO];
        let _: () = msg_send![panel, setHidesOnDeactivate: Bool::NO];
        let _: () = msg_send![panel, setAcceptsMouseMovedEvents: Bool::YES];
        let parent_level: NSInteger = msg_send![parent, level];
        let _: () = msg_send![panel, setLevel: parent_level];

        let frame: NSRect = msg_send![panel, frame];
        let grab = options.grab;
        POPUPS.with_borrow_mut(|popups| {
            popups.insert(
                panel as usize,
                Popup {
                    parent,
                    options,
                    size: size(px_f64(frame.size.width), px_f64(frame.size.height)),
                    placing: false,
                    shadow_size: None,
                    observers: Vec::new(),
                    grab: None,
                },
            )
        });
        place_panel(panel);

        if request.show {
            // Adding the child window shows it right above the parent; a
            // passive popup is not ordered to the front as well, which would
            // bring the parent in front of the application's other windows.
            let _: () =
                msg_send![parent, addChildWindow: panel, ordered: NSWindowOrderingMode::Above];
            if grab {
                let _: () = msg_send![panel, makeKeyAndOrderFront: ptr::null_mut::<AnyObject>()];
            }
        }

        let observers = observe_windows(panel, parent, &executor);
        let grab = grab.then(|| start_grab(panel, executor));
        POPUPS.with_borrow_mut(|popups| {
            if let Some(popup) = popups.get_mut(&(panel as usize)) {
                popup.observers = observers;
                popup.grab = grab;
            }
        });
    }
    Ok(window)
}

/// Called after a window draws a frame: recomputes a popup's shadow once a
/// frame of a new size is on screen, as the window server takes the shadow's
/// shape from the content.
pub(crate) fn drawn(state: &MacWindowState) {
    let native_window = state.native_window;
    let changed = POPUPS.with_borrow_mut(|popups| {
        let popup = popups.get_mut(&(native_window as usize))?;
        let content = unsafe { content_size(native_window) };
        (popup.shadow_size != Some(content)).then(|| popup.shadow_size = Some(content))
    });
    if changed.is_some()
        && let Some(panel) = unsafe { Retained::retain(native_window) }
    {
        state
            .foreground_executor
            .spawn(async move {
                let _: () = unsafe { msg_send![&*panel, invalidateShadow] };
            })
            .detach();
    }
}

/// `PlatformWindow::set_input_region`, which on macOS supports only `None`
/// (the whole window receives input) and an empty region (no pointer input
/// at all: every event passes through, as a tooltip wants).
///
/// The window server cannot let events through part of a window, so a
/// non-empty region is treated as the whole window: the window receives
/// input everywhere, outside the region too.
pub(crate) fn set_input_region(window: &MacWindow, region: Option<&[Bounds<Pixels>]>) {
    let native_window = window.0.lock().native_window;
    let ignores = region.is_some_and(|region| region.is_empty());
    unsafe {
        let _: () = msg_send![native_window, setIgnoresMouseEvents: Bool::new(ignores)];
    }
}

struct Popup {
    /// Null once the parent has started closing: it may be freed before this
    /// popup's own close runs.
    parent: *mut AnyObject,
    options: PopupOptions,
    /// The size asked for, which a resize adjustment may have shrunk on screen.
    size: Size<Pixels>,
    /// Set while the popup's own frame is being changed here.
    placing: bool,
    shadow_size: Option<Size<Pixels>>,
    observers: Vec<Observer>,
    grab: Option<Grab>,
}

thread_local! {
    static POPUPS: RefCell<FxHashMap<usize, Popup>> = RefCell::default();
}

fn px_f64(value: f64) -> Pixels {
    gpui::px(value as f32)
}

unsafe fn content_size(window: *mut AnyObject) -> Size<Pixels> {
    unsafe {
        let content_view: *mut AnyObject = msg_send![window, contentView];
        let frame: NSRect = msg_send![content_view, frame];
        size(px_f64(frame.size.width), px_f64(frame.size.height))
    }
}

/// Places a popup for its parent's current frame and its own requested size.
unsafe fn place_panel(panel: *mut AnyObject) {
    let Some((parent, options, popup_size)) = POPUPS.with_borrow(|popups| {
        let popup = popups.get(&(panel as usize))?;
        Some((popup.parent, popup.options.clone(), popup.size))
    }) else {
        return;
    };
    if parent.is_null() {
        return;
    }
    unsafe {
        let anchor = parent_rect_in_screen(parent, options.anchor_rect);
        let (screens, parent_screen) = screen_areas(parent);
        let Some(area) = popup_area(&screens, parent_screen, anchor) else {
            return;
        };
        let frame = place(
            anchor,
            popup_size,
            options.anchor,
            options.gravity,
            options.offset,
            options.constraint_adjustment,
            area,
        );
        log::debug!("anchored popup: anchor {anchor:?} in {area:?} placed at {frame:?}");
        let current: NSRect = msg_send![panel, frame];
        let target = to_cocoa(frame);
        if current == target {
            return;
        }
        set_placing(panel, true);
        let _: () = msg_send![panel, setFrame: target, display: Bool::NO];
        set_placing(panel, false);
    }
}

fn set_placing(panel: *mut AnyObject, placing: bool) {
    POPUPS.with_borrow_mut(|popups| {
        if let Some(popup) = popups.get_mut(&(panel as usize)) {
            popup.placing = placing;
        }
    });
}

/// The popup was resized by its window (not by placement): keep the new size
/// as the requested one and place it again.
unsafe fn popup_resized(panel: *mut AnyObject) {
    let resized = POPUPS.with_borrow_mut(|popups| {
        let popup = popups.get_mut(&(panel as usize))?;
        if popup.placing {
            return None;
        }
        popup.size = unsafe { content_size(panel) };
        Some(())
    });
    if resized.is_some() {
        unsafe { place_panel(panel) };
    }
}

/// A notification observer, removed when dropped.
pub(crate) struct Observer(Retained<AnyObject>);

impl Drop for Observer {
    fn drop(&mut self) {
        unsafe {
            let center: *mut AnyObject = msg_send![class!(NSNotificationCenter), defaultCenter];
            let _: () = msg_send![center, removeObserver: &*self.0];
        }
    }
}

pub(crate) unsafe fn observe(
    name: &str,
    object: *mut AnyObject,
    handler: impl Fn() + 'static,
) -> Observer {
    unsafe {
        let block = RcBlock::new(move |_notification: *mut AnyObject| handler());
        let center: *mut AnyObject = msg_send![class!(NSNotificationCenter), defaultCenter];
        let name = NSString::from_str(name);
        let observer: Retained<AnyObject> = msg_send![
            center,
            addObserverForName: &*name,
            object: object,
            queue: ptr::null_mut::<AnyObject>(),
            usingBlock: &*block
        ];
        Observer(observer)
    }
}

/// Closes the popup on a later turn of the main loop: closing runs GPUI's
/// close callback, which must not run inside AppKit's notification or event
/// delivery while the app may be borrowed.
fn close_later(panel: &Retained<AnyObject>, executor: &ForegroundExecutor) {
    let panel = panel.clone();
    executor
        .spawn(async move {
            let _: () = unsafe { msg_send![&*panel, close] };
        })
        .detach();
}

unsafe fn observe_windows(
    panel: *mut AnyObject,
    parent: *mut AnyObject,
    executor: &ForegroundExecutor,
) -> Vec<Observer> {
    unsafe {
        let retained = Retained::retain(panel).expect("popup panel");
        let place_again = move || place_panel(panel);
        let mut observers = vec![{
            let executor = executor.clone();
            let retained = retained.clone();
            observe("NSWindowWillCloseNotification", parent, move || {
                POPUPS.with_borrow_mut(|popups| {
                    if let Some(popup) = popups.get_mut(&(panel as usize)) {
                        popup.parent = ptr::null_mut();
                    }
                });
                close_later(&retained, &executor)
            })
        }];
        for name in [
            "NSWindowDidResizeNotification",
            "NSWindowDidMoveNotification",
            "NSWindowDidChangeScreenNotification",
        ] {
            observers.push(observe(name, parent, place_again));
        }
        observers.push(observe("NSWindowDidResizeNotification", panel, move || {
            popup_resized(panel)
        }));
        drop(retained);
        observers
    }
}

/// The event monitors that close a grabbing popup on input the app cannot
/// see. Removed when dropped.
struct Grab {
    local_monitor: Retained<AnyObject>,
    global_monitor: Option<Retained<AnyObject>>,
    _resign_observer: Observer,
}

impl Drop for Grab {
    fn drop(&mut self) {
        unsafe {
            let _: () = msg_send![class!(NSEvent), removeMonitor: &*self.local_monitor];
            if let Some(monitor) = &self.global_monitor {
                let _: () = msg_send![class!(NSEvent), removeMonitor: &**monitor];
            }
        }
    }
}

/// Left, right and other mouse button presses.
const MOUSE_DOWN_MASK: NSUInteger = (1 << 1) | (1 << 3) | (1 << 25);

unsafe fn start_grab(panel: *mut AnyObject, executor: ForegroundExecutor) -> Grab {
    unsafe {
        let retained = Retained::retain(panel).expect("popup panel");

        let local_monitor: Retained<AnyObject> = {
            let retained = retained.clone();
            let executor = executor.clone();
            let handler = RcBlock::new(move |event: *mut AnyObject| -> *mut AnyObject {
                if !press_reaches_gpui(event) {
                    close_later(&retained, &executor);
                }
                event
            });
            msg_send![
                class!(NSEvent),
                addLocalMonitorForEventsMatchingMask: MOUSE_DOWN_MASK,
                handler: &*handler
            ]
        };

        let global_monitor: Option<Retained<AnyObject>> = {
            let retained = retained.clone();
            let executor = executor.clone();
            let handler =
                RcBlock::new(move |_event: *mut AnyObject| close_later(&retained, &executor));
            msg_send![
                class!(NSEvent),
                addGlobalMonitorForEventsMatchingMask: MOUSE_DOWN_MASK,
                handler: &*handler
            ]
        };

        let resign_observer = observe(
            "NSApplicationDidResignActiveNotification",
            ptr::null_mut(),
            move || close_later(&retained, &executor),
        );

        Grab {
            local_monitor,
            global_monitor,
            _resign_observer: resign_observer,
        }
    }
}

/// Whether a mouse press in this application lands on content GPUI draws,
/// and so reaches GPUI, rather than on a part of a window it does not draw
/// (a native title bar, its buttons) or on a window that is not GPUI's.
pub(crate) unsafe fn press_reaches_gpui(event: *mut AnyObject) -> bool {
    unsafe {
        let window: *mut AnyObject = msg_send![event, window];
        if window.is_null() || !is_gpui_window(window) {
            return false;
        }
        let gpui_view = get_window_state(&*window).lock().native_view.as_ptr();
        let content_view: *mut AnyObject = msg_send![window, contentView];
        let frame_view: *mut AnyObject = msg_send![content_view, superview];
        let root = if frame_view.is_null() {
            content_view
        } else {
            frame_view
        };
        let location: NSPoint = msg_send![event, locationInWindow];
        let hit: *mut AnyObject = msg_send![root, hitTest: location];
        if hit.is_null() {
            return false;
        }
        let reaches: Bool = msg_send![hit, isDescendantOf: gpui_view];
        reaches.as_bool()
    }
}

unsafe fn find_native_window(handle: AnyWindowHandle) -> Option<*mut AnyObject> {
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let windows: *mut AnyObject = msg_send![app, windows];
        let count: NSUInteger = msg_send![windows, count];
        (0..count).find_map(|index| {
            let window: *mut AnyObject = msg_send![windows, objectAtIndex: index];
            (is_gpui_window(window) && get_window_state(&*window).lock().handle == handle)
                .then_some(window)
        })
    }
}

/// The popup panel class for a grabbing or a passive popup.
fn popup_class(grab: bool) -> &'static AnyClass {
    static CLASSES: OnceLock<(usize, usize)> = OnceLock::new();
    let (grabbing, passive) = *CLASSES.get_or_init(|| unsafe {
        let panel_class = &*PANEL_CLASS;
        let build = |name: &std::ffi::CStr, can_become_key: bool| {
            let mut decl = ClassBuilder::new(name, panel_class).unwrap();
            if can_become_key {
                decl.add_method(sel!(canBecomeKeyWindow), yes as extern "C" fn(_, _) -> _);
            } else {
                decl.add_method(sel!(canBecomeKeyWindow), no as extern "C" fn(_, _) -> _);
            }
            decl.add_method(sel!(canBecomeMainWindow), no as extern "C" fn(_, _) -> _);
            decl.add_method(sel!(close), close_popup as extern "C" fn(_, _));
            decl.register() as *const AnyClass as usize
        };
        (
            build(c"GPUIGrabbingPopupPanel", true),
            build(c"GPUIPassivePopupPanel", false),
        )
    });
    unsafe { &*((if grab { grabbing } else { passive }) as *const AnyClass) }
}

fn is_grabbing_popup(window: *mut AnyObject) -> bool {
    !window.is_null() && unsafe { msg_send![window, isKindOfClass: popup_class(true)] }
}

extern "C" fn yes(_: &AnyObject, _: Sel) -> Bool {
    Bool::YES
}

extern "C" fn no(_: &AnyObject, _: Sel) -> Bool {
    Bool::NO
}

extern "C" fn close_popup(this: &AnyObject, _: Sel) {
    let this_ptr = this as *const AnyObject as *mut AnyObject;
    // Dropping the popup's state removes its observers and monitors.
    let popup = POPUPS.with_borrow_mut(|popups| popups.remove(&(this_ptr as usize)));
    let was_key: bool = unsafe { msg_send![this, isKeyWindow] };
    unsafe {
        let parent: *mut AnyObject = msg_send![this, parentWindow];
        if !parent.is_null() {
            let _: () = msg_send![parent, removeChildWindow: this];
        }
        let _: () = msg_send![super(this, &*PANEL_CLASS), close];

        // A grabbing popup nested in another hands the keyboard back to it.
        if let Some(popup) = popup {
            let parent = popup.parent;
            if was_key && is_grabbing_popup(parent) && msg_send![parent, isVisible] {
                let _: () = msg_send![parent, makeKeyWindow];
            }
        }
    }
}

/// A rectangle in the parent's GPUI coordinates, in screen coordinates with
/// y growing downwards (Cocoa's y negated).
pub(crate) unsafe fn parent_rect_in_screen(
    parent: *mut AnyObject,
    rect: Bounds<Pixels>,
) -> Bounds<Pixels> {
    unsafe {
        let view = get_window_state(&*parent).lock().native_view.as_ptr();
        let view_bounds: NSRect = msg_send![view, bounds];
        let in_window: NSRect =
            msg_send![view, convertRect: view_bounds, toView: ptr::null_mut::<AnyObject>()];
        let on_screen: NSRect = msg_send![parent, convertRectToScreen: in_window];
        let view_top_left = from_cocoa(on_screen).origin;
        Bounds::new(view_top_left + rect.origin, rect.size)
    }
}

/// Every screen's area, and which of them shows `window`.
pub(crate) unsafe fn screen_areas(window: *mut AnyObject) -> (Vec<ScreenArea>, Option<usize>) {
    unsafe {
        let window_screen: *mut AnyObject = msg_send![window, screen];
        let screens: *mut AnyObject = msg_send![class!(NSScreen), screens];
        let count: NSUInteger = msg_send![screens, count];
        let mut window_screen_index = None;
        let areas = (0..count)
            .map(|index| {
                let screen: *mut AnyObject = msg_send![screens, objectAtIndex: index];
                if screen == window_screen {
                    window_screen_index = Some(index);
                }
                let frame: NSRect = msg_send![screen, frame];
                let visible: NSRect = msg_send![screen, visibleFrame];
                ScreenArea {
                    frame: from_cocoa(frame),
                    visible: from_cocoa(visible),
                }
            })
            .collect();
        (areas, window_screen_index)
    }
}

fn from_cocoa(rect: NSRect) -> Bounds<Pixels> {
    Bounds::new(
        gpui::point(
            px_f64(rect.origin.x),
            px_f64(-(rect.origin.y + rect.size.height)),
        ),
        size(px_f64(rect.size.width), px_f64(rect.size.height)),
    )
}

pub(crate) fn to_cocoa(bounds: Bounds<Pixels>) -> NSRect {
    let x = f64::from(bounds.origin.x.as_f32());
    let top = f64::from(bounds.origin.y.as_f32());
    let width = f64::from(bounds.size.width.as_f32());
    let height = f64::from(bounds.size.height.as_f32());
    NSRect::new(NSPoint::new(x, -(top + height)), NSSize::new(width, height))
}
