// Modified by Longbridge for gpui-fast.
//! Sends the window one `MouseExited` when the pointer leaves it, as macOS and Wayland do, so
//! hover styles, tooltips and hover cards clear.
//!
//! Upstream only clears `hovered` on `WM_MOUSELEAVE` and `WM_NCMOUSELEAVE`. Those messages end
//! `TrackMouseEvent`'s tracking, which covers either the client area or the non-client area
//! (title bar, caption buttons, resize border), so a move between the two inside the window
//! ends one tracking just like leaving the window does. A leave is the pointer leaving the
//! window only when the window is no longer under the pointer; otherwise the tracking is armed
//! again for the area the pointer is in now, and the window stays hovered. Over one of the
//! window's popups the pointer is still in the window too.
//!
//! While a button is held the window has capture, and Windows posts the leave only once the
//! capture is released, so a drag out of the window gets its `MouseExited` on release, as on
//! macOS. The capture goes with the last button's release, not the first: pressing and
//! releasing another button during a drag would otherwise end it there.
//!
//! Where the pointer is comes from the leave message itself (`GetMessagePos`), not from where it
//! is by the time the message is handled: a leave handled late, after the pointer went on over
//! one of the window's popups and off it again, would otherwise be an exit too, besides the
//! popup's own.

use gpui::{MouseButton, NavigationDirection};
use gpui_util::ResultExt;
use windows::Win32::{
    Foundation::{HWND, LPARAM, POINT, WPARAM},
    UI::{
        Controls::{HOVER_DEFAULT, WM_MOUSELEAVE},
        Input::KeyboardAndMouse::{
            GetKeyState, ReleaseCapture, TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT,
            TRACKMOUSEEVENT_FLAGS, TrackMouseEvent, VIRTUAL_KEY, VK_LBUTTON, VK_MBUTTON,
            VK_RBUTTON, VK_XBUTTON1, VK_XBUTTON2,
        },
        WindowsAndMessaging::{
            GetMessagePos, HTCLIENT, SendMessageW, WM_NCHITTEST, WindowFromPoint,
        },
    },
};

use crate::{WindowsWindowInner, logical_point};

/// The part of the window a `TrackMouseEvent` tracking covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Area {
    Client,
    NonClient,
}

/// What a leave message means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Leave {
    /// The pointer moved to the window's other area: track that one instead.
    Moved(Area),
    /// The pointer left the window: send `MouseExited`.
    Exited,
    /// Nothing to send: the window was not hovered, or Windows ended the tracking of the area
    /// the pointer is still in. Upstream's handler clears `hovered`, and the next move message
    /// arms the tracking again.
    Ignore,
}

/// `left` is the area whose tracking ended, `now` the area under the pointer, or `None` when
/// the pointer is over another window.
fn classify(hovered: bool, left: Area, now: Option<Area>) -> Leave {
    match now {
        _ if !hovered => Leave::Ignore,
        None => Leave::Exited,
        // Arming the tracking of the area that just ended would make Windows post the leave
        // again at once, so this never loops.
        Some(now) if now == left => Leave::Ignore,
        Some(now) => Leave::Moved(now),
    }
}

/// Handles `WM_MOUSELEAVE` and `WM_NCMOUSELEAVE` in place of upstream's
/// `handle_mouse_leave_msg`, which still runs whenever the window stops being hovered.
pub(crate) fn handle_mouse_leave(
    window: &WindowsWindowInner,
    hwnd: HWND,
    msg: u32,
) -> Option<isize> {
    let cursor = message_point();
    // On one of the window's popups the pointer is still in the window: upstream's handler keeps
    // it hovered (`fast::popup_host::mouse_left`, which reads the same point), and the popup
    // sends `MouseExited` when the pointer leaves it.
    if crate::fast::popup_host::popup_at(hwnd, cursor).is_some() {
        return window.handle_mouse_leave_msg(hwnd);
    }
    let left = if msg == WM_MOUSELEAVE {
        Area::Client
    } else {
        Area::NonClient
    };
    let now = area_under_pointer(hwnd, cursor);
    let leave = classify(window.state.hovered.get(), left, now);
    if matches!(leave, Leave::Moved(Area::NonClient) | Leave::Exited) {
        note_left_client_area(window, hwnd, cursor);
    }
    match leave {
        Leave::Moved(area) => {
            log::debug!("pointer moved from the {left:?} area to the {area:?} area");
            track(
                hwnd,
                match area {
                    Area::Client => TME_LEAVE,
                    Area::NonClient => TME_LEAVE | TME_NONCLIENT,
                },
            );
            Some(0)
        }
        // Upstream's handler sends the `MouseExited` itself now.
        Leave::Exited | Leave::Ignore => window.handle_mouse_leave_msg(hwnd),
    }
}

