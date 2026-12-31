// Modified by Longbridge for gpui-fast.
//! Which printable keys go to the IME before keybinding matching.
//!
//! With a CJK input source active, upstream hands plain printable keys to the
//! IME first so multi-stroke bindings like `jj` do not steal composition.
//! gpui-fast also keeps Option (alt) keys out of that path, so Option and
//! Shift+Option keybindings resolve before AppKit text input (gpui-fast #276).
//!
//! A navigation key with no marked text (no composition in progress) skips the
//! IME as well: handing it to `inputContext handleEvent:` costs an 8.8ms
//! roundtrip per repeat while a CJK input source is selected, and the IME has
//! nothing to do with a key that moves a selection. Escape stays with the IME,
//! which needs it to cancel a composition. Whether an IME is *selected* says
//! nothing about whether it is *composing*: Sogou and Wubi stay selected while
//! idle, so this must key off the marked text, not the input source.

use gpui::Keystroke;

/// Keys that move the selection: the IME sees them only while it composes.
const NAVIGATION_KEYS: [&str; 8] = [
    "up", "down", "left", "right", "pageup", "pagedown", "home", "end",
];

/// Whether `keystroke` is a bare navigation key, which skips the IME when
/// nothing is being composed.
pub(crate) fn navigation_key_skips_ime(keystroke: &Keystroke) -> bool {
    keystroke.key_char.is_none()
        && !keystroke.modifiers.control
        && !keystroke.modifiers.function
        && !keystroke.modifiers.platform
        && NAVIGATION_KEYS.contains(&keystroke.key.as_str())
}

/// Whether `keystroke` may go to the IME before key dispatch, on top of
/// upstream's printable-key check.
pub(crate) fn ime_sees_key_first(keystroke: &Keystroke) -> bool {
    !keystroke.modifiers.alt
}

#[cfg(test)]
mod tests {
    use super::{ime_sees_key_first, navigation_key_skips_ime};
    use gpui::{Keystroke, Modifiers};

    fn key(modifiers: Modifiers, key: &str, key_char: &str) -> Keystroke {
        Keystroke {
            modifiers,
            key: key.into(),
            key_char: Some(key_char.into()),
        }
    }

    #[test]
    fn option_shortcuts_skip_the_ime() {
        assert!(ime_sees_key_first(&key(Modifiers::none(), "a", "a")));
        assert!(ime_sees_key_first(&key(Modifiers::shift(), "a", "A")));
        assert!(!ime_sees_key_first(&key(Modifiers::alt(), "g", "\u{a9}")));
        let shift_option = Modifiers {
            shift: true,
            alt: true,
            ..Modifiers::none()
        };
        assert!(!ime_sees_key_first(&key(shift_option, "o", "\u{d8}")));
    }

    fn nav(key: &str) -> Keystroke {
        Keystroke {
            modifiers: Modifiers::none(),
            key: key.into(),
            key_char: None,
        }
    }

    #[test]
    fn navigation_keys_skip_the_ime() {
        for key in [
            "up", "down", "left", "right", "pageup", "pagedown", "home", "end",
        ] {
            assert!(navigation_key_skips_ime(&nav(key)), "{key}");
        }
    }

    #[test]
    fn escape_and_letters_stay_with_the_ime() {
        assert!(!navigation_key_skips_ime(&nav("escape")));
        assert!(!navigation_key_skips_ime(&nav("tab")));
        assert!(!navigation_key_skips_ime(&nav("f1")));
        assert!(!navigation_key_skips_ime(&key(Modifiers::none(), "a", "a")));
        // A navigation key with a modifier is a shortcut, not a bare move.
        assert!(!navigation_key_skips_ime(&key(
            Modifiers::control(),
            "down",
            ""
        )));
        let platform = Modifiers {
            platform: true,
            ..Modifiers::none()
        };
        assert!(!navigation_key_skips_ime(&key(platform, "up", "")));
        let shift = Modifiers {
            shift: true,
            ..Modifiers::none()
        };
        let shift_down = Keystroke {
            modifiers: shift,
            key: "down".into(),
            key_char: None,
        };
        assert!(navigation_key_skips_ime(&shift_down));
    }
}
