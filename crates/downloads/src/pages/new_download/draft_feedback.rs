//! Debounced, advisory checks for the current single-link download draft.

use std::time::Duration;

use fluxdown_protocol::{
    ApplicationErrorCode, TaskCreatePreflightParams, TaskCreatePreflightResult,
};
use fluxdown_ui_components::field_hint;
use fluxdown_ui_theme::active_theme;
use gpui::{App, Context, Div, SharedString, Styled, Task, Window};

use super::NewDownloadView;
use crate::{
    controller::{DownloadsCommand, DownloadsResult},
    model::new_download::{capture_task_destination, preflight_params},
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

fn apply_capture_destination(
    params: &mut TaskCreatePreflightParams,
    captured_name: &str,
    name_explicit: bool,
) {
    if params.category_route.take().is_some() {
        // The agent owns the captured route and may choose a different destination.
        // Only check the URL for duplicates until the destination is explicit.
        params.file_name.clear();
        params.save_dir.clear();
    } else if name_explicit {
        captured_name.trim().clone_into(&mut params.name_hint);
    } else {
        captured_name.trim().clone_into(&mut params.file_name);
    }
}

impl NewDownloadView {
    pub(super) fn draft_preflight_params(&self, cx: &App) -> Option<TaskCreatePreflightParams> {
        let [entry] = self.entries.as_slice() else {
            return None;
        };
        // The port only talks to the controlled host, not to other dispatch destinations.
        if self.is_remote() {
            return None;
        }
        let rename = self.rename_value(cx);
        let (name, explicit) = entry.effective_name(&rename);
        let capture = self.capture_for(&entry.url);
        let file_name = if capture.is_none() && name.is_empty() {
            self.probe.file_name(&self.entries)
        } else {
            name
        };
        let offered = &self.context.save_dir;
        let subfolder = self
            .use_subfolder
            .then(|| self.subfolder_target(cx))
            .flatten();
        let save_dir = self.save_dir.read(cx).value();
        let directory = subfolder.as_deref().unwrap_or(save_dir.trim());
        let route = self
            .context
            .category_route
            .as_ref()
            .filter(|_| subfolder.is_none() && self.routes_by_category(cx));
        let (directory, route) = if let Some(capture) = capture {
            let (directory, disable_intake_route) = capture_task_destination(
                directory,
                if explicit { name } else { "" },
                capture,
                offered,
                route,
            );
            if !disable_intake_route {
                // The agent may use the capture's intake rules, which the form cannot inspect.
                return preflight_params(entry, "", "", offered, None);
            }
            (directory, None)
        } else {
            (directory, route)
        };
        let mut params = preflight_params(entry, file_name, directory, offered, route)?;
        if save_dir.trim().is_empty() || params.save_dir.is_empty() {
            // A blank directory is not a valid submission. Only ask about the URL.
            params.file_name.clear();
            params.name_hint.clear();
        } else if let Some(capture) = capture {
            apply_capture_destination(&mut params, &capture.file_name, explicit);
        } else if !name.is_empty()
            && let Some(hint) =
                self.ordinary_name_hint(&entry.url, name, &self.context.queue_id, cx)
        {
            hint.clone_into(&mut params.name_hint);
        }
        Some(params)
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
        let Some(params) = params else {
            return;
        };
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
        (!self.is_remote() && !self.has_duplicate_task() && self.preflight.has_duplicate())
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
                params.category_route.is_none()
                    && params.name_hint.is_empty()
                    && params.file_name == name
                    && params.save_dir.trim() == dir.trim()
            })
    }
}

fn preflight_warning(text: SharedString, cx: &App) -> Div {
    field_hint(text, cx).text_color(active_theme(cx).extended().colors.warning)
}

#[cfg(test)]
mod tests {
    use fluxdown_protocol::{TaskCreatePreflightParams, TaskCreatePreflightResult};

    use super::{DraftPreflight, apply_capture_destination};

    #[test]
    fn captured_preflight_uses_the_current_name_and_only_checks_known_destinations() {
        let params = TaskCreatePreflightParams {
            url: "https://example.test/download".to_owned(),
            file_name: "stale-name".to_owned(),
            save_dir: "/projects".to_owned(),
            name_hint: String::new(),
            category_route: None,
        };

        let mut routed = TaskCreatePreflightParams {
            category_route: Some(Default::default()),
            ..params.clone()
        };
        apply_capture_destination(&mut routed, "capture.pdf", true);
        assert_eq!(routed.url, params.url);
        assert!(routed.file_name.is_empty());
        assert!(routed.save_dir.is_empty());
        assert!(routed.category_route.is_none());

        let mut automatic = params.clone();
        apply_capture_destination(&mut automatic, "capture.pdf", false);
        assert_eq!(automatic.file_name, "capture.pdf");
        assert_eq!(automatic.save_dir, "/projects");
        assert!(automatic.name_hint.is_empty());

        let mut explicit = TaskCreatePreflightParams {
            file_name: "chosen".to_owned(),
            ..params
        };
        apply_capture_destination(&mut explicit, "capture.pdf", true);
        assert_eq!(explicit.file_name, "chosen");
        assert_eq!(explicit.name_hint, "capture.pdf");
        assert_eq!(explicit.save_dir, "/projects");
    }

    #[test]
    fn changing_or_revisiting_the_draft_cannot_display_old_preflight_results() {
        let first = TaskCreatePreflightParams {
            url: "https://example.test/download".to_owned(),
            file_name: "通知.pdf".to_owned(),
            save_dir: "/projects".to_owned(),
            name_hint: String::new(),
            category_route: None,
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
