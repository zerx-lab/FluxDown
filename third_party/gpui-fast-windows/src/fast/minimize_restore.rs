// Modified by Longbridge for gpui-fast.
//! Keeps the renderer sized to the window across minimize and restore.
//!
//! Upstream's `handle_size_msg` skips `DirectXRenderer::resize` on the first
//! non-minimized `WM_SIZE` after `SIZE_MINIMIZED`, expecting a macOS-style
//! `update_drawable_size_even_if_unchanged` path that Windows does not have.
//! Restoring a window at a different size than it had before minimizing (for
//! example, maximizing or snapping from minimized, or restoring after a
//! display/DPI change) updates `logical_size` and GPUI's `viewport_size` while
//! leaving the DXGI swap chain and `D3D11_VIEWPORT` at the pre-minimize size,
//! clipping the newly exposed region until another resize arrives.
//!
//! It also:
//! - overwrote `restore_from_minimized` unconditionally on every
//!   `SIZE_MINIMIZED`, so a duplicate `SIZE_MINIMIZED` replaced the saved
//!   `request_frame` callback with `None`;
//! - treated `SIZE_MAXHIDE` / `SIZE_MAXSHOW` (which Windows sends to `WS_POPUP`
//!   windows with `lparam == 0`) as normal resizes, shrinking the swap chain to
//!   1x1 and prematurely leaving the minimized state.

use windows::Win32::{
    Foundation::WPARAM,
    UI::WindowsAndMessaging::{IsIconic, SIZE_MAXIMIZED, SIZE_RESTORED},
};

use crate::WindowsWindowInner;

/// Forwarded to by `WindowsWindowInner::handle_size_msg` on `SIZE_MINIMIZED`.
/// Saves `request_frame` only when one is present, so a second `SIZE_MINIMIZED`
/// before restore cannot overwrite it with `None`.
pub(crate) fn on_minimized(window: &WindowsWindowInner) {
    // WM_SIZE can re-enter a draw. In that case the idle timer still runs.
    #[cfg(feature = "d3d11")]
    if let Ok(mut renderer) = window.state.renderer.try_borrow_mut() {
        gpui_renderer_d3d11::fast::release_tiles(&mut renderer);
    }
    if let Some(request_frame) = window.state.callbacks.request_frame.take() {
        window.state.restore_from_minimized.set(Some(request_frame));
    }
}

/// Forwarded to by `WindowsWindowInner::handle_size_msg` on non-minimized
/// `WM_SIZE`.
///
/// Returns `None` for notifications that do not resize this window
/// (`SIZE_MAXHIDE` / `SIZE_MAXSHOW`, which carry `lparam == 0`) or while the
/// HWND is still iconic. For `SIZE_RESTORED` and `SIZE_MAXIMIZED`, restores a
/// saved `request_frame` without clobbering a newer callback registered while
/// minimized, and returns `Some(true)` so `handle_size_change` resizes the
/// renderer (`D3D11Renderer::try_resize` already short-circuits when the
/// physical size is unchanged).
pub(crate) fn on_restored(window: &WindowsWindowInner, wparam: WPARAM) -> Option<bool> {
    match wparam.0 as u32 {
        SIZE_RESTORED | SIZE_MAXIMIZED => {}
        _ => return None,
    }
    if unsafe { IsIconic(window.hwnd) }.as_bool() {
        return None;
    }
    if let Some(saved) = window.state.restore_from_minimized.take() {
        let current = window.state.callbacks.request_frame.take();
        window
            .state
            .callbacks
            .request_frame
            .set(current.or(Some(saved)));
    }
    window.state.fast_frame_request.resume_deferred();
    Some(true)
}

#[cfg(all(test, feature = "d3d11"))]
mod tests {
    use std::{
        cell::{Cell, RefCell},
        rc::Rc,
        time::{Duration, Instant},
    };

    use gpui::{
        AppContext, Application, Bounds, Context, IntoElement, Render, RequestFrameOptions, Styled,
        Window, WindowBounds, WindowOptions, div, point, px, rgb, size,
    };
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::{
        Foundation::{HWND, LPARAM, RECT, WPARAM},
        UI::WindowsAndMessaging::{
            GetClientRect, IsIconic, IsWindow, IsZoomed, PostQuitMessage, SIZE_MAXHIDE,
            SIZE_MAXSHOW, SIZE_MINIMIZED, SIZE_RESTORED, SW_MAXIMIZE, SW_MINIMIZE, SendMessageW,
            ShowWindow, WM_SIZE,
        },
    };

