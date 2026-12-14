use std::sync::Arc;

use fluxdown_protocol::{
    AgentEvent, ApplicationErrorCode, DaemonEvent, DaemonSnapshot, EditTaskParams, ErrorReason,
    RpcErrorData, ServiceEvent, TaskDto, WsServerMsg,
};
use fluxdown_ui_components::{BusyExt as _, ControlExt as _, FluxIcon};
use gpui::{AsyncApp, Context, PathPromptOptions, SharedString, WeakEntity};
use gpui_component::{Disableable as _, button::Button};

use super::{FileAction, ProgressWindowView};
use crate::{
    controller::{DownloadsCommand, DownloadsPort, DownloadsResult},
    model::TaskState,
    strings::error_text,
    submission::is_uncertain,
};

enum MoveError {
    Rpc(RpcErrorData),
    Message(&'static str),
}

enum MoveOutcome {
    Acknowledged(Result<Option<Box<TaskDto>>, MoveError>),
    Indeterminate(MoveError),
}

pub(super) struct MoveSource {
    submitted: (String, String),
    displayed: (String, String),
}

impl MoveSource {
    fn matches_submitted(&self, task: &TaskDto) -> bool {
        task.save_dir == self.submitted.0 && task.file_name == self.submitted.1
    }

    pub(super) fn matches(&self, task: &TaskDto) -> bool {
        self.matches_submitted(task)
            || (task.save_dir == self.displayed.0 && task.file_name == self.displayed.1)
    }
}

#[derive(PartialEq, Eq)]
enum MoveRead {
    NotStarted,
    InFlight,
    Superseded,
}

pub(super) struct PendingMove {
    task_id: String,
    source: MoveSource,
    read: MoveRead,
    location_resolved: bool,
    file_missing: Option<bool>,
}

impl PendingMove {
    fn observe_task(&mut self, task: Option<&TaskDto>) {
        // A task fact received while the read is in flight wins over the reply.
        // An explicit deletion also rules out resurrecting the task with a later read.
        if self.read == MoveRead::InFlight || task.is_none() {
            self.read = MoveRead::Superseded;
        }
        self.location_resolved |= task.is_none_or(|task| !self.source.matches(task));
    }

    pub(super) fn observe_snapshot(&mut self, snapshot: &DaemonSnapshot) {
        if snapshot.task_total.is_none() {
            let task = snapshot.task(&self.task_id);
            self.observe_task(task);
        }
    }

