// Modified by Longbridge for gpui-fast.
//! Pointer input around popups shown beyond a window.
//!
//! An event on a popup's view goes to its window's own input, moved to the
//! window's coordinates ([`forward`]).
//!
//! A panel takes pointer input only where the popup can be hit; elsewhere
//! (a shadow, the room kept around what it draws) it ignores the mouse, so a
//! press there reaches whatever is below it, in this application or
//! another. Which it does follows the pointer ([`update_pass_through`]):
//! while popups are shown, event monitors watch it move in this
//! application and in others. It does not change while a button is held, so
//! a press and its release go to the same window.
//!
//! The window's own tracking loses the pointer as it goes onto a popup that
//! takes it: the exit it hears then is not one from its content
//! ([`swallows`]). It hears nothing more until the pointer is back where it
//! tracks it, which a strip along the window's edges, kept by AppKit for
//! resizing, is not; nor does a panel letting the pointer through. Until
//! then the window is told where the pointer is, over its content, and once
//! that it left, over neither its content nor a popup that takes it
//! ([`follow_pointer`]).
//!
//! The same monitors see presses GPUI cannot see — on the window's title
//! bar, on another window or application, the application deactivating —
//! and hand the window `PopupFrame::outside_press`, so that what closes on a
//! press outside it does ([`press_beyond`]). AppKit reports such a press
//! more than once (a global monitor and the application resigning active),
//! so the popups hear of it once, until the window or the application sees
//! a press again.

use std::{cell::RefCell, ptr};

use block2::RcBlock;
use gpui::{
    Modifiers, MouseExitEvent, MouseMoveEvent, Pixels, PlatformInput, Point, PopupFrame, point,
};
use objc2::{
    class, msg_send,
    rc::Retained,
    runtime::{AnyObject, Sel},
};
use objc2_app_kit::NSEventType;
use objc2_foundation::{NSPoint, NSRect, NSUInteger};

use crate::{
    events::platform_input_from_native,
    fast::anchored_popup::{Observer, observe, press_reaches_gpui},
    window::{MacWindowState, get_window_state},
};

use super::{HOSTS, Panel, panel_of};

thread_local! {
    static MONITORS: RefCell<Option<Monitors>> = const { RefCell::new(None) };
}

/// Left, right and other mouse button presses.
const DOWN_MASK: NSUInteger = (1 << 1) | (1 << 3) | (1 << 25);
/// Their releases.
const UP_MASK: NSUInteger = (1 << 2) | (1 << 4) | (1 << 26);
/// Moves, and drags with each button.
const MOVE_MASK: NSUInteger = (1 << 5) | (1 << 6) | (1 << 7) | (1 << 27);

/// The monitors watching the pointer while popups are shown.
struct Monitors {
    local: Retained<AnyObject>,
    global: Option<Retained<AnyObject>>,
    _resign_active: Observer,
    _become_active: Observer,
}

impl Drop for Monitors {
    fn drop(&mut self) {
        unsafe {
            let _: () = msg_send![class!(NSEvent), removeMonitor: &*self.local];
            if let Some(global) = &self.global {
                let _: () = msg_send![class!(NSEvent), removeMonitor: &**global];
            }
        }
    }
}

/// Starts watching, if not already: a popup is shown.
pub(super) fn start() {
    if MONITORS.with_borrow(Option::is_some) {
        return;
    }
    unsafe {
        let local = RcBlock::new(|event: *mut AnyObject| -> *mut AnyObject {
            if is_press(event) {
                pressed(event);
            } else {
                update_pass_through();
            }
            event
        });
        let local: Retained<AnyObject> = msg_send![
            class!(NSEvent),
            addLocalMonitorForEventsMatchingMask: DOWN_MASK | UP_MASK | MOVE_MASK,
            handler: &*local
        ];
        let global = RcBlock::new(|event: *mut AnyObject| {
            if is_press(event) {
                press_beyond_all();
            }
            update_pass_through();
        });
        let global: Option<Retained<AnyObject>> = msg_send![
            class!(NSEvent),
            addGlobalMonitorForEventsMatchingMask: DOWN_MASK | UP_MASK | MOVE_MASK,
            handler: &*global
        ];
        let resign_active = observe(
            "NSApplicationDidResignActiveNotification",
            ptr::null_mut(),
            press_beyond_all,
        );
        let become_active = observe(
            "NSApplicationDidBecomeActiveNotification",
            ptr::null_mut(),
            || {
                HOSTS.with_borrow_mut(|hosts| {
                    for host in hosts.values_mut() {
                        host.armed = !host.shown.is_empty();
                    }
                })
            },
        );
        MONITORS.set(Some(Monitors {
            local,
            global,
            _resign_active: resign_active,
            _become_active: become_active,
        }));
    }
}

