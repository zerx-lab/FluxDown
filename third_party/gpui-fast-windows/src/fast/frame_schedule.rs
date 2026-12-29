// Modified by Longbridge for gpui-fast.
//! Demand-driven Windows frames, including idle device recovery and manipulation tails.

use super::device_wake::DeviceWake;
use crate::direct_manipulation::DirectManipulationHandler;
use crate::{DrawCoordinator, SafeHwnd, WindowsWindow, WindowsWindowInner};
use gpui::{DispatchEventResult, PlatformInput, WindowVisibility};
use gpui_util::ResultExt;
use std::{
    cell::Cell,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::HWND,
    Graphics::{
        Direct3D11::ID3D11Device,
        DirectManipulation::{DIRECTMANIPULATION_INERTIA, DIRECTMANIPULATION_RUNNING},
        Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
        Gdi::ValidateRect,
    },
    UI::WindowsAndMessaging::{IsIconic, IsWindow, IsWindowVisible},
};

/// Use the same hidden window, wake coalescing and app-borrow deferral as
/// other foreground tasks. No visible window or frame request is needed.
#[cfg(feature = "d3d11")]
pub(crate) fn watch_idle(
    graphics: &crate::graphics::GraphicsSession,
    executor: &gpui::ForegroundExecutor,
) {
    let foreground = executor.to_send();
    gpui_renderer_d3d11::fast::set_idle_flush_hook(graphics, move |flush| {
        foreground
            .spawn(async move {
                let _submitted = flush();
                #[cfg(test)]
                if _submitted {
                    IDLE_FLUSHES.with(|count| count.set(count.get() + 1));
                }
            })
            .detach();
    });
}

