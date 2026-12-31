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
//!
//! The drop target is revoked once: removing a window from GPUI revokes it in
//! the deferred teardown right before `DestroyWindow`, whose `WM_DESTROY`
//! would otherwise revoke it again and log `DRAGDROP_E_NOTREGISTERED`.
//!
//! The HWND can also be destroyed while GPUI still holds the window and uses
//! it: `DestroyWindow` called from outside GPUI, or the destruction of an
//! owner window, during a frame or a window update. GPUI removes the window
//! only on a later turn. Once `WM_DESTROY` runs, the in-flight frame skips
//! presentation and its IME update, popup work stops, and queued fullscreen
//! changes are skipped. Bounds queries use the placement saved at teardown.

use std::{cell::Cell, future::Future, rc::Rc};

use gpui::{Scene, Task};
use gpui_util::ResultExt;
use windows::Win32::{
    Foundation::{ERROR_INVALID_WINDOW_HANDLE, HWND, POINT},
    Graphics::Gdi::ScreenToClient,
    System::Ole::RevokeDragDrop,
    UI::{
        Input::Ime::{HIMC, ImmAssociateContextEx},
        WindowsAndMessaging::{GetWindowPlacement, WINDOWPLACEMENT},
    },
};

use crate::{WindowsWindow, WindowsWindowInner};

/// The VSync worker can still see a tracked HWND after DestroyWindow returns.
/// Even a successful IsWindow check cannot keep it alive through the next call.
pub(crate) fn ignore_closed_window(error: windows::core::Error) -> windows::core::Result<()> {
    if error.code() == ERROR_INVALID_WINDOW_HANDLE.to_hresult() {
        Ok(())
    } else {
        Err(error)
    }
}

/// How far a window's teardown has gone.
#[derive(Default)]
pub(crate) struct Teardown {
    /// `WM_DESTROY` has been handled.
    destroyed: Cell<bool>,
    /// The window's drop target has been revoked.
    drop_target_revoked: Cell<bool>,
    /// The window's placement when `WM_DESTROY` arrived.
    placement: Cell<WINDOWPLACEMENT>,
}

impl Teardown {
    /// The HWND has been destroyed and must not be used any more.
    pub(crate) fn destroyed(&self) -> bool {
        self.destroyed.get()
    }
}

/// The HWND can still receive WM_SIZE and WM_MOVE after GPUI removes
/// the window and before the deferred DestroyWindow runs.
pub(crate) fn clear_bounds_callbacks(callbacks: &crate::window::Callbacks) {
    callbacks.resize.take();
    callbacks.moved.take();
}