/// Records where the pointer left the client area as the last position of a mouse move.
///
/// Upstream's `WM_MOUSEMOVE` handler drops a move without a button held to where the last
/// one went, as a synthetic move from a repaint, and only that handler records the position.
/// Without this, coming back into the client area at the pixel it left from would be dropped,
/// and nothing under the pointer would show as hovered until it moved again.
fn note_left_client_area(window: &WindowsWindowInner, hwnd: HWND, mut cursor: POINT) {
    crate::fast::teardown::to_client(&window.state.fast_teardown, hwnd, &mut cursor);
    let position = logical_point(
        cursor.x as f32,
        cursor.y as f32,
        window.state.scale_factor.get(),
    );
    window.state.mouse_position.set(position);
}

/// The area of `hwnd` at `cursor`, or `None` when another window is there, a child window of
/// `hwnd` included: `hwnd` gets no mouse messages there.
fn area_under_pointer(hwnd: HWND, cursor: POINT) -> Option<Area> {
    if unsafe { WindowFromPoint(cursor) } != hwnd {
        return None;
    }
    let lparam = LPARAM(((cursor.y as u16 as isize) << 16) | cursor.x as u16 as isize);
    let hit = unsafe { SendMessageW(hwnd, WM_NCHITTEST, Some(WPARAM(0)), Some(lparam)) };
    Some(if hit.0 == HTCLIENT as isize {
        Area::Client
    } else {
        Area::NonClient
    })
}

/// Where the pointer was when the message being handled was posted, on the screen.
pub(crate) fn message_point() -> POINT {
    let at = unsafe { GetMessagePos() };
    POINT {
        x: (at & 0xFFFF) as u16 as i16 as i32,
        y: (at >> 16) as u16 as i16 as i32,
    }
}

/// Arms `TrackMouseEvent`'s leave tracking of `hwnd` with `flags`.
pub(crate) fn track(hwnd: HWND, flags: TRACKMOUSEEVENT_FLAGS) {
    unsafe {
        TrackMouseEvent(&mut TRACKMOUSEEVENT {
            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: flags,
            hwndTrack: hwnd,
            dwHoverTime: HOVER_DEFAULT,
        })
    }
    .log_err();
}

/// Forwarded to by upstream's `handle_mouse_up_msg` in place of its `ReleaseCapture`: the
/// capture `handle_mouse_down_msg` took goes with the last button's release.
pub(crate) fn release_capture() {
    if pressed_button().is_none() {
        unsafe { ReleaseCapture() }.log_err();
    }
}

/// Sends `MouseExited` at the position `note_left_client_area` recorded.
/// The button held as of the message being handled, the first of left, right, middle, back
/// and forward.
fn pressed_button() -> Option<MouseButton> {
    first_pressed(|key| unsafe { GetKeyState(key.0 as i32) } < 0)
}

fn first_pressed(pressed: impl Fn(VIRTUAL_KEY) -> bool) -> Option<MouseButton> {
    [
        (VK_LBUTTON, MouseButton::Left),
        (VK_RBUTTON, MouseButton::Right),
        (VK_MBUTTON, MouseButton::Middle),
        (
            VK_XBUTTON1,
            MouseButton::Navigate(NavigationDirection::Back),
        ),
        (
            VK_XBUTTON2,
            MouseButton::Navigate(NavigationDirection::Forward),
        ),
    ]
    .into_iter()
    .find_map(|(key, button)| pressed(key).then_some(button))
}

#[cfg(test)]
mod tests {
    use super::{Area, Leave, classify, first_pressed};
    use gpui::MouseButton;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LBUTTON, VK_RBUTTON};

    #[test]
    fn a_leave_with_another_window_under_the_pointer_exits() {
        assert_eq!(classify(true, Area::Client, None), Leave::Exited);
        assert_eq!(classify(true, Area::NonClient, None), Leave::Exited);
    }

    #[test]
    fn a_move_between_client_and_non_client_areas_stays_in_the_window() {
        assert_eq!(
            classify(true, Area::Client, Some(Area::NonClient)),
            Leave::Moved(Area::NonClient)
        );
        assert_eq!(
            classify(true, Area::NonClient, Some(Area::Client)),
            Leave::Moved(Area::Client)
        );
    }

    #[test]
    fn a_second_leave_or_one_for_the_current_area_sends_nothing() {
        assert_eq!(classify(false, Area::Client, None), Leave::Ignore);
        assert_eq!(
            classify(false, Area::NonClient, Some(Area::Client)),
            Leave::Ignore
        );
        assert_eq!(
            classify(true, Area::Client, Some(Area::Client)),
            Leave::Ignore
        );
    }

    #[test]
    fn the_capture_stays_while_another_button_is_held() {
        // A drag with the left button, the right one pressed and released on the way: as the
        // right one's release is handled, the left one is still held.
        assert_eq!(
            first_pressed(|key| key == VK_LBUTTON),
            Some(MouseButton::Left)
        );
        assert_eq!(
            first_pressed(|key| key == VK_RBUTTON),
            Some(MouseButton::Right)
        );
        assert_eq!(first_pressed(|_| false), None);
    }
}
