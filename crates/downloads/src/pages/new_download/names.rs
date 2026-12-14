//! Optional browser-provided names for the captured download.

use fluxdown_ui_components::{ControlExt as _, field_hint};
use fluxdown_ui_theme::active_theme;
use gpui::{App, ClickEvent, Context, Div, ParentElement, SharedString, Styled, Window, div};
use gpui_component::{button::Button, h_flex};

use super::{NewDownloadView, RenameEdit};
use crate::model::new_download::capture_name_candidates;

impl NewDownloadView {
    fn ordinary_probe_matches_request(&self, url: &str, cx: &App) -> bool {
        // The link probe sends only the URL. A different request can return a different file.
        self.proxy_choice == super::ProxyChoice::FollowGlobal
            && self.cookie.read(cx).value().trim().is_empty()
            && self.http_user.read(cx).value().trim().is_empty()
            && self.auth_autofill.target.as_deref() == Some(url)
            && self.auth_autofill.has_saved_credential == Some(false)
            && self.user_agent.read(cx).value().trim().is_empty()
            && self.referrer.read(cx).value().trim().is_empty()
            && self
                .headers
                .iter()
                .all(|row| row.key.read(cx).value().trim().is_empty())
    }

    fn inherits_probe_user_agent(&self, user_agent: &str) -> bool {
        user_agent.is_empty() || user_agent == self.context.global_user_agent
    }

    fn queue_uses_probe_user_agent(&self, queue_id: &str) -> bool {
        self.context
            .queues
            .iter()
            .find(|queue| queue.id == queue_id)
            .is_some_and(|queue| self.inherits_probe_user_agent(&queue.default_user_agent))
    }

    pub(super) fn ordinary_name_hint(
        &self,
        url: &str,
        file_name: &str,
        queue_id: &str,
        cx: &App,
    ) -> Option<&str> {
        if file_name.is_empty()
            || self.is_remote()
            || self.ignore_tls_errors
            || self.capture_for(url).is_some()
            || !self.ordinary_probe_matches_request(url, cx)
            || !self.queue_uses_probe_user_agent(queue_id)
        {
            return None;
        }
        self.probe.name_hint_for(url, file_name)
    }

    pub(super) fn choose_capture_name(
        &mut self,
        transaction_id: SharedString,
        name: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_current_capture(&transaction_id) {
            return;
        }
        // Selecting a suggestion is explicit for this transaction, not a form-wide rename.
        self.capture_names
            .insert(transaction_id.to_string(), name.clone());
        self.rename_edit = RenameEdit::Automatic(name.clone());
        self.rename
            .update(cx, |input, cx| input.set_value(name, window, cx));
        self.sync_category(window, cx);
        self.sync_duplicate_hint(window, cx);
        cx.notify();
    }

    pub(super) fn render_capture_name_candidates(&self, cx: &mut Context<Self>) -> Option<Div> {
        let capture = self.single_capture()?;
        let names = capture_name_candidates(
            capture,
            self.probe.observed_file_name_for(&capture.url),
            !self.is_remote()
                && !self.ignore_tls_errors
                && self.ordinary_probe_matches_request(&capture.url, cx)
                // The queue can still change via the submit menu after choosing a name.
                && self
                    .context
                    .queues
                    .iter()
                    .all(|queue| self.inherits_probe_user_agent(&queue.default_user_agent)),
        )?;
        if names.link_text.is_none() && names.page_title.is_none() {
            return None;
        }
        let spacing = active_theme(cx).tokens().spacing;
        let mut row = h_flex().w_full().gap(spacing.sm);
        let transaction_id = SharedString::from(capture.transaction_id.clone());
        for (id, source, name) in [
            (
                "new-download-link-name",
                &self.strings.file_name_from_link,
                names.link_text,
            ),
            (
                "new-download-page-name",
                &self.strings.file_name_from_page_title,
                names.page_title,
            ),
        ] {
            let Some(name) = name else {
                continue;
            };
            let name = SharedString::from(name);
            let transaction_id = transaction_id.clone();
            row = row.child(
                Button::new(id)
                    .outline()
                    .control(cx)
                    .flex_1()
                    .min_w_0()
                    .tooltip(name.clone())
                    .child(
                        h_flex()
                            .min_w_0()
                            .w_full()
                            .gap(spacing.xs)
                            .child(field_hint(source.clone(), cx).flex_none())
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis_middle()
                                    .child(name.clone()),
                            ),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.choose_capture_name(transaction_id.clone(), name.clone(), window, cx);
                    })),
            );
        }
        Some(row)
    }
}