/// Called from `WM_DESTROY`, while the handle is still valid.
pub(crate) fn on_destroy(teardown: &Teardown, hwnd: HWND) {
    let mut placement = WINDOWPLACEMENT {
        length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    if unsafe { GetWindowPlacement(hwnd, &mut placement) }
        .log_err()
        .is_some()
    {
        teardown.placement.set(placement);
    }
    teardown.destroyed.set(true);
    crate::fast::popup_host::destroyed(hwnd);
    revoke_drop_target(teardown, hwnd);
}

/// Revokes `hwnd`'s drop target, unless it already was.
pub(crate) fn revoke_drop_target(teardown: &Teardown, hwnd: HWND) {
    if !teardown.drop_target_revoked.replace(true) {
        unsafe { RevokeDragDrop(hwnd).log_err() };
    }
}

/// Converts `point` to client coordinates. After `WM_DESTROY` there is no
/// client area, so `point` is left in screen coordinates.
pub(crate) fn to_client(teardown: &Teardown, hwnd: HWND, point: &mut POINT) {
    if !teardown.destroyed() {
        unsafe { ScreenToClient(hwnd, point).ok().log_err() };
    }
}

/// Forwarded to by `WindowsWindow::draw`.
pub(crate) fn draw(window: &WindowsWindow, scene: &Scene) {
    if window.state.fast_teardown.destroyed() {
        return;
    }
    #[cfg(test)]
    super::native_tests::about_to_draw(window);
    super::resize_background::frame_drawn(window, scene);
    window
        .state
        .renderer
        .borrow_mut()
        .draw(scene, window.state.background_appearance.get())
        .log_err();
    crate::fast::frame_schedule::schedule_frame(window);
}

/// The frame callback can destroy the HWND before the IME state is updated.
pub(crate) fn update_ime_enabled(window: &WindowsWindowInner, hwnd: HWND) {
    if !window.state.fast_teardown.destroyed() {
        window.update_ime_enabled(hwnd);
    }
}

/// Querying text-input eligibility can itself destroy the HWND.
pub(crate) fn should_update_ime(window: &WindowsWindowInner, enabled: bool) -> bool {
    !window.state.fast_teardown.destroyed() && enabled != window.state.ime_enabled.get()
}

/// Completing the IME composition can dispatch text input that destroys the HWND.
pub(crate) fn disassociate_ime(window: &WindowsWindowInner, hwnd: HWND) {
    if !window.state.fast_teardown.destroyed() {
        unsafe { ImmAssociateContextEx(hwnd, HIMC::default(), 0) }
            .ok()
            .log_err();
    }
}

/// `GetWindowPlacement`, for `WindowsWindowState::calculate_window_bounds`.
/// After `WM_DESTROY` it gives the placement the window had then, so GPUI
/// still takes its restore bounds and whether it was maximized from it.
///
/// # Safety
///
/// As `GetWindowPlacement`'s.
pub(crate) unsafe fn window_placement(
    teardown: &Teardown,
    hwnd: HWND,
    placement: &mut WINDOWPLACEMENT,
) -> windows::core::Result<()> {
    if teardown.destroyed() {
        *placement = teardown.placement.get();
        return Ok(());
    }
    unsafe { GetWindowPlacement(hwnd, placement) }
}

/// Spawns a fullscreen task that starts only if `WM_DESTROY` has yet to run.
pub(crate) fn spawn_unless_destroyed(
    window: &Rc<WindowsWindowInner>,
    task: impl Future<Output = ()> + 'static,
) -> Task<()> {
    let inner = window.clone();
    window.executor.spawn(async move {
        if !inner.state.fast_teardown.destroyed() {
            task.await;
        }
    })
}

#[cfg(all(test, feature = "d3d11"))]
mod tests {
    use std::{
        cell::RefCell,
        rc::Rc,
        sync::{Mutex, Once},
        thread::{self, ThreadId},
        time::{Duration, Instant},
    };

    use gpui::{
        AppContext, Application, AsyncApp, Bounds, Context, Empty, IntoElement, ParentElement,
        QuitMode, Render, Styled, Window, WindowBounds, WindowHandle, WindowOptions, canvas,
        deferred, div, point, px, rgb, size,
    };
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{
            DestroyWindow, IsWindow, PostQuitMessage, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
        },
    };

    use crate::{
        WindowsPlatform,
        fast::{native_tests, popup_host},
    };

    /// The threads the tests' applications run on, the only ones captured:
    /// other tests run in parallel in the same process.
    static APP_THREADS: Mutex<Vec<ThreadId>> = Mutex::new(Vec::new());
    /// Every warning and error logged on `APP_THREADS`, with its thread.
    static LOGGED: Mutex<Vec<(ThreadId, String)>> = Mutex::new(Vec::new());

    struct Capture;

    impl log::Log for Capture {
        fn enabled(&self, metadata: &log::Metadata) -> bool {
            metadata.level() <= log::Level::Warn
        }

        fn log(&self, record: &log::Record) {
            let thread = thread::current().id();
            if self.enabled(record.metadata()) && APP_THREADS.lock().unwrap().contains(&thread) {
                LOGGED.lock().unwrap().push((
                    thread,
                    format!("{} {}: {}", record.level(), record.target(), record.args()),
                ));
            }
        }

        fn flush(&self) {}
    }

    /// Captures the warnings and errors logged on this thread from now on.
    fn capture_log() {
        static CAPTURE: Capture = Capture;
        static INSTALL: Once = Once::new();
        INSTALL.call_once(|| {
            log::set_logger(&CAPTURE).unwrap();
            log::set_max_level(log::LevelFilter::Warn);
        });
        APP_THREADS.lock().unwrap().push(thread::current().id());
    }

    /// The warnings and errors logged on this thread.
    fn logged() -> Vec<String> {
        let thread = thread::current().id();
        LOGGED
            .lock()
            .unwrap()
            .iter()
            .filter(|(logged_on, _)| *logged_on == thread)
            .map(|(_, line)| line.clone())
            .collect()
    }

    #[test]
    fn vsync_dispatch_during_close_logs_nothing() {
        use crate::fast::frame_schedule::{FrameRequest, take_request};
        use gpui_util::ResultExt;
        use std::sync::mpsc;
        use windows::{
            Win32::{
                Foundation::{LPARAM, WPARAM},
                Graphics::Gdi::{RDW_INVALIDATE, RedrawWindow},
                UI::WindowsAndMessaging::{CreateWindowExW, PostMessageW},
            },
            core::w,
        };

        // Let the owner destroy the HWND after the worker's IsWindow check,
        // but before the worker posts the visibility change or invalidates it.
        let (created, window) = mpsc::channel();
        let (close, requested) = mpsc::channel();
        let owner = thread::spawn(move || unsafe {
            let hwnd = CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!("gpui_vsync_close"),
                Default::default(),
                0,
                0,
                100,
                100,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            created.send(crate::SafeHwnd::from(hwnd)).unwrap();
            requested.recv().unwrap();
            DestroyWindow(hwnd).unwrap();
        });

        capture_log();
        let hwnd = window.recv().unwrap().as_raw();
        let request = FrameRequest::new(Default::default());
        request.request();
        assert!(take_request(hwnd, &request));
        close.send(()).unwrap();
        owner.join().unwrap();
        assert!(!unsafe { IsWindow(Some(hwnd)) }.as_bool());

        unsafe {
            PostMessageW(
                Some(hwnd),
                crate::events::WM_GPUI_PRESENTABILITY_CHANGED,
                WPARAM(0),
                LPARAM(0),
            )
            .or_else(super::ignore_closed_window)
            .log_err();
            RedrawWindow(Some(hwnd), None, None, RDW_INVALIDATE)
                .ok()
                .or_else(super::ignore_closed_window)
                .log_err();
        }
        assert_eq!(logged(), Vec::<String>::new());
    }

    #[test]
    fn vsync_dispatch_logs_other_errors() {
        use gpui_util::ResultExt;
        use windows::Win32::Foundation::ERROR_ACCESS_DENIED;

        capture_log();
        let error = windows::core::Error::from(ERROR_ACCESS_DENIED.to_hresult());
        let message = error.to_string();
        super::ignore_closed_window(error).log_err();
        let errors = logged();
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains(&message));
    }

    fn hwnd_of(window: &Window) -> HWND {
        let RawWindowHandle::Win32(handle) =
            HasWindowHandle::window_handle(window).unwrap().as_raw()
        else {
            unreachable!()
        };
        HWND(handle.hwnd.get() as *mut _)
    }

    /// Opens a window, shows it without activating it, removes it from GPUI
    /// and changes its bounds before deferred destruction runs.
    #[test]
    fn removing_a_window_logs_nothing() {
        capture_log();

        let platform = Rc::new(WindowsPlatform::new(false).unwrap());
        Application::with_platform(platform).run(|cx| {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(120.), px(120.)),
                    size(px(320.), px(200.)),
                ))),
                focus: false,
                ..Default::default()
            };
            let window = cx.open_window(options, |_, cx| cx.new(|_| Empty));
            cx.spawn(async move |cx| {
                let window = window.await.unwrap();
                cx.background_executor()
                    .timer(Duration::from_millis(300))
                    .await;
                let hwnd = window
                    .update(cx, |_, window, _| {
                        let RawWindowHandle::Win32(handle) =
                            window.window_handle().unwrap().as_raw()
                        else {
                            unreachable!()
                        };
                        window.remove_window();
                        HWND(handle.hwnd.get() as *mut _)
                    })
                    .unwrap();
                // The HWND still receives WM_MOVE and WM_SIZE, but GPUI no
                // longer has a window for the bounds callbacks to update.
                unsafe {
                    SetWindowPos(hwnd, None, 80, 80, 480, 320, SWP_NOACTIVATE | SWP_NOZORDER)
                        .unwrap();
                }
                let removed = Instant::now();
                while unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                    assert!(
                        removed.elapsed() < Duration::from_secs(5),
                        "the window was not destroyed"
                    );
                    cx.background_executor()
                        .timer(Duration::from_millis(10))
                        .await;
                }
                // Let anything still queued for the window arrive.
                cx.background_executor()
                    .timer(Duration::from_millis(300))
                    .await;
                unsafe { PostQuitMessage(0) };
            })
            .detach();
        });

        let logged = logged();
        assert!(
            logged.is_empty(),
            "logged while removing a window: {logged:#?}"
        );
    }

    /// What the frame that destroyed a window saw.
    #[derive(Default)]
    struct Destroyed {
        destroyed: bool,
        panel_shown: bool,
        popup_prepared: bool,
        /// The window's bounds right before `DestroyWindow`.
        before: Option<WindowBounds>,
        /// The window's bounds right after it, the HWND gone.
        after: Option<WindowBounds>,
        presents_before: usize,
        presents_after: usize,
        draws_after: usize,
        popup_calls_after: (usize, usize),
        kept_host: Option<bool>,
    }

    /// A window showing a popup beyond it, whose HWND is destroyed from
    /// outside GPUI in the middle of the frame drawn once `destroy` is set,
    /// after prepaint has prepared the popup and a fullscreen change is queued.
    struct DestroyedWhileDrawing {
        destroy: bool,
        seen: Rc<RefCell<Destroyed>>,
    }

    impl Render for DestroyedWhileDrawing {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let destroy = std::mem::take(&mut self.destroy);
            let seen = self.seen.clone();
            div().size_full().child(
                deferred(
                    div()
                        .absolute()
                        .top(px(150.))
                        .left(px(20.))
                        .w(px(120.))
                        .h(px(120.))
                        .bg(rgb(if destroy { 0x6633cc } else { 0x3366cc }))
                        .child(
                            canvas(
                                |_, _, _| (),
                                move |_, (), window, _| {
                                    if destroy {
                                        let mut seen = seen.borrow_mut();
                                        seen.popup_prepared = window.beyond_window_area().is_some();
                                        seen.presents_before = native_tests::present_count();
                                        seen.before = Some(window.window_bounds());
                                        window.toggle_fullscreen();
                                        let hwnd = hwnd_of(window);
                                        seen.destroyed = unsafe { DestroyWindow(hwnd) }.is_ok();
                                        seen.after = Some(window.window_bounds());
                                    }
                                },
                            )
                            .size_full(),
                        ),
                )
                .beyond_window(),
            )
        }
    }

    /// Waits for `window`'s popup to show, destroys its HWND during its next
    /// frame and waits for GPUI to have removed it.
    async fn destroy_while_drawing(
        cx: &mut AsyncApp,
        window: WindowHandle<DestroyedWhileDrawing>,
        composed: bool,
    ) {
        let (hwnd, seen) = window
            .update(cx, |view, window, _| {
                if composed {
                    // A surface besides the base and overlay ones splits the
                    // scene, so the window draws through `draw_composed`.
                    window
                        .enable_window_composition()
                        .unwrap()
                        .create_gpui_surface(None)
                        .unwrap();
                }
                let hwnd = hwnd_of(window);
                native_tests::count_presents(hwnd);
                native_tests::take_draws_after_destroy();
                popup_host::take_destroyed_popup_calls();
                window.refresh();
                (hwnd, view.seen.clone())
            })
            .unwrap();
        let opened = Instant::now();
        while popup_host::shown_panel(hwnd).is_none() || native_tests::present_count() == 0 {
            if opened.elapsed() >= Duration::from_secs(5) {
                return;
            }
            cx.background_executor()
                .timer(Duration::from_millis(10))
                .await;
        }
        seen.borrow_mut().panel_shown = true;
        window
            .update(cx, |view, _, cx| {
                view.destroy = true;
                cx.notify();
            })
            .unwrap();
        let destroying = Instant::now();
        while unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            if destroying.elapsed() >= Duration::from_secs(5) {
                return;
            }
            cx.background_executor()
                .timer(Duration::from_millis(10))
                .await;
        }
        // Let the fullscreen change, GPUI's removal of the window and
        // anything else still queued for it run.
        cx.background_executor()
            .timer(Duration::from_millis(300))
            .await;
        let mut seen = seen.borrow_mut();
        seen.kept_host = Some(popup_host::hosts(hwnd));
        seen.presents_after = native_tests::present_count();
        seen.draws_after = native_tests::take_draws_after_destroy();
        seen.popup_calls_after = popup_host::take_destroyed_popup_calls();
    }

    #[test]
    fn fullscreen_spawn_uses_a_qualified_teardown_hook() {
        let window_source = include_str!("../window.rs");
        assert!(window_source.contains("crate::fast::teardown::spawn_unless_destroyed("));
    }

    /// Destroys the HWND of a maximized window drawn plainly, then of a
    /// window drawn through `draw_composed`, each in the middle of a frame,
    /// with a popup shown and a fullscreen change queued. The in-flight frame
    /// reaches the popup host and queries bounds even after destruction.
    #[test]
    fn destroying_a_window_while_it_draws_logs_nothing() {
        capture_log();

        let seen: [Rc<RefCell<Destroyed>>; 2] = Default::default();
        let platform = Rc::new(WindowsPlatform::new(false).unwrap());
        Application::with_platform(platform).run({
            let seen = seen.clone();
            move |cx| {
                cx.set_quit_mode(QuitMode::Explicit);
                let [plain, composed] = [(true, 120., &seen[0]), (false, 480., &seen[1])].map(
                    |(maximized, x, seen)| {
                        let bounds = Bounds::new(point(px(x), px(120.)), size(px(320.), px(200.)));
                        let window_bounds = if maximized {
                            WindowBounds::Maximized(bounds)
                        } else {
                            WindowBounds::Windowed(bounds)
                        };
                        let options = WindowOptions {
                            window_bounds: Some(window_bounds),
                            focus: false,
                            ..Default::default()
                        };
                        let seen = seen.clone();
                        cx.open_window(options, |_, cx| {
                            cx.new(|_| DestroyedWhileDrawing {
                                destroy: false,
                                seen,
                            })
                        })
                    },
                );
                cx.spawn(async move |cx| {
                    destroy_while_drawing(cx, plain.await.unwrap(), false).await;
                    destroy_while_drawing(cx, composed.await.unwrap(), true).await;
                    unsafe { PostQuitMessage(0) };
                })
                .detach();
            }
        });

        for (seen, maximized) in seen.iter().zip([true, false]) {
            let seen = seen.borrow();
            assert!(seen.panel_shown, "the native popup panel did not show");
            assert!(seen.destroyed, "DestroyWindow failed");
            assert!(seen.popup_prepared, "prepaint did not prepare the popup");
            assert!(seen.presents_before > 0, "the live window did not present");
            assert_eq!(seen.kept_host, Some(false), "the host was kept or restored");
            let (room_queries, present_attempts) = seen.popup_calls_after;
            assert!(
                room_queries > 0,
                "the dead window's popup room was not queried"
            );
            assert!(present_attempts > 0, "the prepared popup was not submitted");
            assert_eq!(seen.draws_after, 0, "the dead window reached the renderer");
            assert_eq!(seen.presents_after, seen.presents_before);
            assert_eq!(
                matches!(seen.before, Some(WindowBounds::Maximized(_))),
                maximized,
                "bounds before DestroyWindow: {:?}",
                seen.before
            );
            assert_eq!(
                seen.after, seen.before,
                "bounds after DestroyWindow differ from those before"
            );
        }
        let logged = logged();
        assert!(
            logged.is_empty(),
            "logged while destroying a window during a frame: {logged:#?}"
        );
    }
}
