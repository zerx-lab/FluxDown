// Modified by Longbridge for gpui-fast.
//! The window side of `gpui_renderer_d3d11::fast::device_recovery`: a resize that failed without losing
//! the device asks for a frame to retry it, and a window whose renderer failed to rebuild on
//! recovered devices waits for the session's device monitor to recreate them again.

use std::rc::Rc;

use gpui::{DevicePixels, Size};
use gpui_util::ResultExt;

use crate::graphics::GraphicsSession;
use crate::{WindowsPlatformInner, WindowsWindowInner};

/// Forwarded to by `WindowsWindowInner::handle_size_change`. Requests a frame either way: it
/// retries a pending resize, or wakes the VSync worker to act on devices a failed resize
/// invalidated.
pub(crate) fn resize(window: &WindowsWindowInner, size: Size<DevicePixels>) {
    window.state.renderer.borrow_mut().resize(size);
    crate::fast::frame_schedule::FrameRequest::request(&window.state.fast_frame_request);
}

/// Forwarded to by `WindowsWindowInner::draw_window`: retries a resize that failed. Retrying
/// does not request another frame, which would spin on a size that cannot be allocated yet.
pub(crate) fn retry_resize(window: &WindowsWindowInner) {
    gpui_renderer_d3d11::fast::device_recovery::retry_resize(
        &mut window.state.renderer.borrow_mut(),
    );
}

/// Forwarded to by `WindowsPlatformInner::handle_device_lost` before it tells the windows to
/// rebuild: they share the lost device, and while one of them holds it, no other can replace
/// its swap chain.
pub(crate) fn release_lost_device(platform: &WindowsPlatformInner, graphics: &GraphicsSession) {
    let Some(windows) = platform.raw_window_handles.upgrade() else {
        return;
    };
    // Releasing a swap chain can send window messages, so the registry is not kept locked.
    let windows: Vec<Rc<WindowsWindowInner>> = windows
        .read()
        .iter()
        .filter_map(|window| crate::window::window_from_hwnd(window.as_raw()))
        .collect();
    for window in windows {
        if window.destroyed.get() {
            continue;
        }
        // A failure here means the new device is lost too, which the rebuild reports.
        gpui_renderer_d3d11::fast::device_recovery::release_lost_device(
            graphics,
            &mut window.state.renderer.borrow_mut(),
        )
        .log_err();
    }
}

/// Forwarded to by `WindowsWindowInner::handle_device_lost`: rebuilds the renderer on the
/// session's new devices, and returns whether it can draw again.
pub(crate) fn recover(window: &WindowsWindowInner, graphics: &GraphicsSession) -> bool {
    let recovered = gpui_renderer_d3d11::fast::device_recovery::recover(
        graphics,
        &mut window.state.renderer.borrow_mut(),
    );
    if !recovered {
        crate::fast::frame_schedule::FrameRequest::request(&window.state.fast_frame_request);
    }
    recovered
}

pub(crate) use gpui_renderer_d3d11::fast::device_recovery::recovery_failed;
