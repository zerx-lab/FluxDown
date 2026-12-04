// Modified by Longbridge for gpui-fast.
//! Window teardown after the HWND is gone.
//!
//! Closing a window from its title bar runs `DefWindowProc` → `DestroyWindow`
//! before GPUI drops the `WindowsWindow`. Upstream's `Drop` and deferred
//! teardown then call `ShowWindowAsync`, `RevokeDragDrop` and `DestroyWindow`
//! on a handle that no longer exists, and `mouse_position` calls
//! `ScreenToClient` on it, each logging `ERROR_INVALID_WINDOW_HANDLE`.
//! We record when `WM_DESTROY` arrives, revoke the drop target while the
//! handle is still valid, and skip the calls that would run on a dead handle.

use std::cell::Cell;

use gpui_util::ResultExt;
use windows::Win32::{
    Foundation::{HWND, POINT},
    Graphics::Gdi::ScreenToClient,
    System::Ole::RevokeDragDrop,
    UI::WindowsAndMessaging::{DestroyWindow, SW_HIDE, ShowWindowAsync},
};

/// Whether `WM_DESTROY` has been handled for a window.
#[derive(Default)]
pub(crate) struct Teardown(Cell<bool>);

impl Teardown {
    /// The HWND has been destroyed and must not be used any more.
    pub(crate) fn destroyed(&self) -> bool {
        self.0.get()
    }
}

/// Called from `WM_DESTROY`, while the handle is still valid.
pub(crate) fn on_destroy(teardown: &Teardown, hwnd: HWND) {
    teardown.0.set(true);
    unsafe { RevokeDragDrop(hwnd).log_err() };
}

/// Deferred teardown from `Drop`; the drop target was revoked in `WM_DESTROY`
/// or is revoked by `DestroyWindow` sending it.
pub(crate) fn destroy_window(teardown: &Teardown, hwnd: HWND) {
    if !teardown.destroyed() {
        unsafe { DestroyWindow(hwnd).log_err() };
    }
}

/// `Drop` hides the window before destroying it; nothing to hide once destroyed.
pub(crate) fn hide_window(teardown: &Teardown, hwnd: HWND) {
    if !teardown.destroyed() {
        unsafe { ShowWindowAsync(hwnd, SW_HIDE).ok().log_err() };
    }
}

/// Converts `point` to client coordinates. After `WM_DESTROY` there is no
/// client area, so `point` is left in screen coordinates.
pub(crate) fn to_client(teardown: &Teardown, hwnd: HWND, point: &mut POINT) {
    if !teardown.destroyed() {
        unsafe { ScreenToClient(hwnd, point).ok().log_err() };
    }
}
