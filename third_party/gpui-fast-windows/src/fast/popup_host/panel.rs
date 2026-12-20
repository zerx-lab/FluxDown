// Modified by Longbridge for gpui-fast.
//! A popup's two windows, both borderless, owned so that each stays above
//! what it should (see the module above), and never activated, so the GPUI
//! window keeps the keyboard.
//!
//! The one that shows the popup (`GpuiFast::Popup`) is layered and
//! `WS_EX_TRANSPARENT`: the system never finds it under the pointer, which
//! goes through it to whatever is below, wherever it is.
//!
//! The one that takes the popup's input (`GpuiFast::PopupInput`) lies exactly
//! over it, draws nothing (it has no redirection surface and no content), and
//! is not layered, so the system hit-tests its window region, not its pixels.
//! That region is the union of what can be hit in the popup
//! ([`set_shape`]): there the input window is found under the pointer;
//! elsewhere it is not, and a press goes to whatever is below, of any
//! process, decided by the system as it routes the press, with nothing to
//! race.
//!
//! Pointer input on the input window is the GPUI window's: each mouse
//! message is handed to that window's input at the same point of its client
//! area. The input window tracks the pointer's leaving it, which is leaving
//! what can be hit, and hands the GPUI window's hover on to whatever the
//! pointer went to.
//!
//! A press the input window takes is the GPUI window's until its release:
//! the input window captures the pointer for it, so a press dragged out of
//! what can be hit keeps its moves and its release. If it loses the capture
//! before the release comes (it hides, or another window takes the
//! capture), or a move shows the release went elsewhere, the GPUI window is
//! handed a release where the pointer is, so that it never waits on one.
//!
//! UI Automation: what a popup draws is in the GPUI window's tree, with its
//! screen rectangles past the window's edges. Both windows answer
//! `WM_GETOBJECT` with a provider of their own ([`super::uia`]), which keeps
//! them out of the control and content views. UI Automation finds the window
//! at a point by a walk of its own, which passes over layered
//! `WS_EX_TRANSPARENT` windows but checks a window's region only when it is
//! not a plain rectangle; it then asks `WM_NCHITTEST`, and goes on below on
//! `HTTRANSPARENT`. So the input window answers that by its region too
//! ([`in_shape`]), and a point query past what can be hit finds what is
//! below, as the pointer does.

use std::{cell::RefCell, ffi::c_void, rc::Rc, sync::Once};

use gpui::{
    DevicePixels, MouseButton, MouseDownEvent, MouseExitEvent, MouseMoveEvent, MouseUpEvent,
    NavigationDirection, Pixels, PlatformInput, Point, point,
};
use gpui_util::ResultExt;
use windows::{
    Win32::{
        Foundation::{COLORREF, HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Gdi::{
            ClientToScreen, CombineRgn, CreateRectRgn, DeleteObject, GetWindowRgn, HRGN,
            PtInRegion, RGN_ERROR, RGN_OR, ScreenToClient, SetWindowRgn, ValidateRect,
        },
        System::LibraryLoader::{
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            GetModuleHandleExW,
        },
        System::SystemServices::{
            MK_LBUTTON, MK_MBUTTON, MK_RBUTTON, MK_XBUTTON1, MK_XBUTTON2, MODIFIERKEYS_FLAGS,
        },
        UI::{
            Controls::WM_MOUSELEAVE,
            Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture, TME_LEAVE},
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_HWNDPARENT, GWLP_USERDATA,
                GetCursorPos, GetWindowRect, HTCLIENT, HTTRANSPARENT, IDC_ARROW, LWA_ALPHA,
                LoadCursorW, MA_NOACTIVATE, RegisterClassW, SendMessageW, SetCursor,
                SetLayeredWindowAttributes, WINDOW_EX_STYLE, WM_CAPTURECHANGED, WM_DPICHANGED,
                WM_ERASEBKGND, WM_GETOBJECT, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN,
                WM_MBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL,
                WM_NCDESTROY, WM_NCHITTEST, WM_PAINT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR,
                WM_XBUTTONDOWN, WM_XBUTTONUP, WNDCLASSW, WNDPROC, WS_EX_LAYERED, WS_EX_NOACTIVATE,
                WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP, XBUTTON1,
                XBUTTON2,
            },
        },
    },
    core::{PCWSTR, w},
};

use crate::{
    WindowsWindowInner, current_modifiers, logical_point,
    util::{get_window_long, set_window_long},
    window_from_hwnd,
};