#[cfg(all(test, feature = "d3d11"))]
thread_local! {
    static IDLE_FLUSHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How long a touchpad contact keeps Direct Manipulation updating before its gesture starts.
const CONTACT_POLL: Duration = Duration::from_secs(1);

/// Bounded wakeup interval used only while at least one live, visible, non-minimized
/// window is cloaked by DWM (e.g. on another virtual desktop) and holds a deferred
/// frame, since Windows sends no window message on uncloak. Hidden, minimized, and
/// idle windows wake on window messages or new requests with 0 wakeups/sec.
const DEFERRED_POLL: Duration = Duration::from_millis(250);

/// Fallback poll interval when Windows cannot register a device-removal notification.
const NO_DEVICE_NOTIFICATION_POLL: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(crate) struct FrameWake {
    pending: parking_lot::Mutex<bool>,
    changed: parking_lot::Condvar,
}

impl FrameWake {
    pub(crate) fn request(&self) {
        *self.pending.lock() = true;
        // A replacement GPU thread may start before the previous one exits.
        self.changed.notify_all();
    }

    #[cfg(test)]
    pub(crate) fn wait(&self, stopped: &AtomicBool, device_notifications: bool) -> bool {
        self.wait_inner(stopped, device_notifications, false)
    }

    fn wait_inner(
        &self,
        stopped: &AtomicBool,
        device_notifications: bool,
        poll_deferred: bool,
    ) -> bool {
        let timeout = if poll_deferred {
            Some(DEFERRED_POLL)
        } else if !device_notifications {
            // Keep recovery available if Windows cannot register a device notification.
            Some(NO_DEVICE_NOTIFICATION_POLL)
        } else {
            None
        };
        let deadline = timeout.map(|limit| Instant::now() + limit);
        let mut pending = self.pending.lock();
        while !*pending && !stopped.load(Ordering::Acquire) {
            match deadline {
                Some(deadline) => {
                    if self.changed.wait_until(&mut pending, deadline).timed_out() {
                        break;
                    }
                }
                None => self.changed.wait(&mut pending),
            }
        }
        if stopped.load(Ordering::Acquire) {
            return false;
        }
        *pending = false;
        true
    }
}

const PENDING: u8 = 1 << 0;
const DEFERRED: u8 = 1 << 1;

pub(crate) struct FrameRequest {
    /// Bitmask of [`PENDING`] (a request has woken the VSync worker) and
    /// [`DEFERRED`] (a pending request was discarded while the window was not
    /// presentable and should be delivered once the window becomes presentable
    /// again).
    state: AtomicU8,
    hwnd: Option<SafeHwnd>,
    wake: Arc<FrameWake>,
}

impl FrameRequest {
    #[cfg(test)]
    pub(crate) fn new(wake: Arc<FrameWake>) -> Self {
        Self {
            state: AtomicU8::new(0),
            hwnd: None,
            wake,
        }
    }

    fn with_hwnd(hwnd: HWND, wake: Arc<FrameWake>) -> Self {
        Self {
            state: AtomicU8::new(0),
            hwnd: Some(SafeHwnd::from(hwnd)),
            wake,
        }
    }

    pub(crate) fn request(&self) {
        // A request already pending has woken the worker, which has yet to take it.
        if self.state.fetch_or(PENDING, Ordering::AcqRel) & PENDING == 0 {
            self.wake.request();
        }
    }

    /// Starts scheduling after the window is added to the worker's tracked list.
    pub(crate) fn start(&self) {
        // A creation-time request may have woken the worker before registration.
        self.state.fetch_or(PENDING, Ordering::Release);
        self.wake.request();
    }

    /// Atomically moves [`PENDING`] to [`DEFERRED`] for a non-presentable window
    /// so future `request()` calls can still wake the worker instead of seeing a
    /// stale pending bit forever, while remembering that a frame was requested.
    /// Returns `true` if a pending request was moved to [`DEFERRED`].
    pub(crate) fn discard(&self) -> bool {
        let mut state = self.state.load(Ordering::Acquire);
        loop {
            if state & PENDING == 0 {
                return false;
            }
            let next = (state & !PENDING) | DEFERRED;
            match self
                .state
                .compare_exchange_weak(state, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return true,
                Err(actual) => state = actual,
            }
        }
    }

    pub(crate) fn has_deferred(&self) -> bool {
        self.state.load(Ordering::Acquire) & DEFERRED != 0
    }

    /// Re-arms the worker when a window with a deferred request becomes
    /// presentable again or receives input.
    pub(crate) fn resume_deferred(&self) {
        let mut state = self.state.load(Ordering::Acquire);
        loop {
            if state & DEFERRED == 0 {
                return;
            }
            let next = (state & !DEFERRED) | PENDING;
            match self
                .state
                .compare_exchange_weak(state, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(prev) => {
                    if prev & PENDING == 0 {
                        self.wake.request();
                    }
                    return;
                }
                Err(actual) => state = actual,
            }
        }
    }

    pub(crate) fn take(&self) -> bool {
        self.state.swap(0, Ordering::AcqRel) != 0
    }

    fn is_presentable(&self) -> bool {
        self.hwnd
            .is_some_and(|hwnd| crate::window::is_window_presentable(hwnd.as_raw()))
    }

    /// Whether this window is live, visible, not minimized, and currently cloaked
    /// by DWM. Only cloaked windows need the bounded poll because Windows sends
    /// no message on uncloak; hidden and minimized windows wake on `WM_SHOWWINDOW`
    /// / `WM_SIZE` via `on_visibility_change` and `minimize_restore::on_restored`.
    fn is_cloaked_visible(&self) -> bool {
        self.hwnd.is_some_and(|hwnd| {
            let hwnd = hwnd.as_raw();
            unsafe {
                if !IsWindow(Some(hwnd)).as_bool()
                    || !IsWindowVisible(hwnd).as_bool()
                    || IsIconic(hwnd).as_bool()
                {
                    return false;
                }
                let mut cloaked = 0u32;
                DwmGetWindowAttribute(
                    hwnd,
                    DWMWA_CLOAKED,
                    (&raw mut cloaked).cast(),
                    std::mem::size_of::<u32>() as u32,
                )
                .is_ok_and(|()| cloaked != 0)
            }
        })
    }
}

/// The VSync worker's side of the schedule: its wake, and the device-removal registration
/// that lets it sleep without polling for device loss.
pub(crate) struct Worker {
    wake: Arc<FrameWake>,
    device_wake: Option<DeviceWake>,
}

impl Worker {
    pub(crate) fn new(wake: Arc<FrameWake>, device: &ID3D11Device) -> Self {
        let device_wake = DeviceWake::start(device, &wake);
        Self { wake, device_wake }
    }

    pub(crate) fn wait(&self, stopped: &AtomicBool) -> bool {
        let poll_deferred = HAS_DEFERRED.replace(false);
        self.wake
            .wait_inner(stopped, self.device_wake.is_some(), poll_deferred)
    }

    /// Registers for removal of the device that replaced a lost one.
    pub(crate) fn watch(&mut self, device: &ID3D11Device) {
        self.device_wake = DeviceWake::start(device, &self.wake);
    }

    /// After the session's device monitor ran: registers for removal of the device it
    /// recreated, if it recreated one.
    pub(crate) fn watch_recovered(&mut self, device: &WatchedDevice) {
        if let Some(recovered) = device.0.lock().1.take() {
            self.watch(&recovered);
        }
    }
}

/// The device the VSync worker registers for removal: the session's device, and the one
/// zed#67885's device monitor recreated after a loss, until the worker takes it.
#[derive(Clone)]
pub(crate) struct WatchedDevice(Arc<parking_lot::Mutex<(ID3D11Device, Option<ID3D11Device>)>>);

impl WatchedDevice {
    pub(crate) fn new(graphics: &crate::graphics::GraphicsSession) -> Self {
        let device = gpui_renderer_d3d11::fast::device(graphics);
        Self(Arc::new(parking_lot::Mutex::new((device, None))))
    }

    /// Called from the device monitor's recovery callback with the new session snapshot.
    pub(crate) fn recovered(&self, graphics: &crate::graphics::GraphicsSession) {
        let device = gpui_renderer_d3d11::fast::device(graphics);
        let mut watched = self.0.lock();
        watched.0 = device.clone();
        watched.1 = Some(device);
    }

    pub(crate) fn device(&self) -> ID3D11Device {
        self.0.lock().0.clone()
    }
}

pub(crate) fn frame_wake(coordinator: &DrawCoordinator) -> Arc<FrameWake> {
    coordinator.fast_frame_wake.clone()
}

/// Drops a pending request for a non-presentable window so `FrameRequest::request`
/// never stalls on a stale `PENDING` bit after the worker goes back to sleep.
///
/// Re-checks presentability after clearing `PENDING`: if the window became
/// presentable between the worker's initial check and `discard()` (for example,
/// `ShowWindow` followed immediately by `request()`), re-arms the worker so that
/// transition cannot miss a wakeup. Otherwise, if the window is cloaked by DWM
/// while still holding a deferred frame, marks `HAS_DEFERRED` so the next worker
/// sleep uses a bounded timeout to catch silent uncloaking; hidden and minimized
/// windows do not poll and instead wake via visibility/restore notifications.
pub(crate) fn discard_request(request: &FrameRequest) {
    let discarded = request.discard();
    if request.has_deferred() {
        if discarded && request.is_presentable() {
            request.resume_deferred();
        } else if request.is_cloaked_visible() {
            HAS_DEFERRED.set(true);
        }
    }
}

/// Takes a window's pending request; the worker redraws only windows that asked for a frame.
pub(crate) fn take_request(hwnd: HWND, request: &FrameRequest) -> bool {
    #[cfg(test)]
    crate::fast::native_tests::before_frame_request(hwnd);
    // The main thread may destroy a window while the VSync thread still holds its handle;
    // skip it instead of letting the caller call RedrawWindow on an invalid HWND.
    request.take() && unsafe { IsWindow(Some(hwnd)) }.as_bool()
}

/// A gap longer than this between frames means the worker woke from idle.
const IDLE_GAP: std::time::Duration = std::time::Duration::from_millis(40);

thread_local! {
    static LAST_FRAME: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
    /// Set by `discard_request` during a worker sweep whenever at least one live
    /// DWM-cloaked window still holds a `DEFERRED` frame; consumed and reset
    /// by `Worker::wait` before sleeping.
    static HAS_DEFERRED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Waits for the VSync that paces the next frame on the VSync worker thread.
///
/// A worker woken from idle draws at once: DWM has nothing queued for the window, so the
/// Present lands at the next composition anyway, while `DwmFlush` after an idle period tends
/// to return early and fall back to sleeping a full interval. Frames that follow closely stay
/// on VSync, so continuous animation cannot spin.
pub(crate) fn next(vsync: &crate::vsync::VSyncProvider) -> gpui::FrameRequestSource {
    let idle = LAST_FRAME.get().is_none_or(|at| at.elapsed() > IDLE_GAP);
    let source = if idle {
        gpui::FrameRequestSource::LocalSchedule
    } else {
        vsync.wait_for_vsync()
    };
    LAST_FRAME.set(Some(Instant::now()));
    source
}

pub(crate) fn stop_vsync(stop: Arc<AtomicBool>, coordinator: &DrawCoordinator) {
    // Joining here would deadlock a worker sending a synchronous window message.
    stop.store(true, Ordering::Release);
    coordinator.fast_frame_wake.request();
}

pub(crate) fn new_request(hwnd: HWND, coordinator: &DrawCoordinator) -> Arc<FrameRequest> {
    Arc::new(FrameRequest::with_hwnd(
        hwnd,
        coordinator.fast_frame_wake.clone(),
    ))
}

pub(crate) fn frame_waker(window: &WindowsWindow) -> Option<Rc<dyn Fn()>> {
    let request = window.state.fast_frame_request.clone();
    Some(Rc::new(move || request.request()))
}

pub(crate) fn schedule_frame(window: &WindowsWindow) {
    if window.state.fast_teardown.destroyed() {
        return;
    }
    window.state.fast_frame_request.request();
}

pub(crate) fn on_input(
    window: &WindowsWindow,
    mut callback: Box<dyn FnMut(PlatformInput) -> DispatchEventResult>,
) {
    #[cfg(test)]
    let hwnd = gpui::PlatformWindow::get_raw_handle(window).0 as usize;
    let request = window.state.fast_frame_request.clone();
    window
        .state
        .callbacks
        .input
        .set(Some(Box::new(move |event| {
            #[cfg(test)]
            crate::fast::native_tests::input(hwnd);
            let result = callback(event);
            request.resume_deferred();
            result
        })));
}

pub(crate) fn on_visibility_change(
    window: &WindowsWindow,
    mut callback: Box<dyn FnMut(WindowVisibility)>,
) -> Box<dyn FnMut(WindowVisibility)> {
    let request = window.state.fast_frame_request.clone();
    Box::new(move |visibility| {
        callback(visibility);
        if visibility == WindowVisibility::Visible {
            request.resume_deferred();
        }
    })
}

pub(crate) fn defer_draw(window: &WindowsWindowInner, handle: HWND) {
    // Validate nested paints now and retry at VSync instead of spinning a modal message loop.
    validate_current_paint(handle);
    window.state.fast_frame_request.request();
}

pub(crate) fn validate_current_paint(handle: HWND) {
    // Retire only the current paint, before callbacks can request another one.
    // A trailing ValidateRect would also erase a concurrent worker invalidation.
    unsafe {
        ValidateRect(Some(handle), None).ok().log_err();
    }
}

/// Keeps Direct Manipulation updating while a touchpad gesture may be in progress.
pub(crate) struct ManipulationFrames {
    request: Arc<FrameRequest>,
    contact_at: Cell<Option<Instant>>,
}

impl ManipulationFrames {
    pub(crate) fn new(request: Arc<FrameRequest>) -> Self {
        Self {
            request,
            contact_at: Cell::new(None),
        }
    }

    pub(crate) fn contact(&self) {
        self.contact_at.set(Some(Instant::now()));
        self.request.request();
    }
}

pub(crate) fn update_manipulation(handler: &DirectManipulationHandler) {
    let frames = &handler.fast_manipulation;
    unsafe {
        handler.update_manager.Update(None).log_err();
        let running = handler.viewport.GetStatus().is_ok_and(|status| {
            status == DIRECTMANIPULATION_RUNNING || status == DIRECTMANIPULATION_INERTIA
        });
        if running {
            frames.contact_at.set(None);
        }
        // Direct Manipulation consumes a contact's pointer messages, so until the gesture
        // starts nothing else requests the frames that run Update.
        let contact = frames
            .contact_at
            .get()
            .is_some_and(|at| at.elapsed() < CONTACT_POLL);
        if running || contact {
            frames.request.request();
        } else {
            frames.contact_at.set(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{FrameRequest, FrameWake};
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
        thread,
        time::Duration,
    };

    #[test]
    fn window_registration_schedules_initial_frame() {
        for (requested, consumed) in [(false, false), (true, false), (true, true)] {
            let wake = Arc::new(FrameWake::default());
            let request = FrameRequest::new(wake.clone());
            if requested {
                request.request();
                assert!(wake.wait(&AtomicBool::new(false), true));
            }
            if consumed {
                assert!(request.take());
            }
            request.start();
            assert!(*wake.pending.lock());
            assert!(wake.wait(&AtomicBool::new(false), true));
            assert!(request.take());
            assert!(!request.take());
            assert!(!*wake.pending.lock());
        }
    }

    #[test]
    fn requests_coalesce_without_invalidating_other_windows() {
        let wake = Arc::new(FrameWake::default());
        let first = FrameRequest::new(wake.clone());
        let second = FrameRequest::new(wake.clone());
        first.request();
        first.request();
        assert!(first.take());
        assert!(!first.take());
        assert!(!second.take());
        assert!(wake.wait(&AtomicBool::new(false), true));
        assert!(!*wake.pending.lock());
    }

    #[test]
    fn stop_wakes_a_sleeping_worker() {
        let wake = Arc::new(FrameWake::default());
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let worker = {
            let wake = wake.clone();
            let stop = stop.clone();
            thread::spawn(move || {
                tx.send(wake.wait(&stop, true)).unwrap();
            })
        };
        assert!(matches!(
            rx.recv_timeout(Duration::from_millis(20)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        stop.store(true, Ordering::Release);
        wake.request();
        assert!(!rx.recv_timeout(Duration::from_secs(2)).unwrap());
        worker.join().unwrap();
    }

    #[test]
    fn replacement_worker_cannot_consume_the_old_workers_stop() {
        let wake = Arc::new(FrameWake::default());
        let old_stop = Arc::new(AtomicBool::new(false));
        let new_stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let workers = [(true, old_stop.clone()), (false, new_stop)].map(|(old, stop)| {
            let wake = wake.clone();
            let tx = tx.clone();
            thread::spawn(move || {
                tx.send((old, wake.wait(&stop, true))).unwrap();
            })
        });
        old_stop.store(true, Ordering::Release);
        wake.request();
        let mut results = [
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        ];
        results.sort_by_key(|(old, _)| *old);
        assert_eq!(results, [(false, true), (true, false)]);
        for worker in workers {
            worker.join().unwrap();
        }
    }

    #[test]
    fn discard_clears_pending_so_subsequent_request_wakes_worker() {
        let wake = Arc::new(FrameWake::default());
        let request = FrameRequest::new(wake.clone());

        request.request();
        assert!(wake.wait(&AtomicBool::new(false), true));
        assert!(!*wake.pending.lock());

        assert!(request.discard());
        assert!(!request.discard());
        assert!(!*wake.pending.lock());

        request.request();
        assert!(
            *wake.pending.lock(),
            "request() after discard() must wake the VSync worker"
        );
        assert!(wake.wait(&AtomicBool::new(false), true));
        assert!(request.take());
        assert!(!request.take());
    }

    #[test]
    fn take_delivers_deferred_request_once_presentable() {
        let wake = Arc::new(FrameWake::default());
        let request = FrameRequest::new(wake.clone());

        request.request();
        assert!(wake.wait(&AtomicBool::new(false), true));
        assert!(request.discard());
        assert!(!*wake.pending.lock());

        assert!(
            request.take(),
            "take() must deliver a deferred frame once the window becomes presentable"
        );
        assert!(!request.take());
    }

    #[test]
    fn resume_deferred_wakes_worker_and_ignores_idle_or_already_pending() {
        let wake = Arc::new(FrameWake::default());
        let request = FrameRequest::new(wake.clone());

        // Idle window: resume_deferred is a no-op and must not wake the worker.
        request.resume_deferred();
        assert!(!*wake.pending.lock());
        assert!(!request.take());

        // Deferred window: resume_deferred moves DEFERRED -> PENDING and wakes the worker.
        request.request();
        assert!(wake.wait(&AtomicBool::new(false), true));
        assert!(request.discard());
        assert!(!*wake.pending.lock());

        request.resume_deferred();
        assert!(
            *wake.pending.lock(),
            "resume_deferred() must wake the worker when a request was deferred"
        );
        assert!(wake.wait(&AtomicBool::new(false), true));
        assert!(request.take());
        assert!(!request.take());

        // Both DEFERRED and PENDING set: resume_deferred clears DEFERRED without double-waking.
        request.request();
        assert!(wake.wait(&AtomicBool::new(false), true));
        assert!(request.discard());
        request.request();
        assert!(wake.wait(&AtomicBool::new(false), true));
        assert!(!*wake.pending.lock());

        request.resume_deferred();
        assert!(
            !*wake.pending.lock(),
            "resume_deferred() must not wake again when PENDING is already armed"
        );
        assert!(request.take());
        assert!(!request.take());
    }

    #[test]
    fn deferred_poll_wakes_bounded_while_idle_sleeps_indefinitely() {
        let wake = Arc::new(FrameWake::default());
        let stop = Arc::new(AtomicBool::new(false));

        // Without deferred work, the worker does not wake spontaneously.
        let (tx, rx) = mpsc::channel();
        let idle_worker = {
            let wake = wake.clone();
            let stop = stop.clone();
            thread::spawn(move || {
                tx.send(wake.wait_inner(&stop, true, false)).unwrap();
            })
        };
        assert!(matches!(
            rx.recv_timeout(Duration::from_millis(80)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        stop.store(true, Ordering::Release);
        wake.request();
        assert!(!rx.recv_timeout(Duration::from_secs(2)).unwrap());
        idle_worker.join().unwrap();

        // With deferred work, wait_inner wakes on the bounded poll interval.
        let wake = Arc::new(FrameWake::default());
        let stop = Arc::new(AtomicBool::new(false));
        let started = std::time::Instant::now();
        assert!(wake.wait_inner(&stop, true, true));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "deferred poll wait should wake within its bounded timeout"
        );
    }

    #[cfg(feature = "d3d11")]
    mod windows_e2e {
        use std::{
            cell::{Cell, RefCell},
            future::Future,
            pin::Pin,
            rc::Rc,
            sync::Arc,
            time::{Duration, Instant},
        };

        use gpui::{
            AppContext, Application, AsyncApp, Bounds, Context, Entity, IntoElement, ParentElement,
            QuitMode, Render, Styled, Window, WindowBounds, WindowOptions, div, point, px, rgb,
            size,
        };
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use windows::Win32::{
            Foundation::HWND,
            Graphics::Dwm::{
                DWMWA_CLOAK, DWMWA_CLOAKED, DwmGetWindowAttribute, DwmSetWindowAttribute,
            },
            UI::WindowsAndMessaging::{
                IsIconic, IsWindow, IsWindowVisible, PostQuitMessage, SW_HIDE, SW_SHOWMINNOACTIVE,
                SW_SHOWNA, SW_SHOWNOACTIVATE, ShowWindow,
            },
        };

        use super::super::{FrameRequest, FrameWake, HAS_DEFERRED, discard_request};
        use crate::WindowsPlatform;

        struct CounterView {
            value: usize,
            renders: Rc<Cell<usize>>,
        }

        impl Render for CounterView {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.renders.set(self.renders.get() + 1);
                div()
                    .size_full()
                    .bg(rgb(0x243654))
                    .child(format!("value={}", self.value))
            }
        }

        struct QuitOnDrop;

        impl Drop for QuitOnDrop {
            fn drop(&mut self) {
                unsafe { PostQuitMessage(0) };
            }
        }

        fn window_hwnd(window: &Window) -> Result<HWND, String> {
            let handle = HasWindowHandle::window_handle(window)
                .map_err(|error| format!("window handle failed: {error}"))?;
            match handle.as_raw() {
                RawWindowHandle::Win32(win32) => Ok(HWND(win32.hwnd.get() as *mut _)),
                other => Err(format!("expected Win32 handle, got {other:?}")),
            }
        }

        async fn wait_for_renders_gt(
            cx: &AsyncApp,
            renders: &Rc<Cell<usize>>,
            baseline: usize,
            timeout: Duration,
        ) -> Result<usize, String> {
            let deadline = Instant::now() + timeout;
            loop {
                let current = renders.get();
                if current > baseline {
                    return Ok(current);
                }
                if Instant::now() >= deadline {
                    return Err(format!(
                        "timed out after {timeout:?} waiting for renders > {baseline} (stuck at {current})"
                    ));
                }
                cx.background_executor()
                    .timer(Duration::from_millis(10))
                    .await;
            }
        }

        async fn wait_until_renders_settle(
            cx: &AsyncApp,
            renders: &Rc<Cell<usize>>,
            quiet: Duration,
            timeout: Duration,
        ) -> Result<usize, String> {
            let deadline = Instant::now() + timeout;
            let mut last = renders.get();
            let mut stable_since = Instant::now();
            loop {
                let current = renders.get();
                if current != last {
                    last = current;
                    stable_since = Instant::now();
                } else if current > 0 && stable_since.elapsed() >= quiet {
                    return Ok(current);
                }
                if Instant::now() >= deadline {
                    return Err(format!(
                        "timed out after {timeout:?} waiting for initial renders to settle (at {current})"
                    ));
                }
                cx.background_executor()
                    .timer(Duration::from_millis(10))
                    .await;
            }
        }

        fn run_window_test<F>(body: F)
        where
            F: FnOnce(
                    HWND,
                    Entity<CounterView>,
                    Rc<Cell<usize>>,
                    AsyncApp,
                ) -> Pin<Box<dyn Future<Output = Result<(), String>>>>
                + 'static,
        {
            let result: Rc<RefCell<Option<Result<(), String>>>> = Rc::new(RefCell::new(None));
            let platform = Rc::new(WindowsPlatform::new(false).expect("WindowsPlatform::new"));
            Application::with_platform(platform).run({
                let result = result.clone();
                move |cx| {
                    cx.set_quit_mode(QuitMode::Explicit);
                    let renders = Rc::new(Cell::new(0usize));
                    let options = WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                            point(px(120.), px(120.)),
                            size(px(320.), px(200.)),
                        ))),
                        focus: false,
                        ..Default::default()
                    };
                    let view_renders = renders.clone();
                    let window_task = cx.open_window(options, move |_, cx| {
                        cx.new(|_| CounterView {
                            value: 0,
                            renders: view_renders,
                        })
                    });
                    cx.spawn(async move |cx| {
                        let _quit = QuitOnDrop;
                        let outcome = async {
                            let window = window_task
                                .await
                                .map_err(|error| format!("open_window failed: {error:#}"))?;
                            let view = window
                                .entity(cx)
                                .map_err(|error| format!("window.entity failed: {error:#}"))?;
                            let hwnd = window
                                .update(cx, |_, window, _| window_hwnd(window))
                                .map_err(|error| format!("window update failed: {error:#}"))??;

                            let _ = wait_until_renders_settle(
                                cx,
                                &renders,
                                Duration::from_millis(80),
                                Duration::from_secs(5),
                            )
                            .await?;

                            let test_outcome = body(hwnd, view, renders, cx.clone()).await;
                            *result.borrow_mut() = Some(test_outcome);

                            let _ = window.update(cx, |_, window, _| window.remove_window());
                            let teardown_deadline = Instant::now() + Duration::from_secs(5);
                            while unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                                if Instant::now() >= teardown_deadline {
                                    let overwrite =
                                        result.borrow().as_ref().is_none_or(Result::is_ok);
                                    if overwrite {
                                        *result.borrow_mut() = Some(Err(
                                            "test window HWND was not destroyed".to_string(),
                                        ));
                                    }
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
                Some(Ok(())) => {}
                Some(Err(message)) => panic!("{message}"),
                None => panic!("frame_schedule e2e test exited without producing a result"),
            }
        }

        #[test]
        fn idle_atlas_flush_runs_once_on_the_window_thread() {
            use gpui::{AtlasKey, DevicePixels, ImageId, RenderImageParams};
            use std::borrow::Cow;

            run_window_test(|hwnd, _, _, cx| {
                Box::pin(async move {
                    let before = super::super::IDLE_FLUSHES.get();
                    let inner = crate::window_from_hwnd(hwnd)
                        .ok_or_else(|| "missing test window".to_string())?;
                    let atlas = inner.state.renderer.borrow().sprite_atlas();
                    let key = AtlasKey::Image(RenderImageParams {
                        image_id: ImageId(1),
                        frame_index: 0,
                    });
                    let pixels = vec![0; 600 * 600 * 4];
                    let extent = size(DevicePixels(600), DevicePixels(600));
                    atlas
                        .get_or_insert_with(key.clone(), &mut || {
                            Ok(Some((extent, Cow::Borrowed(&pixels))))
                        })
                        .map_err(|error| format!("upload failed: {error:#}"))?
                        .ok_or_else(|| "missing atlas tile".to_string())?;
                    atlas.remove(&key);
                    let limit = Instant::now() + Duration::from_secs(10);
                    while super::super::IDLE_FLUSHES.get() == before && Instant::now() < limit {
                        cx.background_executor().timer(Duration::from_millis(50)).await;
                    }
                    let count = super::super::IDLE_FLUSHES.get() - before;
                    if count != 1 {
                        return Err(format!("expected one foreground idle flush, got {count}"));
                    }
                    Ok(())
                })
            });
        }

        #[test]
        fn notify_repaints_window_after_startup_via_vsync() {
            run_window_test(|_hwnd, view, renders, mut cx| {
                Box::pin(async move {
                    let before = renders.get();
                    view.update(&mut cx, |view, cx| {
                        view.value += 1;
                        cx.notify();
                    });

                    let _ =
                        wait_for_renders_gt(&cx, &renders, before, Duration::from_secs(1)).await?;
                    Ok(())
                })
            });
        }

        #[test]
        fn hide_notify_show_resumes_vsync_repaints() {
            run_window_test(|hwnd, view, renders, mut cx| {
                Box::pin(async move {
                    unsafe {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                    if unsafe { IsWindowVisible(hwnd) }.as_bool() {
                        return Err("ShowWindow(SW_HIDE) did not hide HWND".to_string());
                    }

                    let renders_when_hidden = renders.get();
                    view.update(&mut cx, |view, cx| {
                        view.value += 1;
                        cx.notify();
                    });

                    // Let the VSync worker wake, see `!presentable`, discard PENDING, and sleep.
                    cx.background_executor()
                        .timer(Duration::from_millis(150))
                        .await;
                    let renders_while_hidden = renders.get();
                    if renders_while_hidden != renders_when_hidden {
                        return Err(format!(
                            "expected 0 renders while hidden, got {}",
                            renders_while_hidden - renders_when_hidden
                        ));
                    }

                    unsafe {
                        let _ = ShowWindow(hwnd, SW_SHOWNA);
                    }
                    if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
                        return Err("ShowWindow(SW_SHOWNA) did not show HWND".to_string());
                    }

                    // Verify the frame requested while hidden is delivered upon showing.
                    let _ = wait_for_renders_gt(
                        &cx,
                        &renders,
                        renders_when_hidden,
                        Duration::from_secs(1),
                    )
                    .await?;

                    let after_show = wait_until_renders_settle(
                        &cx,
                        &renders,
                        Duration::from_millis(80),
                        Duration::from_secs(2),
                    )
                    .await?;

                    view.update(&mut cx, |view, cx| {
                        view.value += 1;
                        cx.notify();
                    });

                    let _ = wait_for_renders_gt(&cx, &renders, after_show, Duration::from_secs(1))
                        .await?;
                    Ok(())
                })
            });
        }

        #[test]
        fn minimize_notify_restore_resumes_vsync_repaints() {
            run_window_test(|hwnd, view, renders, mut cx| {
                Box::pin(async move {
                    unsafe {
                        let _ = ShowWindow(hwnd, SW_SHOWMINNOACTIVE);
                    }
                    if !unsafe { IsIconic(hwnd) }.as_bool() {
                        return Err(
                            "ShowWindow(SW_SHOWMINNOACTIVE) did not minimize HWND".to_string()
                        );
                    }

                    let renders_when_minimized = renders.get();
                    view.update(&mut cx, |view, cx| {
                        view.value += 1;
                        cx.notify();
                    });

                    cx.background_executor()
                        .timer(Duration::from_millis(150))
                        .await;
                    let renders_while_minimized = renders.get();
                    if renders_while_minimized != renders_when_minimized {
                        return Err(format!(
                            "expected 0 renders while minimized, got {}",
                            renders_while_minimized - renders_when_minimized
                        ));
                    }

                    unsafe {
                        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                    }
                    if unsafe { IsIconic(hwnd) }.as_bool() {
                        return Err(
                            "ShowWindow(SW_SHOWNOACTIVATE) did not restore HWND".to_string()
                        );
                    }

                    let _ = wait_for_renders_gt(
                        &cx,
                        &renders,
                        renders_when_minimized,
                        Duration::from_secs(1),
                    )
                    .await?;

                    let after_restore = wait_until_renders_settle(
                        &cx,
                        &renders,
                        Duration::from_millis(80),
                        Duration::from_secs(2),
                    )
                    .await?;

                    view.update(&mut cx, |view, cx| {
                        view.value += 1;
                        cx.notify();
                    });

                    let _ =
                        wait_for_renders_gt(&cx, &renders, after_restore, Duration::from_secs(1))
                            .await?;
                    Ok(())
                })
            });
        }

        fn set_cloaked(hwnd: HWND, cloaked: bool) -> Result<(), String> {
            let value: u32 = u32::from(cloaked);
            unsafe {
                DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_CLOAK,
                    (&raw const value).cast(),
                    std::mem::size_of::<u32>() as u32,
                )
            }
            .map_err(|error| {
                format!("DwmSetWindowAttribute(DWMWA_CLOAK={cloaked}) failed: {error}")
            })
        }

        fn is_cloaked(hwnd: HWND) -> Result<bool, String> {
            let mut cloaked = 0u32;
            unsafe {
                DwmGetWindowAttribute(
                    hwnd,
                    DWMWA_CLOAKED,
                    (&raw mut cloaked).cast(),
                    std::mem::size_of::<u32>() as u32,
                )
            }
            .map_err(|error| format!("DwmGetWindowAttribute(DWMWA_CLOAKED) failed: {error}"))?;
            Ok(cloaked != 0)
        }

        #[test]
        fn cloak_notify_uncloak_delivers_deferred_and_subsequent_repaints() {
            run_window_test(|hwnd, view, renders, mut cx| {
                Box::pin(async move {
                    set_cloaked(hwnd, true)?;
                    if !is_cloaked(hwnd)? {
                        return Err(
                            "DwmSetWindowAttribute(DWMWA_CLOAK=1) did not cloak HWND".to_string()
                        );
                    }

                    let renders_when_cloaked = renders.get();
                    view.update(&mut cx, |view, cx| {
                        view.value += 1;
                        cx.notify();
                    });

                    // Let the VSync worker wake, see `!presentable`, discard PENDING -> DEFERRED, and sleep.
                    cx.background_executor()
                        .timer(Duration::from_millis(150))
                        .await;
                    let renders_while_cloaked = renders.get();
                    if renders_while_cloaked != renders_when_cloaked {
                        return Err(format!(
                            "expected 0 renders while cloaked, got {}",
                            renders_while_cloaked - renders_when_cloaked
                        ));
                    }

                    // Uncloaking sends no WM_SHOWWINDOW/WM_SIZE/WM_PAINT message; the bounded
                    // deferred poll must still detect presentability and deliver the frame.
                    set_cloaked(hwnd, false)?;
                    if is_cloaked(hwnd)? {
                        return Err(
                            "DwmSetWindowAttribute(DWMWA_CLOAK=0) did not uncloak HWND".to_string()
                        );
                    }

                    let _ = wait_for_renders_gt(
                        &cx,
                        &renders,
                        renders_when_cloaked,
                        Duration::from_secs(2),
                    )
                    .await?;

                    let after_uncloak = wait_until_renders_settle(
                        &cx,
                        &renders,
                        Duration::from_millis(80),
                        Duration::from_secs(2),
                    )
                    .await?;

                    view.update(&mut cx, |view, cx| {
                        view.value += 1;
                        cx.notify();
                    });

                    let _ =
                        wait_for_renders_gt(&cx, &renders, after_uncloak, Duration::from_secs(1))
                            .await?;
                    Ok(())
                })
            });
        }

        #[test]
        fn deferred_poll_only_arms_for_cloaked_windows() {
            run_window_test(|hwnd, _view, _renders, _cx| {
                Box::pin(async move {
                    let probe = FrameRequest::with_hwnd(hwnd, Arc::new(FrameWake::default()));

                    // Hidden window: discard marks DEFERRED but does NOT arm HAS_DEFERRED.
                    unsafe {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                    if unsafe { IsWindowVisible(hwnd) }.as_bool() {
                        return Err("ShowWindow(SW_HIDE) did not hide HWND".to_string());
                    }
                    probe.request();
                    HAS_DEFERRED.set(false);
                    discard_request(&probe);
                    if !probe.has_deferred() {
                        return Err("hidden discard_request must record DEFERRED".to_string());
                    }
                    if HAS_DEFERRED.replace(false) {
                        return Err("hidden window must not arm bounded deferred poll".to_string());
                    }
                    if !probe.take() {
                        return Err("hidden probe.take() must clear DEFERRED".to_string());
                    }
                    unsafe {
                        let _ = ShowWindow(hwnd, SW_SHOWNA);
                    }

                    // Minimized window: discard marks DEFERRED but does NOT arm HAS_DEFERRED.
                    unsafe {
                        let _ = ShowWindow(hwnd, SW_SHOWMINNOACTIVE);
                    }
                    if !unsafe { IsIconic(hwnd) }.as_bool() {
                        return Err(
                            "ShowWindow(SW_SHOWMINNOACTIVE) did not minimize HWND".to_string()
                        );
                    }
                    probe.request();
                    HAS_DEFERRED.set(false);
                    discard_request(&probe);
                    if !probe.has_deferred() {
                        return Err("minimized discard_request must record DEFERRED".to_string());
                    }
                    if HAS_DEFERRED.replace(false) {
                        return Err(
                            "minimized window must not arm bounded deferred poll".to_string()
                        );
                    }
                    if !probe.take() {
                        return Err("minimized probe.take() must clear DEFERRED".to_string());
                    }
                    unsafe {
                        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                    }

                    // Cloaked visible window: discard marks DEFERRED AND arms HAS_DEFERRED.
                    set_cloaked(hwnd, true)?;
                    if !is_cloaked(hwnd)? {
                        return Err(
                            "DwmSetWindowAttribute(DWMWA_CLOAK=1) did not cloak HWND".to_string()
                        );
                    }
                    probe.request();
                    HAS_DEFERRED.set(false);
                    discard_request(&probe);
                    if !probe.has_deferred() {
                        return Err("cloaked discard_request must record DEFERRED".to_string());
                    }
                    if !HAS_DEFERRED.replace(false) {
                        return Err("cloaked window must arm bounded deferred poll".to_string());
                    }
                    if !probe.take() {
                        return Err("cloaked probe.take() must clear DEFERRED".to_string());
                    }
                    set_cloaked(hwnd, false)?;
                    Ok(())
                })
            });
        }
    }
}
