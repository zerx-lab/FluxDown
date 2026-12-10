// Win32 wheel delta units and the SPI_GETWHEELSCROLLLINES page sentinel.
const WHEEL_DELTA: f32 = 120.0;
const WHEEL_PAGESCROLL: u32 = u32::MAX;

#[derive(Debug, PartialEq)]
pub(crate) enum MouseWheelDelta {
    VerticalLines(f32),
    HorizontalLines(f32),
    VerticalPages(f32),
}

pub(crate) fn mouse_wheel_delta(
    delta: i16,
    scroll_lines: u32,
    scroll_chars: u32,
    shift: bool,
) -> MouseWheelDelta {
    let detents = f32::from(delta) / WHEEL_DELTA;
    if shift {
        MouseWheelDelta::HorizontalLines(detents * scroll_chars as f32)
    } else if scroll_lines == WHEEL_PAGESCROLL {
        MouseWheelDelta::VerticalPages(detents)
    } else {
        MouseWheelDelta::VerticalLines(detents * scroll_lines as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::{MouseWheelDelta, mouse_wheel_delta};

    #[test]
    fn page_mode_preserves_signed_fractional_detents() {
        for (delta, pages) in [(120, 1.0), (-240, -2.0), (30, 0.25), (-60, -0.5)] {
            assert_eq!(
                mouse_wheel_delta(delta, u32::MAX, 3, false),
                MouseWheelDelta::VerticalPages(pages),
            );
        }
    }

    #[test]
    fn shift_uses_horizontal_characters_in_page_mode() {
        assert_eq!(
            mouse_wheel_delta(-60, u32::MAX, 5, true),
            MouseWheelDelta::HorizontalLines(-2.5),
        );
    }

    #[test]
    fn line_mode_respects_the_configured_line_count() {
        assert_eq!(
            mouse_wheel_delta(60, 3, 5, false),
            MouseWheelDelta::VerticalLines(1.5),
        );
        assert_eq!(
            mouse_wheel_delta(120, 0, 5, false),
            MouseWheelDelta::VerticalLines(0.0),
        );
    }
}