/// Stops watching: no popup is shown. On a later turn, as this can run in
/// a monitor's own handler.
pub(super) fn stop() {
    let Some(monitors) = MONITORS.take() else {
        return;
    };
    let executor =
        HOSTS.with_borrow(|hosts| hosts.values().next().map(|host| host.executor.clone()));
    match executor {
        Some(executor) => executor.spawn(async move { drop(monitors) }).detach(),
        None => drop(monitors),
    }
}

unsafe fn is_press(event: *mut AnyObject) -> bool {
    let kind: NSEventType = unsafe { msg_send![event, type] };
    matches!(
        kind,
        NSEventType::LeftMouseDown | NSEventType::RightMouseDown | NSEventType::OtherMouseDown
    )
}

/// A press in this application: beyond each window showing popups, unless
/// it is on one of that window's popups or reaches its GPUI content, which
/// dispatches it itself.
fn pressed(event: *mut AnyObject) {
    let window: *mut AnyObject = unsafe { msg_send![event, window] };
    let reaches_gpui = unsafe { press_reaches_gpui(event) };
    let beyond: Vec<usize> = HOSTS.with_borrow_mut(|hosts| {
        hosts
            .values_mut()
            .filter(|host| !host.shown.is_empty())
            .filter_map(|host| {
                let on_popup = host
                    .shown
                    .values()
                    .any(|panel| Retained::as_ptr(&panel.panel).cast_mut() == window);
                if on_popup || (window == host.parent && reaches_gpui) {
                    // The window sees this press: the popups hear of the
                    // next one it does not.
                    host.armed = true;
                    None
                } else {
                    Some(host.parent as usize)
                }
            })
            .collect()
    });
    for parent in beyond {
        press_beyond(parent as *mut AnyObject);
    }
}

fn press_beyond_all() {
    let parents: Vec<usize> = HOSTS.with_borrow(|hosts| {
        hosts
            .values()
            .filter(|host| !host.shown.is_empty())
            .map(|host| host.parent as usize)
            .collect()
    });
    for parent in parents {
        press_beyond(parent as *mut AnyObject);
    }
}

/// Window `parent`'s popups hear of a press beyond everything the window
/// shows, unless they already have: on a later turn, as this runs inside
/// AppKit's event delivery.
pub(super) fn press_beyond(parent: *mut AnyObject) {
    let executor = HOSTS.with_borrow_mut(|hosts| {
        let host = hosts.get_mut(&(parent as usize))?;
        if !host.armed || host.shown.is_empty() {
            return None;
        }
        host.armed = false;
        Some(host.executor.clone())
    });
    let Some(executor) = executor else {
        return;
    };
    let parent = parent as usize;
    executor
        .spawn(async move {
            let shown = HOSTS.with_borrow(|hosts| {
                hosts
                    .get(&parent)
                    .is_some_and(|host| !host.shown.is_empty())
            });
            if shown {
                unsafe { dispatch(parent as *mut AnyObject, PopupFrame::outside_press()) };
            }
        })
        .detach();
}

/// Has each panel take the pointer where its popup can be hit and let it
/// through elsewhere, as the pointer is now; a panel that starts taking it
/// tells its window where the pointer is, as the panel's own tracking only
/// does on the next move.
pub(super) fn update_pass_through() {
    let buttons: NSUInteger = unsafe { msg_send![class!(NSEvent), pressedMouseButtons] };
    if buttons != 0 {
        return;
    }
    let parents: Vec<usize> = HOSTS.with_borrow(|hosts| {
        hosts
            .values()
            .filter(|host| !host.shown.is_empty() && !host.hidden)
            .map(|host| host.parent as usize)
            .collect()
    });
    for parent in parents {
        let window = parent as *mut AnyObject;
        let (position, _) = unsafe { pointer(window) };
        let switched: Vec<(Retained<AnyObject>, bool)> = HOSTS.with_borrow_mut(|hosts| {
            let Some(host) = hosts.get_mut(&parent) else {
                return Vec::new();
            };
            host.shown
                .values_mut()
                .filter_map(|panel| {
                    let takes = takes_pointer(panel, position);
                    (panel.ignores_mouse == takes).then(|| {
                        panel.ignores_mouse = !takes;
                        (panel.panel.clone(), takes)
                    })
                })
                .collect()
        });
        let mut entered = false;
        for (panel, takes) in switched {
            unsafe {
                let _: () = msg_send![&*panel, setIgnoresMouseEvents: !takes];
            }
            entered |= takes;
        }
        if entered {
            move_later(window, position);
        }
        follow_pointer(window);
    }
}

