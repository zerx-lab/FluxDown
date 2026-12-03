//! Optional captured names and advisory preflight for the current download draft.

use std::time::Duration;

use fluxdown_protocol::{
    ApplicationErrorCode, TaskCreatePreflightParams, TaskCreatePreflightResult,
};
use fluxdown_ui_components::{ControlExt as _, field_hint};
use fluxdown_ui_theme::active_theme;
use gpui::{App, ClickEvent, Context, Div, ParentElement, SharedString, Styled, Task, Window, div};
use gpui_component::{button::Button, h_flex};

use super::{NewDownloadView, RenameEdit};
use crate::{
    controller::{DownloadsCommand, DownloadsResult},
    model::{
        devices::DispatchTarget,
        new_download::{capture_name_candidates, preflight_params},
    },
};

const PREFLIGHT_DEBOUNCE: Duration = Duration::from_millis(250);

#[derive(Default)]
pub(super) struct DraftPreflight {
    params: Option<TaskCreatePreflightParams>,
    revision: u64,
    result: Option<TaskCreatePreflightResult>,
    task: Option<Task<()>>,
}

impl DraftPreflight {
    fn retarget(&mut self, params: Option<&TaskCreatePreflightParams>) -> Option<u64> {
        if self.params.as_ref() == params {
            return None;
        }
        self.params = params.cloned();
        self.revision = self.revision.wrapping_add(1);
        self.result = None;
        self.task = None;
        Some(self.revision)
    }

    fn record(&mut self, revision: u64, result: TaskCreatePreflightResult) -> bool {
        if self.revision != revision || self.params.is_none() {
            return false;
        }
        self.result = Some(result);
        self.has_duplicate() || self.has_file_conflict()
    }

    fn has_duplicate(&self) -> bool {
        self.result
            .as_ref()
            .is_some_and(|result| result.active_duplicate)
    }

    fn has_file_conflict(&self) -> bool {
        self.result.as_ref().and_then(|result| result.file_conflict) == Some(true)
    }
}

impl NewDownloadView {
    fn draft_preflight_params(&self, cx: &App) -> Option<TaskCreatePreflightParams> {
        let [entry] = self.entries.as_slice() else {
            return None;
        };
        // The port only talks to the controlled host, not to other dispatch destinations.
        if self.target != DispatchTarget::Local {
            return None;
        }
        let explicit = self.rename_value(cx);
        let file_name = if explicit.is_empty() {
            self.probe.file_name(&self.entries)
        } else {
            &explicit
        };
        if self.use_subfolder
            && let Some(directory) = self.subfolder_target(cx)
        {
            return preflight_params(entry, file_name, &directory, &self.context.save_dir, None);
        }
        let save_dir = self.save_dir.read(cx).value();
        let route = self
            .context
            .category_route
            .as_ref()
            .filter(|_| self.routes_by_category(cx));
        preflight_params(entry, file_name, &save_dir, &self.context.save_dir, route)
    }

    pub(super) fn reset_preflight(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.preflight.retarget(None).is_some() {
            cx.notify();
        }
        self.sync_preflight(window, cx);
    }

