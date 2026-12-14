use std::{collections::HashSet, rc::Rc, time::Duration};

use fluxdown_protocol::{
    ApplicationErrorCode, CreateGroupRequest, CreateTaskRequest, ResolvePreviewResponse,
    RpcErrorData,
};
use fluxdown_ui_components::ControlExt as _;
use fluxdown_ui_components::toast;
use fluxdown_ui_theme::{Pane, active_theme};
use gpui::{
    App, AppContext as _, ClickEvent, Context, IntoElement, ParentElement as _, Styled as _, Window,
};
use gpui_component::{WindowExt as _, button::Button, v_flex};

use super::{CaptureLookup, NewDownloadView, RenameEdit, SubfolderDestination, UA_PRESET_DEFAULT};
use crate::{
    controller::{DownloadsCommand, DownloadsResult},
    model::new_download::{BuiltRequests, append_entries_tracking_prefills, capture_entry},
    pages::manifest::ManifestView,
    strings::error_text,
    submission::{NewDownloadSubmission, SubmissionHooks, run_submission},
};

const PREVIEW_TIMEOUT: Duration = Duration::from_secs(90);

pub(super) struct PendingPreview {
    built: BuiltRequests,
    source: PreviewSource,
    subfolder: Option<SubfolderDestination>,
}

struct PreviewSource {
    transaction_id: Option<String>,
    text_len: usize,
    capture_ids: HashSet<String>,
}

