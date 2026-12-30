use super::{RssView, date_text, status_badge, status_badge_body};
use crate::controller::FailedItem;
use crate::editor;
use crate::provider::{BUILTIN_PROVIDER_ID, FOLDER, directory_provider, normalize_provider_id};
use fluxdown_protocol::download_diagnostics::{
    Finding, http_failure, network_failure, preview_failure, preview_guidance,
};
use fluxdown_protocol::{RssItemDto, RssSourceDto};
use fluxdown_ui_components::tooltip_view;
use fluxdown_ui_theme::active_theme;
use gpui::{
    App, AppContext as _, ClickEvent, Context, Div, Entity, Hsla, InteractiveElement as _,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled,
};

/// Only a task identity crosses the capability boundary. The feed and GUID stay in RSS.
pub struct RssDiagnosis {
    pub task_id: String,
    pub created: String,
    pub current: Entity<bool>,
}

impl gpui::EventEmitter<RssDiagnosis> for RssView {}

pub(super) struct Diagnosis {
    target: FailedItem,
    current: gpui::WeakEntity<bool>,
}

fn source_failure(provider: &str, error: &str) -> Finding {
    let unknown = || preview_failure("feedUnknown");
    if provider != BUILTIN_PROVIDER_ID {
        return unknown();
    }
    match error {
        "rss-health:invalid" => preview_failure("feedInvalid"),
        "rss-health:unsafe" => preview_failure("feedUnsafe"),
        "rss-health:limit" => preview_failure("feedLimit"),
        _ => {
            if let Some(tag) = error.strip_prefix("rss-health:network:") {
                return network_failure(tag).unwrap_or_else(unknown);
            }
            if let Some(raw) = error.strip_prefix("rss-health:http:")
                && raw.len() == 3
                && let Ok(status @ 400..=599) = raw.parse::<u16>()
            {
                return http_failure(status);
            }
            unknown()
        }
    }
}

impl RssView {
    pub(super) fn source_guidance(&self, source: &RssSourceDto, detail: bool, cx: &App) -> String {
        let provider = normalize_provider_id(&source.provider_id);
        if directory_provider(provider) {
            let key = if provider == FOLDER {
                editor::folder_error_key(&source.last_error)
            } else {
                editor::remote_error_key(&source.last_error)
            };
            return self.t(key, cx).to_string();
        }
        let finding = source_failure(provider, source.health_code.as_deref().unwrap_or_default());
        let (reason, step) = preview_guidance(&finding);
        let mut text = match reason {
            "feedUnknown" => self.t("rssEmptyError", cx).to_string(),
            "feedLimit" => self.t("rssHealthLimit", cx).to_string(),
            _ => self.t(&format!("downloadDiag_{reason}"), cx).to_string(),
        };
        if let Some(value) = finding.value {
            text = text.replace("{value}", &value.to_string());
        }
        if detail {
            text.push(' ');
            if reason == "feedUnknown" {
                text.push_str(&self.t("rssEmptyErrorHint", cx));
            } else {
                text.push_str(&self.t(&format!("guideStep_{step}"), cx));
            }
        }
        text
    }

    pub(super) fn health_history(&self, source: &RssSourceDto, cx: &App) -> String {
        let when = |time, key, never| {
            if time > 0 {
                self.with(key, &[("when", &date_text(time))], cx)
            } else {
                self.t(never, cx).to_string()
            }
        };
        format!(
            "{} · {} · {}",
            self.with(
                "rssFailedTimes",
                &[("n", &source.fail_count.to_string())],
                cx
            ),
            when(source.last_fetch_at, "rssLastAttempt", "rssNeverAttempted"),
            when(
                source.last_success_at,
                "rssLastSuccess",
                "rssNeverSucceeded"
            ),
        )
    }

    pub(super) fn close_diagnosis(&mut self, cx: &mut App) {
        if let Some(current) = self.diagnosis.take().and_then(|d| d.current.upgrade()) {
            current.update(cx, |valid, cx| {
                *valid = false;
                cx.notify();
            });
        }
    }

    pub(super) fn reconcile_diagnosis(&mut self, cx: &mut App) {
        if let Some(d) = &self.diagnosis
            && (self.load_error
                || d.current.upgrade().is_none()
                || !self.controller.still_failed(&d.target))
        {
            self.close_diagnosis(cx);
        }
    }

    pub(super) fn diagnostic_badge(
        &self,
        id: SharedString,
        status: SharedString,
        tone: Option<Hsla>,
        item: &RssItemDto,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let Some(target) = self
            .controller
            .failed_item(item)
            .filter(|_| !self.load_error)
        else {
            return status_badge(id, status, tone, cx);
        };
        let hint = self.t("downloadDiagTitle", cx);
        let destructive = active_theme(cx).tokens().colors.destructive;
        status_badge_body(id, status, Some(destructive), cx)
            .cursor_pointer()
            .hover(|style| style.underline())
            .tooltip(move |window, cx| tooltip_view(hint.clone(), window, cx))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                if this.load_error
                    || this.controller.loading
                    || !this.controller.still_failed(&target)
                {
                    return;
                }
                this.close_diagnosis(cx);
                let current = cx.new(|_| true);
                this.diagnosis = Some(Diagnosis {
                    target: target.clone(),
                    current: current.downgrade(),
                });
                cx.emit(RssDiagnosis {
                    task_id: target.task.clone(),
                    created: target.created.clone(),
                    current,
                });
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_accepts_only_exact_engine_evidence() {
        for (error, reason, step) in [
            ("rss-health:http:403", "http403", "previewHttp403"),
            ("rss-health:http:503", "httpStatus", "previewHttpServer"),
            ("rss-health:network:tls", "netTls", "previewNetwork"),
            ("rss-health:invalid", "feedInvalid", "feedInvalid"),
            ("rss-health:unsafe", "feedUnsafe", "feedUnsafe"),
            ("rss-health:limit", "feedLimit", "feedLimit"),
        ] {
            let finding = source_failure(BUILTIN_PROVIDER_ID, error);
            assert_eq!(preview_guidance(&finding), (reason, step));
            assert_eq!(
                source_failure("plugin", error),
                preview_failure("feedUnknown")
            );
        }
        for error in [
            "403 at https://user:pass@example.org/?secret",
            "rss-health:http:0403",
            "rss-health:http:600",
            "rss-health:network:dns\nAuthorization: secret",
            "rss-health:unknown",
        ] {
            assert_eq!(
                source_failure(BUILTIN_PROVIDER_ID, error),
                preview_failure("feedUnknown")
            );
        }
    }
}
