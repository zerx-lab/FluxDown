// Modified by Longbridge for gpui-fast.
//! The window side of window composition: forwards `WindowsWindow`'s composition calls to
//! `gpui_renderer_d3d11::fast::composition`, which owns the swap chains and visuals.

use std::rc::Rc;

use anyhow::Result;
use gpui::{ComposedScene, PlatformCompositionSurface, PlatformSurfaceAttachment};

use crate::WindowsWindow;

/// Forwarded to by `WindowsWindow::draw_composed`.
pub(crate) fn draw_composed(window: &WindowsWindow, scene: ComposedScene<'_>) {
    if window.state.fast_teardown.destroyed() {
        return;
    }
    #[cfg(test)]
    super::native_tests::about_to_draw(window);
    let background_appearance = window.state.background_appearance.get();
    gpui_renderer_d3d11::fast::composition::draw_composed(
        &mut window.state.renderer.borrow_mut(),
        scene,
        background_appearance,
    );
}

/// Forwarded to by `WindowsWindow::enable_window_composition`.
pub(crate) fn enable_window_composition(window: &WindowsWindow) -> Result<()> {
    gpui_renderer_d3d11::fast::composition::enable_window_composition(
        &window.state.renderer.borrow(),
    )
}

/// Forwarded to by `WindowsWindow::create_native_surface`.
pub(crate) fn create_native_surface(
    window: &WindowsWindow,
) -> Result<Rc<dyn PlatformSurfaceAttachment>> {
    gpui_renderer_d3d11::fast::composition::create_native_surface(
        &mut window.state.renderer.borrow_mut(),
    )
}

/// Forwarded to by `WindowsWindow::set_composition_order`.
pub(crate) fn set_composition_order(
    window: &WindowsWindow,
    surfaces: &[PlatformCompositionSurface],
) -> Result<()> {
    gpui_renderer_d3d11::fast::composition::set_composition_order(
        &mut window.state.renderer.borrow_mut(),
        surfaces,
    )
}
