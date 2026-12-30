use std::sync::Arc;

use base64::Engine as _;
use fluxdown_protocol::{
    CreateTaskRequest, DaemonCreateTaskParams,
    daemon::{BrowserSource, TaskRestartFileOutcome},
    method,
};
use fluxdown_ui_downloads::{
    BrowserRecoverySource, DownloadsCommand, DownloadsPort, DownloadsResult, PortFuture,
};
use serde_json::{Value, json};

use crate::agent_client::AgentClient;

#[derive(Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RedownloadProjection {
    name_explicit: Option<bool>,
    browser_source: Option<BrowserSource>,
    #[serde(default)]
    hls_hint: bool,
}

impl RedownloadProjection {
    fn recreate(self, request: CreateTaskRequest) -> DaemonCreateTaskParams {
        DaemonCreateTaskParams {
            request,
            torrent_blob_id: None,
            unattended: false,
            fresh_download: true,
            hint_file_size: None,
            hls_hint: self.hls_hint,
            name_hint: None,
            // Older daemons only report browserSource; keep their prior behavior.
            name_is_hint: self.name_explicit == Some(false),
            browser_source: self.browser_source,
            category_route: None,
        }
    }
}

async fn load_redownload_projection(
    client: &AgentClient,
    task_id: &str,
) -> Result<RedownloadProjection, fluxdown_protocol::RpcErrorData> {
    client
        .call(
            method::DAEMON_TASK_EDIT_INFO,
            Some(json!({ "taskId": task_id, "browserSourceOnly": true })),
        )
        .await
}

pub struct AgentDownloadsPort {
    client: Arc<AgentClient>,
}

impl AgentDownloadsPort {
    #[must_use]
    pub fn new(client: Arc<AgentClient>) -> Self {
        Self { client }
    }
}

