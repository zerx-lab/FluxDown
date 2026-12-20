// Modified by Longbridge for gpui-fast.
//! Where an anchored popup goes: the `xdg_positioner` rules (anchor, gravity,
//! offset, then flip, slide and resize per axis) and the screen area it is
//! kept inside. Coordinates are screen points with y growing downwards.

use gpui::{
    Bounds, Pixels, Point, Size, point,
    popup::{PopupAnchor, PopupConstraintAdjustment, PopupGravity},
    px, size,
};

/// A screen's whole frame and the part of it windows may use (`visibleFrame`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct ScreenArea {
    pub(crate) frame: Bounds<Pixels>,
    pub(crate) visible: Bounds<Pixels>,
}

/// The area a popup is kept inside: the visible part of the screen its parent
/// window is shown on. A window is only shown on one screen when displays
/// have separate Spaces, so the anchor's own screen may not show the parent
/// at all. Without a parent screen, the screen holding the anchor's center,
/// then the one overlapping the anchor most.
pub(crate) fn popup_area(
    screens: &[ScreenArea],
    parent_screen: Option<usize>,
    anchor: Bounds<Pixels>,
) -> Option<Bounds<Pixels>> {
    if let Some(screen) = parent_screen.and_then(|index| screens.get(index)) {
        return Some(screen.visible);
    }
    let center = anchor.center();
    screens
        .iter()
        .find(|screen| screen.frame.contains(&center))
        .or_else(|| {
            screens
                .iter()
                .max_by(|a, b| overlap(a.frame, anchor).total_cmp(&overlap(b.frame, anchor)))
        })
        .map(|screen| screen.visible)
}

fn overlap(a: Bounds<Pixels>, b: Bounds<Pixels>) -> f32 {
    let intersection = a.intersect(&b);
    intersection.size.width.as_f32().max(0.) * intersection.size.height.as_f32().max(0.)
}

/// One axis of a placement: the start of the anchor rectangle and its length,
/// where on it the popup is anchored, and which way the popup extends.
#[derive(Clone, Copy)]
enum Side {
    Start,
    Middle,
    End,
}

impl Side {
    fn flip(self) -> Self {
        match self {
            Side::Start => Side::End,
            Side::Middle => Side::Middle,
            Side::End => Side::Start,
        }
    }
}

fn anchor_sides(anchor: PopupAnchor) -> (Side, Side) {
    match anchor {
        PopupAnchor::Center => (Side::Middle, Side::Middle),
        PopupAnchor::Top => (Side::Middle, Side::Start),
        PopupAnchor::Bottom => (Side::Middle, Side::End),
        PopupAnchor::Left => (Side::Start, Side::Middle),
        PopupAnchor::Right => (Side::End, Side::Middle),
        PopupAnchor::TopLeft => (Side::Start, Side::Start),
        PopupAnchor::BottomLeft => (Side::Start, Side::End),
        PopupAnchor::TopRight => (Side::End, Side::Start),
        PopupAnchor::BottomRight => (Side::End, Side::End),
    }
}

fn gravity_sides(gravity: PopupGravity) -> (Side, Side) {
    match gravity {
        PopupGravity::Center => (Side::Middle, Side::Middle),
        PopupGravity::Top => (Side::Middle, Side::Start),
        PopupGravity::Bottom => (Side::Middle, Side::End),
        PopupGravity::Left => (Side::Start, Side::Middle),
        PopupGravity::Right => (Side::End, Side::Middle),
        PopupGravity::TopLeft => (Side::Start, Side::Start),
        PopupGravity::BottomLeft => (Side::Start, Side::End),
        PopupGravity::TopRight => (Side::End, Side::Start),
        PopupGravity::BottomRight => (Side::End, Side::End),
    }
}

/// Where the popup starts on one axis, before any adjustment.
fn axis_start(
    anchor_start: f32,
    anchor_len: f32,
    anchor: Side,
    gravity: Side,
    len: f32,
    offset: f32,
) -> f32 {
    let point = match anchor {
        Side::Start => anchor_start,
        Side::Middle => anchor_start + anchor_len / 2.0,
        Side::End => anchor_start + anchor_len,
    };
    let start = match gravity {
        Side::Start => point - len,
        Side::Middle => point - len / 2.0,
        Side::End => point,
    };
    start + offset
}

