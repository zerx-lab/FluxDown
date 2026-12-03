use std::sync::Arc;

use fluxdown_protocol::{ApplicationErrorCode, EditTaskParams, RpcErrorData};
use fluxdown_ui_components::{BusyExt as _, ControlExt as _, FluxIcon};
use gpui::{AsyncApp, Context, PathPromptOptions, WeakEntity};
use gpui_component::{Disableable as _, button::Button};

use super::{FileAction, ProgressWindowView};
use crate::{
    controller::{DownloadsCommand, DownloadsPort, DownloadsResult},
    model::TaskState,
    strings::error_text,
};

enum MoveError {
    Rpc(RpcErrorData),
    Message(&'static str),
}

impl ProgressWindowView {
    pub(super) fn render_move_button(&self, missing: bool, cx: &mut Context<Self>) -> Button {
        Button::new("progress-move-to")
            .outline()
            .control(cx)
            .icon(FluxIcon::Folder)
            .label(self.t(cx, "btMoveStorage"))
            .busy(self.file_action == Some(FileAction::Move) || self.move_busy_hold.is_held())
            .disabled(
                missing || (self.file_action != Some(FileAction::Move) && self.actions_blocked()),
            )
            .on_click(cx.listener(|this, _, _, cx| this.move_to(cx)))
    }

    fn move_target_is_current(&self, task_id: &str) -> bool {
        !self.closed
            && self.task_id == task_id
            && self
                .row()
                .is_some_and(|row| row.state == TaskState::Completed && !row.file_missing)
    }

    fn move_to(&mut self, cx: &mut Context<Self>) {
        if self.actions_blocked() || !self.move_target_is_current(&self.task_id) {
            return;
        }
        let task_id = self.task_id.clone();
        let port = Arc::clone(&self.port);
        self.file_action = Some(FileAction::Move);
        self.move_busy_hold.start(cx);
        cx.spawn(async move |this, cx| {
            let result = move_storage(&this, cx, port.as_ref(), &task_id).await;
            let Ok(()) = this.update(cx, |view, cx| {
                view.file_action = None;
                cx.notify();
                if view.closed || view.task_id != task_id {
                    return;
                }
                match result {
                    Ok(false) => {} // Cancelled or no directory change.
                    Ok(true) => {
                        // The normal task update projects the committed path. Shell actions resolve by ID.
                        view.moved_task = Some(task_id);
                        view.copied_task = None;
                        view.last_error = None;
                    }
                    Err(error) => {
                        view.moved_task = None;
                        view.last_error = Some(match error {
                            MoveError::Rpc(error)
                                if error.code == ApplicationErrorCode::Conflict
                                    && error.reason.is_none() =>
                            {
                                view.t(cx, "progressWindowMoveConflict")
                            }
                            MoveError::Rpc(error) => {
                                let translator = view.translator.read(cx);
                                translator
                                    .text_with(
                                        "taskEditSaveFailed",
                                        &[("error", &error_text(translator, &error))],
                                    )
                                    .into()
                            }
                            MoveError::Message(key) => view.t(cx, key),
                        });
                    }
                }
            }) else {
                // The window was released while the move was pending.
                return;
            };
        })
        .detach();
    }
}

async fn move_storage(
    view: &WeakEntity<ProgressWindowView>,
    cx: &mut AsyncApp,
    port: &dyn DownloadsPort,
    task_id: &str,
) -> Result<bool, MoveError> {
    let DownloadsResult::TaskEditInfo(snapshot) = port
        .execute(DownloadsCommand::TaskEditInfo {
            task_id: task_id.to_owned(),
        })
        .await
        .map_err(MoveError::Rpc)?
    else {
        return Err(MoveError::Message("taskEditUnexpectedResult"));
    };
    if snapshot.task_id != task_id {
        return Err(MoveError::Message("taskEditUnexpectedResult"));
    }
    if !snapshot.capabilities.storage {
        return Err(MoveError::Message("taskEditUnsupported"));
    }
    let Ok(Some(picker)) = view.update(cx, |view, cx| {
        view.move_target_is_current(task_id).then(|| {
            cx.prompt_for_paths(PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: Some(view.t(cx, "taskEditSelectDirectory")),
            })
        })
    }) else {
        return Ok(false);
    };
    let Some(paths) = picker
        .await
        .map_err(|_| MoveError::Message("filePickerErrorNative"))?
        .map_err(|_| MoveError::Message("filePickerErrorNative"))?
    else {
        return Ok(false);
    };
    let Some(save_dir) = paths
        .into_iter()
        .next()
        .and_then(|path| path.into_os_string().into_string().ok())
    else {
        return Err(MoveError::Message("progressWindowMoveUnsupportedPath"));
    };
    if save_dir == snapshot.save_dir {
        return Ok(false);
    }
    // EditTask trims its path; never move to a different directory than the picker returned.
    if save_dir.is_empty() || save_dir.trim() != save_dir {
        return Err(MoveError::Message("progressWindowMoveUnsupportedPath"));
    }
    let Ok(true) = view.update(cx, |view, _| view.move_target_is_current(task_id)) else {
        return Ok(false);
    };
    match port
        .execute(DownloadsCommand::EditTask(Box::new(EditTaskParams {
            task_id: snapshot.task_id,
            expected_revision: snapshot.revision,
            save_dir: Some(save_dir),
            ..EditTaskParams::default()
        })))
        .await
        .map_err(MoveError::Rpc)?
    {
        DownloadsResult::Unit => Ok(true),
        _ => Err(MoveError::Message("taskEditUnexpectedResult")),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        path::PathBuf,
        sync::{Arc, Mutex},
    };

