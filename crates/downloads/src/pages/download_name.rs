use std::borrow::Cow;

use gpui::{App, Entity, SharedString, Window};
use gpui_component::input::InputState;

pub(super) struct DownloadName {
    detected: SharedString,
    mode: NameMode,
}

enum NameMode {
    Auto,
    // Retain the exact text to restore when automatic naming is turned off.
    AutoWithDraft(SharedString),
    Manual,
}

impl DownloadName {
    pub(super) fn with_fixed_name(detected: SharedString) -> Self {
        Self {
            detected,
            mode: NameMode::Auto,
        }
    }

    pub(super) fn is_auto(&self) -> bool {
        !matches!(self.mode, NameMode::Manual)
    }

    pub(super) fn set_auto(
        &mut self,
        auto: bool,
        input: &Entity<InputState>,
        window: &mut Window,
        cx: &mut App,
    ) {
        if auto == self.is_auto() {
            return;
        }
        if auto {
            let text = input.read(cx).text();
            if text == self.detected.as_str() {
                self.mode = NameMode::Auto;
            } else {
                let text: Cow<'_, str> = text.into();
                self.mode = NameMode::AutoWithDraft(SharedString::from(text.as_ref()));
                set_text(input, self.detected.clone(), window, cx);
            }
        } else {
            let previous = std::mem::replace(&mut self.mode, NameMode::Manual);
            if let NameMode::AutoWithDraft(text) = previous
                && input.read(cx).text() != text.as_str()
            {
                set_text(input, text, window, cx);
            }
        }
    }

    pub(super) fn override_name(&self, input: &InputState) -> Option<String> {
        if !matches!(self.mode, NameMode::Manual) {
            return None;
        }
        // Restoring the fixed name means no rename.
        if input.text() == self.detected.as_str() {
            return None;
        }
        let value: Cow<'_, str> = input.text().into();
        let trimmed = value.trim();
        if trimmed.is_empty() || trimmed == self.detected.trim() {
            None
        } else if trimmed.len() == value.len() {
            Some(value.into_owned())
        } else {
            Some(trimmed.to_owned())
        }
    }
}

fn set_text(input: &Entity<InputState>, value: SharedString, window: &mut Window, cx: &mut App) {
    input.update(cx, |input, cx| input.set_value(value, window, cx));
}
