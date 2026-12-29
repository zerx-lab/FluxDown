// Modified by Longbridge for gpui-fast.
//! Popups shown beyond a window (`gpui::PlatformPopupHost`) on AppKit.
//!
//! Each popup a window shows beyond itself is a borderless, non-activating,
//! clear `NSPanel`, a child window of the window (or of the popup it was
//! opened from, so it stays above it), whose content view hosts a
//! `CAMetalLayer` drawn by a renderer sharing the window renderer's device
//! and sprite atlas. The window server draws no shadow: GPUI draws it.
//!
//! The panel never becomes key, so the window keeps the keyboard, and it is
//! not an accessibility element: the popup's nodes are in the window's tree,
//! and an accessibility hit test on the panel goes to the window's view.
//! Pointer input on the panel goes to the window's own input, moved to
//! window coordinates ([`input`]); elsewhere on it the panel lets the
//! pointer through to whatever is below.
//!
//! A popup's room is the visible frame of the screen containing the point
//! it is attached at, else of the window's screen ([`room`]); with displays
//! having separate Spaces, always the window's screen, the only one that
//! shows it.
//!
//! A window keeps up to [`POOL_SIZE`] hidden panels for its next popups.
//! Its panels close with it, and hide while it is miniaturized or not
//! visible.

mod input;
mod room;

use std::{cell::RefCell, ptr, rc::Rc, sync::OnceLock};

use gpui::{Bounds, DevicePixels, ForegroundExecutor, Pixels, Point, PopupFrame, Scene, Size};
use gpui_util::collections::FxHashMap;
use objc2::{
    class, msg_send,
    rc::Retained,
    runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel},
    sel,
};
use objc2_app_kit::{NSWindowOrderingMode, NSWindowStyleMask};
use objc2_foundation::{NSInteger, NSPoint, NSRect, NSSize, NSUInteger};
use parking_lot::Mutex;

use crate::{
    fast::anchored_popup::{Observer, observe, parent_rect_in_screen, screen_areas, to_cocoa},
    renderer,
    window::{MacWindow, MacWindowState, get_window_state},
};

pub(crate) use input::swallows;

/// How many hidden panels a window keeps for its next popups.
const POOL_SIZE: usize = 2;

thread_local! {
    /// The popups of each window showing or having shown any, by its
    /// `NSWindow`.
    static HOSTS: RefCell<FxHashMap<usize, Host>> = RefCell::default();
    /// The screens as each window's popups see them, as last asked of
    /// AppKit, until the window moves, resizes or changes screen, or the
    /// screens change. Kept apart from [`HOSTS`], as AppKit tells of those
    /// changes at any time.
    static SCREENS: RefCell<FxHashMap<usize, room::Screens>> = RefCell::default();
}

/// What one window shows beyond itself.
struct Host {
    parent: *mut AnyObject,
    executor: ForegroundExecutor,
    shown: FxHashMap<u64, Panel>,
    /// Hidden panels for the next popups. A panel draws with its window's
    /// sprite atlas, so it serves no other window.
    pool: Vec<Panel>,
    /// Whether the popups have yet to hear of a press the window cannot see
    /// ([`input`]): set when one is shown and when the window or the
    /// application sees a press again, so that the several ways AppKit
    /// reports one press reach them once.
    armed: bool,
    /// Whether the window is miniaturized or not visible, and its popups
    /// with it.
    hidden: bool,
    /// Whether the window's own tracking lost the pointer to a popup that
    /// takes it and has not had it since: until then the window is told
    /// where the pointer is ([`input`]).
    untracked: bool,
    _observers: Vec<Observer>,
}

/// A popup's panel and what draws it.
struct Panel {
    panel: Retained<AnyObject>,
    view: *mut AnyObject,
    renderer: renderer::Renderer,
    /// Its frame in its window's coordinates.
    frame: Bounds<Pixels>,
    /// The popup it was opened from.
    parent_popup: Option<u64>,
    /// The window it is a child window of, null while it is not shown.
    attached_to: *mut AnyObject,
    /// Where it takes pointer input, in its window's coordinates.
    input_regions: Vec<Bounds<Pixels>>,
    ignores_mouse: bool,
    /// The scale its drawable was last sized for.
    scale: f32,
}