    pub(super) fn observe_event(&mut self, event: &ServiceEvent) {
        let ServiceEvent::Agent(event) = event else {
            return;
        };
        match event {
            AgentEvent::DaemonSnapshotReplaced(snapshot)
            | AgentEvent::Daemon(DaemonEvent::SnapshotReplaced(snapshot)) => {
                self.observe_snapshot(snapshot);
            }
            AgentEvent::Daemon(DaemonEvent::TaskChanged(task)) if task.task_id == self.task_id => {
                self.observe_task(Some(task));
            }
            AgentEvent::Daemon(DaemonEvent::TasksChanged(tasks)) => {
                if let Some(task) = tasks.iter().find(|task| task.task_id == self.task_id) {
                    self.observe_task(Some(task));
                }
            }
            AgentEvent::Daemon(DaemonEvent::TaskDeleted { task_id })
                if *task_id == self.task_id =>
            {
                self.observe_task(None);
            }
            AgentEvent::Daemon(DaemonEvent::TasksDeleted { task_ids })
                if task_ids.contains(&self.task_id) =>
            {
                self.observe_task(None);
            }
            AgentEvent::Daemon(DaemonEvent::Engine(WsServerMsg::TaskProgress {
                task_id,
                status: 4,
                error_message,
                ..
            })) if *task_id == self.task_id && error_message == "deleted" => {
                self.observe_task(None);
            }
            AgentEvent::Daemon(DaemonEvent::Engine(WsServerMsg::FileMissingChanged {
                updates,
            })) if self.read == MoveRead::InFlight => {
                if let Some(update) = updates
                    .iter()
                    .rfind(|update| update.task_id == self.task_id)
                {
                    self.file_missing = Some(update.missing);
                }
            }
            AgentEvent::Daemon(DaemonEvent::Engine(WsServerMsg::TasksSnapshot { tasks })) => {
                let task = tasks.iter().find(|task| task.task_id == self.task_id);
                self.observe_task(task);
            }
            _ => {}
        }
    }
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
                let pending = view.pending_move.take();
                cx.notify();
                if view.closed {
                    return;
                }
                match (result, pending) {
                    (Ok(Some(outcome)), Some(pending)) => {
                        view.reconcile_move(pending, outcome, cx);
                    }
                    (Err(error), _) if view.task_id == task_id => view.show_move_error(error, cx),
                    _ => {}
                }
            }) else {
                // The window was released while the move was pending.
                return;
            };
        })
        .detach();
    }

    fn show_move_error(&mut self, error: MoveError, cx: &Context<Self>) {
        self.moved_task = None;
        self.last_error = Some(match error {
            MoveError::Rpc(error) if error.code == ApplicationErrorCode::Conflict => {
                match error.reason {
                    Some(ErrorReason::TaskStateConflict) => {
                        self.t(cx, "progressWindowMoveStateConflict")
                    }
                    None => self.t(cx, "progressWindowMoveConflict"),
                    _ => self.move_rpc_error(&error, cx),
                }
            }
            MoveError::Rpc(error) => self.move_rpc_error(&error, cx),
            MoveError::Message(key) => self.t(cx, key),
        });
    }

    fn move_rpc_error(&self, error: &RpcErrorData, cx: &Context<Self>) -> SharedString {
        let translator = self.translator.read(cx);
        translator
            .text_with(
                "taskEditSaveFailed",
                &[("error", &error_text(translator, error))],
            )
            .into()
    }

    fn reconcile_move(
        &mut self,
        pending: PendingMove,
        outcome: MoveOutcome,
        cx: &mut Context<Self>,
    ) {
        let PendingMove {
            task_id,
            source,
            read,
            location_resolved,
            file_missing,
        } = pending;
        let error = match outcome {
            // An older host may ignore `persisted` and return the old live row.
            MoveOutcome::Acknowledged(Ok(Some(mut task)))
                if read != MoveRead::Superseded && !source.matches(&task) =>
            {
                if let Some(missing) = file_missing {
                    task.file_missing = missing;
                }
                self.unconfirmed_move_paths.remove(&task_id);
                self.apply_event(
                    &ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::TaskChanged(*task))),
                    cx,
                );
                None
            }
            MoveOutcome::Acknowledged(Ok(None)) if read != MoveRead::Superseded => {
                self.apply_event(
                    &ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::TaskDeleted {
                        task_id: task_id.clone(),
                    })),
                    cx,
                );
                None
            }
            MoveOutcome::Acknowledged(result) if !location_resolved => {
                self.unconfirmed_move_paths.insert(task_id.clone(), source);
                Some(match result {
                    Err(MoveError::Rpc(error)) => {
                        error_text(self.translator.read(cx), &error).into()
                    }
                    Err(MoveError::Message(key)) => self.t(cx, key),
                    Ok(_) => self.t(cx, "taskEditUnexpectedResult"),
                })
            }
            MoveOutcome::Acknowledged(_) => None,
            MoveOutcome::Indeterminate(error) => {
                if !location_resolved {
                    self.unconfirmed_move_paths.insert(task_id.clone(), source);
                }
                if self.task_id == task_id {
                    self.show_move_error(error, cx);
                }
                return;
            }
        };
        if self.move_target_is_current(&task_id) {
            self.moved_task = Some(task_id);
            self.copied_task = None;
            self.last_error = error;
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
    let submitted = (snapshot.save_dir, snapshot.file_name);
    let Ok(Some(())) = view.update(cx, |view, _| {
        if !view.move_target_is_current(task_id) {
            return None;
        }
        let task = view.controller.task_dto(task_id)?;
        view.pending_move = Some(PendingMove {
            task_id: task_id.to_owned(),
            source: MoveSource {
                submitted,
                displayed: (task.save_dir.clone(), task.file_name.clone()),
            },
            read: MoveRead::NotStarted,
            location_resolved: false,
            file_missing: None,
        });
        Some(())
    }) else {
        return Ok(None);
    };
    match port
        .execute(DownloadsCommand::EditTask(Box::new(EditTaskParams {
            task_id: snapshot.task_id,
            expected_revision: snapshot.revision,
            save_dir: Some(save_dir),
            ..EditTaskParams::default()
        })))
        .await
    {
        Ok(DownloadsResult::Unit) => {
            let Ok(true) = view.update(cx, |view, _| {
                if view.closed {
                    return false;
                }
                let Some(pending) = view.pending_move.as_mut() else {
                    return false;
                };
                if pending.read == MoveRead::Superseded {
                    return false;
                }
                pending.read = MoveRead::InFlight;
                true
            }) else {
                return Ok(None);
            };
            Ok(Some(MoveOutcome::Acknowledged(
                read_committed_task(port, task_id).await,
            )))
        }
        // Only a typed pre-dispatch rejection proves that an unavailable
        // transport did not run the edit. A lost reply still guards drag.
        Err(error)
            if is_uncertain(&error)
                && error.reason != Some(ErrorReason::RpcRequestNotSubmitted) =>
        {
            Ok(Some(MoveOutcome::Indeterminate(MoveError::Rpc(error))))
        }
        Err(error) => Err(MoveError::Rpc(error)),
        Ok(_) => Ok(Some(MoveOutcome::Indeterminate(MoveError::Message(
            "taskEditUnexpectedResult",
        )))),
    }
}