/// The class of the windows that show popups.
const VISUAL_CLASS: PCWSTR = w!("GpuiFast::Popup");
/// The class of the windows that take popups' input.
const INPUT_CLASS: PCWSTR = w!("GpuiFast::PopupInput");

thread_local! {
    /// The buttons whose press an input window took and whose release it
    /// has not had yet, with the input window's handle.
    static HELD: RefCell<Vec<(isize, MouseButton)>> = const { RefCell::new(Vec::new()) };
}

/// Makes a popup's windows, hidden until it is drawn and placed: the one
/// that shows it, owned by `owner`, and the one that takes its input, owned
/// by the first and taking nothing until it is shaped. Input goes to GPUI
/// window `window`.
pub(super) fn create(window: HWND, owner: HWND) -> Option<(HWND, HWND)> {
    register();
    let visual = make(
        VISUAL_CLASS,
        WS_EX_NOACTIVATE
            | WS_EX_TOOLWINDOW
            | WS_EX_NOREDIRECTIONBITMAP
            | WS_EX_LAYERED
            | WS_EX_TRANSPARENT,
        window,
        owner,
    )?;
    // A layered window shows nothing until it is given an opacity.
    unsafe { SetLayeredWindowAttributes(visual, COLORREF(0), 255, LWA_ALPHA) }.log_err();
    let Some(input) = make(
        INPUT_CLASS,
        WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
        window,
        visual,
    ) else {
        let _ = unsafe { DestroyWindow(visual) };
        return None;
    };
    set_shape(input, &[]);
    Some((visual, input))
}

fn make(class: PCWSTR, style: WINDOW_EX_STYLE, window: HWND, owner: HWND) -> Option<HWND> {
    let hwnd = unsafe {
        CreateWindowExW(
            style,
            class,
            w!(""),
            WS_POPUP,
            0,
            0,
            1,
            1,
            Some(owner),
            None,
            Some(module().into()),
            None,
        )
    }
    .log_err()?;
    unsafe { set_window_long(hwnd, GWLP_USERDATA, window.0 as isize) };
    Some(hwnd)
}

/// Makes `owner` own popup window `hwnd`, which keeps it above `owner`.
pub(super) fn set_owner(hwnd: HWND, owner: HWND) {
    unsafe { set_window_long(hwnd, GWLP_HWNDPARENT, owner.0 as isize) };
}

/// Shapes input window `hwnd` to the union of `rects`, in its own device
/// pixels: the system finds it under the pointer there, and only there.
pub(super) fn set_shape(hwnd: HWND, rects: &[RECT]) {
    let region = region(rects);
    // The system owns the region once it is set.
    if unsafe { SetWindowRgn(hwnd, Some(region), false) } == 0 {
        log::error!("shaping a popup's input window failed");
        let _ = unsafe { DeleteObject(region.into()) };
    }
}

/// The union of `rects`; an empty region for none.
fn region(rects: &[RECT]) -> HRGN {
    let region = unsafe { CreateRectRgn(0, 0, 0, 0) };
    for rect in rects {
        unsafe {
            let part = CreateRectRgn(rect.left, rect.top, rect.right, rect.bottom);
            CombineRgn(Some(region), Some(region), Some(part), RGN_OR);
            let _ = DeleteObject(part.into());
        }
    }
    region
}

/// The GPUI window popup window `hwnd` hands its input to.
fn window_of(hwnd: HWND) -> HWND {
    HWND(get_window_long(hwnd, GWLP_USERDATA) as *mut c_void)
}

fn register() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let classes: [(PCWSTR, WNDPROC); 2] = [
            (VISUAL_CLASS, Some(visual_procedure)),
            (INPUT_CLASS, Some(input_procedure)),
        ];
        for (name, procedure) in classes {
            let class = WNDCLASSW {
                lpfnWndProc: procedure,
                lpszClassName: name,
                hInstance: module().into(),
                hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
                ..Default::default()
            };
            unsafe { RegisterClassW(&class) };
        }
    });
}

/// This module, the one the classes are registered in.
fn module() -> HMODULE {
    let mut module = HMODULE::default();
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            VISUAL_CLASS,
            &mut module,
        )
    }
    .log_err();
    module
}

