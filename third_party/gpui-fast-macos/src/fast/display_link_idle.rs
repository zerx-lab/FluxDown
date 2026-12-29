// Modified by Longbridge for gpui-fast.
//! Idle pausing for a window paced by the `CVDisplayLink`.
//!
//! Before macOS 14, or while a window hosts native views, frames come from a
//! `CVDisplayLink` (upstream's `display_link.rs`), which has no idle pause:
//! an idle window in front is woken on every refresh. [`DisplayLinkIdle`]
//! takes the window off the link after a few idle ticks, and the window's
//! waker puts it back on the next frame request. `window.rs` only holds the
//! state and calls the hooks below.

use std::{
    cell::Cell,
    rc::{Rc, Weak},
};

use gpui_platform_apple::display_link::DisplayLinkFrames;
use parking_lot::Mutex;

use crate::window::{FrameSource, MacWindowState};

/// Wakes a window that left the `CVDisplayLink` while idle.
pub(crate) type Waker = Rc<dyn Fn()>;

/// Idle pausing for a window paced by the `CVDisplayLink`, like the view
/// link's `DisplayLinkFrames`: after [`IDLE_TICKS_BEFORE_LEAVING`] ticks in a
/// row in which GPUI neither presented nor asked for another frame, the window
/// leaves the link (which stops once no window on its display is subscribed),
/// and the next wake joins it again. Without this an idle window in front is woken on every
/// refresh, on the link's thread and then on the main thread.
/// Unlike pausing the view's `CADisplayLink`, leaving the `CVDisplayLink` can
/// stop and later restart it, so a window that draws every other refresh (a
/// 30 Hz timer, say) stays on the link instead of leaving it on every frame.
const IDLE_TICKS_BEFORE_LEAVING: u32 = 3;

#[derive(Default)]
pub(crate) struct DisplayLinkIdle {
    /// Idle ticks in a row.
    idle_ticks: Cell<u32>,
    /// Whether GPUI asked for a frame since the current tick began.
    woken: Cell<bool>,
    /// Whether GPUI presented since the current tick began.
    presented: Cell<bool>,
    /// Whether the window left the link because it was idle.
    paused: Cell<bool>,
}

impl DisplayLinkIdle {
    pub(crate) fn begin_frame(&self) {
        self.woken.set(false);
        self.presented.set(false);
    }

    pub(crate) fn did_present(&self) {
        self.presented.set(true);
    }

    /// Records a request for a frame. Returns whether the window had left the
    /// link while idle and must join it again.
    pub(crate) fn wake(&self) -> bool {
        self.woken.set(true);
        self.paused.replace(false)
    }

    /// Ends a tick. Returns whether the window should leave the link, and if
    /// so, records that it did.
    pub(crate) fn end_frame(&self) -> bool {
        if self.presented.get() || self.woken.get() {
            self.idle_ticks.set(0);
            return false;
        }
        let idle_ticks = self.idle_ticks.get() + 1;
        if idle_ticks < IDLE_TICKS_BEFORE_LEAVING {
            self.idle_ticks.set(idle_ticks);
            return false;
        }
        self.idle_ticks.set(0);
        self.paused.set(true);
        true
    }

    /// The window joined the link for another reason (shown, moved to another
    /// display, resized), so a wake no longer needs to restart it.
    pub(crate) fn resumed(&self) {
        self.paused.set(false);
    }

    #[cfg(test)]
    fn is_paused(&self) -> bool {
        self.paused.get()
    }
}

/// The window's waker. It runs inside GPUI updates, so it does not take the
/// window lock; the window rejoins the link from the main queue, before the
/// link's next tick.
pub(crate) fn waker(window_state: &Rc<Mutex<MacWindowState>>) -> Waker {
    let (idle, executor) = {
        let state = window_state.lock();
        (
            state.display_link_idle.clone(),
            state.foreground_executor.clone(),
        )
    };
    let window_state = Rc::downgrade(window_state);
    Rc::new(move || {
        if !idle.wake() {
            return;
        }
        let window_state = window_state.clone();
        executor
            .spawn(async move {
                let Some(window_state) = window_state.upgrade() else {
                    return;
                };
                let mut state = window_state.lock();
                if matches!(state.frame_source, FrameSource::DisplayLink(_)) {
                    state.start_display_link();
                }
            })
            .detach();
    })
}

/// Runs the waker, for `PlatformWindow::request_frame`-style callers.
pub(crate) fn wake(waker: &Waker) {
    waker();
}

/// `PlatformWindow::frame_waker`: wakes the view link, if any, and the
/// `CVDisplayLink` waker.
pub(crate) fn frame_waker(
    view_link: Option<&Rc<DisplayLinkFrames>>,
    waker: &Waker,
) -> Option<Rc<dyn Fn()>> {
    let view_link = view_link.map(Rc::downgrade);
    let wake_display_link = waker.clone();
    Some(Rc::new(move || {
        if let Some(view_link) = view_link.as_ref().and_then(Weak::upgrade) {
            view_link.wake();
        }
        wake_display_link();
    }))
}

/// Starts a tick of the `step` callback; returns the state to end it with.
pub(crate) fn begin_frame(state: &MacWindowState) -> Rc<DisplayLinkIdle> {
    let idle = state.display_link_idle.clone();
    idle.begin_frame();
    idle
}

/// Ends a tick of the `step` callback, leaving the link if the window idled
/// long enough.
pub(crate) fn end_frame(window_state: &Rc<Mutex<MacWindowState>>, idle: &DisplayLinkIdle) {
    let mut state = window_state.lock();
    if let FrameSource::DisplayLink(Some(frame_source)) = &mut state.frame_source
        && idle.end_frame()
    {
        frame_source.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::DisplayLinkIdle;

    #[test]
    fn idle_ticks_leave_the_link_until_the_next_wake() {
        let idle = DisplayLinkIdle::default();
        let idle_tick = || {
            idle.begin_frame();
            idle.end_frame()
        };
        let idle_ticks = |n| (0..n).map(|_| idle_tick()).collect::<Vec<_>>();

        assert_eq!(
            idle_ticks(3),
            [false, false, true],
            "leaves after 3 idle ticks"
        );
        assert!(idle.is_paused());
        assert!(idle.wake(), "the first wake after leaving rejoins");
        assert!(!idle.wake(), "later wakes do not rejoin again");

        idle_ticks(2);
        idle.begin_frame();
        idle.did_present();
        assert!(!idle.end_frame(), "a tick that presented keeps the link");
        idle_ticks(2);
        idle.begin_frame();
        idle.wake();
        assert!(!idle.end_frame(), "a wake during the tick keeps the link");
        assert_eq!(
            idle_ticks(3),
            [false, false, true],
            "each busy tick restarts the count, and a wake before the tick was served by it"
        );

        idle.resumed();
        assert!(!idle.wake(), "a window that rejoined for another reason");
    }
}