    use fluxdown_protocol::{
        AgentEvent, ApplicationErrorCode, DaemonEvent, RpcErrorData, ServiceEvent, TaskDto,
        TaskEditCapabilities, TaskEditSnapshot, WsServerMsg,
    };
    use fluxdown_ui_i18n::I18nCatalog;
    use gpui::{AppContext as _, Entity, TestAppContext};
    use serde_json::json;

    use super::{DownloadsCommand, DownloadsPort, DownloadsResult, ProgressWindowView};
    use crate::controller::PortFuture;

    const TASK_ID: &str = "report";
    const SOURCE: &str = "/Downloads";
    const PROJECT: &str = "/Projects/共同 资料/2026 📄";

    #[derive(Default)]
    struct Port {
        calls: Mutex<Vec<DownloadsCommand>>,
        storage_allowed: bool,
        conflict: bool,
    }

    impl DownloadsPort for Port {
        fn execute(&self, command: DownloadsCommand) -> PortFuture<DownloadsResult> {
            let result = match &command {
                DownloadsCommand::TaskEditInfo { task_id } => {
                    Ok(DownloadsResult::TaskEditInfo(Box::new(TaskEditSnapshot {
                        task_id: task_id.clone(),
                        url: "https://example.com/notice.pdf".to_owned(),
                        browser_source: None,
                        revision: "snapshot-revision".to_owned(),
                        save_dir: SOURCE.to_owned(),
                        file_name: "notice.pdf".to_owned(),
                        proxy_url: String::new(),
                        segments: 8,
                        properties: Default::default(),
                        headers: Default::default(),
                        cookies_configured: true,
                        capabilities: TaskEditCapabilities {
                            storage: self.storage_allowed,
                            ..Default::default()
                        },
                    })))
                }
                DownloadsCommand::EditTask(_) if self.conflict => {
                    Err(RpcErrorData::new(ApplicationErrorCode::Conflict, false))
                }
                _ => Ok(DownloadsResult::Unit),
            };
            self.calls.lock().expect("port calls").push(command);
            Box::pin(async move { result })
        }
    }

    fn task(save_dir: &str) -> TaskDto {
        serde_json::from_value(json!({
            "taskId": TASK_ID, "url": "https://example.com/notice.pdf", "fileName": "notice.pdf",
            "saveDir": save_dir, "status": 3, "downloadedBytes": 1, "totalBytes": 1,
            "errorMessage": "", "createdAt": "1", "proxyUrl": "", "queueId": "main", "checksum": ""
        }))
        .expect("task")
    }