unsafe extern "system" fn visual_procedure(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if let Some(result) = handle_common(hwnd, msg, wparam, lparam) {
        return result;
    }
    match msg {
        // Never hit, by its style; and should a message ask, it is not
        // there.
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe extern "system" fn input_procedure(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if let Some(result) = handle_common(hwnd, msg, wparam, lparam) {
        return result;
    }
    let window = window_of(hwnd);
    if !window.is_invalid()
        && let Some(result) = handle_input(hwnd, window, msg, wparam, lparam)
    {
        return result;
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// What both of a popup's windows answer alike.
fn handle_common(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    #[cfg(all(test, feature = "d3d11"))]
    if super::tests::destroy_owner_on_popup_message(hwnd, msg, wparam) {
        return Some(LRESULT(0));
    }
    match msg {
        WM_MOUSEACTIVATE => Some(LRESULT(MA_NOACTIVATE as isize)),
        WM_ERASEBKGND => Some(LRESULT(1)),
        WM_PAINT => {
            unsafe { ValidateRect(Some(hwnd), None) }.ok().log_err();
            Some(LRESULT(0))
        }
        // Placed and sized at the GPUI window's scale, not the one of the
        // display it is over.
        WM_DPICHANGED => Some(LRESULT(0)),
        WM_GETOBJECT => super::uia::answer(hwnd, wparam, lparam),
        _ => None,
    }
}

fn handle_input(
    hwnd: HWND,
    window: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Option<LRESULT> {
    match msg {
        WM_NCHITTEST => Some(LRESULT(if in_shape(hwnd, lparam) {
            HTCLIENT as isize
        } else {
            HTTRANSPARENT as isize
        })),
        WM_SETCURSOR if lparam.0 as u32 & 0xFFFF == HTCLIENT => {
            let inner = window_from_hwnd(window)?;
            unsafe { SetCursor(inner.state.current_cursor.get()) };
            Some(LRESULT(1))
        }
        // The wheel's position is on the screen: the GPUI window reads it as
        // its own.
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            Some(unsafe { SendMessageW(window, msg, Some(wparam), Some(lparam)) })
        }
        WM_MOUSEMOVE => mouse_move(hwnd, window, wparam, lparam),
        // `lparam` is the window taking the capture, which is this one
        // when it takes it again for another button.
        WM_CAPTURECHANGED if lparam.0 != hwnd.0 as isize => {
            log::debug!("popup {:?}: capture lost to {:#x}", hwnd.0, lparam.0);
            capture_lost(hwnd, window);
            Some(LRESULT(0))
        }
        WM_NCDESTROY => {
            HELD.with_borrow_mut(|held| held.retain(|(popup, _)| *popup != hwnd.0 as isize));
            None
        }
        WM_MOUSELEAVE => {
            log::debug!("popup {:?}: the pointer left what can be hit", hwnd.0);
            super::pointer_left(window, hwnd, crate::fast::pointer_exit::message_point());
            Some(LRESULT(0))
        }
        WM_LBUTTONDOWN => button(hwnd, window, MouseButton::Left, true, lparam),
        WM_RBUTTONDOWN => button(hwnd, window, MouseButton::Right, true, lparam),
        WM_MBUTTONDOWN => button(hwnd, window, MouseButton::Middle, true, lparam),
        WM_XBUTTONDOWN => button(hwnd, window, x_button(wparam)?, true, lparam),
        WM_LBUTTONUP => button(hwnd, window, MouseButton::Left, false, lparam),
        WM_RBUTTONUP => button(hwnd, window, MouseButton::Right, false, lparam),
        WM_MBUTTONUP => button(hwnd, window, MouseButton::Middle, false, lparam),
        WM_XBUTTONUP => button(hwnd, window, x_button(wparam)?, false, lparam),
        _ => None,
    }
}

/// Whether screen point `lparam` is in input window `hwnd`'s region. The
/// system asks `WM_NCHITTEST` only there, but UI Automation's point query
/// asks anywhere in the window's rectangle: it checks a window's region only
/// when that is not a plain rectangle, and takes `HTTRANSPARENT` as "not
/// here", going on to the windows below.
fn in_shape(hwnd: HWND, lparam: LPARAM) -> bool {
    let (x, y) = (
        (lparam.0 & 0xFFFF) as i16 as i32,
        ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
    );
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
        return true;
    }
    unsafe {
        let region = CreateRectRgn(0, 0, 0, 0);
        // A window's region is relative to its top left corner; with none,
        // the window is its rectangle.
        let inside = GetWindowRgn(hwnd, region) == RGN_ERROR
            || PtInRegion(region, x - rect.left, y - rect.top).as_bool();
        let _ = DeleteObject(region.into());
        inside
    }
}

fn x_button(wparam: WPARAM) -> Option<MouseButton> {
    match (wparam.0 >> 16) as u16 {
        XBUTTON1 => Some(MouseButton::Navigate(NavigationDirection::Back)),
        XBUTTON2 => Some(MouseButton::Navigate(NavigationDirection::Forward)),
        _ => None,
    }
}

/// Popup `hwnd`'s client point in `lparam`, in GPUI window `window`'s
/// client area: in device pixels, and in its logical pixels.
fn window_point(
    hwnd: HWND,
    window: HWND,
    inner: &WindowsWindowInner,
    lparam: LPARAM,
) -> (Point<DevicePixels>, Point<Pixels>) {
    let mut at = POINT {
        x: (lparam.0 & 0xFFFF) as i16 as i32,
        y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
    };
    unsafe {
        let _ = ClientToScreen(hwnd, &mut at);
        let _ = ScreenToClient(window, &mut at);
    }
    let scale = inner.state.scale_factor.get();
    (
        point(DevicePixels(at.x), DevicePixels(at.y)),
        logical_point(at.x as f32, at.y as f32, scale),
    )
}

fn mouse_move(hwnd: HWND, window: HWND, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    let inner = window_from_hwnd(window)?;
    if super::pointer_entered(window, hwnd) {
        crate::fast::pointer_exit::track(hwnd, TME_LEAVE);
        log::debug!("popup {:?}: the pointer came over what can be hit", hwnd.0);
        set_hovered(&inner, true);
    }
    let (_, position) = window_point(hwnd, window, &inner, lparam);
    let flags = MODIFIERKEYS_FLAGS(wparam.0 as u32 & 0xFFFF);
    released_elsewhere(hwnd, &inner, flags, position);
    let pressed_button = if flags.contains(MK_LBUTTON) {
        Some(MouseButton::Left)
    } else if flags.contains(MK_RBUTTON) {
        Some(MouseButton::Right)
    } else if flags.contains(MK_MBUTTON) {
        Some(MouseButton::Middle)
    } else if flags.contains(MK_XBUTTON1) {
        Some(MouseButton::Navigate(NavigationDirection::Back))
    } else if flags.contains(MK_XBUTTON2) {
        Some(MouseButton::Navigate(NavigationDirection::Forward))
    } else {
        None
    };
    inner.state.mouse_position.set(position);
    dispatch(
        &inner,
        PlatformInput::MouseMove(MouseMoveEvent {
            position,
            pressed_button,
            modifiers: current_modifiers(),
        }),
    )
}

fn button(
    hwnd: HWND,
    window: HWND,
    button: MouseButton,
    down: bool,
    lparam: LPARAM,
) -> Option<LRESULT> {
    let inner = window_from_hwnd(window)?;
    let (device_position, position) = window_point(hwnd, window, &inner, lparam);
    log::debug!(
        "popup {:?}: {button:?} {} at {position:?}",
        hwnd.0,
        if down { "down" } else { "up" }
    );
    let input = if down {
        // The release, and the moves until then, come here wherever the
        // pointer goes.
        unsafe { SetCapture(hwnd) };
        HELD.with_borrow_mut(|held| {
            if !held.contains(&(hwnd.0 as isize, button)) {
                held.push((hwnd.0 as isize, button));
            }
        });
        PlatformInput::MouseDown(MouseDownEvent {
            button,
            position,
            modifiers: current_modifiers(),
            click_count: inner.state.click_state.update(button, device_position),
            first_mouse: false,
        })
    } else {
        let others_held = HELD.with_borrow_mut(|held| {
            held.retain(|entry| *entry != (hwnd.0 as isize, button));
            held.iter().any(|(popup, _)| *popup == hwnd.0 as isize)
        });
        if !others_held && unsafe { GetCapture() } == hwnd {
            unsafe { ReleaseCapture() }.log_err();
        }
        PlatformInput::MouseUp(MouseUpEvent {
            button,
            position,
            modifiers: current_modifiers(),
            click_count: inner.state.click_state.current_count.get(),
        })
    };
    dispatch(&inner, input)
}

/// Input window `hwnd` lost the capture: the buttons whose press it took and
/// whose release it did not get are released, for the GPUI window, where
/// the pointer is. On a later turn, as the capture may go while the window
/// draws (a popup hides).
fn capture_lost(hwnd: HWND, window: HWND) {
    let buttons: Vec<MouseButton> = HELD.with_borrow_mut(|held| {
        let mut buttons = Vec::new();
        held.retain(|&(popup, button)| {
            let lost = popup == hwnd.0 as isize;
            if lost {
                buttons.push(button);
            }
            !lost
        });
        buttons
    });
    if buttons.is_empty() {
        return;
    }
    log::debug!(
        "popup {:?}: releasing {buttons:?} after losing the capture",
        hwnd.0
    );
    let Some(inner) = window_from_hwnd(window) else {
        return;
    };
    let mut at = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut at);
        let _ = ScreenToClient(window, &mut at);
    }
    let position = logical_point(at.x as f32, at.y as f32, inner.state.scale_factor.get());
    inner
        .executor
        .clone()
        .spawn(async move {
            for button in buttons {
                let _ = dispatch(
                    &inner,
                    PlatformInput::MouseUp(MouseUpEvent {
                        button,
                        position,
                        modifiers: current_modifiers(),
                        click_count: inner.state.click_state.current_count.get(),
                    }),
                );
            }
        })
        .detach();
}

/// A move on input window `hwnd` without a button whose press it took:
/// that press's release went elsewhere, routed before the capture was taken
/// (a press and a release past what can be hit, close together). The GPUI
/// window is handed the release here, before the move, and the capture
/// goes once no press is left.
fn released_elsewhere(
    hwnd: HWND,
    inner: &WindowsWindowInner,
    flags: MODIFIERKEYS_FLAGS,
    position: Point<Pixels>,
) {
    let (released, others_held) = HELD.with_borrow_mut(|held| {
        let mut released = Vec::new();
        held.retain(|&(popup, button)| {
            let gone = popup == hwnd.0 as isize && !flags.contains(key_flag(button));
            if gone {
                released.push(button);
            }
            !gone
        });
        let others_held = held.iter().any(|(popup, _)| *popup == hwnd.0 as isize);
        (released, others_held)
    });
    if released.is_empty() {
        return;
    }
    log::debug!(
        "popup {:?}: the release of {released:?} went elsewhere",
        hwnd.0
    );
    if !others_held && unsafe { GetCapture() } == hwnd {
        unsafe { ReleaseCapture() }.log_err();
    }
    for button in released {
        let _ = dispatch(
            inner,
            PlatformInput::MouseUp(MouseUpEvent {
                button,
                position,
                modifiers: current_modifiers(),
                click_count: inner.state.click_state.current_count.get(),
            }),
        );
    }
}

/// The flag a mouse message's key state has while `button` is down.
fn key_flag(button: MouseButton) -> MODIFIERKEYS_FLAGS {
    match button {
        MouseButton::Left => MK_LBUTTON,
        MouseButton::Right => MK_RBUTTON,
        MouseButton::Middle => MK_MBUTTON,
        MouseButton::Navigate(NavigationDirection::Back) => MK_XBUTTON1,
        MouseButton::Navigate(NavigationDirection::Forward) => MK_XBUTTON2,
    }
}

/// Tells GPUI window `window` the pointer left it and its popups, for
/// screen point `at`: the window's own leave is not an exit while the pointer
/// is on a popup, so nothing else does, and what shows while hovered would
/// stay.
pub(super) fn exited(inner: &WindowsWindowInner, window: HWND, mut at: POINT) {
    unsafe {
        let _ = ScreenToClient(window, &mut at);
    }
    let position = logical_point(at.x as f32, at.y as f32, inner.state.scale_factor.get());
    let _ = dispatch(
        inner,
        PlatformInput::MouseExited(MouseExitEvent {
            position,
            pressed_button: None,
            modifiers: current_modifiers(),
        }),
    );
}

/// Hands `input` to the GPUI window's input, as its own window procedure
/// does.
pub(super) fn dispatch(inner: &WindowsWindowInner, input: PlatformInput) -> Option<LRESULT> {
    let Some(mut callback) = inner.state.callbacks.input.take() else {
        log::debug!("popup input dropped, the window's input is busy: {input:?}");
        return None;
    };
    let handled = !callback(input).propagate;
    inner.state.callbacks.input.set(Some(callback));
    Some(LRESULT(if handled { 0 } else { 1 }))
}

/// Tells the GPUI window whether the pointer is over it, popups included.
pub(super) fn set_hovered(inner: &Rc<WindowsWindowInner>, hovered: bool) {
    if let Some(mut callback) = inner.state.callbacks.hovered_status_change.take() {
        callback(hovered);
        inner
            .state
            .callbacks
            .hovered_status_change
            .set(Some(callback));
    }
}
