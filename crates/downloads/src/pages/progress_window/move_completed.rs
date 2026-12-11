use std::sync::Arc;

use fluxdown_protocol::{
    AgentEvent, ApplicationErrorCode, DaemonEvent, EditTaskParams, RpcErrorData, ServiceEvent,
    TaskDto,
};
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

enum MoveOutcome {
    Moved(Box<TaskDto>),
    Deleted,
    RefreshFailed {
        error: MoveError,
        source: (String, String),
        previous: (String, String),
    },
}

impl ProgressWindowView {
    pub(super) fn render_move_button(&self, missing: bool, cx: &mut Context<Self>) -> Button {
        let moving = self.file_action == Some(FileAction::Move);
        Button::new("progress-move-to")
            .outline()
            .control(cx)
            .icon(FluxIcon::Folder)
            .label(self.t(cx, "btMoveStorage"))
            .busy(moving || self.move_busy_hold.is_held())
            .disabled(missing || (!moving && self.actions_blocked()))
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
                    Ok(None) => {} // Cancelled or no directory change.
                    Ok(Some(outcome)) => view.reconcile_committed_move(&task_id, outcome, cx),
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

    fn reconcile_committed_move(
        &mut self,
        task_id: &str,
        outcome: MoveOutcome,
        cx: &mut Context<Self>,
    ) {
        match outcome {
            MoveOutcome::Moved(task) => {
                self.unconfirmed_move_paths.remove(task_id);
                self.apply_event(
                    &ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::TaskChanged(*task))),
                    cx,
                );
            }
            MoveOutcome::Deleted => self.apply_event(
                &ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::TaskDeleted {
                    task_id: task_id.to_owned(),
                })),
                cx,
            ),
            MoveOutcome::RefreshFailed {
                error,
                source,
                previous,
            } => {
                // TaskChanged can confirm the path before the read fails.
                // Only quarantine a path we had before submitting the edit.
                if let Some(task) = self.controller.task_dto(task_id)
                    && ((task.save_dir == source.0 && task.file_name == source.1)
                        || (task.save_dir == previous.0 && task.file_name == previous.1))
                {
                    self.unconfirmed_move_paths.insert(
                        task_id.to_owned(),
                        (task.save_dir.clone(), task.file_name.clone()),
                    );
                    self.moved_task = Some(task_id.to_owned());
                    self.copied_task = None;
                    self.last_error = Some(match error {
                        MoveError::Rpc(error) => error_text(self.translator.read(cx), &error).into(),
                        MoveError::Message(key) => self.t(cx, key),
                    });
                    return;
                }
            }
        }
        if self.move_target_is_current(task_id) {
            self.moved_task = Some(task_id.to_owned());
            self.copied_task = None;
            self.last_error = None;
        }
    }
}

async fn move_storage(
    view: &WeakEntity<ProgressWindowView>,
    cx: &mut AsyncApp,
    port: &dyn DownloadsPort,
    task_id: &str,
) -> Result<Option<MoveOutcome>, MoveError> {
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
        return Ok(None);
    };
    let Some(paths) = picker
        .await
        .map_err(|_| MoveError::Message("filePickerErrorNative"))?
        .map_err(|_| MoveError::Message("filePickerErrorNative"))?
    else {
        return Ok(None);
    };
    let Some(save_dir) = paths
        .into_iter()
        .next()
        .and_then(|path| path.into_os_string().into_string().ok())
    else {
        return Err(MoveError::Message("progressWindowMoveUnsupportedPath"));
    };
    if save_dir == snapshot.save_dir {
        return Ok(None);
    }
    // EditTask trims its path; never move to a different directory than the picker returned.
    if save_dir.is_empty() || save_dir.trim() != save_dir {
        return Err(MoveError::Message("progressWindowMoveUnsupportedPath"));
    }
    let Ok(Some(previous)) = view.update(cx, |view, _| {
        view.move_target_is_current(task_id)
            .then(|| view.controller.task_dto(task_id))
            .flatten()
            .map(|task| (task.save_dir.clone(), task.file_name.clone()))
    }) else {
        return Ok(None);
    };
    let source = (snapshot.save_dir, snapshot.file_name);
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
        DownloadsResult::Unit => {
            Ok(Some(read_committed_task(port, task_id, source, previous).await))
        }
        _ => Err(MoveError::Message("taskEditUnexpectedResult")),
    }
}