/// Shared by every window through AgentClient. Waiting submissions retain their
/// unsubmitted commands in run_submission, including after their window closes.
pub(crate) struct SubmissionGate {
    state: tokio::sync::watch::Sender<SubmissionState>,
    boundary: Arc<tokio::sync::Mutex<()>>,
    controls: std::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    pub(crate) interruption: tokio::sync::watch::Sender<Option<SubmissionInterruption>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SubmissionInterruption {
    pub(crate) url: Option<String>,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct SubmissionState {
    ready: bool,
    paused: bool,
    control_pending: bool,
    revision: u64,
    pause_generation: u64,
}

impl SubmissionState {
    /// 导入被「全部暂停」或结果不确定的提交挂起，直到「全部开始」成功才解除。
    pub(crate) fn suspended(self) -> bool {
        self.paused
    }
}

#[derive(Clone, Copy, Default)]
struct ControlRevision {
    sequence: u64,
    pause_generation: u64,
}

impl Default for SubmissionGate {
    fn default() -> Self {
        Self {
            state: tokio::sync::watch::channel(SubmissionState::default()).0,
            boundary: Arc::new(tokio::sync::Mutex::new(())),
            controls: std::sync::Mutex::new(None),
            interruption: tokio::sync::watch::channel(None).0,
        }
    }
}

impl SubmissionGate {
    fn control_turn(
        &self,
    ) -> (
        Option<tokio::sync::oneshot::Receiver<()>>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (done, next) = tokio::sync::oneshot::channel();
        let mut controls = match self.controls.lock() {
            Ok(controls) => controls,
            Err(error) => {
                log::error!("recovering poisoned submission control queue");
                error.into_inner()
            }
        };
        let previous = controls.replace(next);
        (previous, done)
    }

    pub(crate) fn set_ready(&self, ready: bool) {
        self.state.send_modify(|state| state.ready = ready);
    }

    /// 订阅闸门状态（主窗口据此让「全部开始」在导入挂起时保持可点）。
    pub(crate) fn subscribe(&self) -> tokio::sync::watch::Receiver<SubmissionState> {
        self.state.subscribe()
    }

    fn begin_control(&self, pause: bool) -> ControlRevision {
        let mut revision = ControlRevision::default();
        self.state.send_modify(|state| {
            // Resume only blocks admission temporarily; its failure must not
            // create a new persistent pause (including overlapping resumes).
            state.paused |= pause;
            if pause {
                state.pause_generation = state.pause_generation.wrapping_add(1);
            }
            state.control_pending = true;
            state.revision = state.revision.wrapping_add(1);
            revision = ControlRevision {
                sequence: state.revision,
                pause_generation: state.pause_generation,
            };
        });
        revision
    }

    fn pause(&self) -> ControlRevision {
        let revision = self.begin_control(true);
        self.complete_control(revision, false, false);
        revision
    }

    pub(crate) fn interrupt(&self, url: Option<String>) {
        self.pause();
        self.interruption
            .send_replace(Some(SubmissionInterruption { url }));
        log::warn!(
            "download import suspended after an uncertain result; the command will not be retried"
        );
    }

    #[cfg(test)]
    fn resume(&self, revision: ControlRevision) {
        self.complete_control(revision, true, true);
    }

    fn complete_control(&self, revision: ControlRevision, resume: bool, succeeded: bool) {
        self.state.send_modify(|state| {
            // A later Resume does not revoke an earlier successful Resume.
            // Only a newer Pause or uncertain submission creates a new intent.
            if resume && succeeded && state.pause_generation == revision.pause_generation {
                state.paused = false;
            }
            if state.revision == revision.sequence {
                state.control_pending = false;
            }
        });
    }

    pub(crate) async fn admit(
        &self,
    ) -> Result<tokio::sync::OwnedMutexGuard<()>, fluxdown_protocol::RpcErrorData> {
        let mut state = self.state.subscribe();
        loop {
            let current = *state.borrow_and_update();
            if current.ready && !current.paused && !current.control_pending {
                let guard = self.boundary.clone().lock_owned().await;
                let current = *state.borrow();
                if current.ready && !current.paused && !current.control_pending {
                    return Ok(guard);
                }
            }
            if state.changed().await.is_err() {
                log::error!("submission admission channel closed");
                return Err(fluxdown_protocol::RpcErrorData::new(
                    fluxdown_protocol::ApplicationErrorCode::Unavailable,
                    true,
                ));
            }
        }
    }
}

fn queue_fields(fields: &fluxdown_ui_downloads::QueueFields) -> Value {
    json!({
        "name": fields.name,
        "speedLimitKbps": fields.speed_limit_kbps,
        "uploadLimitKbps": fields.upload_limit_kbps,
        "maxConcurrent": fields.max_concurrent,
        "defaultSaveDir": fields.default_save_dir,
        "defaultSegments": fields.default_segments,
        "defaultUserAgent": fields.default_user_agent,
    })
}

impl DownloadsPort for AgentDownloadsPort {
    fn execute(&self, command: DownloadsCommand) -> PortFuture<DownloadsResult> {
        // Capture confirmations pause in transport, even if the caller cancels.
        // CreateMany can be resent idempotently with the same batchId.
        let torrent = matches!(&command, DownloadsCommand::SubmitTorrentFile { .. });
        let source = match &command {
            DownloadsCommand::Create(params) | DownloadsCommand::RecordFlv(params) => {
                Some(params.request.url.clone())
            }
            DownloadsCommand::CreateGroup { context, .. } => Some(context.url.clone()),
            DownloadsCommand::SubmitTorrentFile { path, .. } => Some(path.clone()),
            DownloadsCommand::SeedLocal(params) => Some(params.path.clone()),
            DownloadsCommand::Redownload(request, _) => Some(request.url.clone()),
            _ => None,
        };
        let pause = matches!(&command, DownloadsCommand::PauseAll);
        let resume = matches!(&command, DownloadsCommand::ResumeAll);
        // Close admission synchronously, before this RPC future can be scheduled.
        let revision = (pause || resume).then(|| self.client.submissions.begin_control(pause));
        let turn = revision.map(|_| self.client.submissions.control_turn());
        let client = self.client.clone();
        Box::pin(async move {
            let done = if let Some((previous, done)) = turn {
                if let Some(previous) = previous
                    && previous.await.is_err()
                {
                    log::debug!("previous global download command was cancelled");
                }
                Some(done)
            } else {
                None
            };
            let _boundary = if pause || resume {
                Some(client.submissions.boundary.lock().await)
            } else {
                None
            };
            // Read naming intent and provenance before restartFile can delete the original.
            // A lookup failure cannot have submitted a download, so don't suspend imports.
            let projection = if let DownloadsCommand::Redownload(_, task_id) = &command {
                load_redownload_projection(&client, task_id).await?
            } else {
                RedownloadProjection::default()
            };
            let result = Self::execute_rpc(client.clone(), command, projection).await;
            if let Some(revision) = revision {
                client
                    .submissions
                    .complete_control(revision, resume, result.is_ok());
            }
            if let Some(source) = source
                && result.as_ref().is_err_and(|error| match error.reason {
                    Some(
                        fluxdown_protocol::ErrorReason::RpcRequestNotSubmitted
                        | fluxdown_protocol::ErrorReason::RpcCapabilitiesRefreshing,
                    ) => false,
                    // Transport already interrupted a torrent file with a lost reply.
                    Some(fluxdown_protocol::ErrorReason::RpcReplyLost) => !torrent,
                    _ => {
                        !error.dispatch_not_delivered
                            && matches!(
                                error.code,
                                fluxdown_protocol::ApplicationErrorCode::Unavailable
                                    | fluxdown_protocol::ApplicationErrorCode::Timeout
                            )
                    }
                })
            {
                // The server may have committed this command. Never retry it;
                // retain the remaining list until explicit ResumeAll after reconnect.
                client.submissions.interrupt(Some(source));
            }
            if let Some(done) = done
                && done.send(()).is_err()
            {
                log::debug!("global download command successor released");
            }
            result
        })
    }
}

async fn persisted_task(
    client: &AgentClient,
    task_id: String,
) -> Result<fluxdown_protocol::TaskDto, fluxdown_protocol::RpcErrorData> {
    client
        .call(
            method::DAEMON_TASK_GET,
            Some(json!({ "taskId": task_id, "persisted": true })),
        )
        .await
}

#[cfg(any(windows, test))]
pub(crate) async fn shell_task_args(
    client: &AgentClient,
    task_id: String,
    reveal: bool,
) -> Result<[String; 3], fluxdown_protocol::RpcErrorData> {
    use fluxdown_protocol::shell_open::{OPEN_TASK_ARG, REVEAL_TASK_ARG};

    let task = persisted_task(client, task_id).await?;
    let flag = if reveal {
        REVEAL_TASK_ARG
    } else {
        OPEN_TASK_ARG
    };
    Ok([flag.to_owned(), task.save_dir, task.file_name])
}

impl AgentDownloadsPort {
    fn execute_rpc(
        client: Arc<AgentClient>,
        command: DownloadsCommand,
        projection: RedownloadProjection,
    ) -> PortFuture<DownloadsResult> {
        Box::pin(async move {
            let mut capture_boundary = None;
            let (method, params) = match command {
                DownloadsCommand::ReadPersistedTask { task_id } => {
                    let task = persisted_task(&client, task_id).await?;
                    return Ok(DownloadsResult::PersistedTask(Box::new(task)));
                }
                DownloadsCommand::TaskEditInfo { ref task_id }
                | DownloadsCommand::TaskRecoverySource { ref task_id } => {
                    let snapshot: fluxdown_protocol::TaskEditSnapshot = client
                        .call(
                            method::DAEMON_TASK_EDIT_INFO,
                            Some(json!({ "taskId": task_id })),
                        )
                        .await?;
                    if matches!(command, DownloadsCommand::TaskRecoverySource { .. }) {
                        let source = if snapshot.task_id == *task_id {
                            snapshot
                                .browser_source
                                .and_then(|source| recovery_source(snapshot.url, source))
                        } else {
                            None
                        };
                        return Ok(DownloadsResult::TaskRecoverySource(source));
                    }
                    return Ok(DownloadsResult::TaskEditInfo(Box::new(snapshot)));
                }
                DownloadsCommand::EditTask(params) => {
                    (method::DAEMON_TASK_EDIT, serialize(params)?)
                }
                DownloadsCommand::TaskActivity(query) => {
                    let page = client
                        .call(method::DAEMON_TASK_ACTIVITY, Some(query))
                        .await?;
                    return Ok(DownloadsResult::TaskActivity(page));
                }
                DownloadsCommand::TaskSpeedHistory(query) => {
                    let history = client
                        .call(method::DAEMON_TASK_SPEED_HISTORY, Some(query))
                        .await?;
                    return Ok(DownloadsResult::TaskSpeedHistory(history));
                }
                DownloadsCommand::BtStatus(params) => {
                    let status = client
                        .call(method::DAEMON_TASK_BT_STATUS, Some(params))
                        .await?;
                    return Ok(DownloadsResult::BtStatus(status));
                }
                DownloadsCommand::BtFiles { task_id } => {
                    let files = client
                        .call(
                            method::DAEMON_TASK_BT_FILES,
                            Some(json!({ "taskId": task_id })),
                        )
                        .await?;
                    return Ok(DownloadsResult::BtFiles(files));
                }
                DownloadsCommand::Ed2kStatus(params) => {
                    let status: fluxdown_protocol::Ed2kStatusDto = client
                        .call(method::DAEMON_TASK_ED2K_STATUS, Some(params))
                        .await?;
                    return Ok(DownloadsResult::Ed2kStatus(Box::new(status)));
                }
                DownloadsCommand::Ed2kIdCheck => {
                    let network = client
                        .call(method::DAEMON_ED2K_ID_CHECK, Some(json!({})))
                        .await?;
                    return Ok(DownloadsResult::Ed2kNetwork(network));
                }
                DownloadsCommand::BtGuardAddEntry(params) => {
                    (method::DAEMON_BT_GUARD_ENTRIES_ADD, serialize(params)?)
                }
                DownloadsCommand::BtGuardBanClient { value } => {
                    return ban_client(&client, &value)
                        .await
                        .map(DownloadsResult::Value);
                }
                DownloadsCommand::BtGuardEvidence { ip_group } => {
                    let (entries_params, events_params) = evidence_params(&ip_group);
                    let entries: fluxdown_protocol::BtGuardEntriesListDto = client
                        .call(method::DAEMON_BT_GUARD_ENTRIES_LIST, Some(entries_params))
                        .await?;
                    let events: fluxdown_protocol::BtGuardEventsListDto = client
                        .call(method::DAEMON_BT_GUARD_EVENTS_LIST, Some(events_params))
                        .await?;
                    return Ok(DownloadsResult::BtGuardEvidence(
                        fluxdown_ui_downloads::BtGuardEvidence {
                            entries: entries.items,
                            events: events.items,
                        },
                    ));
                }
                DownloadsCommand::FileIcon(params) => {
                    let icon: fluxdown_protocol::PlatformFileIconDto = client
                        .call(method::AGENT_PLATFORM_FILE_ICON, Some(params))
                        .await?;
                    let png = base64::engine::general_purpose::STANDARD
                        .decode(icon.png)
                        .map_err(|_| internal_error())?;
                    return Ok(DownloadsResult::FileIcon(png));
                }
                DownloadsCommand::CreateMany(params) => {
                    let result = client
                        .call(method::DAEMON_TASK_CREATE_MANY, Some(params))
                        .await?;
                    return Ok(DownloadsResult::CreateMany(result));
                }
                DownloadsCommand::Create(params) => {
                    (method::DAEMON_TASK_CREATE, serialize(params)?)
                }
                DownloadsCommand::RecordFlv(params) => {
                    (method::DAEMON_TASK_RECORD_FLV, serialize(params)?)
                }
                DownloadsCommand::Pause { task_id } => {
                    (method::DAEMON_TASK_PAUSE, json!({ "taskId": task_id }))
                }
                DownloadsCommand::Resume { task_id } => {
                    (method::DAEMON_TASK_RESUME, json!({ "taskId": task_id }))
                }
                DownloadsCommand::SaveHtmlResponse { task_id } => {
                    (method::DAEMON_TASK_SAVE_HTML, json!({ "taskId": task_id }))
                }
                DownloadsCommand::Rename { task_id, file_name } => (
                    method::DAEMON_TASK_RENAME,
                    json!({ "taskId": task_id, "fileName": file_name }),
                ),
                DownloadsCommand::ChangeUrl { task_id, url } => (
                    method::DAEMON_TASK_CHANGE_URL,
                    serialize(fluxdown_protocol::ChangeTaskUrlParams {
                        task_id,
                        url,
                        audio_url: None,
                    })?,
                ),
                DownloadsCommand::SetProxy { task_id, proxy_url } => (
                    method::DAEMON_TASK_SET_PROXY,
                    serialize(fluxdown_protocol::SetTaskProxyParams { task_id, proxy_url })?,
                ),
                DownloadsCommand::SetSegments { task_id, segments } => (
                    method::DAEMON_TASK_SET_SEGMENTS,
                    serialize(fluxdown_protocol::SetTaskSegmentsParams { task_id, segments })?,
                ),
                DownloadsCommand::SetPiecePicking {
                    task_id,
                    sequential,
                    first_last_pieces_first,
                } => (
                    method::DAEMON_TASK_SET_PIECE_PICKING,
                    serialize(fluxdown_protocol::SetTaskPiecePickingParams {
                        task_id,
                        sequential,
                        first_last_pieces_first,
                    })?,
                ),
                DownloadsCommand::SetFilePriorities(params) => {
                    (method::DAEMON_TASK_SET_FILE_PRIORITIES, serialize(params)?)
                }
                DownloadsCommand::RenameBtFile(params) => {
                    (method::DAEMON_TASK_RENAME_BT_FILE, serialize(params)?)
                }
                DownloadsCommand::RecheckTask { task_id } => {
                    (method::DAEMON_TASK_RECHECK, json!({ "taskId": task_id }))
                }
                DownloadsCommand::MoveStorage(params) => {
                    (method::DAEMON_TASK_MOVE_STORAGE, serialize(params)?)
                }
                DownloadsCommand::SetBtLimits(params) => {
                    (method::DAEMON_TASK_SET_BT_LIMITS, serialize(params)?)
                }
                DownloadsCommand::SetSuperSeeding(params) => {
                    (method::DAEMON_TASK_SET_SUPER_SEEDING, serialize(params)?)
                }
                DownloadsCommand::AddWebSeed(params) => {
                    (method::DAEMON_TASK_ADD_WEB_SEED, serialize(params)?)
                }
                DownloadsCommand::Reannounce { task_id } => {
                    (method::DAEMON_TASK_REANNOUNCE, json!({ "taskId": task_id }))
                }
                DownloadsCommand::VerifyTask { task_id } => {
                    let result = client
                        .call(
                            method::DAEMON_TASK_VERIFY,
                            Some(json!({ "taskId": task_id })),
                        )
                        .await?;
                    return Ok(DownloadsResult::TaskVerify(result));
                }
                DownloadsCommand::HashTask {
                    task_id,
                    algorithm,
                    expected_hex,
                } => {
                    let result = client
                        .call(
                            method::DAEMON_TASK_HASH,
                            Some(serialize(fluxdown_protocol::DaemonTaskHashParams {
                                task_id,
                                algorithm,
                                expected_hex,
                            })?),
                        )
                        .await?;
                    return Ok(DownloadsResult::TaskHash(result));
                }
                DownloadsCommand::TorrentShare {
                    task_id,
                    include_torrent,
                } => {
                    let share: fluxdown_protocol::TorrentShareDto = client
                        .call(
                            method::DAEMON_TASK_TORRENT_SHARE,
                            Some(serialize(fluxdown_protocol::DaemonTorrentShareParams {
                                task_id,
                                include_torrent,
                            })?),
                        )
                        .await?;
                    let torrent = share
                        .torrent_b64
                        .map(|encoded| base64::engine::general_purpose::STANDARD.decode(encoded))
                        .transpose()
                        .map_err(|_| internal_error())?;
                    return Ok(DownloadsResult::TorrentShare(
                        fluxdown_ui_downloads::TorrentShare {
                            name: share.name,
                            magnet: share.magnet,
                            torrent,
                        },
                    ));
                }
                DownloadsCommand::CreateFromTorrent { task_id } => (
                    method::DAEMON_TASK_CREATE_FROM_TORRENT,
                    json!({ "taskId": task_id }),
                ),
                DownloadsCommand::SeedLocal(params) => {
                    (method::DAEMON_TASK_SEED_LOCAL, serialize(*params)?)
                }
                DownloadsCommand::Delete {
                    task_id,
                    delete_files,
                } => (
                    method::DAEMON_TASK_DELETE,
                    json!({ "taskId": task_id, "deleteFiles": delete_files }),
                ),
                DownloadsCommand::ClearTaskFile { task_id } => {
                    (method::DAEMON_TASK_CLEAR_FILE, json!({ "taskId": task_id }))
                }
                DownloadsCommand::RestartMissingFile { task_id } => (
                    method::DAEMON_TASK_RESTART_FILE,
                    json!({ "taskId": task_id }),
                ),
                DownloadsCommand::PauseMany { task_ids } => (
                    method::DAEMON_TASK_PAUSE_MANY,
                    json!({ "taskIds": task_ids }),
                ),
                DownloadsCommand::ResumeMany { task_ids } => (
                    method::DAEMON_TASK_RESUME_MANY,
                    json!({ "taskIds": task_ids }),
                ),
                DownloadsCommand::DeleteMany {
                    task_ids,
                    delete_files,
                } => (
                    method::DAEMON_TASK_DELETE_MANY,
                    json!({ "taskIds": task_ids, "deleteFiles": delete_files }),
                ),
                DownloadsCommand::CleanUnfinished { task_ids } => {
                    let deleted: usize = client
                        .call(
                            method::DAEMON_TASK_CLEAN_UNFINISHED,
                            Some(json!({ "taskIds": task_ids })),
                        )
                        .await?;
                    return Ok(DownloadsResult::CleanedUnfinished(deleted));
                }
                DownloadsCommand::PauseAll => (method::DAEMON_TASK_PAUSE_ALL, json!({})),
                DownloadsCommand::ResumeAll => (method::DAEMON_TASK_RESUME_ALL, json!({})),
                DownloadsCommand::IgnorePluginRetry { task_id } => (
                    method::DAEMON_PLUGIN_IGNORE_RETRY,
                    json!({ "taskId": task_id }),
                ),
                DownloadsCommand::ToggleBoost { task_id } => {
                    (method::DAEMON_QUEUE_BOOST, json!({ "id": task_id }))
                }
                DownloadsCommand::Redownload(request, task_id) => {
                    let create = serialize(projection.recreate(*request))?;
                    let outcome: TaskRestartFileOutcome = client
                        .call(
                            method::DAEMON_TASK_RESTART_FILE,
                            Some(json!({
                                "taskId": task_id,
                                "recreateIfPresent": true,
                                "recreate": &create,
                            })),
                        )
                        .await?;
                    match outcome {
                        TaskRestartFileOutcome::RestartedInPlace => {
                            return Ok(DownloadsResult::RestartedInPlace);
                        }
                        TaskRestartFileOutcome::Recreated(task_id) => {
                            return Ok(DownloadsResult::Value(json!({ "taskId": task_id })));
                        }
                        // An older host has only deleted the original.
                        TaskRestartFileOutcome::Recreate => (method::DAEMON_TASK_CREATE, create),
                    }
                }
                DownloadsCommand::MoveToQueue { task_id, queue_id } => (
                    method::DAEMON_QUEUE_MOVE_TASK,
                    json!({ "taskId": task_id, "queueId": queue_id }),
                ),
                DownloadsCommand::SetSeedLimits { task_id, limits } => (
                    method::DAEMON_TASK_SET_SEED_LIMITS,
                    json!({
                        "taskId": task_id,
                        "ratioLimitMilli": limits.ratio_limit_milli,
                        "postRatioLimitMilli": limits.post_ratio_limit_milli,
                        "seedTimeLimitMinutes": limits.seed_time_limit_minutes,
                        "inactiveTimeLimitMinutes": limits.inactive_time_limit_minutes,
                        "uploadLimitBps": limits.upload_limit_bps,
                    }),
                ),
                DownloadsCommand::PatchConfig {
                    values,
                    expected_revision,
                } => (
                    method::DAEMON_CONFIG_PATCH,
                    json!({ "expectedRevision": expected_revision, "values": values }),
                ),
                DownloadsCommand::QueueCreate(fields) => {
                    (method::DAEMON_QUEUE_CREATE, queue_fields(&fields))
                }
                DownloadsCommand::QueueUpdate { queue_id, fields } => {
                    let mut params = queue_fields(&fields);
                    if let Value::Object(map) = &mut params {
                        map.insert("queueId".to_owned(), Value::String(queue_id));
                    }
                    (method::DAEMON_QUEUE_UPDATE, params)
                }
                DownloadsCommand::QueueSchedule {
                    queue_id,
                    enabled,
                    start_time,
                    stop_time,
                    days,
                } => (
                    method::DAEMON_QUEUE_SCHEDULE,
                    json!({
                        "queueId": queue_id,
                        "enabled": enabled,
                        "startTime": start_time,
                        "stopTime": stop_time,
                        "days": days,
                    }),
                ),
                DownloadsCommand::QueueStart { queue_id } => {
                    (method::DAEMON_QUEUE_START, json!({ "queueId": queue_id }))
                }
                DownloadsCommand::QueueStop { queue_id } => {
                    (method::DAEMON_QUEUE_STOP, json!({ "queueId": queue_id }))
                }
                DownloadsCommand::QueueDelete { queue_id } => {
                    (method::DAEMON_QUEUE_DELETE, json!({ "queueId": queue_id }))
                }
                DownloadsCommand::GroupPause { group_id } => {
                    (method::DAEMON_GROUP_PAUSE, json!({ "groupId": group_id }))
                }
                DownloadsCommand::GroupResume { group_id } => {
                    (method::DAEMON_GROUP_RESUME, json!({ "groupId": group_id }))
                }
                DownloadsCommand::GroupDelete {
                    group_id,
                    delete_files,
                } => (
                    method::DAEMON_GROUP_DELETE,
                    json!({ "groupId": group_id, "deleteFiles": delete_files }),
                ),
                DownloadsCommand::ResolveSelection(params) => {
                    (method::DAEMON_SELECTION_RESOLVE, serialize(params)?)
                }
                DownloadsCommand::CaptureResolve(params, boundary) => {
                    capture_boundary = boundary;
                    (method::AGENT_CAPTURE_RESOLVE, serialize(params)?)
                }
                DownloadsCommand::ResolvePreview {
                    request,
                    transaction_id,
                } => {
                    let preview = match transaction_id {
                        Some(transaction_id) => {
                            client
                                .call(
                                    method::AGENT_CAPTURE_PREVIEW,
                                    Some(fluxdown_protocol::CapturePreviewParams {
                                        transaction_id,
                                        request: *request,
                                    }),
                                )
                                .await?
                        }
                        None => {
                            client
                                .call(
                                    method::DAEMON_GROUP_RESOLVE_PREVIEW,
                                    Some(preview_request(*request)),
                                )
                                .await?
                        }
                    };
                    return Ok(DownloadsResult::Preview(Box::new(preview)));
                }
                DownloadsCommand::CreateGroup {
                    mut request,
                    context,
                    transaction_id,
                } => match transaction_id {
                    Some(transaction_id) => (
                        method::AGENT_CAPTURE_CREATE_GROUP,
                        serialize(fluxdown_protocol::CaptureCreateGroupParams {
                            transaction_id,
                            request: *request,
                            context: *context,
                        })?,
                    ),
                    None => {
                        apply_basic_auth(&mut request.extra_headers, &context);
                        let value: Value = client
                            .call(method::DAEMON_GROUP_CREATE, Some(request))
                            .await?;
                        if context.save_site_auth && !context.http_user.is_empty() {
                            let credentials = fluxdown_protocol::SiteAuthSaveRequest {
                                site: context.url,
                                user: context.http_user,
                                pass: context.http_password,
                            };
                            if let Err(error) = client
                                .call::<_, Value>(method::DAEMON_SITE_AUTH_SAVE, Some(credentials))
                                .await
                            {
                                log::warn!(
                                    "group created but HTTP credentials could not be saved: {:?}",
                                    error.code
                                );
                            }
                        }
                        return Ok(DownloadsResult::Value(value));
                    }
                },
                DownloadsCommand::SiteAuthMatch { url } => (
                    method::DAEMON_SITE_AUTH_MATCH,
                    serialize(fluxdown_protocol::SiteAuthMatchParams { url })?,
                ),
                DownloadsCommand::ProbeLink { url } => (
                    method::DAEMON_LINK_PROBE,
                    serialize(fluxdown_protocol::LinkProbeParams { url })?,
                ),
                DownloadsCommand::DefaultFileExists { file_name } => (
                    method::DAEMON_FS_DEFAULT_FILE_EXISTS,
                    json!({ "fileName": file_name }),
                ),
                DownloadsCommand::PreflightCreate(params) => {
                    let result = client
                        .call(method::DAEMON_TASK_PREFLIGHT_CREATE, Some(params))
                        .await?;
                    return Ok(DownloadsResult::CreatePreflight(result));
                }
                DownloadsCommand::RemoteDispatch(params) => {
                    (method::AGENT_REMOTE_DISPATCH, serialize(params)?)
                }
                DownloadsCommand::LinkDispatch(params) => {
                    (method::AGENT_LINK_DISPATCH, serialize(params)?)
                }
                DownloadsCommand::RemoteCommand(params) => {
                    (method::AGENT_REMOTE_COMMAND, serialize(params)?)
                }
                DownloadsCommand::RemoteCommandMany(params) => {
                    let result: fluxdown_protocol::RemoteCommandManyResult = client
                        .call(method::AGENT_REMOTE_COMMAND_MANY, Some(params))
                        .await?;
                    return remote_many_outcome(result);
                }
                // Windows 由前台界面进程拉起一次性 agent 打开，系统才会把窗口置前（见 shell_open）。
                #[cfg(windows)]
                DownloadsCommand::OpenTask { task_id } => {
                    crate::shell_open::task(&client, task_id, false).await?;
                    return Ok(DownloadsResult::Unit);
                }
                #[cfg(windows)]
                DownloadsCommand::RevealTask { task_id } => {
                    crate::shell_open::task(&client, task_id, true).await?;
                    return Ok(DownloadsResult::Unit);
                }
                #[cfg(not(windows))]
                DownloadsCommand::OpenTask { task_id } => (
                    method::AGENT_PLATFORM_OPEN_TASK,
                    json!({ "taskId": task_id }),
                ),
                #[cfg(not(windows))]
                DownloadsCommand::RevealTask { task_id } => (
                    method::AGENT_PLATFORM_REVEAL_TASK,
                    json!({ "taskId": task_id }),
                ),
                // 剪贴板不涉及前台授权，Windows 同样由常驻 agent 写入（进程常驻，X11 剪贴板内容不丢）。
                DownloadsCommand::CopyTaskFiles { task_ids } => (
                    method::AGENT_PLATFORM_COPY_TASK_FILES,
                    serialize(fluxdown_protocol::PlatformCopyTaskFilesParams { task_ids })?,
                ),
                DownloadsCommand::RescanFiles => (method::DAEMON_TASK_RESCAN, json!({})),
                DownloadsCommand::SubmitTorrentFile {
                    path,
                    silent,
                    save_dir,
                    queue_id,
                    start_paused,
                } => (
                    method::AGENT_CAPTURE_SUBMIT_TORRENT_FILE,
                    torrent_file_params(path, silent, save_dir, queue_id, start_paused),
                ),
                DownloadsCommand::SetLocalPreference { key, value } => (
                    method::AGENT_PREFERENCES_PATCH,
                    json!({ "values": { key: value }, "sync": false }),
                ),
                DownloadsCommand::SetSyncedPreference { key, value } => (
                    method::AGENT_PREFERENCES_PATCH,
                    json!({ "values": { key: value } }),
                ),
            };
            let value: Value = client
                .call_with_capture_boundary(method, Some(params), capture_boundary)
                .await?;
            Ok(if value == json!({ "ok": true }) {
                DownloadsResult::Unit
            } else {
                DownloadsResult::Value(value)
            })
        })
    }
}

fn recovery_source(
    task_url: String,
    source: fluxdown_protocol::daemon::BrowserSource,
) -> Option<BrowserRecoverySource> {
    for (url, first_request) in [(source.page_url, false), (source.first_url, true)] {
        if let Some(url) = url
            && let Some(origin) = browser_source_origin(&url)
        {
            return Some(BrowserRecoverySource {
                task_url,
                url,
                origin,
                first_request,
            });
        }
    }
    None
}

fn browser_source_origin(url: &str) -> Option<String> {
    // Reject ambiguous authority/userinfo before the URL parser can normalize it away.
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        || authority.is_empty()
        || authority.contains('@')
        || url.contains(|c: char| c == '\\' || c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let parsed = reqwest::Url::parse(url).ok()?;
    Some(parsed.origin().ascii_serialization())
}

#[cfg(test)]
mod recovery_tests {
    use super::recovery_source;
    use fluxdown_protocol::daemon::BrowserSource;

    #[test]
    fn only_display_the_canonical_origin_of_the_preferred_page() {
        let page = "https://BÜCHER.example:8443/secret-path?token=abc#private";
        let selected = recovery_source(
            "https://download.example/item".into(),
            BrowserSource {
                page_url: Some(page.into()),
                first_url: Some("https://cdn.example/file".into()),
            },
        )
        .expect("valid browser page");
        assert!(!selected.first_request);
        assert_eq!(selected.url, page);
        assert_eq!(selected.origin, "https://xn--bcher-kva.example:8443");
    }

    #[test]
    fn skip_invalid_sources_and_fall_back_to_a_valid_first_request() {
        for invalid in [
            "",
            "javascript:alert(1)",
            "https:///host",
            "https://user:password@private.example/",
            "https://@private.example/",
            "https://private.example\\@other.example",
            "https://[invalid]/",
            "https://private.example:70000/",
            "https://some.example/\nsecret",
            "https://invalid.example\0/",
            "https://999.999.999.999/",
        ] {
            let selected = recovery_source(
                "https://download.example/item".into(),
                BrowserSource {
                    page_url: Some(invalid.into()),
                    first_url: Some("http://[::1]:8080/file?signature=my-token".into()),
                },
            )
            .expect("valid first request");
            assert!(selected.first_request);
            assert_eq!(selected.origin, "http://[::1]:8080");
        }
        assert!(
            recovery_source(
                "https://download.example/item".into(),
                BrowserSource {
                    page_url: None,
                    first_url: Some("file:///private".into()),
                },
            )
            .is_none()
        );
    }
}

fn serialize<T: serde::Serialize>(value: T) -> Result<Value, fluxdown_protocol::RpcErrorData> {
    serde_json::to_value(value).map_err(|_| internal_error())
}

/// 「查看证据」的两次查询参数：条目取覆盖该 IP 的全部名单条目，事件按 IP 组精确过滤，均由 daemon 筛选。
fn evidence_params(
    ip_group: &str,
) -> (
    fluxdown_protocol::BtGuardEntriesListParams,
    fluxdown_protocol::BtGuardEventsListParams,
) {
    (
        fluxdown_protocol::BtGuardEntriesListParams {
            contains_ip: Some(ip_group.to_owned()),
            limit: fluxdown_protocol::BT_GUARD_LIST_MAX_LIMIT,
            ..Default::default()
        },
        fluxdown_protocol::BtGuardEventsListParams {
            ip_group: Some(ip_group.to_owned()),
            limit: fluxdown_protocol::BT_GUARD_LIST_MAX_LIMIT,
            ..Default::default()
        },
    )
}

/// `agent.remote.commandMany` 结果 → 命令结果：全部成功为 `Unit`；有失败时以第一条失败的错误
/// 返回（页面横幅按其 `reason` 给出原因；已成功的行由 agent 投影即时更新）。
fn remote_many_outcome(
    result: fluxdown_protocol::RemoteCommandManyResult,
) -> Result<DownloadsResult, fluxdown_protocol::RpcErrorData> {
    match result.failed.into_iter().next() {
        Some(failure) => Err(failure.error),
        None => Ok(DownloadsResult::Unit),
    }
}

fn internal_error() -> fluxdown_protocol::RpcErrorData {
    fluxdown_protocol::RpcErrorData::new(fluxdown_protocol::ApplicationErrorCode::Internal, false)
}

fn preview_request(
    mut request: fluxdown_protocol::CreateTaskRequest,
) -> fluxdown_protocol::ResolvePreviewRequest {
    let mut extra_headers = request.headers.take().unwrap_or_default();
    apply_basic_auth(&mut extra_headers, &request);
    fluxdown_protocol::ResolvePreviewRequest {
        url: request.url,
        cookies: request.cookies,
        referrer: request.referrer,
        user_agent: request.user_agent,
        extra_headers,
    }
}

fn apply_basic_auth(
    headers: &mut std::collections::HashMap<String, String>,
    request: &fluxdown_protocol::CreateTaskRequest,
) {
    if !request.http_user.is_empty() {
        headers.retain(|name, _| !name.eq_ignore_ascii_case("authorization"));
        let credentials = base64::engine::general_purpose::STANDARD
            .encode(format!("{}:{}", request.http_user, request.http_password));
        headers.insert("Authorization".to_owned(), format!("Basic {credentials}"));
    }
}

/// `agent.capture.submitTorrentFile` 参数：`saveDir` / `queueId` / `startPaused` 仅在表单入口
/// 携带，缺省时省略，agent 维持原有默认行为。
fn torrent_file_params(
    path: String,
    silent: bool,
    save_dir: Option<String>,
    queue_id: Option<String>,
    start_paused: Option<bool>,
) -> Value {
    let mut params = json!({ "path": path, "silent": silent });
    if let Value::Object(map) = &mut params {
        if let Some(save_dir) = save_dir {
            map.insert("saveDir".to_owned(), Value::String(save_dir));
        }
        if let Some(queue_id) = queue_id {
            map.insert("queueId".to_owned(), Value::String(queue_id));
        }
        if let Some(start_paused) = start_paused {
            map.insert("startPaused".to_owned(), Value::Bool(start_paused));
        }
    }
    params
}

#[cfg(test)]
mod evidence_params_tests {
    use super::evidence_params;

    #[test]
    fn evidence_queries_are_filtered_by_the_daemon() {
        let (entries, events) = evidence_params("2001:db8::/64");
        assert_eq!(entries.contains_ip.as_deref(), Some("2001:db8::/64"));
        assert!(entries.query.is_none());
        assert_eq!(events.ip_group.as_deref(), Some("2001:db8::/64"));
    }
}

#[cfg(test)]
mod remote_many_tests {
    use fluxdown_protocol::{
        ApplicationErrorCode, ErrorReason, RemoteCommandFailure, RemoteCommandManyResult,
        RpcErrorData,
    };
    use fluxdown_ui_downloads::DownloadsResult;

    use super::remote_many_outcome;

    #[test]
    fn all_succeeded_is_unit() {
        let result = RemoteCommandManyResult {
            succeeded: vec!["a".to_owned(), "b".to_owned()],
            failed: Vec::new(),
        };
        assert!(matches!(
            remote_many_outcome(result),
            Ok(DownloadsResult::Unit)
        ));
    }

    #[test]
    fn first_failure_becomes_the_command_error() {
        let gone = RpcErrorData::new(ApplicationErrorCode::NotFound, false)
            .with_reason(ErrorReason::RemoteTaskGone);
        let offline = RpcErrorData::new(ApplicationErrorCode::Unavailable, false)
            .with_reason(ErrorReason::TargetDeviceOffline);
        let result = RemoteCommandManyResult {
            succeeded: vec!["a".to_owned()],
            failed: vec![
                RemoteCommandFailure {
                    task_id: "b".to_owned(),
                    error: gone.clone(),
                },
                RemoteCommandFailure {
                    task_id: "c".to_owned(),
                    error: offline,
                },
            ],
        };
        assert!(matches!(remote_many_outcome(result), Err(error) if error == gone));
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::torrent_file_params;

    #[tokio::test]
    async fn new_import_waits_while_paused_and_stale_resume_cannot_reopen_gate() {
        let gate = super::SubmissionGate::default();
        gate.set_ready(true);
        let first = gate.pause();
        let admission = gate.admit();
        tokio::pin!(admission);
        assert!(futures_util::poll!(&mut admission).is_pending());
        let latest = gate.pause();
        gate.resume(first);
        assert!(futures_util::poll!(&mut admission).is_pending());
        gate.resume(latest);
        let guard = admission.await.expect("resumed admission");
        drop(guard);
        gate.set_ready(false);
        let admission = gate.admit();
        tokio::pin!(admission);
        assert!(futures_util::poll!(&mut admission).is_pending());
        gate.set_ready(true);
        drop(admission.await.expect("reconnected admission"));
    }

    #[tokio::test]
    async fn global_controls_keep_call_order_even_when_polled_in_reverse() {
        let gate = super::SubmissionGate::default();
        let (first, first_done) = gate.control_turn();
        let (second, second_done) = gate.control_turn();
        assert!(first.is_none());
        let second = second.expect("prior control");
        tokio::pin!(second);
        assert!(futures_util::poll!(&mut second).is_pending());
        first_done.send(()).expect("second control remains queued");
        second.await.expect("first control completed");
        second_done.send(()).expect("gate retains control tail");
    }

    #[test]
    fn user_initiated_torrent_carries_form_options() {
        let params = torrent_file_params(
            "/tmp/a.torrent".to_owned(),
            false,
            Some("/data".to_owned()),
            Some("q1".to_owned()),
            Some(true),
        );
        assert_eq!(
            params,
            json!({
                "path": "/tmp/a.torrent",
                "silent": false,
                "saveDir": "/data",
                "queueId": "q1",
                "startPaused": true,
            })
        );
    }

    #[test]
    fn torrent_without_form_options_omits_them() {
        let params = torrent_file_params("/tmp/a.torrent".to_owned(), true, None, None, None);
        assert_eq!(params, json!({ "path": "/tmp/a.torrent", "silent": true }));
    }

    #[test]
    fn redownload_recreates_with_the_stored_name_intent_and_provenance() {
        let page_url = "https://example.test/page";
        for (explicit, name_is_hint) in [(Some(false), true), (Some(true), false), (None, false)] {
            let mut response = json!({"browserSource": {"pageUrl": page_url}});
            if let Some(explicit) = explicit {
                response["nameExplicit"] = json!(explicit);
            }
            let projection: super::RedownloadProjection =
                serde_json::from_value(response).expect("redownload metadata");
            let request = serde_json::from_value(json!({
                "url": "https://example.test/file",
                "fileName": "Saved file.zip",
                "saveDir": "/archive",
            }))
            .expect("saved task request");
            let params = projection.recreate(request);
            assert_eq!(params.request.file_name, "Saved file.zip");
            assert_eq!(params.request.save_dir, "/archive");
            assert!(params.fresh_download);
            assert!(params.category_route.is_none());
            assert_eq!(params.name_is_hint, name_is_hint);
            assert_eq!(
                params
                    .browser_source
                    .expect("original provenance")
                    .page_url
                    .as_deref(),
                Some(page_url)
            );
        }
    }

    #[test]
    fn redownload_preserves_hls_intent_for_an_extensionless_signed_url() {
        let url = "https://cdn.example.test/play?signature=a%2Fb";
        for response in [json!({"hlsHint": true}), json!({})] {
            let expected = response.get("hlsHint").cloned();
            let projection: super::RedownloadProjection =
                serde_json::from_value(response).expect("redownload metadata");
            let request = serde_json::from_value(json!({
                "url": url,
                "fileName": "Saved clip.mp4",
            }))
            .expect("saved task request");
            let params = super::serialize(projection.recreate(request)).expect("create params");
            assert_eq!(params["request"]["url"], url);
            assert_eq!(params.get("hlsHint"), expected.as_ref());
        }
    }
}

/// 读最新配置 → 追加名字封禁规则 → 带版本写回；版本冲突时重取重放。
async fn ban_client(
    client: &AgentClient,
    value: &str,
) -> Result<Value, fluxdown_protocol::RpcErrorData> {
    use fluxdown_protocol::{ApplicationErrorCode, DaemonConfigPatch, DaemonConfigSnapshot};
    use fluxdown_ui_downloads::{BanClientEdit, CLIENT_RULES_KEY, append_ban_client_rule};
    const MAX_CONFLICT_RETRIES: usize = 3;
    let mut conflicts = 0;
    loop {
        let snapshot: DaemonConfigSnapshot = client
            .call(method::DAEMON_CONFIG_GET, Some(json!({})))
            .await?;
        let current = snapshot
            .values
            .get(CLIENT_RULES_KEY)
            .map_or("", String::as_str);
        let next = match append_ban_client_rule(current, value) {
            BanClientEdit::Added(next) => next,
            BanClientEdit::Exists => return Ok(Value::Bool(false)),
            BanClientEdit::Full => {
                return Err(fluxdown_protocol::RpcErrorData::new(
                    ApplicationErrorCode::InvalidArgument,
                    false,
                ));
            }
        };
        let patch = DaemonConfigPatch {
            expected_revision: snapshot.revision,
            values: std::collections::BTreeMap::from([(CLIENT_RULES_KEY.to_owned(), next)]),
        };
        match client
            .call::<_, Value>(method::DAEMON_CONFIG_PATCH, Some(patch))
            .await
        {
            Ok(_) => return Ok(Value::Bool(true)),
            Err(error)
                if error.code == ApplicationErrorCode::Conflict
                    && conflicts < MAX_CONFLICT_RETRIES =>
            {
                conflicts += 1;
            }
            Err(error) => return Err(error),
        }
    }
}