impl gpui::PlatformPopupHost for MacWindow {
    fn popup_room(&self, at: Point<Pixels>) -> Option<Bounds<Pixels>> {
        let (parent, executor) = {
            let state = self.0.lock();
            (state.native_window, state.foreground_executor.clone())
        };
        let key = parent as usize;
        if let Some(room) =
            SCREENS.with_borrow(|screens| screens.get(&key).map(|screens| screens.room_at(at)))
        {
            return room;
        }
        ensure_host(parent, executor);
        let screens = unsafe { screens_now(parent) };
        let room = screens.room_at(at);
        SCREENS.with_borrow_mut(|all| all.insert(key, screens));
        room
    }

    fn present_popup(&self, popup: &PopupFrame, scene: &Scene) {
        let (parent, scale, executor) = {
            let state = self.0.lock();
            (
                state.native_window,
                state.scale_factor(),
                state.foreground_executor.clone(),
            )
        };
        ensure_host(parent, executor);
        let taken = HOSTS.with_borrow_mut(|hosts| {
            let host = hosts.get_mut(&(parent as usize))?;
            let panel = host.shown.remove(&popup.id()).or_else(|| host.pool.pop());
            let attach_to = popup
                .parent()
                .and_then(|parent| host.shown.get(&parent))
                .map_or(parent, |panel| Retained::as_ptr(&panel.panel).cast_mut());
            Some((panel, attach_to, host.hidden))
        });
        let Some((panel, attach_to, hidden)) = taken else {
            return;
        };
        let Some(mut panel) = panel.or_else(|| unsafe { create_panel(&self.0) }) else {
            return;
        };
        let newly_shown = panel.attached_to.is_null();
        let frame = popup.bounds();
        // Only what changed is set again: a popup scrolled or animated in
        // place is drawn every frame.
        let resized = panel.frame.size != frame.size || panel.scale != scale;
        let moved_or_resized = panel.frame != frame || resized;
        unsafe {
            if panel.frame != frame || newly_shown {
                let screen = parent_rect_in_screen(parent, frame);
                let _: () = msg_send![&*panel.panel, setFrame: to_cocoa(screen), display: Bool::NO];
                panel.frame = frame;
            }
            if resized || newly_shown {
                panel.renderer.update_drawable_size(Size {
                    width: DevicePixels((frame.size.width.as_f32() * scale).round() as i32),
                    height: DevicePixels((frame.size.height.as_f32() * scale).round() as i32),
                });
                let layer = panel.renderer.layer_ptr().cast::<AnyObject>();
                let _: () = msg_send![layer, setContentsScale: scale as f64];
                panel.scale = scale;
            }
            panel.renderer.draw(scene);
            panel.parent_popup = popup.parent();
            if panel.attached_to != attach_to {
                detach(&mut panel);
                if !hidden {
                    attach(&mut panel, parent, attach_to);
                } else {
                    panel.attached_to = attach_to;
                }
            }
        }
        let regions_changed = panel.input_regions != popup.input_regions();
        if regions_changed {
            panel.input_regions = popup.input_regions().to_vec();
        }
        HOSTS.with_borrow_mut(|hosts| {
            if let Some(host) = hosts.get_mut(&(parent as usize)) {
                host.armed |= newly_shown;
                host.shown.insert(popup.id(), panel);
            }
        });
        input::start();
        // The pointer's own moves keep this up to date otherwise.
        if newly_shown || moved_or_resized || regions_changed {
            input::update_pass_through();
        }
    }

    fn hide_popup(&self, popup: u64) {
        let parent = self.0.lock().native_window;
        let Some(mut panel) = HOSTS.with_borrow_mut(|hosts| {
            hosts
                .get_mut(&(parent as usize))
                .and_then(|host| host.shown.remove(&popup))
        }) else {
            return;
        };
        unsafe { detach(&mut panel) };
        panel.input_regions.clear();
        let closed = HOSTS.with_borrow_mut(|hosts| {
            let host = hosts.get_mut(&(parent as usize))?;
            if host.shown.is_empty() {
                host.armed = false;
            }
            if host.pool.len() < POOL_SIZE {
                host.pool.push(panel);
                None
            } else {
                Some(panel)
            }
        });
        if let Some(panel) = closed {
            unsafe { close(panel) };
        }
        input::follow_pointer(parent);
        if !any_shown() {
            input::stop();
        }
    }
}

