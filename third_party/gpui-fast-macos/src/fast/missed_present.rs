// Modified by Longbridge for gpui-fast.
//! Presenting again after a frame got no drawable (longbridge/gpui-kit#4418).
//!
//! The renderer records a present whose `nextDrawable` returned nil (see
//! `gpui_apple`'s `fast::missed_present`). Upstream counts that frame as
//! presented: the view link pauses once nothing re-renders, and a window whose
//! content did not change keeps showing a stale frame. Here the link keeps
//! ticking after a miss, and each tick asks GPUI to present the latest frame
//! again until one gets a drawable.

use std::rc::Rc;

use gpui_platform_apple::display_link::DisplayLinkFrames;

use crate::window::MacWindowState;

/// After a draw: when any of the window's renderers got no drawable, keeps
/// the view link ticking so the next tick presents again.
pub(crate) fn after_draw(state: &MacWindowState, view_frames: Option<&Rc<DisplayLinkFrames>>) {
    if let Some(view_frames) = view_frames
        && require_presentation(state)
    {
        view_frames.wake();
    }
}

/// Whether the latest frame has yet to reach the screen, so a view link tick
/// must present even if nothing re-rendered.
pub(crate) fn require_presentation(state: &MacWindowState) -> bool {
    state.renderer.fast_missed_present()
        || crate::fast::composition::surfaces_missed_present(&state.fast_composition)
}