    use crate::{WindowsPlatform, WindowsWindowInner, window_from_hwnd};

    struct SolidView;

    impl Render for SolidView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().bg(rgb(0x243654))
        }
    }

    struct QuitOnDrop;

    impl Drop for QuitOnDrop {
        fn drop(&mut self) {
            unsafe { PostQuitMessage(0) };
        }
    }

    fn make_wm_size_lparam(width: u32, height: u32) -> LPARAM {
        LPARAM((((height & 0xFFFF) << 16) | (width & 0xFFFF)) as usize as isize)
    }

    fn window_hwnd(window: &Window) -> Result<HWND, String> {
        let handle = HasWindowHandle::window_handle(window)
            .map_err(|error| format!("window handle failed: {error}"))?;
        match handle.as_raw() {
            RawWindowHandle::Win32(win32) => Ok(HWND(win32.hwnd.get() as *mut _)),
            other => Err(format!("expected Win32 handle, got {other:?}")),
        }
    }

    fn client_size(hwnd: HWND) -> Result<(u32, u32), String> {
        let mut rect = RECT::default();
        unsafe { GetClientRect(hwnd, &mut rect) }
            .map_err(|error| format!("GetClientRect failed: {error}"))?;
        let width = u32::try_from(rect.right - rect.left)
            .map_err(|_| format!("negative client width: {}", rect.right - rect.left))?;
        let height = u32::try_from(rect.bottom - rect.top)
            .map_err(|_| format!("negative client height: {}", rect.bottom - rect.top))?;
        Ok((width, height))
    }

    fn has_request_frame(inner: &WindowsWindowInner) -> bool {
        let cb = inner.state.callbacks.request_frame.take();
        let present = cb.is_some();
        inner.state.callbacks.request_frame.set(cb);
        present
    }

    fn has_saved_restore_callback(inner: &WindowsWindowInner) -> bool {
        let cb = inner.state.restore_from_minimized.take();
        let present = cb.is_some();
        inner.state.restore_from_minimized.set(cb);
        present
    }

    /// Runs `body` against a real Windows GPUI window without panicking inside
    /// the WndProc message loop (panicking across `extern "system"` aborts the
    /// test process), and destroys the HWND cleanly before posting WM_QUIT.
    fn with_test_window<T: 'static>(
        body: impl FnOnce(HWND, Rc<WindowsWindowInner>, (u32, u32)) -> Result<T, String> + 'static,
    ) -> T {
        let result: Rc<RefCell<Option<Result<T, String>>>> = Rc::new(RefCell::new(None));
        let platform = Rc::new(WindowsPlatform::new(false).expect("WindowsPlatform::new"));
        Application::with_platform(platform).run({
            let result = result.clone();
            move |cx| {
                let options = WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(120.), px(120.)),
                        size(px(320.), px(200.)),
                    ))),
                    focus: false,
                    ..Default::default()
                };
                let window_task = cx.open_window(options, |_, cx| cx.new(|_| SolidView));
                cx.spawn(async move |cx| {
                    let _quit = QuitOnDrop;
                    let outcome = async {
                        let window = window_task
                            .await
                            .map_err(|error| format!("open_window failed: {error:#}"))?;
                        let hwnd = window
                            .update(cx, |_, window, _| window_hwnd(window))
                            .map_err(|error| format!("window update failed: {error:#}"))??;
                        let inner = window_from_hwnd(hwnd)
                            .ok_or_else(|| "window_from_hwnd returned None".to_string())?;

                        let deadline = Instant::now() + Duration::from_secs(5);
                        let initial_size = loop {
                            if let Some(sz) = gpui_renderer_d3d11::fast::swap_chain_size(
                                &inner.state.renderer.borrow(),
                            ) && sz.0 > 1
                                && sz.1 > 1
                            {
                                break sz;
                            }
                            if Instant::now() >= deadline {
                                return Err("initial swap chain was not sized".to_string());
                            }
                            cx.background_executor()
                                .timer(Duration::from_millis(10))
                                .await;
                        };

                        let output = body(hwnd, inner, initial_size);
                        *result.borrow_mut() = Some(output);

                        let _ = window.update(cx, |_, window, _| window.remove_window());
                        let teardown_deadline = Instant::now() + Duration::from_secs(5);
                        while unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                            if Instant::now() >= teardown_deadline {
                                *result.borrow_mut() =
                                    Some(Err("test window HWND was not destroyed".to_string()));
                                break;
                            }
                            cx.background_executor()
                                .timer(Duration::from_millis(10))
                                .await;
                        }

                        Ok::<(), String>(())
                    }
                    .await;
                    if let Err(error) = outcome {
                        *result.borrow_mut() = Some(Err(error));
                    }
                })
                .detach();
            }
        });

        match result.borrow_mut().take() {
            Some(Ok(value)) => value,
            Some(Err(message)) => panic!("{message}"),
            None => panic!("minimize/restore test exited without producing a result"),
        }
    }

    #[test]
    fn maximizing_from_minimized_resizes_the_renderer() {
        let (initial_size, maximized_client_size, actual_swap_chain_size, has_frame, has_saved) =
            with_test_window(|hwnd, inner, initial_size| {
                unsafe {
                    let _ = ShowWindow(hwnd, SW_MINIMIZE);
                }
                if !unsafe { IsIconic(hwnd) }.as_bool() {
                    return Err("ShowWindow(SW_MINIMIZE) did not make HWND iconic".to_string());
                }
                unsafe {
                    let _ = ShowWindow(hwnd, SW_MAXIMIZE);
                }
                if unsafe { IsIconic(hwnd) }.as_bool() || !unsafe { IsZoomed(hwnd) }.as_bool() {
                    return Err("ShowWindow(SW_MAXIMIZE) did not maximize HWND".to_string());
                }

                let maximized_client_size = client_size(hwnd)?;
                let actual_swap_chain_size =
                    gpui_renderer_d3d11::fast::swap_chain_size(&inner.state.renderer.borrow())
                        .ok_or_else(|| "swap chain missing after maximize".to_string())?;
                Ok((
                    initial_size,
                    maximized_client_size,
                    actual_swap_chain_size,
                    has_request_frame(&inner),
                    has_saved_restore_callback(&inner),
                ))
            });

        assert!(
            maximized_client_size.0 > initial_size.0 && maximized_client_size.1 > initial_size.1,
            "expected maximized client size {maximized_client_size:?} to exceed initial {initial_size:?}"
        );
        assert!(has_frame, "request_frame callback must be restored");
        assert!(
            !has_saved,
            "restore_from_minimized must be cleared after restore"
        );
        assert_eq!(
            actual_swap_chain_size, maximized_client_size,
            "swap chain stayed at pre-minimize size instead of resizing to maximized dimensions"
        );
    }

    #[test]
    fn restoring_at_a_different_size_resizes_the_renderer() {
        let (target_size, actual_size, has_frame, has_saved) =
            with_test_window(|hwnd, inner, initial_size| {
                let target_size = (initial_size.0 + 160, initial_size.1);
                unsafe {
                    SendMessageW(
                        hwnd,
                        WM_SIZE,
                        Some(WPARAM(SIZE_MINIMIZED as usize)),
                        Some(LPARAM(0)),
                    );
                    SendMessageW(
                        hwnd,
                        WM_SIZE,
                        Some(WPARAM(SIZE_RESTORED as usize)),
                        Some(make_wm_size_lparam(target_size.0, target_size.1)),
                    );
                }
                let actual_size =
                    gpui_renderer_d3d11::fast::swap_chain_size(&inner.state.renderer.borrow())
                        .ok_or_else(|| "swap chain size missing after restore".to_string())?;
                Ok((
                    target_size,
                    actual_size,
                    has_request_frame(&inner),
                    has_saved_restore_callback(&inner),
                ))
            });

        assert!(has_frame, "request_frame callback must be restored");
        assert!(
            !has_saved,
            "restore_from_minimized must be cleared after restore"
        );
        assert_eq!(
            actual_size, target_size,
            "swap chain stayed at pre-minimize size instead of resizing to restored dimensions"
        );
    }

    #[test]
    fn duplicate_size_minimized_preserves_request_frame_callback() {
        let (target_size, actual_size, has_frame, has_saved) =
            with_test_window(|hwnd, inner, initial_size| {
                let target_size = (initial_size.0 + 160, initial_size.1);
                unsafe {
                    SendMessageW(
                        hwnd,
                        WM_SIZE,
                        Some(WPARAM(SIZE_MINIMIZED as usize)),
                        Some(LPARAM(0)),
                    );
                    SendMessageW(
                        hwnd,
                        WM_SIZE,
                        Some(WPARAM(SIZE_MINIMIZED as usize)),
                        Some(LPARAM(0)),
                    );
                    SendMessageW(
                        hwnd,
                        WM_SIZE,
                        Some(WPARAM(SIZE_RESTORED as usize)),
                        Some(make_wm_size_lparam(target_size.0, target_size.1)),
                    );
                }
                let actual_size =
                    gpui_renderer_d3d11::fast::swap_chain_size(&inner.state.renderer.borrow())
                        .ok_or_else(|| "swap chain size missing after restore".to_string())?;
                Ok((
                    target_size,
                    actual_size,
                    has_request_frame(&inner),
                    has_saved_restore_callback(&inner),
                ))
            });

        assert!(
            has_frame,
            "duplicate SIZE_MINIMIZED must not overwrite restore_from_minimized with None"
        );
        assert!(
            !has_saved,
            "restore_from_minimized must be cleared after restore"
        );
        assert_eq!(actual_size, target_size);
    }

    #[test]
    fn size_maxhide_maxshow_and_replaced_callback_are_handled_safely() {
        let (
            initial_size,
            size_after_visible_maxhide_show,
            size_after_minimized_maxhide_show,
            still_saved_while_minimized,
            still_paused_while_minimized,
            new_callback_ran,
        ) = with_test_window(|hwnd, inner, initial_size| {
            unsafe {
                SendMessageW(
                    hwnd,
                    WM_SIZE,
                    Some(WPARAM(SIZE_MAXHIDE as usize)),
                    Some(LPARAM(0)),
                );
                SendMessageW(
                    hwnd,
                    WM_SIZE,
                    Some(WPARAM(SIZE_MAXSHOW as usize)),
                    Some(LPARAM(0)),
                );
            }
            let size_after_visible_maxhide_show =
                gpui_renderer_d3d11::fast::swap_chain_size(&inner.state.renderer.borrow())
                    .ok_or_else(|| {
                        "swap chain missing after visible MAXHIDE/MAXSHOW".to_string()
                    })?;

            unsafe {
                SendMessageW(
                    hwnd,
                    WM_SIZE,
                    Some(WPARAM(SIZE_MINIMIZED as usize)),
                    Some(LPARAM(0)),
                );
                SendMessageW(
                    hwnd,
                    WM_SIZE,
                    Some(WPARAM(SIZE_MAXHIDE as usize)),
                    Some(LPARAM(0)),
                );
                SendMessageW(
                    hwnd,
                    WM_SIZE,
                    Some(WPARAM(SIZE_MAXSHOW as usize)),
                    Some(LPARAM(0)),
                );
            }
            let size_after_minimized_maxhide_show =
                gpui_renderer_d3d11::fast::swap_chain_size(&inner.state.renderer.borrow())
                    .ok_or_else(|| {
                        "swap chain missing after minimized MAXHIDE/MAXSHOW".to_string()
                    })?;
            let still_saved_while_minimized = has_saved_restore_callback(&inner);
            let still_paused_while_minimized = !has_request_frame(&inner);

            // Simulate a newer `on_request_frame` callback registered while minimized:
            // restoring must not clobber it with the stale pre-minimize callback.
            let called = Rc::new(Cell::new(false));
            let called_flag = called.clone();
            inner
                .state
                .callbacks
                .request_frame
                .set(Some(Box::new(move |_| {
                    called_flag.set(true);
                })));
            unsafe {
                SendMessageW(
                    hwnd,
                    WM_SIZE,
                    Some(WPARAM(SIZE_RESTORED as usize)),
                    Some(make_wm_size_lparam(initial_size.0, initial_size.1)),
                );
            }
            if let Some(mut cb) = inner.state.callbacks.request_frame.take() {
                cb(RequestFrameOptions::default());
                inner.state.callbacks.request_frame.set(Some(cb));
            }

            Ok((
                initial_size,
                size_after_visible_maxhide_show,
                size_after_minimized_maxhide_show,
                still_saved_while_minimized,
                still_paused_while_minimized,
                called.get(),
            ))
        });

        assert_eq!(
            size_after_visible_maxhide_show, initial_size,
            "SIZE_MAXHIDE/SIZE_MAXSHOW (lparam=0) must not shrink swap chain to 1x1"
        );
        assert_eq!(
            size_after_minimized_maxhide_show, initial_size,
            "SIZE_MAXHIDE/SIZE_MAXSHOW while minimized must not resize swap chain"
        );
        assert!(
            still_saved_while_minimized && still_paused_while_minimized,
            "SIZE_MAXHIDE/SIZE_MAXSHOW must not prematurely leave minimized state"
        );
        assert!(
            new_callback_ran,
            "on_restored must preserve a newer request_frame callback registered while minimized"
        );
    }
}
