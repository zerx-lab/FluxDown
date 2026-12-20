// Modified by Longbridge for gpui-fast.
//! Keeps the caption buttons clickable at the top edge of a window with a hidden title bar.
//!
//! Upstream's `handle_hit_test_msg` answers `HTTOP`/`HTTOPRIGHT` for the whole top frame band
//! before looking at what the app reported under the pointer, so the top few pixels of the
//! close, maximize and minimize buttons resize the window instead of pressing the button
//! (longbridge/gpui-kit#4598). A caption button wins over the resize band; the rest of the top
//! edge still resizes.

use windows::Win32::UI::WindowsAndMessaging::{HTCLOSE, HTMAXBUTTON, HTMINBUTTON};

/// The hit-test result to return before the top resize band check, if `area` is a caption button.
pub(crate) fn before_resize_band(area: Option<isize>) -> Option<isize> {
    area.filter(|&area| {
        area == HTCLOSE as isize || area == HTMAXBUTTON as isize || area == HTMINBUTTON as isize
    })
}

#[cfg(test)]
mod tests {
    use super::before_resize_band;
    use windows::Win32::UI::WindowsAndMessaging::{
        HTCAPTION, HTCLOSE, HTMAXBUTTON, HTMINBUTTON, HTNOWHERE,
    };

    #[test]
    fn caption_buttons_win_over_the_resize_band() {
        for button in [HTCLOSE, HTMAXBUTTON, HTMINBUTTON] {
            assert_eq!(before_resize_band(Some(button as _)), Some(button as _));
        }
    }

    #[test]
    fn other_areas_keep_the_resize_band() {
        assert_eq!(before_resize_band(None), None);
        assert_eq!(before_resize_band(Some(HTCAPTION as _)), None);
        assert_eq!(before_resize_band(Some(HTNOWHERE as _)), None);
    }
}