/// The screens as window `parent`'s popups see them now.
unsafe fn screens_now(parent: *mut AnyObject) -> room::Screens {
    unsafe {
        let view_origin = parent_rect_in_screen(parent, Bounds::default()).origin;
        let (areas, shown_on) = screen_areas(parent);
        let separate_spaces: Bool = msg_send![class!(NSScreen), screensHaveSeparateSpaces];
        room::Screens {
            areas,
            shown_on,
            separate_spaces: separate_spaces.as_bool(),
            view_origin,
        }
    }
}

/// Starts keeping window `parent`'s popups, if not yet.
fn ensure_host(parent: *mut AnyObject, executor: ForegroundExecutor) {
    if !HOSTS.with_borrow(|hosts| hosts.contains_key(&(parent as usize))) {
        let host = unsafe { new_host(parent, executor) };
        HOSTS.with_borrow_mut(|hosts| hosts.insert(parent as usize, host));
    }
}

fn any_shown() -> bool {
    HOSTS.with_borrow(|hosts| hosts.values().any(|host| !host.shown.is_empty()))
}

/// Makes `panel` a child window of `attach_to`, above it, at the level of
/// window `parent`.
///
/// Adding the child window shows it right above `attach_to`; ordering it to
/// the front as well would bring its whole window group, window `parent`
/// included, in front of the application's other windows.
unsafe fn attach(panel: &mut Panel, parent: *mut AnyObject, attach_to: *mut AnyObject) {
    unsafe {
        let level: NSInteger = msg_send![parent, level];
        let _: () = msg_send![&*panel.panel, setLevel: level];
        let _: () = msg_send![
            attach_to,
            addChildWindow: &*panel.panel,
            ordered: NSWindowOrderingMode::Above
        ];
    }
    panel.attached_to = attach_to;
}

/// Takes `panel` off the screen and off the window it is a child of.
unsafe fn detach(panel: &mut Panel) {
    if panel.attached_to.is_null() {
        return;
    }
    unsafe {
        let parent: *mut AnyObject = msg_send![&*panel.panel, parentWindow];
        if !parent.is_null() {
            let _: () = msg_send![parent, removeChildWindow: &*panel.panel];
        }
        let _: () = msg_send![&*panel.panel, orderOut: ptr::null_mut::<AnyObject>()];
    }
    panel.attached_to = ptr::null_mut();
}

unsafe fn close(mut panel: Panel) {
    unsafe {
        detach(&mut panel);
        let _: () = msg_send![&*panel.panel, close];
    }
}

/// Starts keeping the popups of window `parent`: they close with it and
/// hide while it does.
unsafe fn new_host(parent: *mut AnyObject, executor: ForegroundExecutor) -> Host {
    let parent_key = parent as usize;
    let visibility_changed = {
        let executor = executor.clone();
        move || {
            executor
                .spawn(async move { sync_visibility(parent_key) })
                .detach()
        }
    };
    let observers = unsafe {
        let mut observers = vec![observe(
            "NSWindowWillCloseNotification",
            parent,
            move || parent_closing(parent_key),
        )];
        for name in [
            "NSWindowDidMiniaturizeNotification",
            "NSWindowDidDeminiaturizeNotification",
            "NSWindowDidChangeOcclusionStateNotification",
        ] {
            observers.push(observe(name, parent, visibility_changed.clone()));
        }
        let forget_room = move || {
            SCREENS.with_borrow_mut(|screens| screens.remove(&parent_key));
        };
        for name in [
            "NSWindowDidMoveNotification",
            "NSWindowDidResizeNotification",
            "NSWindowDidChangeScreenNotification",
            "NSWindowDidChangeBackingPropertiesNotification",
        ] {
            observers.push(observe(name, parent, forget_room));
        }
        observers.push(observe(
            "NSApplicationDidChangeScreenParametersNotification",
            ptr::null_mut(),
            forget_room,
        ));
        observers
    };
    Host {
        parent,
        executor,
        shown: FxHashMap::default(),
        pool: Vec::new(),
        armed: false,
        hidden: false,
        untracked: false,
        _observers: observers,
    }
}

/// Window `parent` is closing: its popups go with it, now, while it is
/// there to take them off; the rest, its observers among them, on a later
/// turn, out of the notification that runs this.
fn parent_closing(parent: usize) {
    SCREENS.with_borrow_mut(|screens| screens.remove(&parent));
    let Some(mut host) = HOSTS.with_borrow_mut(|hosts| hosts.remove(&parent)) else {
        return;
    };
    for panel in host.shown.values_mut() {
        unsafe { detach(panel) };
    }
    if !any_shown() {
        input::stop();
    }
    let executor = host.executor.clone();
    executor
        .spawn(async move {
            for (_, panel) in host.shown.drain() {
                unsafe { close(panel) };
            }
            for panel in host.pool.drain(..) {
                unsafe { close(panel) };
            }
        })
        .detach();
}