    fn window_view(cx: &TestAppContext, port: Arc<Port>) -> Entity<ProgressWindowView> {
        cx.update(|cx| {
            let catalog = I18nCatalog::load_embedded().expect("catalog");
            let translator = cx.new(|_| catalog.translator("en"));
            let view = cx
                .new(|cx| ProgressWindowView::new(translator, TASK_ID.to_owned(), port, true, cx));
            view.update(cx, |view, cx| {
                view.apply_event(
                    &ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::Engine(
                        WsServerMsg::TasksSnapshot {
                            tasks: vec![task(SOURCE)],
                        },
                    ))),
                    cx,
                );
                view.append_completed(vec![TASK_ID.to_owned()], 1, cx);
            });
            view
        })
    }

    fn begin_move(cx: &TestAppContext, view: &Entity<ProgressWindowView>) {
        cx.update(|cx| view.update(cx, |view, cx| view.move_to(cx)));
        cx.run_until_parked();
    }

    fn choose_project(cx: &TestAppContext) {
        cx.simulate_path_prompt_response(|options| {
            assert!(options.directories && !options.files && !options.multiple);
            Some(vec![PathBuf::from(PROJECT)])
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn completed_move_only_edits_storage_and_keeps_window_open(cx: &mut TestAppContext) {
        let port = Arc::new(Port {
            storage_allowed: true,
            ..Port::default()
        });
        let view = window_view(cx, Arc::clone(&port));
        begin_move(cx, &view);
        choose_project(cx);
        {
            let calls = port.calls.lock().expect("port calls");
            let [
                DownloadsCommand::TaskEditInfo { task_id },
                DownloadsCommand::EditTask(edit),
            ] = calls.as_slice()
            else {
                panic!("expected one edit following the snapshot read");
            };
            assert_eq!(task_id, TASK_ID);
            let mut sent = serde_json::to_value(edit).expect("edit");
            sent.as_object_mut()
                .expect("edit fields")
                .retain(|_, value| !value.is_null());
            assert_eq!(
                sent,
                json!({
                    "taskId": TASK_ID, "expectedRevision": "snapshot-revision", "saveDir": PROJECT,
                }),
            );
        }
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                assert_eq!(view.row().expect("completed row").save_dir, SOURCE);
                view.apply_event(
                    &ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::TaskChanged(task(
                        PROJECT,
                    )))),
                    cx,
                );
                assert_eq!(view.row().expect("completed row").save_dir, PROJECT);
                assert!(view.contains_completed(TASK_ID) && !view.closed);
                view.open_file(TASK_ID.to_owned(), cx);
            });
        });
        assert!(matches!(
            port.calls.lock().expect("port calls").last(),
            Some(DownloadsCommand::OpenTask { task_id }) if task_id == TASK_ID
        ));
    }

    #[gpui::test]
    async fn completed_move_cancel_blocks_competing_actions_without_editing(
        cx: &mut TestAppContext,
    ) {
        let port = Arc::new(Port {
            storage_allowed: true,
            ..Port::default()
        });
        let view = window_view(cx, Arc::clone(&port));
        cx.update(|cx| {
            view.update(cx, |view, _| {
                view.last_error = Some("Previous failure".into());
            });
        });
        begin_move(cx, &view);
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.move_to(cx);
                view.reveal(TASK_ID.to_owned(), cx);
                view.copy_to_clipboard(TASK_ID.to_owned(), cx);
            });
        });
        cx.simulate_path_prompt_response(|_| None);
        cx.run_until_parked();
        assert!(matches!(
            port.calls.lock().expect("port calls").as_slice(),
            [DownloadsCommand::TaskEditInfo { task_id }] if task_id == TASK_ID
        ));
        cx.read(|cx| {
            let view = view.read(cx);
            assert!(!view.actions_blocked());
            assert_eq!(view.last_error.as_deref(), Some("Previous failure"));
            assert_eq!(view.row().expect("completed row").save_dir, SOURCE);
        });
    }

    #[gpui::test]
    async fn completed_move_conflict_preserves_the_original_location(cx: &mut TestAppContext) {
        let port = Arc::new(Port {
            storage_allowed: true,
            conflict: true,
            ..Port::default()
        });
        let view = window_view(cx, port);
        begin_move(cx, &view);
        choose_project(cx);
        cx.read(|cx| {
            let view = view.read(cx);
            assert_eq!(view.row().expect("completed row").save_dir, SOURCE);
            assert_eq!(
                view.last_error,
                Some(view.t(cx, "progressWindowMoveConflict"))
            );
            assert!(view.moved_task.is_none());
            assert!(!view.actions_blocked());
        });
    }

    #[gpui::test]
    async fn completed_move_requires_storage_permission_before_prompting(cx: &mut TestAppContext) {
        let port = Arc::new(Port::default());
        let view = window_view(cx, Arc::clone(&port));
        begin_move(cx, &view);
        assert!(!cx.did_prompt_for_paths());
        assert!(matches!(
            port.calls.lock().expect("port calls").as_slice(),
            [DownloadsCommand::TaskEditInfo { task_id }] if task_id == TASK_ID
        ));
        cx.read(|cx| {
            let view = view.read(cx);
            assert_eq!(view.last_error, Some(view.t(cx, "taskEditUnsupported")));
            assert!(!view.actions_blocked());
        });
    }

    #[gpui::test]
    async fn completed_move_never_submits_a_trimmed_picker_path(cx: &mut TestAppContext) {
        let port = Arc::new(Port {
            storage_allowed: true,
            ..Port::default()
        });
        let view = window_view(cx, Arc::clone(&port));
        begin_move(cx, &view);
        cx.simulate_path_prompt_response(|_| Some(vec![PathBuf::from("/Projects/trailing ")]));
        cx.run_until_parked();
        assert!(matches!(
            port.calls.lock().expect("port calls").as_slice(),
            [DownloadsCommand::TaskEditInfo { .. }]
        ));
        cx.read(|cx| {
            let view = view.read(cx);
            assert_eq!(
                view.last_error,
                Some(view.t(cx, "progressWindowMoveUnsupportedPath")),
            );
        });
    }
}