impl NewDownloadView {
    pub(super) fn start_preview(
        &mut self,
        built: BuiltRequests,
        request: CreateTaskRequest,
        subfolder: Option<SubfolderDestination>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let generation = self.preview_gate.begin();
        let transaction_id = self
            .capture_for(&request.url)
            .map(|capture| capture.transaction_id.clone());
        let future = self.port.execute(DownloadsCommand::ResolvePreview {
            request: Box::new(request),
            transaction_id: transaction_id.clone(),
        });
        self.preview_request = Some(PendingPreview {
            built,
            source: PreviewSource {
                transaction_id,
                text_len: self.urls.read(cx).value().trim_end().len(),
                capture_ids: self
                    .captures
                    .iter()
                    .map(|capture| capture.transaction_id.clone())
                    .collect(),
            },
            subfolder,
        });
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = future.await;
            let Ok(()) = this.update_in(cx, |this, window, cx| {
                this.finish_preview(generation, result, window, cx)
            }) else {
                // 窗口关闭：预解析只读，不再创建任务。
                return;
            };
        })
        .detach();
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(PREVIEW_TIMEOUT).await;
            let Ok(()) = this.update_in(cx, |this, window, cx| {
                this.finish_preview(
                    generation,
                    Err(RpcErrorData::new(ApplicationErrorCode::Timeout, true)),
                    window,
                    cx,
                )
            }) else {
                return;
            };
        })
        .detach();
    }

    fn finish_preview(
        &mut self,
        generation: u64,
        result: Result<DownloadsResult, RpcErrorData>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.preview_gate.finish(generation) {
            return;
        }
        let Some(PendingPreview {
            built,
            source,
            subfolder,
        }) = self.preview_request.take()
        else {
            return;
        };
        let capture = source.transaction_id.as_ref().and_then(|id| {
            self.captures
                .iter()
                .find(|capture| &capture.transaction_id == id)
        });
        if source.transaction_id.is_some() && capture.is_none() {
            // The capture was resolved during preview. Its context no longer exists.
            cx.notify();
            return;
        }
        let manifest = match result {
            Ok(DownloadsResult::Preview(manifest))
                if manifest.error.is_empty() && !manifest.items.is_empty() =>
            {
                Some(*manifest)
            }
            Ok(DownloadsResult::Preview(manifest)) if manifest.error.is_empty() => None,
            Ok(_) => {
                window.push_notification(
                    toast::warning(error_text(
                        self.translator.read(cx),
                        &RpcErrorData::new(ApplicationErrorCode::Internal, false),
                    )),
                    cx,
                );
                None
            }
            Err(error) => {
                window.push_notification(
                    toast::warning(error_text(self.translator.read(cx), &error)),
                    cx,
                );
                None
            }
        };
        match manifest {
            Some(manifest) => self.show_manifest(
                manifest,
                self.preview_task_request(&built, capture, cx),
                source,
                window,
                cx,
            ),
            None => self.submit_requests(
                built,
                CaptureLookup::Preview(source.transaction_id),
                subfolder,
                window,
                cx,
            ),
        }
    }

    fn show_manifest(
        &mut self,
        manifest: ResolvePreviewResponse,
        request: CreateTaskRequest,
        source: PreviewSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let weak = cx.entity().downgrade();
        let context = request.clone();
        let source = Rc::new(source);
        let back_source = source.clone();
        let submit = Rc::new(move |group, window: &mut Window, cx: &mut App| {
            let Ok(()) = weak.update(cx, |this, cx| {
                this.submit_group(group, context.clone(), source.clone(), window, cx);
            }) else {
                // 表单释放后不提交。
                return;
            };
        });
        let weak = cx.entity().downgrade();
        let back = Rc::new(
            move |unconfirmed: bool, window: &mut Window, cx: &mut App| {
                let Ok(()) = weak.update(cx, |this, cx| {
                    if unconfirmed {
                        this.leave_submitted_manifest(&back_source, window, cx);
                    } else {
                        this.manifest = None;
                        cx.notify();
                    }
                }) else {
                    return;
                };
            },
        );
        self.manifest = Some(cx.new(|cx| {
            ManifestView::new(
                self.translator.clone(),
                manifest,
                request.clone(),
                self.context.queues.clone(),
                self.context
                    .category_route
                    .clone()
                    .filter(|_| self.routes_by_category(cx) && !self.is_remote()),
                self.context.save_dir.clone(),
                submit,
                back,
                window,
                cx,
            )
        }));
        cx.notify();
    }

    fn submit_group(
        &mut self,
        request: CreateGroupRequest,
        context: CreateTaskRequest,
        source: Rc<PreviewSource>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.manifest.is_none() {
            return;
        }
        if source.transaction_id.as_ref().is_some_and(|id| {
            !self
                .captures
                .iter()
                .any(|capture| &capture.transaction_id == id)
        }) {
            self.manifest = None;
            cx.notify();
            return;
        }
        self.record_save_dir_history(&request.save_dir, cx);
        let port = self.port.clone();
        let timer = cx.background_executor().clone();
        let submission = NewDownloadSubmission::Group {
            request: Box::new(request),
            context: Box::new(context),
            transaction_id: source.transaction_id.clone(),
            last_category_mode: crate::model::save_dir_category::category_mode_preference(
                &self.category_mode,
            ),
        };
        cx.spawn_in(window, async move |this, cx| {
            let report = run_submission(
                submission,
                move |command| port.execute(command),
                SubmissionHooks::new(move |delay| timer.timer(delay)),
            )
            .await;
            let Ok(()) = this.update_in(cx, |this, window, cx| {
                if report.outcome_unknown() {
                    if let Some(id) = &source.transaction_id {
                        this.captures
                            .retain(|capture| &capture.transaction_id != id);
                    }
                    if let Some(manifest) = &this.manifest {
                        manifest.update(cx, |view, cx| view.mark_submission_unconfirmed(cx));
                    }
                    return;
                }
                if report.failed() {
                    if let Some(manifest) = &this.manifest {
                        manifest.update(cx, |view, cx| view.set_submitting(false, cx));
                    }
                    window.push_notification(
                        toast::error(report.notice(this.translator.read(cx)).message),
                        cx,
                    );
                } else {
                    if let Some(id) = &source.transaction_id {
                        this.captures
                            .retain(|capture| &capture.transaction_id != id);
                    }
                    this.leave_submitted_manifest(&source, window, cx);
                }
            }) else {
                // agent 已接管建组；关窗不重复提交，也不恢复已成功消费的捕获。
                return;
            };
        })
        .detach();
    }

    fn leave_submitted_manifest(
        &mut self,
        source: &PreviewSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The editor has been hidden since preview started. Only external appends can
        // follow the submitted text; never expose that original text as a fresh draft.
        let text = self.urls.read(cx).value();
        let remaining = text[source.text_len..].trim_start_matches('\n');
        // Older captures belong to the previous editor, including rows removed
        // by the user. Keep them only for cleanup on close, not URL matching.
        self.discarded_captures
            .extend(self.captures.extract_if(.., |capture| {
                source.capture_ids.contains(&capture.transaction_id)
            }));
        self.capture_names
            .retain(|id, _| !source.capture_ids.contains(id));
        if remaining.is_empty() && self.captures.is_empty() {
            window.remove_window();
            return;
        }
        let offset = text.len() - remaining.len();
        self.capture_name_prefills.retain_mut(|range| {
            if range.start < offset {
                return false;
            }
            range.start -= offset;
            range.end -= offset;
            true
        });
        // A newly arrived capture can share the group source URL. Its row was
        // coalesced on append, so materialize it now that the old source is gone.
        let remaining = append_entries_tracking_prefills(
            remaining,
            self.captures
                .iter()
                .map(|capture| capture_entry(&capture.url, &capture.file_name)),
            &mut self.literal_urls,
            Some(&mut self.capture_name_prefills),
        );
        self.manifest = None;
        // Request-scoped overrides belong to the submitted source, not the new links.
        self.rename_edit = RenameEdit::Automatic(Default::default());
        self.use_subfolder = false;
        self.auth_autofill = Default::default();
        self.save_site_auth = false;
        self.referrer_filled = None;
        self.proxy_choice = super::ProxyChoice::FollowGlobal;
        self.ignore_tls_errors = false;
        self.hint_fill = Default::default();
        self.headers.clear();
        self.ua_preset = UA_PRESET_DEFAULT.to_owned();
        for input in [
            &self.rename,
            &self.http_user,
            &self.http_password,
            &self.referrer,
            &self.user_agent,
            &self.checksum,
        ] {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.cookie
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.urls.update(cx, |input, cx| {
            input.set_value(remaining, window, cx);
            input.focus(window, cx);
        });
        self.refresh_entries(window, cx);
    }

    pub(super) fn render_preview(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        v_flex()
            .size_full()
            .bg(theme.pane(Pane::Surface))
            .items_center()
            .justify_center()
            .gap(tokens.spacing.lg)
            .child(
                self.translator
                    .read(cx)
                    .text("manifestResolvingLabel")
                    .to_owned(),
            )
            .child(
                Button::new("manifest-resolving-cancel")
                    .outline()
                    .control(cx)
                    .label(
                        self.translator
                            .read(cx)
                            .text("manifestResolvingCancel")
                            .to_owned(),
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.preview_gate.cancel();
                        this.preview_request = None;
                        cx.notify();
                    })),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc, sync::Arc};

    use fluxdown_protocol::PendingCaptureDto;
    use fluxdown_ui_i18n::I18nCatalog;
    use gpui::{AppContext as _, TestApp};

    use super::{DownloadsCommand, DownloadsResult, NewDownloadSubmission, NewDownloadView};
    use crate::{
        controller::{DownloadsPort, PortFuture},
        model::new_download::{DraftOptions, UrlEntry, build_requests},
    };

    struct NoManifest;

    impl DownloadsPort for NoManifest {
        fn execute(&self, command: DownloadsCommand) -> PortFuture<DownloadsResult> {
            Box::pin(async move {
                if let DownloadsCommand::ResolvePreview { request, .. } = command {
                    Ok(DownloadsResult::Preview(Box::new(
                        fluxdown_protocol::ResolvePreviewResponse {
                            name: String::new(),
                            source_url: request.url,
                            error: String::new(),
                            plugin_id: String::new(),
                            items: Vec::new(),
                            archive_metadata: None,
                        },
                    )))
                } else {
                    Ok(DownloadsResult::Unit)
                }
            })
        }
    }

    #[test]
    fn preview_fallback_keeps_its_original_capture_binding() {
        const URL: &str = "https://example.test/resource";
        let capture = |id: &str, name: &str| PendingCaptureDto {
            transaction_id: id.into(),
            url: URL.into(),
            file_name: name.into(),
            created_at_unix_ms: 0,
            name_hints: None,
            file_size: 0,
            referrer: String::new(),
            save_dir: String::new(),
            save_dir_explicit: false,
            has_cookies: false,
            header_names: Vec::new(),
            suggested_target: None,
            routing_error: None,
            plain_get: false,
        };

        for (initial, original_survives) in [(Some("A"), true), (Some("A"), false), (None, false)] {
            let mut app = TestApp::new();
            let translator = app.update(|cx| {
                gpui_component::init(cx);
                fluxdown_ui_theme::init(cx);
                let catalog = I18nCatalog::load_embedded().expect("catalog");
                cx.new(|_| catalog.translator("en"))
            });
            let submitted = Rc::new(RefCell::new(None));
            let mut window = app.open_window(|window, cx| {
                NewDownloadView::new(
                    translator,
                    Default::default(),
                    Arc::new(NoManifest),
                    Rc::new({
                        let submitted = submitted.clone();
                        move |submission, _, _| *submitted.borrow_mut() = Some(submission)
                    }),
                    |_| None,
                    window,
                    cx,
                )
            });
            window.update(|view, window, cx| {
                view.captures
                    .extend(initial.map(|id| capture(id, "browser.zip")));
                let built = build_requests(
                    &[UrlEntry {
                        url: URL.into(),
                        file_name: "browser.zip".into(),
                        file_name_prefilled: true,
                        ..Default::default()
                    }],
                    &DraftOptions::default(),
                );
                let request = built.request_for(&built.items[0]);
                view.start_preview(built, request, None, window, cx);
                view.captures.clear();
                view.captures.push(capture("B", "different.zip"));
                if original_survives {
                    view.captures.push(capture("A", "browser.zip"));
                }
            });
            let submission = submitted.borrow_mut().take();
            if initial.is_some() && !original_survives {
                assert!(
                    submission.is_none(),
                    "a resolved capture must not be resubmitted"
                );
                continue;
            }
            let Some(NewDownloadSubmission::Tasks {
                items, captures, ..
            }) = submission
            else {
                panic!("empty preview must submit its draft");
            };
            if original_survives {
                assert!(items.is_empty());
                assert_eq!(captures.len(), 1);
                assert_eq!(captures[0].transaction_id, "A");
            } else {
                assert!(
                    captures.is_empty(),
                    "do not confirm the replacement capture"
                );
                assert_eq!(items.len(), 1);
                assert_eq!(items[0].file_name, "browser.zip");
            }
        }
    }
}