/// Hides window `parent`'s popups while it is miniaturized or not visible,
/// and shows them again when it is back. A popup's content hears of it as
/// of a press outside it.
fn sync_visibility(parent: usize) {
    let window = parent as *mut AnyObject;
    let visible = unsafe {
        let visible: Bool = msg_send![window, isVisible];
        let miniaturized: Bool = msg_send![window, isMiniaturized];
        visible.as_bool() && !miniaturized.as_bool()
    };
    let Some(mut panels) = HOSTS.with_borrow_mut(|hosts| {
        let host = hosts.get_mut(&parent)?;
        if host.hidden == !visible {
            return None;
        }
        host.hidden = !visible;
        Some(host.shown.drain().collect::<Vec<_>>())
    }) else {
        return;
    };
    if visible {
        // Parents before the popups opened from them.
        panels.sort_by_key(|(_, panel)| panel.parent_popup.is_some());
        let mut shown = FxHashMap::<u64, *mut AnyObject>::default();
        for (id, panel) in &mut panels {
            let attach_to = panel
                .parent_popup
                .and_then(|parent| shown.get(&parent).copied())
                .unwrap_or(window);
            panel.attached_to = ptr::null_mut();
            unsafe { attach(panel, window, attach_to) };
            shown.insert(*id, Retained::as_ptr(&panel.panel).cast_mut());
        }
    } else {
        for (_, panel) in panels.iter_mut().rev() {
            let attached_to = panel.attached_to;
            unsafe { detach(panel) };
            // Shown again where it was when the window is back.
            panel.attached_to = attached_to;
        }
    }
    HOSTS.with_borrow_mut(|hosts| {
        if let Some(host) = hosts.get_mut(&parent) {
            host.shown.extend(panels);
        }
    });
    if !visible {
        input::press_beyond(window);
    }
}

unsafe fn create_panel(window_state: &Rc<Mutex<MacWindowState>>) -> Option<Panel> {
    let renderer = {
        let state = window_state.lock();
        renderer::new_overlay_renderer(
            state.fast_composition.renderer_context.clone(),
            &state.renderer,
        )
        .inspect_err(|error| log::error!("popup renderer: {error:#}"))
        .ok()?
    };
    unsafe {
        let (panel_class, view_class) = classes();
        let rect = NSRect::new(NSPoint::new(0., 0.), NSSize::new(10., 10.));
        let panel: *mut AnyObject = msg_send![panel_class, alloc];
        let panel: *mut AnyObject = msg_send![
            panel,
            initWithContentRect: rect,
            styleMask: NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
            backing: 2 as NSUInteger,
            defer: Bool::NO
        ];
        let panel = Retained::from_raw(panel)?;
        let clear: *mut AnyObject = msg_send![class!(NSColor), clearColor];
        let _: () = msg_send![&*panel, setOpaque: Bool::NO];
        let _: () = msg_send![&*panel, setBackgroundColor: clear];
        let _: () = msg_send![&*panel, setHasShadow: Bool::NO];
        let _: () = msg_send![&*panel, setHidesOnDeactivate: Bool::NO];
        let _: () = msg_send![&*panel, setReleasedWhenClosed: Bool::NO];
        let _: () = msg_send![&*panel, setAcceptsMouseMovedEvents: Bool::YES];
        // Until the pointer is over what the popup takes input on.
        let _: () = msg_send![&*panel, setIgnoresMouseEvents: Bool::YES];

        let view: *mut AnyObject = msg_send![view_class, alloc];
        let view: *mut AnyObject = msg_send![view, initWithFrame: rect];
        let _: () = msg_send![view, setWantsLayer: Bool::YES];
        let _: () = msg_send![view, setLayer: renderer.layer_ptr().cast::<AnyObject>()];
        // Moves, enters and exits over the whole panel, whether or not the
        // app is active, following the view's size.
        let options: NSUInteger = 0x01 | 0x02 | 0x80 | 0x200;
        let area: *mut AnyObject = msg_send![class!(NSTrackingArea), alloc];
        let area: *mut AnyObject = msg_send![
            area,
            initWithRect: rect,
            options: options,
            owner: view,
            userInfo: ptr::null_mut::<AnyObject>()
        ];
        let _: () = msg_send![view, addTrackingArea: area];
        let _: () = msg_send![area, release];
        let _: () = msg_send![&*panel, setContentView: view];
        let _: () = msg_send![view, release];
        Some(Panel {
            panel,
            view,
            renderer,
            frame: Bounds::default(),
            parent_popup: None,
            attached_to: ptr::null_mut(),
            input_regions: Vec::new(),
            ignores_mouse: true,
            scale: 0.,
        })
    }
}