/// Where the pointer is in window `parent`'s view, and whether on it.
unsafe fn pointer(parent: *mut AnyObject) -> (Point<Pixels>, bool) {
    let view = unsafe { get_window_state(&*parent).lock().native_view.as_ptr() };
    unsafe { pointer_on(parent, view) }
}

/// [`pointer`], with the window's view `view`: for when the window's state
/// is locked.
unsafe fn pointer_on(parent: *mut AnyObject, view: *mut AnyObject) -> (Point<Pixels>, bool) {
    unsafe {
        let at: NSPoint = msg_send![class!(NSEvent), mouseLocation];
        let bounds: NSRect = msg_send![view, bounds];
        let in_window: NSRect =
            msg_send![view, convertRect: bounds, toView: ptr::null_mut::<AnyObject>()];
        let on_screen: NSRect = msg_send![parent, convertRectToScreen: in_window];
        let x = at.x - on_screen.origin.x;
        let y = on_screen.origin.y + on_screen.size.height - at.y;
        let on_view = x >= 0. && y >= 0. && x < bounds.size.width && y < bounds.size.height;
        (point(Pixels::from(x), Pixels::from(y)), on_view)
    }
}

/// Whether `panel` takes the pointer at `position`, in its window's
/// coordinates: over what can be hit in its popup.
fn takes_pointer(panel: &Panel, position: Point<Pixels>) -> bool {
    panel.frame.contains(&position)
        && panel
            .input_regions
            .iter()
            .any(|region| region.contains(&position))
}

/// Whether the pointer, at `position`, is on a popup of window `parent`
/// that takes it.
fn on_popups(parent: *mut AnyObject, position: Point<Pixels>) -> bool {
    HOSTS.with_borrow(|hosts| {
        hosts.get(&(parent as usize)).is_some_and(|host| {
            !host.hidden
                && host
                    .shown
                    .values()
                    .any(|panel| takes_pointer(panel, position))
        })
    })
}

/// Follows the pointer for window `parent` while its own tracking lost it to
/// a popup: from a popup that takes it, the window is told on a later turn
/// where the pointer is as it moves over the window's content, and once that
/// it left as it goes to neither that nor such a popup.
pub(super) fn follow_pointer(parent: *mut AnyObject) {
    let buttons: NSUInteger = unsafe { msg_send![class!(NSEvent), pressedMouseButtons] };
    if buttons != 0 {
        return;
    }
    let (position, on_content) = unsafe { pointer(parent) };
    let on_popup = on_popups(parent, position);
    let tell = HOSTS.with_borrow_mut(|hosts| {
        let host = hosts.get_mut(&(parent as usize))?;
        if on_popup {
            host.untracked = true;
            return None;
        }
        if !host.untracked {
            return None;
        }
        host.untracked = on_content;
        Some(on_content)
    });
    match tell {
        Some(true) => move_later(parent, position),
        Some(false) => exit_later(parent, position),
        None => {}
    }
}

/// Tells window `parent` the pointer left it, at `position`, on a later turn.
fn exit_later(parent: *mut AnyObject, position: Point<Pixels>) {
    let executor = HOSTS.with_borrow(|hosts| {
        hosts
            .get(&(parent as usize))
            .map(|host| host.executor.clone())
    });
    let Some(executor) = executor else {
        return;
    };
    let parent = parent as usize;
    executor
        .spawn(async move {
            let window = parent as *mut AnyObject;
            let back_on_popup =
                HOSTS.with_borrow(|hosts| hosts.get(&parent).is_none_or(|host| host.untracked));
            if !back_on_popup && !unsafe { pointer(window) }.1 {
                let input = PlatformInput::MouseExited(MouseExitEvent {
                    position,
                    pressed_button: None,
                    modifiers: Modifiers::default(),
                });
                unsafe { dispatch(window, input) };
            }
        })
        .detach();
}