async fn read_committed_task(
    port: &dyn DownloadsPort,
    task_id: &str,
    source: (String, String),
    previous: (String, String),
) -> MoveOutcome {
    let error = match port
        .execute(DownloadsCommand::ReadPersistedTask {
            task_id: task_id.to_owned(),
        })
        .await
    {
        Ok(DownloadsResult::PersistedTask(task))
            if task.task_id == task_id && (task.save_dir != source.0 || task.file_name != source.1) =>
        {
            return MoveOutcome::Moved(task);
        }
        // An older host may ignore `persisted` and return the old live row.
        Ok(_) => MoveError::Message("taskEditUnexpectedResult"),
        Err(error) if error.code == ApplicationErrorCode::NotFound => return MoveOutcome::Deleted,
        Err(error) => MoveError::Rpc(error),
    };
    MoveOutcome::RefreshFailed {
        error,
        source,
        previous,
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
    use crate::{controller::PortFuture, pages::progress_window::ExternalDragPayload};

    const TASK_ID: &str = "report";
    const SOURCE: &str = "/Downloads";
    const PROJECT: &str = "/Projects/共同 资料/2026 📄";
    const SUPERSEDED: &str = "/Other";

    #[derive(Default)]
    struct Port {
        calls: Mutex<Vec<DownloadsCommand>>,
        storage_allowed: bool,
        conflict: bool,
        committed_dir: Option<&'static str>,
        read_release: Mutex<Option<futures_channel::oneshot::Receiver<()>>>,
    }

    impl DownloadsPort for Port {
        fn execute(&self, command: DownloadsCommand) -> PortFuture<DownloadsResult> {
            let result = match &command {
                DownloadsCommand::TaskEditInfo { task_id } => {
                    Ok(DownloadsResult::TaskEditInfo(Box::new(TaskEditSnapshot {
                        task_id: task_id.clone(),
                        url: "https://example.com/notice.pdf".to_owned(),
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
                DownloadsCommand::ReadPersistedTask { .. } => self
                    .committed_dir
                    .map(|dir| DownloadsResult::PersistedTask(Box::new(task(dir))))
                    .ok_or_else(|| RpcErrorData::new(ApplicationErrorCode::Unavailable, false)),
                _ => Ok(DownloadsResult::Unit),
            };
            let read_release = if matches!(&command, DownloadsCommand::ReadPersistedTask { .. }) {
                self.read_release.lock().expect("read release").take()
            } else {
                None
            };
            self.calls.lock().expect("port calls").push(command);
            Box::pin(async move {
                if let Some(release) = read_release {
                    release.await.expect("read released");
                }
                result
            })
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
            committed_dir: Some(SUPERSEDED),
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
                DownloadsCommand::ReadPersistedTask { task_id: refreshed },
            ] = calls.as_slice()
            else {
                panic!("expected the move to read the committed task");
            };
            assert_eq!(task_id, TASK_ID);
            assert_eq!(refreshed, TASK_ID);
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
                // No table event arrived; the read sees a later move than the requested path.
                assert_eq!(view.row().expect("completed row").save_dir, SUPERSEDED);
                assert_eq!(view.moved_task.as_deref(), Some(TASK_ID));
                assert!(!view.actions_blocked());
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
    async fn completed_move_read_failure_unlocks_actions_without_dragging_old_path(
        cx: &mut TestAppContext,
    ) {
        let port = Arc::new(Port {
            storage_allowed: true,
            ..Port::default()
        });
        let view = window_view(cx, Arc::clone(&port));
        begin_move(cx, &view);
        choose_project(cx);

        cx.update(|cx| {
            view.update(cx, |view, cx| {
                assert!(!view.actions_blocked());
                let existing = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
                assert!(view.resolve_drag_payload(&existing, true, cx).is_none());
                view.apply_event(
                    &ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::TaskChanged(task(
                        PROJECT,
                    )))),
                    cx,
                );
                assert!(view.resolve_drag_payload(&existing, false, cx).is_some());
                view.reveal(TASK_ID.to_owned(), cx);
            });
        });
        assert!(matches!(
            port.calls.lock().expect("port calls").last(),
            Some(DownloadsCommand::RevealTask { task_id }) if task_id == TASK_ID
        ));
    }

    #[gpui::test]
    async fn completed_move_keeps_drag_when_event_precedes_failed_read(cx: &mut TestAppContext) {
        let (finish_read, read_release) = futures_channel::oneshot::channel();
        let port = Arc::new(Port {
            storage_allowed: true,
            read_release: Mutex::new(Some(read_release)),
            ..Port::default()
        });
        let view = window_view(cx, port);
        begin_move(cx, &view);
        choose_project(cx);
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                assert!(view.actions_blocked());
                view.apply_event(
                    &ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::TaskChanged(task(PROJECT)))),
                    cx,
                );
            });
        });
        finish_read.send(()).expect("read still pending");
        cx.run_until_parked();
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                assert_eq!(view.row().expect("completed row").save_dir, PROJECT);
                let existing = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
                assert!(view.resolve_drag_payload(&existing, false, cx).is_some());
                assert!(view.last_error.is_none());
            });
        });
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
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.move_to(cx);
                view.reveal(TASK_ID.to_owned(), cx);
                view.copy_to_clipboard(TASK_ID.to_owned(), cx);
                assert!(view.resolve_drag_payload(&path, true, cx).is_none());
                assert!(view.tracked_drag_path.is_none());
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
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                let ExternalDragPayload::Files(paths) = view
                    .resolve_drag_payload(&path, false, cx)
                    .expect("drag is restored after cancelling the move");
                assert_eq!(paths.entries(), &[(path, false)]);
            });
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
