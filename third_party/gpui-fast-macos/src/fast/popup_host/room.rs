// Modified by Longbridge for gpui-fast.
//! The room a popup gets: the visible area of the screen containing the
//! point it is attached at, else of the window's screen.

use gpui::{Bounds, Pixels, Point, Size};

use crate::fast::anchored_popup::placement::{ScreenArea, popup_area};

/// The screens as a window's popups see them, until the window moves,
/// resizes or changes screen, or the screens change. Screen points, y
/// growing downwards.
pub(super) struct Screens {
    pub(super) areas: Vec<ScreenArea>,
    /// The screen showing the window.
    pub(super) shown_on: Option<usize>,
    /// Displays have separate Spaces: a window is then shown on one screen
    /// only, and the part of it over another screen, with anything attached
    /// there, is not shown at all.
    pub(super) separate_spaces: bool,
    /// The window's view's top left.
    pub(super) view_origin: Point<Pixels>,
}

impl Screens {
    /// The room of a popup attached at `at`, in the view's coordinates.
    pub(super) fn room_at(&self, at: Point<Pixels>) -> Option<Bounds<Pixels>> {
        let at = self.view_origin + at;
        let attached_on = (!self.separate_spaces)
            .then(|| self.areas.iter().find(|screen| screen.frame.contains(&at)))
            .flatten()
            .map(|screen| screen.visible);
        let area = attached_on.or_else(|| {
            popup_area(
                &self.areas,
                self.shown_on,
                Bounds::new(self.view_origin, Size::default()),
            )
        })?;
        Some(Bounds::new(area.origin - self.view_origin, area.size))
    }
}

#[cfg(test)]
mod tests {
    use gpui::{point, px, size};

    use super::{Bounds, Pixels, ScreenArea, Screens};

    fn bounds(x: f32, y: f32, width: f32, height: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(width), px(height)))
    }

    /// Two screens side by side, each with a menu bar 25 points high; the
    /// window's view starts at (1500, 100), on the left one, which shows it.
    fn screens(separate_spaces: bool) -> Screens {
        Screens {
            areas: vec![
                ScreenArea {
                    frame: bounds(0., 0., 1920., 1080.),
                    visible: bounds(0., 25., 1920., 1055.),
                },
                ScreenArea {
                    frame: bounds(1920., 0., 1280., 720.),
                    visible: bounds(1920., 25., 1280., 695.),
                },
            ],
            shown_on: Some(0),
            separate_spaces,
            view_origin: point(px(1500.), px(100.)),
        }
    }

    #[test]
    fn a_popup_gets_the_screen_it_is_attached_on() {
        let screens = screens(false);
        // At view x 300, screen x 1800: the left screen.
        assert_eq!(
            screens.room_at(point(px(300.), px(40.))),
            Some(bounds(-1500., -75., 1920., 1055.))
        );
        // At view x 500, screen x 2000: the right one, though the window's
        // centre and its screen are on the left.
        assert_eq!(
            screens.room_at(point(px(500.), px(40.))),
            Some(bounds(420., -75., 1280., 695.))
        );
    }

    #[test]
    fn a_popup_attached_on_no_screen_gets_the_windows() {
        let screens = screens(false);
        // Below the right screen, where no screen is.
        assert_eq!(
            screens.room_at(point(px(500.), px(900.))),
            Some(bounds(-1500., -75., 1920., 1055.))
        );
    }

    #[test]
    fn with_separate_spaces_a_popup_gets_the_windows_screen() {
        let screens = screens(true);
        assert_eq!(
            screens.room_at(point(px(500.), px(40.))),
            Some(bounds(-1500., -75., 1920., 1055.))
        );
    }

    #[test]
    fn a_point_on_the_border_belongs_to_the_screen_it_starts() {
        let screens = screens(false);
        assert_eq!(
            screens.room_at(point(px(420.), px(40.))),
            Some(bounds(420., -75., 1280., 695.))
        );
    }
}