/// Tells window `parent` the pointer is at `position`, on a later turn.
fn move_later(parent: *mut AnyObject, position: Point<Pixels>) {
    let executor = HOSTS.with_borrow(|hosts| {
        hosts
            .get(&(parent as usize))
            .map(|host| host.executor.clone())
    });
    let Some(executor) = executor else {
        return;
    };
    let parent = parent as usize;
    executor
        .spawn(async move {
            if HOSTS.with_borrow(|hosts| hosts.contains_key(&parent)) {
                let input = PlatformInput::MouseMove(MouseMoveEvent {
                    position,
                    pressed_button: None,
                    modifiers: Modifiers::default(),
                });
                unsafe { dispatch(parent as *mut AnyObject, input) };
            }
        })
        .detach();
}

/// An event on a popup's view: the window's own input, at the same point of
/// the window.
pub(super) extern "C" fn forward(this: &AnyObject, _: Sel, native_event: *mut AnyObject) {
    let view = this as *const AnyObject as *mut AnyObject;
    let Some((parent, frame, ignores_mouse)) = panel_of(view) else {
        return;
    };
    // A panel letting the pointer through takes no input, though its
    // tracking area still hands its view moves.
    if ignores_mouse {
        return;
    }
    unsafe {
        let kind: NSEventType = msg_send![native_event, type];
        // Back over the window, or over another of its popups: their own
        // tracking reports where the pointer is.
        if kind == NSEventType::MouseExited && pointer_over_window_or_popups(parent) {
            return;
        }
        let Some(mut input) = platform_input_from_native(native_event, Some(frame.size.height))
        else {
            return;
        };
        if kind == NSEventType::MouseExited {
            // Told now: not again as the panel lets the pointer through.
            HOSTS.with_borrow_mut(|hosts| {
                if let Some(host) = hosts.get_mut(&(parent as usize)) {
                    host.untracked = false;
                }
            });
        }
        move_input(&mut input, frame.origin);
        dispatch(parent, input);
    }
}

fn move_input(input: &mut PlatformInput, by: Point<Pixels>) {
    let position = match input {
        PlatformInput::MouseDown(event) => &mut event.position,
        PlatformInput::MouseUp(event) => &mut event.position,
        PlatformInput::MousePressure(event) => &mut event.position,
        PlatformInput::MouseMove(event) => &mut event.position,
        PlatformInput::MouseExited(event) => &mut event.position,
        PlatformInput::Scroll(event) => &mut event.position,
        PlatformInput::Pinch(event) => &mut event.position,
        _ => return,
    };
    *position = *position + by;
}

/// Hands `input` to window `parent`'s input callback.
unsafe fn dispatch(parent: *mut AnyObject, input: PlatformInput) {
    let state = unsafe { get_window_state(&*parent) };
    let callback = state.lock().event_callback.take();
    if let Some(mut callback) = callback {
        callback(input);
        state.lock().event_callback = Some(callback);
    }
}

fn contains(frame: NSRect, at: NSPoint) -> bool {
    at.x >= frame.origin.x
        && at.y >= frame.origin.y
        && at.x < frame.origin.x + frame.size.width
        && at.y < frame.origin.y + frame.size.height
}

unsafe fn pointer_over_window_or_popups(parent: *mut AnyObject) -> bool {
    unsafe {
        let at: NSPoint = msg_send![class!(NSEvent), mouseLocation];
        let frame: NSRect = msg_send![parent, frame];
        contains(frame, at) || on_popups(parent, pointer(parent).0)
    }
}

/// `native_event_observed`'s hook, for each event on a window's view:
/// whether to drop it. Its own exit as the pointer goes onto a popup that
/// takes it, as it is now, is not an exit from its content: its tracking
/// lost the pointer to the popup. An exit let through tells it the pointer
/// left, and any other event off the popups that its tracking has it.
pub(crate) fn swallows(state: &MacWindowState, event: *mut AnyObject) -> bool {
    let parent = state.native_window;
    if !HOSTS.with_borrow(|hosts| {
        hosts
            .get(&(parent as usize))
            .is_some_and(|host| !host.shown.is_empty())
    }) {
        return false;
    }
    let (exit, position) = unsafe {
        let kind: NSEventType = msg_send![event, type];
        let view = state.native_view.as_ptr();
        (kind == NSEventType::MouseExited, pointer_on(parent, view).0)
    };
    let on_popup = on_popups(parent, position);
    let swallowed = exit && on_popup;
    HOSTS.with_borrow_mut(|hosts| {
        if let Some(host) = hosts.get_mut(&(parent as usize)) {
            host.untracked = if exit {
                swallowed
            } else {
                host.untracked && on_popup
            };
        }
    });
    swallowed
}