async fn read_committed_task(
    port: &dyn DownloadsPort,
    task_id: &str,
) -> Result<Option<Box<TaskDto>>, MoveError> {
    match port
        .execute(DownloadsCommand::ReadPersistedTask {
            task_id: task_id.to_owned(),
        })
        .await
    {
        Ok(DownloadsResult::PersistedTask(task)) if task.task_id == task_id => Ok(Some(task)),
        Ok(_) => Err(MoveError::Message("taskEditUnexpectedResult")),
        Err(error) if error.code == ApplicationErrorCode::NotFound => Ok(None),
        Err(error) => Err(MoveError::Rpc(error)),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        path::PathBuf,
        sync::{Arc, Mutex},
    };

    use fluxdown_protocol::{
        AgentEvent, ApplicationErrorCode, DaemonEvent, ErrorReason, FileMissingUpdateDto,
        RpcErrorData, ServiceEvent, TaskDto, TaskEditCapabilities, TaskEditSnapshot, WsServerMsg,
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
        edit_error: Option<RpcErrorData>,
        committed_dir: Option<&'static str>,
        submitted_dir: Option<&'static str>,
        read_error: Option<ApplicationErrorCode>,
        read_release: Mutex<Option<futures_channel::oneshot::Receiver<()>>>,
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
                        save_dir: self.submitted_dir.unwrap_or(SOURCE).to_owned(),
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
                DownloadsCommand::EditTask(_) if self.edit_error.is_some() => {
                    Err(self.edit_error.clone().expect("edit error"))
                }
                DownloadsCommand::ReadPersistedTask { .. } => self
                    .committed_dir
                    .map(|dir| DownloadsResult::PersistedTask(Box::new(task(dir))))
                    .ok_or_else(|| {
                        RpcErrorData::new(
                            self.read_error.unwrap_or(ApplicationErrorCode::Unavailable),
                            false,
                        )
                    }),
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
    async fn completed_move_rejects_stale_displayed_source(cx: &mut TestAppContext) {
        let view = window_view(
            cx,
            Arc::new(Port {
                storage_allowed: true,
                submitted_dir: Some(SUPERSEDED),
                committed_dir: Some(SOURCE),
                ..Port::default()
            }),
        );
        begin_move(cx, &view);
        choose_project(cx);
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                assert!(!view.actions_blocked());
                let existing = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
                assert!(view.resolve_drag_payload(&existing, true, cx).is_none());
            });
        });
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
                    &ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::TaskChanged(task(
                        PROJECT,
                    )))),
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
    async fn completed_move_keeps_newer_location_when_persisted_read_is_stale(
        cx: &mut TestAppContext,
    ) {
        let (finish_read, read_release) = futures_channel::oneshot::channel();
        let view = window_view(
            cx,
            Arc::new(Port {
                storage_allowed: true,
                committed_dir: Some(PROJECT),
                read_release: Mutex::new(Some(read_release)),
                ..Port::default()
            }),
        );
        begin_move(cx, &view);
        choose_project(cx);
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.apply_event(
                    &ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::TaskChanged(task(
                        SUPERSEDED,
                    )))),
                    cx,
                );
            });
        });
        finish_read.send(()).expect("read still pending");
        cx.run_until_parked();
        cx.read(|cx| {
            let view = view.read(cx);
            assert_eq!(view.row().expect("completed row").save_dir, SUPERSEDED);
            assert!(view.last_error.is_none());
        });
    }

    #[gpui::test]
    async fn completed_move_merges_pathless_file_status_with_persisted_path(
        cx: &mut TestAppContext,
    ) {
        for missing in [false, true] {
            let (finish_read, read_release) = futures_channel::oneshot::channel();
            let view = window_view(
                cx,
                Arc::new(Port {
                    storage_allowed: true,
                    committed_dir: Some(PROJECT),
                    read_release: Mutex::new(Some(read_release)),
                    ..Port::default()
                }),
            );
            begin_move(cx, &view);
            choose_project(cx);
            cx.update(|cx| {
                view.update(cx, |view, cx| {
                    let event = WsServerMsg::FileMissingChanged {
                        updates: vec![FileMissingUpdateDto {
                            task_id: TASK_ID.into(),
                            missing,
                        }],
                    };
                    view.apply_event(
                        &ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::Engine(event))),
                        cx,
                    );
                });
            });
            finish_read.send(()).expect("read still pending");
            cx.run_until_parked();
            cx.read(|cx| {
                let view = view.read(cx);
                let row = view.row().expect("completed row");
                assert_eq!(row.save_dir, PROJECT);
                assert_eq!(row.file_missing, missing);
                assert!(view.last_error.is_none());
                assert!(!view.unconfirmed_move_paths.contains_key(TASK_ID));
            });
        }
    }

    #[gpui::test]
    async fn completed_move_ignores_not_found_read_after_newer_task_event(cx: &mut TestAppContext) {
        let (finish_read, read_release) = futures_channel::oneshot::channel();
        let view = window_view(
            cx,
            Arc::new(Port {
                storage_allowed: true,
                read_error: Some(ApplicationErrorCode::NotFound),
                read_release: Mutex::new(Some(read_release)),
                ..Port::default()
            }),
        );
        begin_move(cx, &view);
        choose_project(cx);
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.apply_event(
                    &ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::TaskChanged(task(
                        PROJECT,
                    )))),
                    cx,
                );
            });
        });
        finish_read.send(()).expect("read still pending");
        cx.run_until_parked();
        cx.read(|cx| {
            let view = view.read(cx);
            assert_eq!(view.row().expect("completed row").save_dir, PROJECT);
            assert!(!view.closed);
        });
    }

    #[gpui::test]
    async fn completed_move_does_not_resurrect_deleted_task_while_loading(cx: &mut TestAppContext) {
        let (finish_read, read_release) = futures_channel::oneshot::channel();
        let view = window_view(
            cx,
            Arc::new(Port {
                storage_allowed: true,
                committed_dir: Some(PROJECT),
                read_release: Mutex::new(Some(read_release)),
                ..Port::default()
            }),
        );
        begin_move(cx, &view);
        choose_project(cx);
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                for event in [
                    DaemonEvent::TablesReloading {
                        tasks: None,
                        queue: Some(1),
                    },
                    DaemonEvent::TaskDeleted {
                        task_id: TASK_ID.to_owned(),
                    },
                ] {
                    view.apply_event(&ServiceEvent::Agent(AgentEvent::Daemon(event)), cx);
                }
            });
        });
        finish_read.send(()).expect("read still pending");
        cx.run_until_parked();
        cx.read(|cx| assert!(view.read(cx).row().is_none()));
    }

    #[gpui::test]
    async fn completed_move_rejected_before_dispatch_allows_drag_after_reconnect(
        cx: &mut TestAppContext,
    ) {
        let view = window_view(
            cx,
            Arc::new(Port {
                storage_allowed: true,
                edit_error: Some(RpcErrorData::not_dispatched()),
                ..Port::default()
            }),
        );
        begin_move(cx, &view);
        choose_project(cx);
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.apply_event(
                    &ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::Engine(
                        WsServerMsg::TasksSnapshot {
                            tasks: vec![task(SOURCE)],
                        },
                    ))),
                    cx,
                );
                let existing = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
                assert_eq!(view.row().expect("completed row").save_dir, SOURCE);
                assert!(view.resolve_drag_payload(&existing, true, cx).is_some());
            });
        });
    }

    #[gpui::test]
    async fn completed_move_lost_reply_guards_drag_until_authoritative_path_change(
        cx: &mut TestAppContext,
    ) {
        let view = window_view(
            cx,
            Arc::new(Port {
                storage_allowed: true,
                edit_error: Some(RpcErrorData::new(ApplicationErrorCode::Unavailable, true)),
                ..Port::default()
            }),
        );
        begin_move(cx, &view);
        choose_project(cx);
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                let existing = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
                assert!(!view.actions_blocked());
                assert!(view.moved_task.is_none());
                assert!(view.resolve_drag_payload(&existing, true, cx).is_none());
                view.apply_event(
                    &ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::TaskChanged(task(
                        SOURCE,
                    )))),
                    cx,
                );
                assert!(view.resolve_drag_payload(&existing, true, cx).is_none());
                view.apply_event(
                    &ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::TaskChanged(task(
                        PROJECT,
                    )))),
                    cx,
                );
                assert_eq!(view.row().expect("completed row").save_dir, PROJECT);
                assert!(view.resolve_drag_payload(&existing, false, cx).is_some());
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
        for (reason, message) in [
            (None, "progressWindowMoveConflict"),
            (
                Some(ErrorReason::TaskStateConflict),
                "progressWindowMoveStateConflict",
            ),
        ] {
            let mut error = RpcErrorData::new(ApplicationErrorCode::Conflict, false);
            error.reason = reason;
            let view = window_view(
                cx,
                Arc::new(Port {
                    storage_allowed: true,
                    edit_error: Some(error),
                    ..Port::default()
                }),
            );
            begin_move(cx, &view);
            choose_project(cx);
            cx.update(|cx| {
                view.update(cx, |view, cx| {
                    assert_eq!(view.row().expect("completed row").save_dir, SOURCE);
                    assert_eq!(view.last_error, Some(view.t(cx, message)));
                    assert!(view.moved_task.is_none());
                    let existing = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
                    assert!(view.resolve_drag_payload(&existing, false, cx).is_some());
                });
            });
        }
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