/// The panel and view classes.
fn classes() -> (&'static AnyClass, &'static AnyClass) {
    static CLASSES: OnceLock<(usize, usize)> = OnceLock::new();
    let (panel, view) = *CLASSES.get_or_init(|| unsafe {
        let mut panel = ClassBuilder::new(c"GPUIBeyondWindowPanel", class!(NSPanel)).unwrap();
        panel.add_method(sel!(canBecomeKeyWindow), no as extern "C" fn(_, _) -> _);
        panel.add_method(sel!(canBecomeMainWindow), no as extern "C" fn(_, _) -> _);
        panel.add_method(sel!(isAccessibilityElement), no as extern "C" fn(_, _) -> _);
        panel.add_method(
            sel!(accessibilityHitTest:),
            accessibility_hit_test as extern "C" fn(_, _, _) -> _,
        );
        let panel = panel.register() as *const AnyClass as usize;

        let mut view = ClassBuilder::new(c"GPUIBeyondWindowView", class!(NSView)).unwrap();
        view.add_method(
            sel!(acceptsFirstMouse:),
            yes_for as extern "C" fn(_, _, _) -> _,
        );
        view.add_method(sel!(isAccessibilityElement), no as extern "C" fn(_, _) -> _);
        view.add_method(
            sel!(accessibilityHitTest:),
            accessibility_hit_test as extern "C" fn(_, _, _) -> _,
        );
        for selector in [
            sel!(mouseDown:),
            sel!(mouseUp:),
            sel!(rightMouseDown:),
            sel!(rightMouseUp:),
            sel!(otherMouseDown:),
            sel!(otherMouseUp:),
            sel!(mouseMoved:),
            sel!(mouseDragged:),
            sel!(rightMouseDragged:),
            sel!(otherMouseDragged:),
            sel!(scrollWheel:),
            sel!(mouseExited:),
            sel!(pressureChangeWithEvent:),
            sel!(magnifyWithEvent:),
        ] {
            view.add_method(selector, input::forward as extern "C" fn(_, _, _));
        }
        let view = view.register() as *const AnyClass as usize;
        (panel, view)
    });
    unsafe { (&*(panel as *const AnyClass), &*(view as *const AnyClass)) }
}

extern "C" fn no(_: &AnyObject, _: Sel) -> Bool {
    Bool::NO
}

extern "C" fn yes_for(_: &AnyObject, _: Sel, _: *mut AnyObject) -> Bool {
    Bool::YES
}

/// The accessibility element at `point` (screen coordinates) over a panel:
/// the window's, whose tree holds the popup's nodes.
extern "C" fn accessibility_hit_test(this: &AnyObject, _: Sel, point: NSPoint) -> *mut AnyObject {
    let this = this as *const AnyObject as *mut AnyObject;
    let Some(parent) = window_of(this) else {
        return ptr::null_mut();
    };
    unsafe {
        let view = get_window_state(&*parent).lock().native_view.as_ptr();
        msg_send![view, accessibilityHitTest: point]
    }
}

/// The window showing the popup whose panel or view is `object`, the
/// popup's frame in the window's coordinates, and whether the panel lets the
/// pointer through.
fn panel_of(object: *mut AnyObject) -> Option<(*mut AnyObject, Bounds<Pixels>, bool)> {
    HOSTS.with_borrow(|hosts| {
        hosts.values().find_map(|host| {
            host.shown
                .values()
                .find(|panel| {
                    panel.view == object || Retained::as_ptr(&panel.panel).cast_mut() == object
                })
                .map(|panel| (host.parent, panel.frame, panel.ignores_mouse))
        })
    })
}

fn window_of(object: *mut AnyObject) -> Option<*mut AnyObject> {
    panel_of(object).map(|(parent, ..)| parent)
}