    pub(super) fn sync_preflight(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let params = self.draft_preflight_params(cx);
        let Some(revision) = self.preflight.retarget(params.as_ref()) else {
            return;
        };
        cx.notify();
        let Some(mut params) = params else {
            return;
        };
        if params.save_dir.is_empty() {
            // A blank directory is not a valid submission in this form. Only ask about the URL.
            params.file_name.clear();
        }
        let port = self.port.clone();
        self.preflight.task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(PREFLIGHT_DEBOUNCE).await;
            let result = match port
                .execute(DownloadsCommand::PreflightCreate(params))
                .await
            {
                Ok(DownloadsResult::CreatePreflight(result)) => result,
                Ok(_) => {
                    eprintln!("unexpected download draft preflight response type");
                    return;
                }
                Err(error) => {
                    // Old hosts may not implement the method. Neither failure nor unknown
                    // must be presented as proof that the destination is clear.
                    if !matches!(
                        error.code,
                        ApplicationErrorCode::Unsupported | ApplicationErrorCode::Unavailable
                    ) {
                        eprintln!("download draft preflight failed: {:?}", error.code);
                    }
                    return;
                }
            };
            let Ok(()) = this.update_in(cx, |this, _, cx| {
                if this.preflight.record(revision, result) {
                    cx.notify();
                }
            }) else {
                // The form closed while the advisory check was running.
                return;
            };
        }));
    }

    pub(super) fn render_duplicate_warning(&self, cx: &App) -> Option<Div> {
        (!self.duplicate_scope_available(cx) && self.preflight.has_duplicate())
            .then(|| preflight_warning(self.strings.preflight_duplicate.clone(), cx))
    }

    pub(super) fn render_file_conflict_warning(&self, cx: &App) -> Option<Div> {
        self.preflight
            .has_file_conflict()
            .then(|| preflight_warning(self.strings.preflight_file_exists.clone(), cx))
    }

    pub(super) fn preflight_confirms_file(&self, name: &str, dir: &str) -> bool {
        self.preflight.has_file_conflict()
            && self.preflight.params.as_ref().is_some_and(|params| {
                params.file_name == name && params.save_dir.trim() == dir.trim()
            })
    }

    pub(super) fn choose_capture_name(
        &mut self,
        name: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Even choosing the automatic suggestion explicitly makes it a user-selected name.
        self.rename_edit = RenameEdit::Custom;
        self.rename
            .update(cx, |input, cx| input.set_value(name, window, cx));
        self.sync_category(window, cx);
        self.sync_duplicate_hint(window, cx);
        cx.notify();
    }

    pub(super) fn render_capture_name_candidates(&self, cx: &mut Context<Self>) -> Option<Div> {
        let [entry] = self.entries.as_slice() else {
            return None;
        };
        let capture = self.capture_for(&entry.url)?;
        let names = capture_name_candidates(capture, self.probe.observed_file_name())?;
        if names.link_text.is_none() && names.page_title.is_none() {
            return None;
        }
        let spacing = active_theme(cx).tokens().spacing;
        let mut row = h_flex().w_full().gap(spacing.sm);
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
                        this.choose_capture_name(name.clone(), window, cx);
                    })),
            );
        }
        Some(row)
    }
}

fn preflight_warning(text: SharedString, cx: &App) -> Div {
    field_hint(text, cx).text_color(active_theme(cx).extended().colors.warning)
}

#[cfg(test)]
mod tests {
    use fluxdown_protocol::{TaskCreatePreflightParams, TaskCreatePreflightResult};

    use super::DraftPreflight;

    #[test]
    fn changing_or_revisiting_the_draft_cannot_display_old_preflight_results() {
        let first = TaskCreatePreflightParams {
            url: "https://example.test/download".to_owned(),
            file_name: "通知.pdf".to_owned(),
            save_dir: "/projects".to_owned(),
        };
        let second = TaskCreatePreflightParams {
            save_dir: "/elsewhere".to_owned(),
            ..first.clone()
        };
        let both_warnings = TaskCreatePreflightResult {
            active_duplicate: true,
            file_conflict: Some(true),
        };
        let mut state = DraftPreflight::default();
        let first_revision = state.retarget(Some(&first)).unwrap();
        assert!(state.record(first_revision, both_warnings.clone()));
        assert!(state.has_duplicate());
        assert!(state.has_file_conflict());

        let second_revision = state.retarget(Some(&second)).unwrap();
        assert!(!state.has_duplicate());
        assert!(!state.has_file_conflict());
        assert!(!state.record(first_revision, both_warnings.clone()));

        let revisited = state.retarget(Some(&first)).unwrap();
        assert!(!state.record(second_revision, both_warnings.clone()));
        assert!(!state.record(first_revision, both_warnings));
        assert!(!state.has_duplicate());
        assert!(!state.has_file_conflict());
        assert!(state.record(
            revisited,
            TaskCreatePreflightResult {
                active_duplicate: true,
                file_conflict: None,
            },
        ));
        assert!(state.has_duplicate());
        assert!(!state.has_file_conflict());

        state.retarget(None).unwrap();
        assert!(!state.has_duplicate());
        assert!(!state.record(
            revisited,
            TaskCreatePreflightResult {
                active_duplicate: true,
                file_conflict: Some(true),
            },
        ));
    }
}