struct Axis {
    anchor_start: f32,
    anchor_len: f32,
    anchor: Side,
    gravity: Side,
    offset: f32,
    area_start: f32,
    area_len: f32,
}

impl Axis {
    fn fits(&self, start: f32, len: f32) -> bool {
        start >= self.area_start && start + len <= self.area_start + self.area_len
    }

    /// Resolves one axis the way `xdg_positioner` does: flip, then slide,
    /// then resize. Returns the start and length.
    fn resolve(&self, len: f32, flip: bool, slide: bool, resize: bool) -> (f32, f32) {
        let mut start = axis_start(
            self.anchor_start,
            self.anchor_len,
            self.anchor,
            self.gravity,
            len,
            self.offset,
        );
        if self.fits(start, len) {
            return (start, len);
        }
        if flip {
            let flipped = axis_start(
                self.anchor_start,
                self.anchor_len,
                self.anchor.flip(),
                self.gravity.flip(),
                len,
                -self.offset,
            );
            if self.fits(flipped, len) {
                return (flipped, len);
            }
        }
        let area_end = self.area_start + self.area_len;
        if slide {
            if start + len > area_end {
                start = area_end - len;
            }
            if start < self.area_start {
                start = self.area_start;
            }
        }
        let mut len = len;
        if resize {
            let end = (start + len).min(area_end);
            start = start.max(self.area_start);
            len = (end - start).max(1.0);
        }
        (start, len)
    }
}

/// The popup's frame, in screen coordinates with y growing downwards.
pub(crate) fn place(
    anchor_rect: Bounds<Pixels>,
    popup_size: Size<Pixels>,
    anchor: PopupAnchor,
    gravity: PopupGravity,
    offset: Point<Pixels>,
    adjust: PopupConstraintAdjustment,
    area: Bounds<Pixels>,
) -> Bounds<Pixels> {
    let (anchor_x, anchor_y) = anchor_sides(anchor);
    let (gravity_x, gravity_y) = gravity_sides(gravity);
    let x = Axis {
        anchor_start: anchor_rect.origin.x.as_f32(),
        anchor_len: anchor_rect.size.width.as_f32(),
        anchor: anchor_x,
        gravity: gravity_x,
        offset: offset.x.as_f32(),
        area_start: area.origin.x.as_f32(),
        area_len: area.size.width.as_f32(),
    };
    let y = Axis {
        anchor_start: anchor_rect.origin.y.as_f32(),
        anchor_len: anchor_rect.size.height.as_f32(),
        anchor: anchor_y,
        gravity: gravity_y,
        offset: offset.y.as_f32(),
        area_start: area.origin.y.as_f32(),
        area_len: area.size.height.as_f32(),
    };
    let (left, width) = x.resolve(
        popup_size.width.as_f32(),
        adjust.contains(PopupConstraintAdjustment::FLIP_X),
        adjust.contains(PopupConstraintAdjustment::SLIDE_X),
        adjust.contains(PopupConstraintAdjustment::RESIZE_X),
    );
    let (top, height) = y.resolve(
        popup_size.height.as_f32(),
        adjust.contains(PopupConstraintAdjustment::FLIP_Y),
        adjust.contains(PopupConstraintAdjustment::SLIDE_Y),
        adjust.contains(PopupConstraintAdjustment::RESIZE_Y),
    );
    Bounds::new(point(px(left), px(top)), size(px(width), px(height)))
}

#[cfg(test)]
mod tests {
    use super::{ScreenArea, place, popup_area};
    use gpui::{
        Bounds, point,
        popup::{PopupAnchor, PopupConstraintAdjustment, PopupGravity},
        px, size,
    };

    fn screen() -> Bounds<gpui::Pixels> {
        Bounds::new(point(px(0.), px(25.)), size(px(1000.), px(775.)))
    }

    fn button() -> Bounds<gpui::Pixels> {
        Bounds::new(point(px(100.), px(100.)), size(px(80.), px(24.)))
    }

    #[test]
    fn drops_below_the_anchor() {
        let frame = place(
            button(),
            size(px(200.), px(300.)),
            PopupAnchor::BottomLeft,
            PopupGravity::BottomRight,
            point(px(0.), px(4.)),
            PopupConstraintAdjustment::all(),
            screen(),
        );
        assert_eq!(
            frame,
            Bounds::new(point(px(100.), px(128.)), size(px(200.), px(300.)))
        );
    }

