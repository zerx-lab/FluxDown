//! A recording URL is a literal, not a batch draft. Only the explicit submit action
//! hands it to the host; even undo history stays out of the ordinary link editor.

use std::borrow::Cow;

use fluxdown_ui_components::{ControlExt as _, field_hint, field_label, option_row};
use fluxdown_ui_theme::active_theme;
use gpui::{App, AppContext as _, Context, Div, Entity, ParentElement, Styled, Window, px};
use gpui_component::{
    Disableable as _,
    input::{Input, InputEvent, TextareaState},
    switch::Switch,
    v_flex,
};

use super::{NewDownloadSubmission, NewDownloadView, category_mode_preference, is_http_link};
use crate::model::{new_download::common_request, url_host};

pub(super) fn valid_url(url: &str) -> bool {
    // Reject missing authorities and backslashes before WHATWG normalization.
    is_http_link(url)
        && !url_host(url).is_empty()
        && !url
            .chars()
            .any(|c| c == '\\' || c.is_whitespace() || c.is_control())
        && gpui::http_client::Url::parse(url).is_ok()
}

/// Predict the engine's output without turning its default into an explicit override.
pub(super) fn output_name(rename: &str) -> Cow<'_, str> {
    if rename.is_empty() {
        Cow::Borrowed("live.flv")
    } else if rename
        .rsplit_once('.')
        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("flv"))
    {
        Cow::Borrowed(rename)
    } else {
        Cow::Owned(format!("{rename}.flv"))
    }
}

impl NewDownloadView {
    /// The host reoffers incoming captures and drops in a regular form after this one closes.
    #[must_use]
    pub fn is_recording_form(&self) -> bool {
        self.recording_url.is_some()
    }

    pub(super) fn recording_header_conflict(&self, cx: &App) -> bool {
        self.headers.iter().any(|row| {
            let key = row.key.read(cx).value();
            let key = key.trim();
            key.eq_ignore_ascii_case("range") || key.eq_ignore_ascii_case("if-range")
        })
    }

    fn can_select_recording(&self, cx: &App) -> bool {
        !self.is_remote()
            && !self.picking
            && !self.checking_subfolder
            && !self.preview_gate.is_active()
            && self.manifest.is_none()
            && self.captures.is_empty()
            && self.discarded_captures.is_empty()
            && self.entries.is_empty()
            && self.urls.read(cx).value().trim().is_empty()
            && self.checksum.read(cx).value().trim().is_empty()
    }

    pub(super) fn set_recording_form(
        &mut self,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if enabled == self.is_recording_form() {
            return;
        }
        if enabled {
            if !self.can_select_recording(cx) {
                return;
            }
            let input = cx.new(|cx| TextareaState::new(window, cx));
            cx.subscribe_in(
                &input,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => {
                        this.sync_category(window, cx);
                        cx.notify();
                    }
                    InputEvent::PressEnter {
                        secondary: true, ..
                    } => {
                        this.submit(false, None, window, cx);
                    }
                    _ => {}
                },
            )
            .detach();
            input.update(cx, |input, cx| input.focus(window, cx));
            self.recording_url = Some(input);
        } else {
            if self
                .recording_url
                .as_ref()
                .is_some_and(|input| !input.read(cx).value().trim().is_empty())
            {
                return;
            }
            self.recording_url = None;
            self.urls.update(cx, |input, cx| input.focus(window, cx));
        }
        self.sync_category(window, cx);
        cx.notify();
    }

    pub(super) fn render_recording_switch(&self, cx: &mut Context<Self>) -> Option<Div> {
        let enabled = self.is_recording_form();
        if !enabled && !self.can_select_recording(cx) {
            return None;
        }
        let locked = self
            .recording_url
            .as_ref()
            .is_some_and(|input| !input.read(cx).value().trim().is_empty());
        Some(option_row(
            self.strings.record_http_flv.clone(),
            None,
            Switch::new("new-download-record-flv")
                .checked(enabled)
                .disabled(locked)
                .on_click(cx.listener(|this, checked: &bool, window, cx| {
                    this.set_recording_form(*checked, window, cx);
                })),
            cx,
        ))
    }

    pub(super) fn render_recording_url(&self, input: &Entity<TextareaState>, cx: &App) -> Div {
        v_flex()
            .w_full()
            .gap(active_theme(cx).tokens().spacing.xs)
            .child(field_label(self.strings.url_label.clone(), cx))
            .child(Self::textarea(input, px(72.), 3., cx))
            .child(field_hint(self.strings.record_http_flv_hint.clone(), cx))
            .child(Input::new(&self.rename).control(cx).w_full().min_w_0())
    }

    pub(super) fn submit_recording(
        &mut self,
        later: bool,
        queue_override: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(input) = &self.recording_url else {
            return;
        };
        let options = self.draft_options(later, queue_override, cx);
        let mut request = common_request(&options, true);
        request.url = input.read(cx).value().trim().to_owned();
        if let Some(end) = request.url.find("://")
            && let Some(scheme) = request.url.get_mut(..end)
        {
            scheme.make_ascii_lowercase();
        }
        request.file_name = self.rename.read(cx).value().trim().to_owned();
        request.segments = 0;
        self.record_save_dir_history(&request.save_dir, cx);
        (self.on_submit)(
            NewDownloadSubmission::RecordFlv {
                request: Box::new(request),
                category_route: self
                    .context
                    .category_route
                    .as_ref()
                    .filter(|_| self.routes_by_category(cx))
                    .cloned(),
                offered_save_dir: self.context.save_dir.clone(),
                last_category_mode: category_mode_preference(&self.category_mode),
            },
            window,
            cx,
        );
        window.remove_window();
    }
}
