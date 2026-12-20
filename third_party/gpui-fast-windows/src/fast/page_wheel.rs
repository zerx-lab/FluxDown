// Modified by Longbridge for gpui-fast.
use gpui::{ScrollDelta, point};
use windows::Win32::UI::WindowsAndMessaging::WHEEL_DELTA;

// Sentinel returned by SPI_GETWHEELSCROLLLINES for one screen at a time.
const WHEEL_PAGESCROLL: u32 = u32::MAX;

pub(crate) fn scroll_delta(delta: i16, scroll_amount: u32, horizontal: bool) -> ScrollDelta {
    let detents = f32::from(delta) / WHEEL_DELTA as f32;
    if horizontal {
        ScrollDelta::Lines(point(detents * scroll_amount as f32, 0.))
    } else if scroll_amount == WHEEL_PAGESCROLL {
        ScrollDelta::Pages(point(0., detents))
    } else {
        ScrollDelta::Lines(point(0., detents * scroll_amount as f32))
    }
}

#[cfg(test)]
mod tests {
    use gpui::{ScrollDelta, point};

    use super::{WHEEL_PAGESCROLL, scroll_delta};

    #[test]
    fn page_mode_preserves_signed_fractional_detents() {
        for (delta, pages) in [(120, 1.), (-240, -2.), (30, 0.25), (-60, -0.5)] {
            let ScrollDelta::Pages(actual) = scroll_delta(delta, WHEEL_PAGESCROLL, false) else {
                panic!("expected a page delta");
            };
            assert_eq!(actual, point(0., pages));
        }
    }

    #[test]
    fn line_mode_respects_the_configured_scroll_amount() {
        for (delta, amount, horizontal, expected) in [
            (60, 3, false, point(0., 1.5)),
            (120, 0, false, point(0., 0.)),
            (-60, 5, true, point(-2.5, 0.)),
        ] {
            let ScrollDelta::Lines(actual) = scroll_delta(delta, amount, horizontal) else {
                panic!("expected a line delta");
            };
            assert_eq!(actual, expected);
        }
    }
}