    #[test]
    fn flips_above_when_there_is_no_room_below() {
        let anchor = Bounds::new(point(px(100.), px(700.)), size(px(80.), px(24.)));
        let frame = place(
            anchor,
            size(px(200.), px(300.)),
            PopupAnchor::BottomLeft,
            PopupGravity::BottomRight,
            point(px(0.), px(4.)),
            PopupConstraintAdjustment::all(),
            screen(),
        );
        assert_eq!(frame.origin, point(px(100.), px(396.)));
    }

    #[test]
    fn slides_when_neither_side_fits() {
        let anchor = Bounds::new(point(px(950.), px(100.)), size(px(40.), px(24.)));
        let frame = place(
            anchor,
            size(px(200.), px(100.)),
            PopupAnchor::BottomLeft,
            PopupGravity::BottomRight,
            point(px(0.), px(0.)),
            PopupConstraintAdjustment::SLIDE_X | PopupConstraintAdjustment::SLIDE_Y,
            screen(),
        );
        assert_eq!(frame.origin.x, px(800.));
    }

    #[test]
    fn shrinks_when_too_tall_for_the_screen() {
        let frame = place(
            button(),
            size(px(200.), px(2000.)),
            PopupAnchor::BottomLeft,
            PopupGravity::BottomRight,
            point(px(0.), px(0.)),
            PopupConstraintAdjustment::FLIP_Y | PopupConstraintAdjustment::RESIZE_Y,
            screen(),
        );
        assert_eq!(frame.origin.y, px(124.));
        assert_eq!(frame.size.height, px(676.));
    }

    #[test]
    fn exact_without_adjustment() {
        let anchor = Bounds::new(point(px(100.), px(700.)), size(px(80.), px(24.)));
        let frame = place(
            anchor,
            size(px(200.), px(300.)),
            PopupAnchor::BottomLeft,
            PopupGravity::BottomRight,
            point(px(0.), px(0.)),
            PopupConstraintAdjustment::empty(),
            screen(),
        );
        assert_eq!(frame.origin.y, px(724.));
    }

    fn screens() -> [ScreenArea; 2] {
        // A 3008x1692 screen with a 1800x1169 one to its right, bottoms aligned.
        [
            ScreenArea {
                frame: Bounds::new(point(px(0.), px(-1692.)), size(px(3008.), px(1692.))),
                visible: Bounds::new(point(px(74.), px(-1662.)), size(px(2934.), px(1662.))),
            },
            ScreenArea {
                frame: Bounds::new(point(px(3008.), px(-1169.)), size(px(1800.), px(1169.))),
                visible: Bounds::new(point(px(3008.), px(-1131.)), size(px(1800.), px(1131.))),
            },
        ]
    }

    #[test]
    fn keeps_to_the_screen_showing_the_parent() {
        // The anchor's center is on the second screen, the parent is shown on the first.
        let anchor = Bounds::new(point(px(2977.), px(-647.)), size(px(198.), px(30.)));
        assert_eq!(
            popup_area(&screens(), Some(0), anchor),
            Some(screens()[0].visible)
        );
        let frame = place(
            anchor,
            size(px(220.), px(360.)),
            PopupAnchor::BottomLeft,
            PopupGravity::BottomRight,
            point(px(0.), px(4.)),
            PopupConstraintAdjustment::all(),
            screens()[0].visible,
        );
        // Slid left to stay on the first screen, still below the anchor.
        assert_eq!(frame.origin, point(px(2788.), px(-613.)));
    }

    #[test]
    fn without_a_parent_screen_uses_the_anchors() {
        let anchor = Bounds::new(point(px(2977.), px(-647.)), size(px(198.), px(30.)));
        assert_eq!(
            popup_area(&screens(), None, anchor),
            Some(screens()[1].visible)
        );
        let off_screen = Bounds::new(point(px(2990.), px(-1500.)), size(px(10.), px(10.)));
        assert_eq!(
            popup_area(&screens(), None, off_screen),
            Some(screens()[0].visible)
        );
        assert_eq!(popup_area(&[], None, anchor), None);
    }
}
